use super::export_links::{Destination, ExportLinks};
use crate::error::ImporterError;
use crate::notion::page::CollabResource;
use crate::util::{FileId, upload_file_url};
use collab::core::collab::default_client_id;
use collab_document::blocks::{Block, BlockType, DocumentData};
use collab_document::document::Document;
use collab_document::document_data::generate_id;
use collab_document::importer::md_importer::MDImporter;
use fancy_regex::Regex;
use markdown::{mdast::Node, to_mdast};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde_json::{Value, json};

// A blob key includes the source extension. Encode URL delimiters within it
// while retaining the padded base64 used by the storage key.
const BLOB_SEGMENT: &AsciiSet = &CONTROLS
  .add(b' ')
  .add(b'"')
  .add(b'#')
  .add(b'%')
  .add(b'/')
  .add(b'<')
  .add(b'>')
  .add(b'?')
  .add(b'`')
  .add(b'{')
  .add(b'}')
  .add(b'\\');
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

enum LinkLayout {
  Inline,
  Standalone,
  CodePreview(String),
  CalloutImage,
}

pub(super) struct MdLink {
  pub url: String,
  span: Range<usize>,
  label: String,
  label_span: Option<Range<usize>>,
  image: bool,
  layout: LinkLayout,
}

fn notion_markdown() -> MDImporter {
  let mut importer = MDImporter::new(None);
  // Notion exports equations with double dollars. A single dollar belongs to
  // currency or ordinary prose, even when another amount follows in the line.
  importer.parse_options.math_text_single_dollar = false;
  importer
}

const CALLOUT_MARKER: &str = "wiki-import-callout-";

fn prepare_emoji_callouts(
  text: &str,
) -> Result<(Cow<'_, str>, HashMap<String, String>), ImporterError> {
  let mut markers = HashMap::new();
  if !text.contains("<aside>") || !text.contains("</aside>") {
    return Ok((Cow::Borrowed(text), markers));
  }
  static OPEN_ASIDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^<aside[ \t>]").unwrap());
  static EMOJI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
      r"\A(?:\p{Extended_Pictographic}[\uFE0E\uFE0F]?\p{Emoji_Modifier}?",
      r"(?:\u200D\p{Extended_Pictographic}[\uFE0E\uFE0F]?\p{Emoji_Modifier}?)*",
      r"|\p{Regional_Indicator}{2}|[#*0-9]\uFE0F?\u20E3)\z"
    ))
    .unwrap()
  });
  let ast =
    to_mdast(text, &notion_markdown().parse_options).map_err(ImporterError::ParseMarkdownError)?;
  let Node::Root(root) = ast else {
    return Ok((Cow::Borrowed(text), markers));
  };
  let mut rewritten = String::new();
  let mut cursor = 0;
  let mut depth = 0usize;
  let mut open = None;

  for node in root.children {
    let Node::Html(html) = node else { continue };
    let Some(pos) = html.position else { continue };
    let raw = &text[pos.start.offset..pos.end.offset];
    let mut lines = raw.lines();
    let first = lines.next().unwrap_or("").trim_end();
    if OPEN_ASIDE.is_match(first).unwrap_or(false) {
      open = None;
      if first.to_ascii_lowercase().ends_with("</aside>")
        || lines
          .clone()
          .any(|line| line.trim().eq_ignore_ascii_case("</aside>"))
      {
        continue;
      }
      depth += 1;
      if depth == 1
        && first == "<aside>"
        && let (Some(title), None) = (lines.next(), lines.next())
      {
        let (icon, heading) = title.split_once(char::is_whitespace).unwrap_or((title, ""));
        if EMOJI.is_match(icon).unwrap_or(false) {
          open = Some((pos.start.offset..pos.end.offset, icon, heading.trim_start()));
        }
      }
    } else if first.eq_ignore_ascii_case("</aside>") {
      depth = depth.saturating_sub(1);
      if depth == 0
        && first == "</aside>"
        && let Some((span, icon, heading)) = open.take()
      {
        let marker = format!("{CALLOUT_MARKER}{}", uuid::Uuid::new_v4());
        rewritten.push_str(&text[cursor..span.start]);
        // Use the existing Markdown container parser for the callout's rich
        // text and children, then materialize it as a native block.
        rewritten.push_str("\n\n> ");
        rewritten.push_str(&marker);
        if !heading.is_empty() {
          rewritten.push(' ');
          rewritten.push_str(heading);
        }
        rewritten.push('\n');
        for line in text[span.end..pos.start.offset].lines().skip(1) {
          rewritten.push_str("> ");
          rewritten.push_str(line);
          rewritten.push('\n');
        }
        rewritten.push('\n');
        markers.insert(marker, icon.to_owned());
        // CommonMark may include the following prose in this HTML node.
        cursor = pos.start.offset + first.len();
      } else {
        open = None;
      }
    } else {
      // Only the exact wrapper belongs to this conversion. Other raw
      // HTML inside the pair remains on the existing literal path.
      open = None;
    }
  }

  if markers.is_empty() {
    return Ok((Cow::Borrowed(text), markers));
  }
  rewritten.push_str(&text[cursor..]);
  Ok((Cow::Owned(rewritten), markers))
}

pub(super) fn markdown_links(
  text: &str,
  is_local_image: impl Fn(&str) -> bool,
) -> Result<Vec<MdLink>, ImporterError> {
  let (text, _) = prepare_emoji_callouts(text)?;
  collect_markdown_links(&text, is_local_image)
}

fn collect_markdown_links(
  text: &str,
  is_local_image: impl Fn(&str) -> bool,
) -> Result<Vec<MdLink>, ImporterError> {
  let ast =
    to_mdast(text, &notion_markdown().parse_options).map_err(ImporterError::ParseMarkdownError)?;
  fn definitions<'a>(node: &'a Node, out: &mut HashMap<&'a str, &'a str>) {
    if let Node::Definition(d) = node {
      out.entry(&d.identifier).or_insert(&d.url);
    }
    if let Some(children) = node.children() {
      for child in children {
        definitions(child, out);
      }
    }
  }
  fn label_span(node: &Node) -> Option<Range<usize>> {
    fn is_text(node: &Node) -> bool {
      match node {
        Node::Text(_) | Node::InlineCode(_) | Node::InlineMath(_) => true,
        Node::Emphasis(_) | Node::Strong(_) | Node::Delete(_) => node
          .children()
          .is_some_and(|children| children.iter().all(is_text)),
        _ => false,
      }
    }
    let children = node.children()?;
    if !children.iter().all(is_text) {
      return None;
    }
    Some(children.first()?.position()?.start.offset..children.last()?.position()?.end.offset)
  }
  fn walk(
    node: &Node,
    text: &str,
    single: bool,
    defs: &HashMap<&str, &str>,
    out: &mut Vec<MdLink>,
  ) {
    if let Node::Html(_) = node
      && let Some(pos) = node.position()
      && let Some(link) = callout_image(&text[pos.start.offset..pos.end.offset], pos.start.offset)
    {
      out.push(link);
      return;
    }
    let result = match node {
      Node::Link(x) => Some((x.url.as_str(), node.to_string(), false)),
      Node::Image(x) => Some((x.url.as_str(), x.alt.clone(), true)),
      Node::LinkReference(x) => defs
        .get(x.identifier.as_str())
        .map(|url| (*url, node.to_string(), false)),
      Node::ImageReference(x) => defs
        .get(x.identifier.as_str())
        .map(|url| (*url, x.alt.clone(), true)),
      _ => None,
    };
    if let Some((url, label, image)) = result
      && let Some(pos) = node.position()
    {
      out.push(MdLink {
        url: url.to_string(),
        label,
        label_span: label_span(node),
        image,
        layout: if single {
          LinkLayout::Standalone
        } else {
          LinkLayout::Inline
        },
        span: pos.start.offset..pos.end.offset,
      });
      return;
    }
    if let Some(children) = node.children() {
      let alone = matches!(node, Node::Paragraph(_)) && children.len() == 1;
      for child in children {
        walk(child, text, alone, defs, out);
      }
    }
  }
  let mut defs = HashMap::new();
  definitions(&ast, &mut defs);
  let mut links = Vec::new();
  walk(&ast, text, false, &defs, &mut links);
  // Some exports indent standalone image lines as Markdown code. Retain the code
  // verbatim and provide a preview only when every line is an archived image.
  fn code_blocks<'a>(node: &'a Node, out: &mut Vec<&'a markdown::mdast::Code>) {
    if let Node::Code(code) = node {
      out.push(code);
    }
    if let Some(children) = node.children() {
      for child in children {
        code_blocks(child, out);
      }
    }
  }
  let mut codes = Vec::new();
  code_blocks(&ast, &mut codes);
  for code in codes {
    let Some(pos) = &code.position else { continue };
    let original = &text[pos.start.offset..pos.end.offset];
    if !original.starts_with("    ") || !code.value.trim_start().starts_with("![") {
      continue;
    }
    // Keep previews in the same list item or blockquote as the source block.
    let prefix = continuation_prefix(text, pos.start.offset);
    let previews: Option<Vec<_>> = code
      .value
      .lines()
      .filter(|line| !line.trim().is_empty())
      .map(|line| {
        let Node::Root(root) = to_mdast(line.trim(), &notion_markdown().parse_options).ok()? else {
          return None;
        };
        let [Node::Paragraph(paragraph)] = root.children.as_slice() else {
          return None;
        };
        let [Node::Image(image)] = paragraph.children.as_slice() else {
          return None;
        };
        is_local_image(&image.url).then(|| MdLink {
          url: image.url.clone(),
          label: image.alt.clone(),
          label_span: None,
          span: pos.end.offset..pos.end.offset,
          image: true,
          layout: LinkLayout::CodePreview(prefix.clone()),
        })
      })
      .collect();
    if let Some(previews) = previews {
      links.extend(previews);
    }
  }
  links.sort_by_key(|link| link.span.start);
  Ok(links)
}

// Notion can start a callout with a raw <aside><img> followed by prose. Keep
// unknown HTML inert. Only the image's HTTP(S) address becomes a user-opened link.
fn callout_image(html: &str, offset: usize) -> Option<MdLink> {
  static TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)^<aside>\s*<img((?:\s+[a-z][a-z0-9_-]*\s*=\s*(?:"[^"]*"|'[^']*'))+)\s*/?>"#)
      .unwrap()
  });
  static ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\s+([a-z][a-z0-9_-]*)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap()
  });
  let tag = TAG.captures(html).ok()??;
  let mut url = None;
  let mut alt = None;
  for attribute in ATTR.captures_iter(tag.get(1)?.as_str()) {
    let attribute = attribute.ok()?;
    let value = attribute.get(2).or_else(|| attribute.get(3))?.as_str();
    let attribute_name = attribute.get(1)?.as_str();
    if attribute_name.eq_ignore_ascii_case("src") && url.replace(value).is_some() {
      return None;
    }
    if attribute_name.eq_ignore_ascii_case("alt") && alt.replace(value).is_some() {
      return None;
    }
  }
  let url = url?;
  if !url.starts_with("https://") && !url.starts_with("http://") {
    return None;
  }
  Some(MdLink {
    url: url.replace("&amp;", "&"),
    label: alt
      .unwrap_or("Image")
      .replace("&amp;", "&")
      .replace("&quot;", "\""),
    label_span: None,
    span: offset..offset + tag.get(0)?.end(),
    image: true,
    layout: LinkLayout::CalloutImage,
  })
}

fn escape_label(value: &str) -> String {
  let mut result = String::new();
  for ch in value.chars() {
    if matches!(
      ch,
      '\\' | '[' | ']' | '*' | '_' | '<' | '>' | '!' | '#' | '|' | '~' | '&' | '\u{60}'
    ) {
      result.push('\\');
    }
    result.push(ch);
  }
  result
}

// Continue a paragraph inside its existing block quote or list item.
fn continuation_prefix(text: &str, offset: usize) -> String {
  let start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
  text[start..offset]
    .chars()
    .map(|ch| if matches!(ch, '>' | '\t') { ch } else { ' ' })
    .collect()
}

fn href(label: &str, url: &str) -> String {
  let url = url
    .replace('\\', "\\\\")
    .replace('&', "&amp;")
    .replace('<', "%3C")
    .replace('>', "%3E")
    .replace('\n', "%0A")
    .replace('\r', "%0D");
  format!("[{label}](<{url}>)")
}

pub(super) fn image_path(path: &Path) -> bool {
  path.extension().and_then(|s| s.to_str()).is_some_and(|x| {
    matches!(
      x.to_ascii_lowercase().as_str(),
      "png" | "jpeg" | "jpg" | "gif" | "webp" | "avif" | "bmp"
    )
  })
}

pub(super) async fn blob_url(
  host: &str,
  workspace: &str,
  owner: &str,
  path: &Path,
) -> Result<String, ImporterError> {
  let id = FileId::from_path(&path.to_path_buf()).await?;
  Ok(upload_file_url(
    host.trim_end_matches('/'),
    workspace,
    owner,
    &utf8_percent_encode(&id, BLOB_SEGMENT).to_string(),
  ))
}

fn materialize(block: &mut Block, url: &str, name: &str, image_alt: Option<&str>) {
  block.ty = if image_alt.is_some() {
    BlockType::Image
  } else {
    BlockType::File
  }
  .to_string();
  block.data.clear();
  block.data.insert("url".into(), json!(url));
  if let Some(alt) = image_alt {
    block.data.insert("alt".into(), json!(alt));
    block.data.insert("image_type".into(), json!(1));
  } else {
    block.data.insert("name".into(), json!(name));
    block.data.insert("url_type".into(), json!(2));
  }
}

fn materialize_emoji_callouts(
  data: &mut DocumentData,
  mut markers: HashMap<String, String>,
) -> Result<(), ImporterError> {
  if markers.is_empty() {
    return Ok(());
  }
  let quote = BlockType::Quote.to_string();
  let callout = BlockType::Callout.to_string();
  for block in data.blocks.values_mut().filter(|block| block.ty == quote) {
    let Some(delta) = block
      .external_id
      .as_ref()
      .and_then(|id| data.meta.text_map.as_mut()?.get_mut(id))
    else {
      continue;
    };
    if !delta.contains(CALLOUT_MARKER) {
      continue;
    }
    let mut ops: Vec<Value> = serde_json::from_str(delta).map_err(anyhow::Error::from)?;
    let Some(first) = ops.first().and_then(|op| op["insert"].as_str()) else {
      continue;
    };
    let (marker, heading) = first.split_once(' ').unwrap_or((first, ""));
    let Some(icon) = markers.remove(marker) else {
      continue;
    };
    if heading.is_empty() {
      ops.remove(0);
    } else {
      ops[0]["insert"] = json!(heading);
    }
    *delta = serde_json::to_string(&ops).map_err(anyhow::Error::from)?;
    block.ty = callout.clone();
    block.data.insert("icon".into(), json!(icon));
  }
  if !markers.is_empty() {
    return Err(ImporterError::InvalidFileType(
      "Markdown callout did not produce a document block".into(),
    ));
  }
  Ok(())
}

fn finish(
  owner: &str,
  data: DocumentData,
  files: BTreeSet<PathBuf>,
) -> Result<(Document, CollabResource), ImporterError> {
  let document = Document::create(owner, data, default_client_id())?;
  let files = files
    .into_iter()
    .map(|path| {
      path
        .into_os_string()
        .into_string()
        .map_err(|_| ImporterError::InvalidPathFormat)
    })
    .collect::<Result<_, _>>()?;
  Ok((
    document,
    CollabResource {
      object_id: owner.to_string(),
      files,
    },
  ))
}

impl ExportLinks {
  pub(crate) async fn render_markdown(
    &self,
    path: &Path,
    content: &str,
    host: &str,
    workspace: &str,
    owner: &str,
  ) -> Result<(Document, CollabResource), ImporterError> {
    let mut files = BTreeSet::new();
    let mut urls = HashMap::<PathBuf, String>::new();
    let mut markers = HashMap::new();
    let (content, callouts) = prepare_emoji_callouts(content)?;
    let content = content.as_ref();
    let mut rewritten = String::with_capacity(content.len());
    let mut cursor = 0;
    for link in collect_markdown_links(
      content,
      |url| matches!(self.resolve(path, url), Destination::Asset(path) if image_path(path)),
    )? {
      if link.span.start < cursor
        || !content.is_char_boundary(link.span.start)
        || !content.is_char_boundary(link.span.end)
      {
        return Err(ImporterError::InvalidPathFormat);
      }
      rewritten.push_str(&content[cursor..link.span.start]);
      let label = if link.label.is_empty() {
        "Attachment"
      } else {
        &link.label
      };
      let formatted = link
        .label_span
        .as_ref()
        .map(|span| content[span.clone()].to_owned())
        .unwrap_or_else(|| escape_label(label));
      let next = match self.checked_target(path, &link.url)? {
        Destination::Asset(asset) => {
          let name = asset
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(ImporterError::InvalidPathFormat)?;
          let url = if let Some(url) = urls.get(asset) {
            url.clone()
          } else {
            let url = blob_url(host, workspace, owner, asset).await?;
            urls.insert(asset.clone(), url.clone());
            url
          };
          files.insert(asset.clone());
          if matches!(
            link.layout,
            LinkLayout::Standalone | LinkLayout::CodePreview(_)
          ) {
            let marker = format!("wiki-import-{}", uuid::Uuid::new_v4());
            let image_alt = (link.image && image_path(asset)).then(|| link.label.clone());
            markers.insert(marker.clone(), (url, name.to_string(), image_alt));
            let file_block = format!("![attachment]({marker})");
            if !link.image && !link.label.is_empty() && link.label != name {
              // The web file block shows its download filename. Keep an authored
              // label as visible text immediately before the native file block.
              let prefix = continuation_prefix(content, link.span.start);
              format!("{formatted}\n{prefix}\n{prefix}{file_block}")
            } else {
              file_block
            }
          } else {
            href(&formatted, &url)
          }
        },
        Destination::Page(target) => href(
          &formatted,
          &target.url(host.trim_end_matches('/'), workspace),
        ),
        Destination::External => href(&formatted, &link.url),
        Destination::Empty if link.label.is_empty() => String::new(),
        Destination::Empty => formatted,
        Destination::Blocked | Destination::Missing => {
          format!("{} (not included in export)", escape_label(label))
        },
      };
      if let LinkLayout::CodePreview(ref prefix) = link.layout {
        rewritten.push('\n');
        rewritten.push_str(prefix);
        rewritten.push('\n');
        rewritten.push_str(prefix);
      }
      rewritten.push_str(&next);
      if matches!(link.layout, LinkLayout::CalloutImage) {
        rewritten.push_str("\n\n");
      }
      cursor = link.span.end;
    }
    rewritten.push_str(&content[cursor..]);
    // The first pass resolved autolinks explicitly. Do not let GFM turn an
    // ordinary URL-shaped label into a nested link that overrides its href.
    let mut importer = notion_markdown();
    importer.parse_options.constructs.gfm_autolink_literal = false;
    let mut data = importer.import(owner, rewritten)?;
    materialize_emoji_callouts(&mut data, callouts)?;
    for block in data.blocks.values_mut() {
      if block.ty == BlockType::Image.to_string()
        && let Some(marker) = block.data.get("url").and_then(|v| v.as_str())
        && let Some((url, name, image_alt)) = markers.remove(marker)
      {
        materialize(block, &url, &name, image_alt.as_deref());
      }
    }
    if !markers.is_empty() {
      return Err(ImporterError::InvalidFileType(
        "Markdown attachment did not produce a document block".into(),
      ));
    }
    finish(owner, data, files)
  }

  pub(crate) async fn render_landing(
    &self,
    paths: &[PathBuf],
    host: &str,
    workspace: &str,
    owner: &str,
  ) -> Result<(Document, CollabResource), ImporterError> {
    let mut data = MDImporter::new(None).import(owner, String::new())?;
    let root_id = data.page_id.clone();
    let root_children = data
      .blocks
      .get(&root_id)
      .ok_or(ImporterError::InvalidPathFormat)?
      .children
      .clone();
    let mut files = BTreeSet::new();
    for path in paths {
      if !self.is_asset(path) {
        return Err(ImporterError::InvalidPathFormat);
      }
      let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(ImporterError::InvalidPathFormat)?;
      let url = blob_url(host, workspace, owner, path).await?;
      let id = generate_id();
      let mut block = Block {
        id: id.clone(),
        parent: root_id.clone(),
        ty: String::new(),
        children: generate_id(),
        external_id: None,
        external_type: None,
        data: Default::default(),
      };
      materialize(&mut block, &url, name, None);
      data
        .meta
        .children_map
        .entry(root_children.clone())
        .or_default()
        .push(id.clone());
      data.blocks.insert(id, block);
      files.insert(path.clone());
    }
    finish(owner, data, files)
  }
}
