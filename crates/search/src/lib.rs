//! `pdfcraft-search` — Multi-PDF folder text search.
//!
//! Scans a directory (optionally recursively) for `.pdf` files, extracts text per page via
//! `pdfcraft-render`, and returns structured matches with readable snippets while gracefully
//! skipping unreadable, encrypted, oversized, or symlinked files.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod snippet;
mod walk;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pdfcraft_render::text::find_in_text;
use pdfcraft_render::{PageRenderer, RenderConfig, RenderRequest, RequestKind};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use snippet::build_snippet;
use walk::collect_pdf_files;

/// Default maximum PDF file size scanned during folder search (256 MiB).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// Configuration for folder and document text searches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchOptions {
    /// Recurse into subdirectories when searching a folder.
    pub recursive: bool,
    /// Require exact letter casing instead of Unicode case folding.
    pub case_sensitive: bool,
    /// Match only complete words (bounded on both sides by non-word characters).
    pub whole_word: bool,
    /// Maximum number of `.pdf` files to scan in a folder search.
    pub max_files: usize,
    /// Maximum file size in bytes; larger PDFs are recorded in `skipped`.
    pub max_file_bytes: u64,
    /// Maximum number of matching pages recorded per PDF file.
    pub max_hits_per_file: usize,
    /// Maximum total matching pages recorded across the entire folder search.
    pub max_total_hits: usize,
    /// Target character budget for each hit's context snippet.
    pub snippet_chars: usize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            recursive: true,
            case_sensitive: false,
            whole_word: false,
            max_files: 2000,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_hits_per_file: 20,
            max_total_hits: 500,
            snippet_chars: 120,
        }
    }
}

/// A single matching page within a PDF file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    /// Path of the matched PDF file.
    pub path: PathBuf,
    /// Zero-based page index within the PDF (consistent with `RenderRequest::page`).
    pub page: usize,
    /// Single-line context snippet around the first match on this page.
    pub snippet: String,
    /// Total number of non-overlapping matches on this page.
    pub match_count_on_page: usize,
}

/// A file or subdirectory that was skipped during folder search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSkipped {
    pub path: PathBuf,
    pub reason: String,
}

/// Aggregated results from [`search_folder`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchReport {
    pub query: String,
    pub files_scanned: usize,
    pub files_matched: usize,
    pub hits: Vec<SearchHit>,
    pub skipped: Vec<SearchSkipped>,
    pub truncated: bool,
}

/// Errors returned by [`search_folder`] and [`search_pdf_bytes`].
#[derive(Debug, Error)]
pub enum SearchError {
    #[error("search query must not be empty")]
    EmptyQuery,
    #[error("invalid search root `{}`: {reason}", path.display())]
    InvalidRoot { path: PathBuf, reason: String },
    #[error("I/O error at `{}`: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not open PDF `{}`: {reason}", path.display())]
    PdfOpen { path: PathBuf, reason: String },
}

/// Validate that the search query contains at least one non-whitespace character.
fn validate_query(query: &str) -> Result<(), SearchError> {
    if query.trim().is_empty() {
        return Err(SearchError::EmptyQuery);
    }
    Ok(())
}

/// Search an in-memory PDF document for `query`, returning up to `opts.max_hits_per_file`
/// matching pages with context snippets.
pub fn search_pdf_bytes(path: PathBuf, bytes: Arc<Vec<u8>>, query: &str, opts: &SearchOptions) -> Result<Vec<SearchHit>, SearchError> {
    validate_query(query)?;

    let mut renderer = PageRenderer::new(bytes, RenderConfig::default());
    let total_pages = renderer.page_count();
    if total_pages == 0 {
        let probe = renderer.render(RenderRequest { page: 0, kind: RequestKind::Text, ..Default::default() });
        if let Some(reason) = probe.error
            && reason != "page 1 does not exist"
        {
            return Err(SearchError::PdfOpen { path, reason });
        }
        return Ok(Vec::new());
    }

    if opts.max_hits_per_file == 0 {
        return Ok(Vec::new());
    }

    let mut hits = Vec::new();
    for page in 0..total_pages {
        if hits.len() >= opts.max_hits_per_file {
            break;
        }
        let rendered = renderer.render(RenderRequest { page, kind: RequestKind::Text, ..Default::default() });
        let Some(page_text) = rendered.text else {
            continue;
        };
        let plain = page_text.plain_text();
        let matches = find_in_text(&plain, query, opts.case_sensitive, opts.whole_word, usize::MAX);
        if let Some(first) = matches.first() {
            let snippet = build_snippet(&plain, first.clone(), opts.snippet_chars);
            hits.push(SearchHit { path: path.clone(), page, snippet, match_count_on_page: matches.len() });
        }
    }

    Ok(hits)
}

/// Validate that `root` exists and is a readable directory.
fn validate_root(root: &Path) -> Result<(), SearchError> {
    let meta = fs::metadata(root).map_err(|source| SearchError::Io { path: root.to_path_buf(), source })?;
    if !meta.is_dir() {
        return Err(SearchError::InvalidRoot { path: root.to_path_buf(), reason: "path is not a directory".into() });
    }
    Ok(())
}

/// Read a single PDF file if it fits within `max_file_bytes`.
fn read_bounded_pdf(path: &Path, max_file_bytes: u64) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > max_file_bytes {
        return Err(format!("file size {} bytes exceeds limit of {} bytes", meta.len(), max_file_bytes));
    }
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > max_file_bytes {
        return Err(format!("file size {} bytes exceeds limit of {} bytes", bytes.len(), max_file_bytes));
    }
    Ok(bytes)
}

/// Search all `.pdf` files under `root` for `query`.
///
/// Symlinks are skipped, file count and byte limits are enforced, and encrypted or corrupt PDFs
/// are recorded in [`SearchReport::skipped`] rather than failing the search.
pub fn search_folder(root: &Path, query: &str, opts: &SearchOptions) -> Result<SearchReport, SearchError> {
    validate_query(query)?;
    validate_root(root)?;

    let mut skipped = Vec::new();
    let (candidates, walk_truncated) = collect_pdf_files(root, opts.recursive, opts.max_files, &mut skipped)?;

    let mut report =
        SearchReport { query: query.to_owned(), files_scanned: 0, files_matched: 0, hits: Vec::new(), skipped, truncated: walk_truncated };

    for path in candidates {
        if report.hits.len() >= opts.max_total_hits {
            report.truncated = true;
            break;
        }
        let bytes = match read_bounded_pdf(&path, opts.max_file_bytes) {
            Ok(b) => b,
            Err(reason) => {
                report.skipped.push(SearchSkipped { path, reason });
                continue;
            }
        };
        report.files_scanned = report.files_scanned.saturating_add(1);
        match search_pdf_bytes(path.clone(), Arc::new(bytes), query, opts) {
            Ok(file_hits) if !file_hits.is_empty() => {
                report.files_matched = report.files_matched.saturating_add(1);
                let remaining = opts.max_total_hits.saturating_sub(report.hits.len());
                if file_hits.len() > remaining {
                    report.hits.extend(file_hits.into_iter().take(remaining));
                    report.truncated = true;
                    break;
                }
                report.hits.extend(file_hits);
            }
            Ok(_) => {}
            Err(err) => {
                report.skipped.push(SearchSkipped { path, reason: err.to_string() });
            }
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::{SearchError, SearchOptions, search_folder, search_pdf_bytes};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Result<Self, std::io::Error> {
            let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("pdfcraft-search-{label}-{}-{id}", std::process::id()));
            fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Escape a literal string for a PDF content stream `(...) Tj`.
    fn pdf_escape(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for ch in text.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '(' => out.push_str("\\("),
                ')' => out.push_str("\\)"),
                _ => out.push(ch),
            }
        }
        out
    }

    /// Build a minimal, spec-valid multi-page PDF containing the given text on each page.
    fn minimal_pdf(pages: &[&str]) -> Vec<u8> {
        let mut objects: Vec<String> = Vec::new();
        let font_id = 3 + pages.len() * 2;

        // 1: Catalog
        objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_owned());

        // 2: Pages
        let kids: String = (0..pages.len()).map(|i| format!("{} 0 R", 3 + i * 2)).collect::<Vec<_>>().join(" ");
        objects.push(format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len()));

        // 3..: Alternating Page and Content stream objects
        for (i, text) in pages.iter().enumerate() {
            let content_id = 4 + i * 2;
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {content_id} 0 R >>"
            ));
            let escaped = pdf_escape(text);
            let stream = format!("BT /F1 12 Tf 72 720 Td ({escaped}) Tj ET");
            objects.push(format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()));
        }

        // Standard Type 1 Helvetica font
        objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());

        let mut buf = Vec::new();
        buf.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = Vec::with_capacity(objects.len());
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(buf.len());
            let obj_num = idx + 1;
            buf.extend_from_slice(format!("{obj_num} 0 obj\n{body}\nendobj\n").as_bytes());
        }

        let xref_offset = buf.len();
        buf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for offset in offsets {
            buf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        buf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n", objects.len() + 1).as_bytes());
        buf
    }

    #[test]
    fn search_pdf_bytes_finds_case_insensitive_matches_and_builds_snippets() -> Result<(), Box<dyn std::error::Error>> {
        let pdf = minimal_pdf(&[
            "Quarterly Financial Report: revenue grew strongly across every region.",
            "Appendix notes mention Revenue twice: net revenue exceeded projections.",
        ]);
        let opts = SearchOptions { snippet_chars: 60, ..SearchOptions::default() };
        let hits = search_pdf_bytes(PathBuf::from("report.pdf"), Arc::new(pdf), "REVENUE", &opts)?;

        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].page, 0);
        assert_eq!(hits[0].match_count_on_page, 1);
        assert!(hits[0].snippet.to_ascii_lowercase().contains("revenue"));
        assert!(hits[0].snippet.chars().count() <= 62);

        assert_eq!(hits[1].page, 1);
        assert_eq!(hits[1].match_count_on_page, 2);
        assert!(hits[1].snippet.to_ascii_lowercase().contains("revenue"));
        Ok(())
    }

    #[test]
    fn search_pdf_bytes_respects_case_sensitive_and_whole_word() -> Result<(), Box<dyn std::error::Error>> {
        let pdf = minimal_pdf(&["Catalog and cataloguing for Cat lovers."]);

        let sensitive = SearchOptions { case_sensitive: true, ..SearchOptions::default() };
        let hits = search_pdf_bytes(PathBuf::from("cats.pdf"), Arc::new(pdf.clone()), "Cat", &sensitive)?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].match_count_on_page, 2);

        let whole = SearchOptions { case_sensitive: false, whole_word: true, ..SearchOptions::default() };
        let hits = search_pdf_bytes(PathBuf::from("cats.pdf"), Arc::new(pdf), "cat", &whole)?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].match_count_on_page, 1);
        Ok(())
    }

    #[test]
    fn search_pdf_bytes_rejects_empty_query_and_corrupt_bytes() {
        let opts = SearchOptions::default();
        let empty_err = search_pdf_bytes(PathBuf::from("a.pdf"), Arc::new(Vec::new()), "   ", &opts);
        assert!(matches!(empty_err, Err(SearchError::EmptyQuery)));

        let corrupt_err = search_pdf_bytes(PathBuf::from("bad.pdf"), Arc::new(b"not a pdf".to_vec()), "hello", &opts);
        assert!(matches!(corrupt_err, Err(SearchError::PdfOpen { .. })));
    }

    #[test]
    fn search_folder_recurses_skips_corrupt_and_respects_flags() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("folder")?;
        let nested = dir.path().join("sub");
        fs::create_dir_all(&nested)?;

        fs::write(dir.path().join("top.pdf"), minimal_pdf(&["Welcome to the top-level Invoice summary."]))?;
        fs::write(nested.join("deep.PDF"), minimal_pdf(&["Nested invoice archive for Q4."]))?;
        fs::write(dir.path().join("broken.pdf"), b"%PDF-1.4\ncorrupt garbage")?;
        fs::write(dir.path().join("notes.txt"), b"invoice in a text file should be ignored")?;

        // Recursive search finds both top.pdf and sub/deep.PDF, skips broken.pdf, ignores notes.txt.
        let report = search_folder(dir.path(), "invoice", &SearchOptions::default())?;
        assert_eq!(report.files_scanned, 3);
        assert_eq!(report.files_matched, 2);
        assert_eq!(report.hits.len(), 2);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].path, dir.path().join("broken.pdf"));
        assert!(!report.truncated);

        // Non-recursive search only scans top-level PDFs.
        let flat_opts = SearchOptions { recursive: false, ..SearchOptions::default() };
        let flat_report = search_folder(dir.path(), "invoice", &flat_opts)?;
        assert_eq!(flat_report.files_scanned, 2);
        assert_eq!(flat_report.files_matched, 1);
        assert_eq!(flat_report.hits.len(), 1);
        assert_eq!(flat_report.hits[0].path, dir.path().join("top.pdf"));
        Ok(())
    }

    #[test]
    fn search_folder_enforces_max_file_bytes_and_max_total_hits() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("limits")?;
        let pdf_a = minimal_pdf(&["needle on page one", "needle on page two"]);
        let pdf_b = minimal_pdf(&["needle in second document"]);
        fs::write(dir.path().join("a.pdf"), &pdf_a)?;
        fs::write(dir.path().join("b.pdf"), &pdf_b)?;

        let capped_hits = SearchOptions { max_total_hits: 2, ..SearchOptions::default() };
        let report = search_folder(dir.path(), "needle", &capped_hits)?;
        assert_eq!(report.hits.len(), 2);
        assert!(report.truncated);

        let tiny_limit = SearchOptions { max_file_bytes: 16, ..SearchOptions::default() };
        let skipped_report = search_folder(dir.path(), "needle", &tiny_limit)?;
        assert_eq!(skipped_report.files_scanned, 0);
        assert_eq!(skipped_report.skipped.len(), 2);
        Ok(())
    }
}
