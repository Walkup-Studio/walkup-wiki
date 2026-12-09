use super::export_links::{Destination, ExportLinks};
use crate::error::ImporterError;
use crate::notion::page::CollabResource;
use crate::util::{FileId, upload_file_url};
use collab::core::collab::default_client_id;
use collab_document::blocks::{Block, BlockType, DocumentData};
use collab_document::document::Document;
use collab_document::document_data::generate_id;
use collab_document::importer::md_importer::MDImporter;
use markdown::{mdast::Node, to_mdast};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde_json::json;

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
use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};

pub(super) struct MdLink {
  pub url: String,
  span: Range<usize>,
  label: String,
  label_span: Option<Range<usize>>,
  image: bool,
  standalone: bool,
  preview: bool,
}

pub(super) fn markdown_links(
  text: &str,
  is_local_image: impl Fn(&str) -> bool,
) -> Result<Vec<MdLink>, ImporterError> {
  let ast = to_mdast(text, &MDImporter::new(None).parse_options)
    .map_err(ImporterError::ParseMarkdownError)?;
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
  fn walk(node: &Node, single: bool, defs: &HashMap<&str, &str>, out: &mut Vec<MdLink>) {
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
        standalone: single,
        preview: false,
        span: pos.start.offset..pos.end.offset,
      });
      return;
    }
    if let Some(children) = node.children() {
      let alone = matches!(node, Node::Paragraph(_)) && children.len() == 1;
      for child in children {
        walk(child, alone, defs, out);
      }
    }
  }
  let mut defs = HashMap::new();
  definitions(&ast, &mut defs);
  let mut links = Vec::new();
  walk(&ast, false, &defs, &mut links);
  // Some exports indent standalone image lines as Markdown code. Retain the code
  // verbatim and provide a preview only when every line is an archived image.
  if let Node::Root(root) = &ast {
    for child in &root.children {
      let Node::Code(code) = child else { continue };
      let Some(pos) = &code.position else { continue };
      let original = &text[pos.start.offset..pos.end.offset];
      if !original.starts_with("    ") || !code.value.trim_start().starts_with("![") {
        continue;
      }
      let previews: Option<Vec<_>> = code
        .value
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
          let Node::Root(root) =
            to_mdast(line.trim(), &MDImporter::new(None).parse_options).ok()?
          else {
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
            standalone: true,
            preview: true,
          })
        })
        .collect();
      if let Some(previews) = previews {
        links.extend(previews);
      }
    }
    links.sort_by_key(|link| link.span.start);
  }
  Ok(links)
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

fn href(label: &str, url: &str) -> String {
  let url = url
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

fn materialize(block: &mut Block, url: &str, name: &str, image: bool) {
  block.ty = if image {
    BlockType::Image
  } else {
    BlockType::File
  }
  .to_string();
  block.data.clear();
  block.data.insert("url".into(), json!(url));
  if image {
    block.data.insert("image_type".into(), json!(1));
  } else {
    block.data.insert("name".into(), json!(name));
    block.data.insert("url_type".into(), json!(2));
  }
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
    let mut rewritten = String::with_capacity(content.len());
    let mut cursor = 0;
    for link in self.markdown_links(path, content)? {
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
      let next = match self.resolve(path, &link.url) {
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
          if link.standalone {
            let marker = format!("appflowy-import-{}", uuid::Uuid::new_v4());
            markers.insert(
              marker.clone(),
              (url, name.to_string(), link.image && image_path(asset)),
            );
            format!("![attachment]({marker})")
          } else {
            href(&formatted, &url)
          }
        },
        Destination::Page(target) => href(
          &formatted,
          &target.url(host.trim_end_matches('/'), workspace),
        ),
        Destination::External => href(&formatted, &link.url),
        Destination::Missing => format!("{} (not included in export)", escape_label(label)),
      };
      if link.preview {
        rewritten.push_str("\n\n");
      }
      rewritten.push_str(&next);
      cursor = link.span.end;
    }
    rewritten.push_str(&content[cursor..]);
    let mut data = MDImporter::new(None).import(owner, rewritten)?;
    for block in data.blocks.values_mut() {
      if block.ty == BlockType::Image.to_string()
        && let Some(marker) = block.data.get("url").and_then(|v| v.as_str())
        && let Some((url, name, image)) = markers.remove(marker)
      {
        materialize(block, &url, &name, image);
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
      materialize(&mut block, &url, name, false);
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
