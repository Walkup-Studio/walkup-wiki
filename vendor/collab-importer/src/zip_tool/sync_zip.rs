use crate::error::ImporterError;
use crate::zip_tool::util::{archive_relative_path, import_folder_name};
use anyhow::{Context, anyhow};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use zip::read::ZipArchive;

// The worker accepts uploads up to 3 GiB. Bound the total expanded writes, including multipart archives.
pub(super) const MAX_ARCHIVE_BYTES: u64 = 3 * 1024 * 1024 * 1024;
const MAX_EXPANDED_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;

struct ExtractionBudget {
  bytes_left: u64,
  entries_left: usize,
}

pub struct UnzipFile {
  pub dir_name: String,
  pub unzip_dir: PathBuf,
  pub parts: Vec<PathBuf>,
}

pub fn sync_unzip(
  file_path: PathBuf,
  out_dir: PathBuf,
  default_file_name: Option<String>,
) -> Result<UnzipFile, ImporterError> {
  let root = extraction_dir(&out_dir, default_file_name.as_deref());
  fs::create_dir_all(&root)?;
  let mut budget = ExtractionBudget {
    bytes_left: MAX_EXPANDED_BYTES,
    entries_left: MAX_ENTRIES,
  };
  extract(&file_path, &root, &mut budget)?;
  finish_export(root, default_file_name, &mut budget)
}

fn extraction_dir(out_dir: &Path, name: Option<&str>) -> PathBuf {
  match name {
    Some(name) => out_dir.join(import_folder_name(name)),
    None => out_dir.to_owned(),
  }
}

fn extract(source: &Path, root: &Path, budget: &mut ExtractionBudget) -> Result<(), ImporterError> {
  let file = File::open(source)?;
  let mut zip = ZipArchive::new(file).context("Cannot read Notion export ZIP")?;
  budget.entries_left = budget
    .entries_left
    .checked_sub(zip.len())
    .context("Too many Notion export entries")?;
  for i in 0..zip.len() {
    let entry = zip.by_index(i).context("Cannot read ZIP entry")?;
    let relative =
      archive_relative_path(&entry.name().map_err(|_| ImporterError::InvalidPathFormat)?)?;
    let path = root.join(relative);
    if entry.is_dir() {
      fs::create_dir_all(path)?;
    } else {
      fs::create_dir_all(path.parent().ok_or(ImporterError::InvalidPathFormat)?)?;
      let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
      let size = entry.size();
      let available = budget.bytes_left.min(MAX_ARCHIVE_BYTES);
      if size > available {
        return Err(anyhow!("Notion export exceeds the expanded size limit").into());
      }
      let copied = io::copy(&mut entry.take(size + 1), &mut file)?;
      if copied != size {
        return Err(anyhow!("ZIP member size mismatch").into());
      }
      budget.bytes_left -= copied;
    }
  }
  Ok(())
}

fn contents(root: &Path) -> io::Result<Vec<PathBuf>> {
  fs::read_dir(root)?
    .map(|entry| entry.map(|entry| entry.path()))
    .filter(|entry| {
      let name = entry
        .as_ref()
        .ok()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str());
      !matches!(name, Some("__MACOSX" | ".DS_Store"))
    })
    .collect()
}

// Notion wraps split exports in a ZIP whose only files are Name-Part-N.zip.
// Ordinary attached archives and Office documents remain intact.
fn export_part(path: &Path) -> Option<(String, u32)> {
  if !path.is_file() || !path.extension()?.eq_ignore_ascii_case("zip") {
    return None;
  }
  let stem = path.file_stem()?.to_str()?;
  let lower = stem.to_ascii_lowercase();
  let (prefix, number) = lower.rsplit_once("-part-")?;
  if prefix.is_empty() {
    return None;
  }
  let index = number.parse::<u32>().ok().filter(|n| *n > 0)?;
  Some((stem[..prefix.len()].to_owned(), index))
}

fn finish_export(
  root: PathBuf,
  default: Option<String>,
  budget: &mut ExtractionBudget,
) -> Result<UnzipFile, ImporterError> {
  let mut entries = contents(&root)?;
  if entries.is_empty() {
    return Err(ImporterError::FileNotFound);
  }
  let mut parts = Vec::new();
  let mut label = default.map(|name| import_folder_name(&name));
  if let Some(mut group) = entries
    .iter()
    .map(|p| export_part(p).map(|(prefix, n)| (prefix, n, p)))
    .collect::<Option<Vec<_>>>()
  {
    group.sort_by_key(|(_, number, _)| *number);
    let prefix = &group[0].0;
    if !group
      .iter()
      .enumerate()
      .all(|(i, (name, n, _))| name == prefix && *n as usize == i + 1)
    {
      return Err(anyhow!("Inconsistent or incomplete Notion multipart export").into());
    }
    label = Some(prefix.clone());
    for (_, _, part) in group {
      extract(part, &root, budget)?;
      parts.push(part.clone());
      fs::remove_file(part)?;
    }
    entries = contents(&root)?;
  }
  if let [only] = entries.as_slice()
    && only.is_dir()
  {
    let dir_name = only
      .file_name()
      .and_then(|s| s.to_str())
      .ok_or(ImporterError::InvalidPathFormat)?
      .to_owned();
    return Ok(UnzipFile {
      dir_name,
      unzip_dir: only.clone(),
      parts,
    });
  }
  if entries.is_empty() {
    return Err(ImporterError::FileNotFound);
  }
  Ok(UnzipFile {
    dir_name: label
      .or_else(|| root.file_name()?.to_str().map(str::to_owned))
      .ok_or(ImporterError::InvalidPathFormat)?,
    unzip_dir: root,
    parts,
  })
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::zip_tool::async_zip::async_unzip;
  use async_zip::base::read::stream::ZipFileReader;
  use std::io::{Cursor, Write};
  use zip::{ZipWriter, write::SimpleFileOptions};

  fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for &(name, contents) in entries {
      zip.start_file(name, SimpleFileOptions::default()).unwrap();
      zip.write_all(contents).unwrap();
    }
    zip.finish().unwrap().into_inner()
  }

  #[tokio::test]
  async fn preserves_zip_based_attachments_in_both_worker_extractors() {
    let office = make_zip(&[("word/document.xml", b"<document/>")]);
    let inputs = [
      ("Page.md", &b"# Page"[..]),
      ("Files/office.docx", &office),
      ("Files/Archive.zip", &office),
    ];
    let zip = make_zip(&inputs);
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("export.zip");
    fs::write(&source, &zip).unwrap();
    let sync = sync_unzip(source, tmp.path().join("sync"), Some("Wiki".into())).unwrap();
    let asynchronous = async_unzip(
      ZipFileReader::new(zip.as_slice()),
      tmp.path().join("stream"),
      Some("Wiki".into()),
    )
    .await
    .unwrap();
    for root in [sync.unzip_dir, asynchronous.unzip_dir_path] {
      for (name, bytes) in inputs {
        assert_eq!(fs::read(root.join(name)).unwrap(), bytes);
      }
    }
  }

  #[test]
  fn extracts_only_complete_top_level_part_sets() {
    let first = make_zip(&[("Workspace/Home.md", b"first")]);
    let second = make_zip(&[("Workspace/More.md", b"second")]);
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("export.zip");
    fs::write(
      &source,
      make_zip(&[
        ("Export-Part-2.zip", &second),
        ("Export-Part-1.zip", &first),
      ]),
    )
    .unwrap();
    let result = sync_unzip(source.clone(), tmp.path().join("good"), Some("Wiki".into())).unwrap();
    assert_eq!(result.parts.len(), 2);
    assert_eq!(
      fs::read(result.unzip_dir.join("More.md")).unwrap(),
      b"second"
    );
    fs::write(&source, make_zip(&[("Export-Part-2.zip", &second)])).unwrap();
    assert!(sync_unzip(source, tmp.path().join("incomplete"), Some("Wiki".into())).is_err());
  }
}
