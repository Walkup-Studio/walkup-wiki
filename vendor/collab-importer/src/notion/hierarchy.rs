use super::file::{ExportLinks, ImportTarget, NotionFile};
use super::importer::CSVRelation;
use super::page::{ImportedRowDocument, NotionPage};
use super::row_map::{SIDECAR, Table, match_documents};
use super::walk_dir::{collect_links_from_node, name_and_id_from_path};
use anyhow::{Context, Result, ensure};
use collab_database::database::get_row_document_id;
use markdown::{ParseOptions, to_mdast};
use percent_encoding::percent_decode_str;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use uuid::Uuid;
use walkdir::WalkDir;

pub(super) struct Source {
  pub name: String,
  pub id: Option<String>,
  pub heading: Option<String>,
  pub properties: HashMap<String, String>,
  links: Vec<String>,
  size: u64,
  view_id: String,
}

// Namespace each role so a source page, table view, native table and row never
// share an object ID. Relative paths survive a retry in a different staging dir.
fn stable_id(scope: &str, role: &str, value: &str) -> String {
  static IMPORT: std::sync::LazyLock<Uuid> = std::sync::LazyLock::new(|| {
    Uuid::new_v5(
      &Uuid::NAMESPACE_URL,
      b"https://wiki.walkup.studio/notion-import/v1",
    )
  });
  let scope = Uuid::new_v5(&IMPORT, scope.as_bytes());
  let role = Uuid::new_v5(&scope, role.as_bytes());
  Uuid::new_v5(&role, value.as_bytes()).to_string()
}

pub(super) fn database_id(view_id: &str) -> String {
  stable_id(view_id, "database", "")
}

pub(super) fn imported_space_id(workspace: &str) -> String {
  stable_id(workspace, "imported-space", "")
}

fn source_key(path: &Path, root: &Path) -> Result<String> {
  let relative = path.strip_prefix(root)?;
  relative
    .components()
    .map(|component| {
      component
        .as_os_str()
        .to_str()
        .context("Invalid source path encoding")
    })
    .collect::<Result<Vec<_>>>()
    .map(|parts| parts.join("/"))
}

pub(super) fn source_id(path: &Path) -> Option<String> {
  let stem = path.file_stem()?.to_str()?.trim_end_matches("_all");
  let id = stem.rsplit_once(' ')?.1;
  (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_ascii_lowercase())
}

fn is_markdown(path: &Path) -> bool {
  path.extension().is_some_and(|ext| ext == "md")
}
fn is_full_csv(path: &Path) -> bool {
  path
    .file_name()
    .and_then(|n| n.to_str())
    .is_some_and(|n| n.ends_with("_all.csv"))
}

impl Source {
  pub(super) fn links_to_sibling(&self, path: &Path, target: &Path) -> bool {
    let Some(parent) = path.parent() else {
      return false;
    };
    target.parent() == Some(parent)
      && self.links.iter().any(|link| {
        let encoded = link.split(['#', '?']).next().unwrap_or("");
        let Ok(relative) = percent_decode_str(encoded).decode_utf8() else {
          return false;
        };
        let relative = Path::new(relative.as_ref());
        relative
          .components()
          .all(|c| matches!(c, Component::CurDir | Component::Normal(_)))
          && parent.join(relative) == target
      })
  }

  fn read(path: &Path, root: &Path, workspace: &str) -> Result<Self> {
    let (name, id) = name_and_id_from_path(path)?;
    let mut heading = None;
    let mut properties = HashMap::new();
    let mut links = Vec::new();
    if is_markdown(path) {
      let content = std::fs::read_to_string(path)?;
      let tree = to_mdast(
        content.trim_start_matches('\u{feff}'),
        &ParseOptions::default(),
      )
      .map_err(|_| anyhow::anyhow!("Invalid Notion Markdown"))?;
      collect_links_from_node(&tree, &mut links);
      let mut lines = content.trim_start_matches('\u{feff}').lines();
      if let Some(value) = lines.next().and_then(|l| l.strip_prefix("# ")) {
        heading = Some(value.trim().to_owned());
        for line in lines.skip_while(|l| l.trim().is_empty()) {
          let Some((key, value)) = line.split_once(": ") else {
            break;
          };
          properties.insert(key.to_owned(), value.trim().to_owned());
        }
      } else {
        heading = Some(name.clone());
      }
    }
    Ok(Self {
      name,
      id,
      heading,
      properties,
      links,
      size: std::fs::metadata(path)?.len(),
      view_id: stable_id(
        workspace,
        if is_markdown(path) {
          "document"
        } else {
          "table-view"
        },
        &source_key(path, root)?,
      ),
    })
  }
}

// Exported views spell the same Notion page links relative to different directories.
fn relation_cell(cell: &str) -> String {
  static LINK: std::sync::LazyLock<fancy_regex::Regex> =
    std::sync::LazyLock::new(|| fancy_regex::Regex::new(r"\(([^()]+\.(?:md|csv))\)").unwrap());
  LINK
    .replace_all(cell, |captures: &fancy_regex::Captures<'_>| {
      let path = percent_decode_str(&captures[1]).decode_utf8_lossy();
      let path = Path::new(path.as_ref());
      source_id(path)
        .zip(path.extension().and_then(|ext| ext.to_str()))
        .map(|(id, ext)| format!("({id}.{ext})"))
        .unwrap_or_else(|| captures[0].to_owned())
    })
    .into_owned()
}

// A filtered view can reorder columns and repeat identical records. Every copy
// must have a counterpart in the full table.
fn contains_projection(parent: &Table, part: &Table) -> bool {
  let mut cols = Vec::new();
  for name in &part.headers {
    let mut matches = parent
      .headers
      .iter()
      .enumerate()
      .filter(|(_, h)| *h == name);
    let Some((index, _)) = matches.next() else {
      return false;
    };
    if matches.next().is_some() || cols.contains(&index) {
      return false;
    }
    cols.push(index);
  }
  let mut available = HashMap::new();
  for row in &parent.rows {
    let values: Vec<_> = cols.iter().map(|&i| relation_cell(&row[i])).collect();
    *available.entry(values).or_insert(0usize) += 1;
  }
  part.rows.iter().all(|row| {
    let values: Vec<_> = row.iter().map(relation_cell).collect();
    let Some(count) = available.get_mut(&values) else {
      return false;
    };
    if *count == 0 {
      return false;
    }
    *count -= 1;
    true
  })
}

fn partial_aliases(
  tables: &BTreeMap<PathBuf, Table>,
  sources: &BTreeMap<PathBuf, Source>,
) -> Result<HashMap<PathBuf, PathBuf>> {
  let mut aliases = HashMap::new();
  let full: Vec<_> = tables.iter().filter(|(p, _)| is_full_csv(p)).collect();
  for (path, part) in tables.iter().filter(|(p, _)| !is_full_csv(p)) {
    let direct = path.with_file_name(format!(
      "{}_all.csv",
      path.file_stem().unwrap().to_string_lossy()
    ));
    if let Some(parent) = tables.get(&direct) {
      ensure!(
        contains_projection(parent, part),
        "Filtered CSV disagrees with the matching full database"
      );
      aliases.insert(path.clone(), direct);
      continue;
    }
    if part.rows.is_empty() {
      continue;
    }
    // Older exports put a linked view under the row page. Identify that
    // relationship from the page's outgoing link AND the rows' backreferences.
    let relation_owners: Vec<_> = sources
      .iter()
      .filter_map(|(doc, source)| {
        if !is_markdown(doc)
          || !source
            .links
            .iter()
            .any(|url| local_child(doc, url).as_ref() == Some(path))
        {
          return None;
        }
        let owner = format!("({}.md)", source.id.as_ref()?);
        part
          .rows
          .iter()
          .all(|row| row.iter().any(|c| relation_cell(c).contains(&owner)))
          .then_some(doc)
      })
      .collect();
    if relation_owners.len() != 1 {
      continue;
    }
    let owner = relation_owners[0];
    let mut matches = full.iter().filter(|(other, parent)| {
      sources[*other].name == sources[path].name
        && other.parent().is_some_and(|dir| owner.starts_with(dir))
        && contains_projection(parent, part)
    });
    if let Some((parent, _)) = matches.next()
      && matches.next().is_none()
    {
      aliases.insert(path.clone(), (*parent).clone());
    }
  }
  Ok(aliases)
}

struct SourceInventory {
  sources: BTreeMap<PathBuf, Source>,
  tables: BTreeMap<PathBuf, Table>,
  assets: HashSet<PathBuf>,
}

fn hierarchy_sources(root: &Path, workspace: &str) -> Result<SourceInventory> {
  let mut sources = BTreeMap::new();
  let mut tables = BTreeMap::new();
  let mut assets = HashSet::new();
  for item in WalkDir::new(root)
    .sort_by_file_name()
    .into_iter()
    .filter_entry(|e| {
      let name = e.file_name().to_string_lossy();
      name != "__MACOSX" && name != ".DS_Store" && !name.starts_with("._")
    })
  {
    let item = item?;
    ensure!(
      !item.file_type().is_symlink(),
      "Unsupported symbolic link in Notion export"
    );
    if !item.file_type().is_file() {
      continue;
    }
    let path = item.into_path();
    if path == root.join(SIDECAR) || path == root.join(super::restore::SIDECAR) {
      continue;
    }
    if is_markdown(&path) || path.extension().is_some_and(|ext| ext == "csv") {
      if !is_markdown(&path) {
        tables.insert(path.clone(), Table::read(&path)?);
      }
      sources.insert(path.clone(), Source::read(&path, root, workspace)?);
    } else {
      assets.insert(path);
    }
  }
  Ok(SourceInventory {
    sources,
    tables,
    assets,
  })
}

fn local_child(source: &Path, link: &str) -> Option<PathBuf> {
  let link = percent_decode_str(link.split(['#', '?']).next()?)
    .decode_utf8()
    .ok()?;
  let rel = Path::new(link.as_ref());
  if !rel
    .components()
    .all(|p| matches!(p, Component::Normal(_) | Component::CurDir))
  {
    return None;
  }
  let target = source.parent()?.join(rel);
  (target.parent()?.parent() == source.parent()).then_some(target)
}

// Notion uses the first and last four hex digits of the ID to distinguish
// sibling folders when two pages have the same display name. In that layout
// the unsuffixed sibling belongs to a different source.
pub(super) fn companion_directories(path: &Path, source: &Source) -> Vec<PathBuf> {
  let mut specific = Vec::new();
  let stem = path
    .file_stem()
    .unwrap()
    .to_str()
    .unwrap()
    .trim_end_matches("_all");
  if let Some(id) = &source.id {
    let full = path.with_file_name(stem);
    let short = path.with_file_name(format!("{} {}-{}", source.name, &id[..4], &id[28..]));
    for dir in [full, short] {
      if dir.is_dir() {
        specific.push(dir);
      }
    }
  }
  if source.id.is_none() && stem != source.name {
    let physical = path.with_file_name(stem);
    if physical.is_dir() {
      specific.push(physical);
    }
  }
  if specific.is_empty() {
    let compact = path.with_file_name(&source.name);
    if compact.is_dir() {
      specific.push(compact);
    }
  }
  specific
}

fn owners(sources: &BTreeMap<PathBuf, Source>) -> HashMap<PathBuf, PathBuf> {
  let mut names: HashMap<PathBuf, BTreeSet<PathBuf>> = HashMap::new();
  let mut linked: HashMap<PathBuf, BTreeSet<PathBuf>> = HashMap::new();
  for (p, s) in sources {
    for dir in companion_directories(p, s) {
      names.entry(dir).or_default().insert(p.clone());
    }
    for link in &s.links {
      if let Some(target) = local_child(p, link)
        && sources.contains_key(&target)
      {
        linked
          .entry(target.parent().unwrap().to_owned())
          .or_default()
          .insert(p.clone());
      }
    }
  }
  let mut selected = HashMap::new();
  for (dir, mut candidates) in names {
    let doc_ids: HashSet<_> = candidates
      .iter()
      .filter(|p| is_markdown(p))
      .filter_map(|p| sources[p].id.as_ref())
      .collect();
    candidates.retain(|p| {
      is_markdown(p)
        || !sources[p]
          .id
          .as_ref()
          .is_some_and(|id| doc_ids.contains(id))
    });
    if candidates.len() == 1 {
      selected.insert(dir.clone(), candidates.pop_first().unwrap());
    } else if let Some(links) = linked.get(&dir)
      && links.len() == 1
      && candidates.contains(links.first().unwrap())
    {
      selected.insert(dir.clone(), links.first().unwrap().clone());
    }
    linked.remove(&dir);
  }
  for (dir, links) in linked {
    if links.len() == 1 {
      selected
        .entry(dir)
        .or_insert_with(|| links.first().unwrap().clone());
    }
  }
  selected
}

fn page(
  host: &str,
  workspace: &str,
  relation: &CSVRelation,
  name: String,
  id: Option<String>,
  view_id: String,
  notion_file: NotionFile,
) -> NotionPage {
  NotionPage {
    notion_name: name,
    notion_id: id,
    view_id,
    notion_file,
    children: vec![],
    external_links: vec![],
    workspace_id: workspace.to_owned(),
    host: host.to_owned(),
    is_dir: false,
    csv_relation: relation.clone(),
  }
}

fn make_tree(
  id: &Path,
  pages: &mut BTreeMap<PathBuf, NotionPage>,
  branches: &BTreeMap<PathBuf, Vec<PathBuf>>,
) -> Result<NotionPage> {
  let mut page = pages
    .remove(id)
    .context("Duplicate or cyclic page in Notion hierarchy")?;
  if let Some(children) = branches.get(id) {
    for child in children {
      page.children.push(make_tree(child, pages, branches)?);
    }
  }
  Ok(page)
}

pub(super) fn discover(root: &Path, host: &str, workspace: &str) -> Result<Vec<NotionPage>> {
  let root = root.canonicalize()?;
  let SourceInventory {
    mut sources,
    mut tables,
    assets,
  } = hierarchy_sources(&root, workspace)?;
  ensure!(
    !sources.is_empty(),
    "Notion export has no Markdown pages or CSV databases"
  );
  let aliases = partial_aliases(&tables, &sources)?;
  for p in aliases.keys() {
    sources.remove(p);
    tables.remove(p);
  }
  let row_pages = match_documents(&root, &sources, &tables)?;
  let row_ids: HashMap<_, Vec<_>> = tables
    .iter()
    .map(|(p, t)| {
      (
        p.clone(),
        (0..t.rows.len())
          .map(|ordinal| stable_id(&sources[p].view_id, "row", &ordinal.to_string()))
          .collect(),
      )
    })
    .collect();
  let relation = CSVRelation::with_row_ids(row_ids);
  let mut targets = HashMap::new();
  for (p, s) in &sources {
    targets.insert(p.clone(), ImportTarget::Page(s.view_id.clone()));
  }
  for (alias, parent) in &aliases {
    targets.insert(
      alias.clone(),
      ImportTarget::Page(sources[parent].view_id.clone()),
    );
  }
  let mut db_of_row = HashMap::new();
  for ((db, i), doc) in &row_pages {
    let row = &relation.row_ids[db][*i];
    let document_id = get_row_document_id(&Uuid::parse_str(row)?.into())?;
    sources.get_mut(doc).unwrap().view_id = document_id;
    targets.insert(
      doc.clone(),
      ImportTarget::Row {
        view_id: sources[db].view_id.clone(),
        row_id: row.clone(),
      },
    );
    db_of_row.insert(doc.clone(), db.clone());
  }
  let mut links = ExportLinks::new(root.clone(), targets, assets)?
    .require_local_targets(root.join(SIDECAR).try_exists()?);
  links.restored = super::restore::load(&root, &tables, &row_pages)?;
  let source_paths = sources.keys().cloned().collect::<Vec<_>>();
  let unlinked = links.unreferenced(&source_paths)?;
  relation
    .links
    .set(links)
    .map_err(|_| anyhow::anyhow!("Import link registry initialized twice"))?;
  let owner = owners(&sources);
  let mut wrappers: HashMap<&str, &PathBuf> = HashMap::new();
  for (p, s) in &sources {
    if is_markdown(p)
      && let Some(id) = &s.id
    {
      wrappers.insert(id, p);
    }
  }
  // A row can itself contain a full database. Row documents live on native
  // records, so the nested database is shown beneath the outer table in the
  // folder and the row's own Markdown links directly to its nested view.
  let nested_tables: HashMap<_, _> = tables
    .keys()
    .filter_map(|table| {
      let wrapper = wrappers.get(sources[table].id.as_deref()?)?;
      db_of_row
        .contains_key(*wrapper)
        .then(|| ((**wrapper).clone(), table.clone()))
    })
    .collect();
  let mut parents = BTreeMap::new();
  let mut pages = BTreeMap::new();
  for (p, s) in &sources {
    let file = if is_markdown(p) {
      NotionFile::Markdown {
        file_path: p.clone(),
        size: s.size,
        resources: vec![],
      }
    } else {
      NotionFile::CSV {
        file_path: p.clone(),
        size: s.size,
        resources: vec![],
        row_documents: vec![],
      }
    };
    pages.insert(
      p.clone(),
      page(
        host,
        workspace,
        &relation,
        s.heading
          .as_deref()
          .filter(|title| !title.is_empty())
          .unwrap_or(&s.name)
          .to_owned(),
        s.id.clone(),
        s.view_id.clone(),
        file,
      ),
    );
    if db_of_row.contains_key(p) {
      continue;
    }
    if !is_markdown(p)
      && let Some(wrapper) = s.id.as_deref().and_then(|id| wrappers.get(id))
      && wrapper.parent() == p.parent()
    {
      parents.insert(
        p.clone(),
        db_of_row.get(*wrapper).unwrap_or(*wrapper).clone(),
      );
      continue;
    }
    let mut child = p.clone();
    while let Some(dir) = child.parent().map(Path::to_owned) {
      if dir == root {
        break;
      }
      if let Some(o) = owner.get(&dir) {
        let parent = nested_tables
          .get(o)
          .or_else(|| db_of_row.get(o))
          .unwrap_or(o);
        parents.insert(child, parent.clone());
        break;
      }
      parents.insert(child, dir.clone());
      if pages.contains_key(&dir) {
        break;
      }
      let name = dir.file_name().unwrap().to_string_lossy().into_owned();
      pages.insert(
        dir.clone(),
        page(
          host,
          workspace,
          &relation,
          name,
          None,
          stable_id(workspace, "folder", &source_key(&dir, &root)?),
          NotionFile::Empty,
        ),
      );
      child = dir;
    }
  }
  let mut sorted_rows: Vec<_> = row_pages.into_iter().collect();
  sorted_rows.sort_by(|(a, _), (b, _)| a.cmp(b));
  for ((db, _i), path) in sorted_rows {
    let row = pages.remove(&path).context("Missing planned row page")?;
    let NotionFile::CSV { row_documents, .. } = &mut pages
      .get_mut(&db)
      .context("Missing planned database")?
      .notion_file
    else {
      anyhow::bail!("Invalid row parent")
    };
    row_documents.push(ImportedRowDocument { page: row });
  }
  let roots = pages
    .keys()
    .filter(|p| !parents.contains_key(*p))
    .cloned()
    .collect::<Vec<_>>();
  let mut branches: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
  for (child, parent) in parents {
    branches.entry(parent).or_default().push(child);
  }
  let mut result = Vec::new();
  for r in roots {
    result.push(make_tree(&r, &mut pages, &branches)?);
  }
  ensure!(pages.is_empty(), "Unreachable pages in Notion hierarchy");
  if !unlinked.is_empty() {
    result.push(page(
      host,
      workspace,
      &relation,
      "Export attachments".into(),
      None,
      stable_id(workspace, "attachments", ""),
      NotionFile::Attachments { files: unlinked },
    ));
  }
  Ok(result)
}

#[cfg(test)]
#[path = "hierarchy_tests.rs"]
mod tests;
