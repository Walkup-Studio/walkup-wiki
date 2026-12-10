use anyhow::{Context, Result};
use async_zip::base::read::stream::{Ready, ZipFileReader};
use async_zip::{StringEncoding, ZipString};
use futures::io::AsyncBufRead;
use std::ffi::OsString;
use std::str;

use std::path::{Path, PathBuf};
use tokio::fs;
use tokio::fs::File;
use tokio::io::BufReader;

use async_zip::base::read::seek::ZipFileReader as SeekZipFileReader;

use tokio::fs::{OpenOptions, create_dir_all};
use tokio_util::compat::TokioAsyncReadCompatExt;
use tokio_util::compat::TokioAsyncWriteCompatExt;

use crate::error::ImporterError;
use crate::zip_tool::sync_zip::{MAX_ARCHIVE_BYTES, sync_unzip};
use crate::zip_tool::util::{archive_relative_path, archive_root_name};

pub struct UnzipFile {
  pub file_name: String,
  pub unzip_dir_path: PathBuf,
  pub parts: Vec<PathBuf>,
}

pub async fn async_unzip<R>(
  zip_reader: ZipFileReader<Ready<R>>,
  out_dir: PathBuf,
  default_file_name: Option<String>,
) -> Result<UnzipFile, ImporterError>
where
  R: AsyncBufRead + Unpin,
{
  // A streaming local header can omit the CRC and size. Spool to a private file so both
  // worker transports validate the central directory and each member with the same extractor.
  fs::create_dir_all(&out_dir).await?;
  let (file, path) = tempfile::NamedTempFile::new_in(&out_dir)?.into_parts();
  let mut output = fs::File::from_std(file).compat_write();
  let mut source =
    futures::AsyncReadExt::take(zip_reader.into_inner().await, MAX_ARCHIVE_BYTES + 1);
  let copied = futures_lite::io::copy(&mut source, &mut output).await?;
  if copied > MAX_ARCHIVE_BYTES {
    return Err(anyhow::anyhow!("Notion archive exceeds the upload limit").into());
  }
  futures_lite::io::AsyncWriteExt::flush(&mut output).await?;
  drop(output);
  // Keep the temporary archive outside the extracted tree even when no label was supplied.
  let destination = out_dir.join(uuid::Uuid::new_v4().to_string());
  let result = tokio::task::spawn_blocking(move || {
    sync_unzip(path.to_path_buf(), destination, default_file_name)
  })
  .await
  .context("Cannot finish the extracted workspace")??;
  Ok(UnzipFile {
    file_name: result.dir_name,
    unzip_dir_path: result.unzip_dir,
    parts: result.parts,
  })
}

pub fn get_filename_from_zip_string(zip_string: &ZipString) -> Result<String, anyhow::Error> {
  match zip_string.encoding() {
    StringEncoding::Utf8 => match zip_string.as_str() {
      Ok(valid_str) => Ok(valid_str.to_string()),
      Err(err) => Err(err.into()),
    },

    StringEncoding::Raw => {
      let raw_bytes = zip_string.as_bytes();
      let utf8_str = str::from_utf8(raw_bytes)?;
      let os_string = OsString::from(utf8_str);
      Ok(os_string.to_string_lossy().into_owned())
    },
  }
}

/// Extracts everything from the ZIP archive to the output directory
pub async fn unzip_single_file(
  archive: File,
  out_dir: &Path,
  mut root_dir: Option<String>,
) -> Result<UnzipFile, ImporterError> {
  if let Some(root) = root_dir.as_deref() {
    let relative = archive_relative_path(root)?;
    if relative.components().count() != 1 {
      return Err(ImporterError::InvalidPathFormat);
    }
    root_dir = archive_root_name(&relative);
  }

  let archive = BufReader::new(archive).compat();
  let mut reader = SeekZipFileReader::new(archive)
    .await
    .map_err(|err| ImporterError::Internal(err.into()))?;

  for index in 0..reader.file().entries().len() {
    let entry = reader.file().entries().get(index).unwrap();
    let file_name = entry
      .filename()
      .as_str()
      .map_err(|err| ImporterError::Internal(err.into()))?;
    let relative = archive_relative_path(file_name)?;
    if root_dir.is_none() && file_name.ends_with('/') {
      root_dir = archive_root_name(&relative);
    }

    let path = out_dir.join(relative);
    // If the filename of the entry ends with '/', it is treated as a directory.
    // This is implemented by previous versions of this crate and the Python Standard Library.
    // https://docs.rs/async_zip/0.0.8/src/async_zip/read/mod.rs.html#63-65
    // https://github.com/python/cpython/blob/820ef62833bd2d84a141adedd9a05998595d6b6d/Lib/zipfile.py#L528
    let entry_is_dir = entry
      .dir()
      .map_err(|err| ImporterError::Internal(err.into()))?;
    let mut entry_reader = reader
      .reader_without_entry(index)
      .await
      .map_err(|err| ImporterError::Internal(err.into()))?;

    if entry_is_dir {
      if !path.exists() {
        create_dir_all(&path).await?;
      }
    } else {
      // Creates parent directories. They may not exist if iteration is out of order
      // or the archive does not contain directory entries.
      if let Some(parent) = path.parent()
        && !parent.is_dir()
      {
        create_dir_all(parent).await?;
      }
      let writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .await?;
      futures_lite::io::copy(&mut entry_reader, &mut writer.compat_write()).await?;
    }
  }
  match root_dir {
    None => Err(ImporterError::FileNotFound),
    Some(root_dir) => Ok(UnzipFile {
      file_name: root_dir.clone(),
      unzip_dir_path: out_dir.join(root_dir),
      parts: vec![],
    }),
  }
}
