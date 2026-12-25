//! Safe, deterministic, iterative directory traversal for PDF files.

use std::fs;
use std::path::{Path, PathBuf};

use crate::{SearchError, SearchSkipped};

/// Check whether a path has a `.pdf` extension (ASCII case-insensitive).
pub(crate) fn is_pdf_path(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
}

/// Read and sort entries of a single directory by file name for deterministic order.
fn sorted_entries(dir: &Path) -> Result<Vec<fs::DirEntry>, std::io::Error> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        entries.push(entry?);
    }
    entries.sort_by_key(fs::DirEntry::file_name);
    Ok(entries)
}

/// Process entries of a single directory, appending PDF files to `files` and subdirectories to `subdirs`.
/// Returns `true` if `max_files` was reached and traversal should stop.
fn scan_entries(
    entries: Vec<fs::DirEntry>,
    recursive: bool,
    max_files: usize,
    files: &mut Vec<PathBuf>,
    subdirs: &mut Vec<PathBuf>,
    skipped: &mut Vec<SearchSkipped>,
) -> bool {
    for entry in entries {
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(ft) => ft,
            Err(err) => {
                skipped.push(SearchSkipped { path, reason: err.to_string() });
                continue;
            }
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if recursive {
                subdirs.push(path);
            }
        } else if file_type.is_file() && is_pdf_path(&path) {
            if files.len() >= max_files {
                return true;
            }
            files.push(path);
        }
    }
    false
}

/// Collect candidate PDF file paths under `root`, skipping symlinks.
///
/// Unreadable subdirectories are recorded in `skipped` rather than aborting traversal;
/// an unreadable `root` itself returns `Err(SearchError::Io)`.
pub(crate) fn collect_pdf_files(
    root: &Path,
    recursive: bool,
    max_files: usize,
    skipped: &mut Vec<SearchSkipped>,
) -> Result<(Vec<PathBuf>, bool), SearchError> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let entries = match sorted_entries(&dir) {
            Ok(list) => list,
            Err(source) => {
                if dir == root {
                    return Err(SearchError::Io { path: dir, source });
                }
                skipped.push(SearchSkipped { path: dir, reason: source.to_string() });
                continue;
            }
        };

        let mut subdirs = Vec::new();
        if scan_entries(entries, recursive, max_files, &mut files, &mut subdirs, skipped) {
            return Ok((files, true));
        }

        // Push in reverse so stack pop visits subdirectories in ascending sorted order.
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }

    Ok((files, false))
}
