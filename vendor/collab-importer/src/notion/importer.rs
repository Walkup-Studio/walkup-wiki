use crate::error::ImporterError;
use crate::imported_collab::{ImportType, ImportedCollab, ImportedCollabInfo};
use crate::notion::file::ExportLinks;
use crate::notion::file::NotionFile;
use crate::notion::page::{CollabResource, NotionPage, build_imported_collab_recursively};
use crate::notion::walk_dir::file_name_from_path;
use collab_folder::hierarchy_builder::{
  NestedChildViewBuilder, NestedViews, ParentChildViews, ViewExtraBuilder,
};
use collab_folder::{SpaceInfo, SpacePermission, ViewLayout};
use futures::stream;
use futures::stream::{Stream, StreamExt};
use std::collections::{HashMap, HashSet};
use std::ops::Deref;

use crate::space_view::create_space_view;
use anyhow::Error;
use collab::preclude::Collab;
use collab_entity::CollabType;
use csv::Reader;
use fancy_regex::Regex;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Debug)]
pub struct NotionImporter {
  uid: i64,
  host: String,
  workspace_id: String,
  path: PathBuf,
  workspace_name: String,
  pub views: Option<NotionPage>,
}

impl NotionImporter {
  pub fn new<P: Into<PathBuf>, S: ToString>(
    uid: i64,
    file_path: P,
    workspace_id: S,
    host: String,
  ) -> Result<Self, ImporterError> {
    let path = file_path.into();
    if !path.exists() {
      return Err(ImporterError::InvalidPath(format!(
        "Path: does not exist: {:?}",
        path
      )));
    }

    let workspace_name = file_name_from_path(&path).unwrap_or_else(|_| {
      let now = chrono::Utc::now();
      format!("import-{}", now.format("%Y-%m-%d %H:%M"))
    });

    Ok(Self {
      uid,
      host,
      workspace_id: workspace_id.to_string(),
      path,
      workspace_name,
      views: None,
    })
  }

  /// Return a ImportedInfo struct that contains all the views and their children recursively.
  pub async fn import(mut self) -> Result<ImportedInfo, ImporterError> {
    let views = self.collect_pages().await?;
    if views.is_empty() {
      return Err(ImporterError::CannotImport);
    }

    ImportedInfo::new(
      self.uid,
      self.workspace_id.clone(),
      self.host.clone(),
      self.workspace_name.clone(),
      views,
    )
  }

  async fn collect_pages(&mut self) -> Result<Vec<NotionPage>, ImporterError> {
    let path = self.path.clone();
    let host = self.host.clone();
    let workspace_id = self.workspace_id.clone();
    tokio::task::spawn_blocking(move || super::hierarchy::discover(&path, &host, &workspace_id))
      .await
      .map_err(|err| ImporterError::Internal(err.into()))?
      .map_err(ImporterError::Internal)
  }
}

#[derive(Debug)]
pub struct ImportedInfo {
  pub uid: i64,
  pub workspace_id: String,
  pub host: String,
  pub name: String,
  views: Vec<NotionPage>,
  space_view: ParentChildViews,
  space_collab: Collab,
}

pub type ImportedCollabInfoStream<'a> =
  Pin<Box<dyn Stream<Item = Result<ImportedCollabInfo, ImporterError>> + 'a>>;
impl ImportedInfo {
  pub fn new(
    uid: i64,
    workspace_id: String,
    host: String,
    name: String,
    views: Vec<NotionPage>,
  ) -> Result<Self, ImporterError> {
    let view_id = super::hierarchy::imported_space_id(&workspace_id);
    let (space_view, space_collab) = create_space_view(
      uid,
      &workspace_id,
      "Imported Space",
      &view_id,
      vec![],
      SpaceInfo::default(),
    )?;
    Ok(Self {
      uid,
      workspace_id,
      host,
      name,
      views,
      space_view,
      space_collab,
    })
  }

  pub fn views(&self) -> &Vec<NotionPage> {
    &self.views
  }

  /// Archive-relative file references absent from an ordinary Notion export.
  pub fn missing_attachments(&self) -> &[String] {
    // Discovery shares a single archive link inventory across all pages.
    self
      .views
      .first()
      .and_then(|page| page.csv_relation.links.get())
      .map_or(&[], |links| links.missing_attachments.as_slice())
  }

  fn has_space_view(&self) -> bool {
    !self.views.iter().any(|view| !view.is_dir)
  }

  fn space_ids(&self) -> Vec<String> {
    let mut space_ids = Vec::new();
    for view in &self.views {
      if view.is_dir {
        space_ids.push(view.view_id.clone());
      }
    }
    space_ids
  }

  pub async fn into_collab_stream(self) -> ImportedCollabInfoStream<'static> {
    // Create a stream for each view by resolving the futures into streams
    let has_space = self.has_space_view();
    let view_streams = self
      .views
      .into_iter()
      .map(move |view| async move { build_imported_collab_recursively(view).await });

    if has_space {
      let combined_stream = stream::iter(view_streams)
        .then(|stream_future| stream_future)
        .flatten();
      Box::pin(combined_stream) as ImportedCollabInfoStream
    } else {
      let imported_space_collab = ImportedCollab {
        object_id: self.space_view.view.id.clone(),
        collab_type: CollabType::Document,
        encoded_collab: self
          .space_collab
          .encode_collab_v1(|_collab| Ok::<_, ImporterError>(()))
          .unwrap(),
      };

      let space_view_collab = ImportedCollabInfo {
        name: self.name.clone(),
        imported_collabs: vec![imported_space_collab],
        resources: vec![CollabResource {
          object_id: self.space_view.view.id,
          files: vec![],
        }],
        import_type: ImportType::Document,
      };

      let space_view_collab_stream = stream::once(async { Ok(space_view_collab) });
      let combined_view_stream = stream::iter(view_streams)
        .then(|stream_future| stream_future)
        .flatten();
      let combined_stream = space_view_collab_stream.chain(combined_view_stream);
      Box::pin(combined_stream) as ImportedCollabInfoStream
    }
  }

  pub async fn build_nested_views(&self) -> NestedViews {
    let space_ids = self.space_ids();
    let parent_id = if space_ids.is_empty() {
      self.space_view.view.id.clone()
    } else {
      self.workspace_id.clone()
    };

    let mut views: Vec<ParentChildViews> = stream::iter(&self.views)
      .then(|notion_page| convert_notion_page_to_parent_child(&parent_id, notion_page, self.uid))
      .collect()
      .await;

    let views = if space_ids.is_empty() {
      let mut space_view = self.space_view.clone();
      space_view.children = views;
      vec![space_view]
    } else {
      views.iter_mut().for_each(|view| {
        if space_ids.contains(&view.view.id) {
          view.view.extra = serde_json::to_string(
            &ViewExtraBuilder::new()
              .is_space(true)
              .with_space_permission(SpacePermission::PublicToAll)
              .build(),
          )
          .ok();
        }
      });
      views
    };

    NestedViews { views }
  }

  pub fn num_of_csv(&self) -> usize {
    self
      .views
      .iter()
      .map(|view| view.num_of_csv())
      .sum::<usize>()
  }

  pub fn num_of_markdown(&self) -> usize {
    self
      .views
      .iter()
      .map(|view| view.num_of_markdown())
      .sum::<usize>()
  }
}

#[async_recursion::async_recursion]
async fn convert_notion_page_to_parent_child(
  parent_id: &str,
  notion_page: &NotionPage,
  uid: i64,
) -> ParentChildViews {
  let view_layout = match notion_page.notion_file {
    NotionFile::Empty | NotionFile::Attachments { .. } => ViewLayout::Document,
    NotionFile::CSV { .. } => ViewLayout::Grid,
    NotionFile::CSVPart { .. } => ViewLayout::Grid,
    NotionFile::Markdown { .. } => ViewLayout::Document,
  };
  let mut view_builder = NestedChildViewBuilder::new(uid, parent_id.to_string())
    .with_name(&notion_page.notion_name)
    .with_layout(view_layout)
    .with_view_id(&notion_page.view_id);

  for child_notion_page in notion_page.folder_children() {
    view_builder = view_builder
      .with_child_view_builder(|_| async {
        convert_notion_page_to_parent_child(&notion_page.view_id, child_notion_page, uid).await
      })
      .await;
  }

  if let Some(file) = notion_page.notion_file.file_path()
    && let Some(entry) = notion_page
      .csv_relation
      .links
      .get()
      .and_then(|links| links.restored.get(file))
  {
    for saved in &entry.views {
      view_builder = view_builder
        .with_child_view_builder(|child| async move {
          child
            .with_name(&saved.name)
            .with_layout(ViewLayout::Grid)
            .with_view_id(&saved.id(&notion_page.view_id))
            .build()
        })
        .await;
    }
  }

  view_builder.build()
}

pub struct NotionExportContext {
  pub csv_relation: CSVRelation,
  pub no_subpages: bool,
}

/// [CSVRelation] manages parent-child relationships between CSV files exported in zip format from Notion.
/// The zip export may contain multiple CSV files that represent views of the main *_all.csv file.
/// When a partial CSV file is encountered, it is replaced with the main *_all.csv file and directed to
/// reference the *_all.csv file using the specified ID.
#[derive(Default, Debug, Clone)]
pub struct CSVRelation {
  pub(crate) links: Arc<OnceLock<ExportLinks>>,
  pub(crate) row_ids: Arc<HashMap<PathBuf, Vec<String>>>,
  inner: Arc<HashMap<String, PathBuf>>,
  page_by_path_buf: Arc<Mutex<HashMap<PathBuf, NotionPage>>>,
}
impl Deref for CSVRelation {
  type Target = HashMap<String, PathBuf>;

  fn deref(&self) -> &Self::Target {
    &self.inner
  }
}

impl CSVRelation {
  pub fn new(inner: Arc<HashMap<String, PathBuf>>) -> Self {
    Self {
      inner,
      ..Default::default()
    }
  }

  pub(crate) fn row_ids(&self, path: &std::path::Path) -> Option<&[String]> {
    self.row_ids.get(path).map(Vec::as_slice)
  }

  pub(super) fn with_row_ids(ids: HashMap<PathBuf, Vec<String>>) -> Self {
    Self {
      row_ids: Arc::new(ids),
      ..Default::default()
    }
  }

  pub fn get_page(&self, file_name: &str) -> Option<NotionPage> {
    let path = self.inner.get(&file_name.to_lowercase())?;
    self.page_by_path_buf.lock().ok()?.get(path).cloned()
  }

  pub fn set_page_by_path_buf(&self, path_buf: PathBuf, page: NotionPage) {
    if let Ok(mut lock_guard) = self.page_by_path_buf.lock() {
      lock_guard.insert(path_buf, page);
    }
  }
}

/// In-memory cache for CSV file content
#[derive(Default)]
pub struct CSVContentCache {
  cache: HashMap<PathBuf, Arc<Vec<HashSet<String>>>>,
}

impl CSVContentCache {
  pub fn new() -> Self {
    Self::default()
  }

  /// Load and cache the content of the given CSV file
  fn get_or_load(&mut self, file: &PathBuf) -> Result<Arc<Vec<HashSet<String>>>, Error> {
    if !self.cache.contains_key(file) {
      let content = self.load_csv(file)?;
      self.cache.insert(file.clone(), Arc::new(content));
    }
    Ok(self.cache.get(file).unwrap().clone())
  }

  /// Load CSV content and return it as a vector of hash sets
  fn load_csv(&self, file: &PathBuf) -> Result<Vec<HashSet<String>>, Error> {
    let mut reader = Reader::from_path(file)?;
    let rows: Vec<HashSet<String>> = reader
      .records()
      .filter_map(|row| {
        row.ok().map(|r| {
          r.iter()
            .filter(|cell| !cell.is_empty())
            .map(extract_file_name_from_view_ref)
            .collect::<HashSet<String>>()
        })
      })
      .collect();
    Ok(rows)
  }
}

pub fn is_csv_contained_cached(
  file_a: &PathBuf,
  file_b: &PathBuf,
  csv_cache: &mut CSVContentCache,
) -> Result<bool, anyhow::Error> {
  let parent_rows = csv_cache.get_or_load(file_a)?;
  let child_rows = csv_cache.get_or_load(file_b)?;
  Ok(are_rows_contained(
    parent_rows.as_ref(),
    child_rows.as_ref(),
  ))
}

/// Check if all rows of child_rows are contained in parent_rows
fn are_rows_contained(parent_rows: &[HashSet<String>], child_rows: &[HashSet<String>]) -> bool {
  for row_b in child_rows {
    if !parent_rows.iter().any(|row_a| row_b.is_subset(row_a)) {
      return false;
    }
  }
  true
}

/// Helper function to normalize strings and extract the file name from a path.
fn extract_file_name_from_view_ref(input: &str) -> String {
  // Regex to match text before the parentheses
  let re = Regex::new(r"^(.*?)\s*\(").unwrap();
  if let Ok(Some(captures)) = re.captures(input)
    && let Some(name) = captures.get(1)
  {
    return name.as_str().trim().to_string();
  }
  input.to_string()
}

#[cfg(test)]
mod test_csv_relation {
  use super::*;
  use csv::Writer;
  use std::error::Error;
  use tempfile::{NamedTempFile, TempPath};

  #[test]
  fn test_is_csv_contained_all_rows_match() -> Result<(), Box<dyn Error>> {
    let header = vec!["Column1", "Column2", "Column3"];
    let file_a = create_temp_csv(vec![
      header.clone(),
      vec!["apple", "banana", "cherry"],
      vec!["dog", "elephant", "frog"],
      vec!["1", "2", "3"],
    ]);

    let file_b = create_temp_csv(vec![
      header.clone(),
      vec!["banana", "apple", "cherry"],
      vec!["dog", "frog", ""],
    ]);

    let mut csv_cache = CSVContentCache::new();
    assert!(is_csv_contained_cached(
      &file_a.to_path_buf(),
      &file_b.to_path_buf(),
      &mut csv_cache
    )?);
    Ok(())
  }

  #[test]
  fn test_is_csv_contained_some_rows_missing() -> Result<(), Box<dyn Error>> {
    let header = vec!["Column1", "Column2", "Column3"];
    let file_a = create_temp_csv(vec![
      header.clone(),
      vec!["apple", "banana", "cherry"],
      vec!["dog", "elephant", "frog"],
    ]);

    let file_b = create_temp_csv(vec![
      header.clone(),
      vec!["banana", "apple", "cherry"],
      vec!["cat", "dog", "elephant"],
    ]);

    let mut csv_cache = CSVContentCache::new();
    assert!(!is_csv_contained_cached(
      &file_a.to_path_buf(),
      &file_b.to_path_buf(),
      &mut csv_cache
    )?);
    Ok(())
  }

  #[test]
  fn test_is_csv_contained_empty_file_b() -> Result<(), Box<dyn Error>> {
    let header = vec!["Column1", "Column2", "Column3"];
    let file_a = create_temp_csv(vec![
      header.clone(),
      vec!["apple", "banana", "cherry"],
      vec!["dog", "elephant", "frog"],
    ]);

    let file_b = create_temp_csv(vec![]);

    let mut csv_cache = CSVContentCache::new();
    assert!(is_csv_contained_cached(
      &file_a.to_path_buf(),
      &file_b.to_path_buf(),
      &mut csv_cache
    )?);
    Ok(())
  }

  #[test]
  fn test_is_csv_contained_no_overlap() -> Result<(), Box<dyn Error>> {
    let header = vec!["Column1", "Column2"];
    let file_a = create_temp_csv(vec![
      header.clone(),
      vec!["apple", "banana"],
      vec!["cat", "dog"],
    ]);

    let file_b = create_temp_csv(vec![
      header.clone(),
      vec!["elephant", ""],
      vec!["banana", ""],
    ]);

    let mut csv_cache = CSVContentCache::new();
    assert!(!is_csv_contained_cached(
      &file_a.to_path_buf(),
      &file_b.to_path_buf(),
      &mut csv_cache
    )?);
    Ok(())
  }

  #[test]
  fn test_complex_csv_containment() -> Result<(), Box<dyn Error>> {
    let header = vec!["Task", "Category", "Related Project", "Related Tasks"];
    let file_a = create_temp_csv(vec![
      header.clone(),
      vec![
        "Develop advertising plan",
        "Improvement, Marketing",
        "Marketing campaign (Projects%20&%20Tasks%20104d4deadd2c805fb3abcaab6d3727e7/Projects%2058b8977d6e4444a98ec4d64176a071e5/Marketing%20campaign%2088ac0cea4cb245efb44d63ace0a37d1e.md)",
        "Create social media plan (Projects%20&%20Tasks%20104d4deadd2c805fb3abcaab6d3727e7/Tasks%2076aaf8a4637542ed8175259692ca08bb/Create%20social%20media%20plan%204e70ea0b7d40427a9648bcf554a121f6.md), Create performance marketing plan (Projects%20&%20Tasks%20104d4deadd2c805fb3abcaab6d3727e7/Tasks%2076aaf8a4637542ed8175259692ca08bb/Create%20performance%20marketing%20plan%20b6aa6a9e9cc1446490984eaecc4930c7.md)",
      ],
    ]);

    let file_b = create_temp_csv(vec![
      header.clone(),
      vec![
        "Create social media plan",
        "Develop advertising plan (../Tasks%2076aaf8a4637542ed8175259692ca08bb/Develop%20advertising%20plan%20a8e534ad763040029d0feb27fdb1820d.md)",
        "Marketing campaign (Marketing%20campaign%2088ac0cea4cb245efb44d63ace0a37d1e.md)",
        "Improvement, Marketing",
      ],
    ]);

    let mut csv_cache = CSVContentCache::new();
    assert!(
      is_csv_contained_cached(&file_a.to_path_buf(), &file_b.to_path_buf(), &mut csv_cache)?,
      "File B should be contained in File A"
    );
    Ok(())
  }

  /// Helper function to create a temporary CSV file with the given rows
  fn create_temp_csv(rows: Vec<Vec<&str>>) -> TempPath {
    let mut temp_file = NamedTempFile::new().unwrap();
    {
      let mut writer = Writer::from_writer(&mut temp_file);
      for row in rows {
        writer.write_record(row).unwrap();
      }
      writer.flush().unwrap();
    }
    temp_file.into_temp_path()
  }
}
