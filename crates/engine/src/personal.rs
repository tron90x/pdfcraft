//! Personal Admin Pack helpers: anti-identity-theft tiled diagonal watermarking.

use crate::{DocId, Edit, Session, Watermark};

/// Options for protecting a personal identity document (CNI, payslip, proof of address)
/// against unauthorized reuse.
#[derive(Clone, Debug, PartialEq)]
pub struct ProtectIdOptions {
    /// Purpose / recipient text stamped across every page (e.g. `"Location appartement - Agence X"`).
    pub reason: String,
    /// Append today's ISO date (`YYYY-MM-DD`) to the watermark text.
    pub include_date: bool,
    /// Watermark opacity in `0.0..=1.0` (clamped to `0.05..=1.0` when drawn).
    pub opacity: f32,
    /// Watermark font size in points (clamped to `6.0..=72.0` when drawn).
    pub font_size: f32,
    /// Strip metadata, comments, attachments, hidden text, and private data (`Edit::Sanitize`).
    pub strip_hidden: bool,
    /// Flatten comments and form fields into page content before sanitizing (`Edit::Flatten`).
    pub flatten: bool,
}

impl Default for ProtectIdOptions {
    fn default() -> Self {
        Self { reason: String::new(), include_date: true, opacity: 0.28, font_size: 20.0, strip_hidden: true, flatten: true }
    }
}

/// Summary of what [`apply_protect_id`] applied to a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtectIdReport {
    pub pages: usize,
    pub watermarks_applied: usize,
    pub sanitized: bool,
    pub flattened: bool,
}

/// Horizontal and vertical tile offsets (points from page centre) forming a 3×3 grid
/// across standard A4 / US Letter pages so cropping cannot remove the watermark.
const TILE_OFFSETS_X: [f64; 3] = [-180.0, 0.0, 180.0];
const TILE_OFFSETS_Y: [f64; 3] = [-240.0, 0.0, 240.0];

fn today_iso_date() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        chrono::Local::now().format("%Y-%m-%d").to_string()
    }
    #[cfg(target_arch = "wasm32")]
    {
        String::new()
    }
}

/// Build a dense 3×3 tiled diagonal grid of watermarks covering the page at 45°.
///
/// When `opts.include_date` is `true`, today's local date (`YYYY-MM-DD` via `chrono`)
/// is appended to the watermark text.
pub fn build_id_watermarks(opts: &ProtectIdOptions) -> Vec<Watermark> {
    let base = opts.reason.trim();
    let label = if base.is_empty() { "PERSONAL COPY" } else { base };
    let text = if opts.include_date {
        let date = today_iso_date();
        if date.is_empty() { label.to_owned() } else { format!("{label} - {date}") }
    } else {
        label.to_owned()
    };

    let opacity = if opts.opacity.is_finite() { f64::from(opts.opacity).clamp(0.05, 1.0) } else { 0.28 };
    let font_size = if opts.font_size.is_finite() && opts.font_size > 0.0 { f64::from(opts.font_size).clamp(6.0, 72.0) } else { 20.0 };

    let mut marks = Vec::with_capacity(TILE_OFFSETS_X.len() * TILE_OFFSETS_Y.len());
    for &dy in &TILE_OFFSETS_Y {
        for &dx in &TILE_OFFSETS_X {
            marks.push(Watermark {
                text: text.clone(),
                source: None,
                scale: 0.5,
                font_size,
                color: [0.45, 0.45, 0.45],
                opacity,
                rotation: 45.0,
                behind: false,
                offset: [dx, dy],
            });
        }
    }
    marks
}

/// Apply the anti-identity-theft protection workflow to an open document:
/// 1. Stamp the 3×3 tiled diagonal watermark grid across all pages.
/// 2. Optionally flatten comments and form fields (`opts.flatten`).
/// 3. Optionally sanitize hidden information and metadata (`opts.strip_hidden`).
pub fn apply_protect_id(session: &mut Session, doc: DocId, opts: &ProtectIdOptions) -> Result<ProtectIdReport, String> {
    if opts.reason.trim().is_empty() {
        return Err("protect-id: reason must not be empty".into());
    }
    let pages = session.get(doc).map(|d| d.info.pages.len()).ok_or_else(|| "protect-id: no open document".to_owned())?;
    if pages == 0 {
        return Err("protect-id: document has no pages".into());
    }

    let watermarks = build_id_watermarks(opts);
    let all_pages: Vec<usize> = (0..pages).collect();
    let mut watermarks_applied = 0usize;

    for (idx, settings) in watermarks.into_iter().enumerate() {
        session.apply(doc, Edit::AddWatermark { pages: all_pages.clone(), settings, replace: idx == 0, file: None }).map_err(|e| e.to_string())?;
        watermarks_applied += 1;
    }

    let flattened = if opts.flatten {
        session.apply(doc, Edit::Flatten { comments: true, fields: true }).map_err(|e| e.to_string())?;
        true
    } else {
        false
    };

    let sanitized = if opts.strip_hidden {
        session.apply(doc, Edit::Sanitize).map_err(|e| e.to_string())?;
        true
    } else {
        false
    };

    Ok(ProtectIdReport { pages, watermarks_applied, sanitized, flattened })
}

#[cfg(test)]
mod tests {
    use super::{ProtectIdOptions, apply_protect_id, build_id_watermarks};
    use crate::Session;
    use std::sync::Arc;

    #[test]
    fn build_id_watermarks_creates_tiled_diagonal_grid_with_date() {
        let opts = ProtectIdOptions { reason: "Location appartement".into(), ..ProtectIdOptions::default() };
        let marks = build_id_watermarks(&opts);
        assert_eq!(marks.len(), 9);
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        for mark in &marks {
            assert!(mark.text.contains("Location appartement"));
            assert!(mark.text.contains(&today));
            assert!((mark.rotation - 45.0).abs() < f64::EPSILON);
            assert!(!mark.behind);
            assert!(mark.opacity > 0.0 && mark.opacity <= 1.0);
        }
        // Distinct offsets cover the page horizontally and vertically.
        let mut xs: Vec<i64> = marks.iter().map(|m| m.offset[0] as i64).collect();
        xs.sort_unstable();
        xs.dedup();
        let mut ys: Vec<i64> = marks.iter().map(|m| m.offset[1] as i64).collect();
        ys.sort_unstable();
        ys.dedup();
        assert_eq!(xs.len(), 3);
        assert_eq!(ys.len(), 3);
    }

    #[test]
    fn build_id_watermarks_omits_date_when_disabled() {
        let opts = ProtectIdOptions { reason: "Banque uniquement".into(), include_date: false, ..ProtectIdOptions::default() };
        let marks = build_id_watermarks(&opts);
        assert_eq!(marks.len(), 9);
        assert!(marks.iter().all(|m| m.text == "Banque uniquement"));
    }

    #[test]
    fn apply_protect_id_rejects_empty_reason() {
        let mut session = Session::new();
        let bytes = Arc::new(crate::tests::fixture(1));
        let doc = session.open("id.pdf", None, bytes, None).unwrap();
        let opts = ProtectIdOptions { reason: "   ".into(), ..ProtectIdOptions::default() };
        assert!(apply_protect_id(&mut session, doc, &opts).is_err());
    }

    #[test]
    fn apply_protect_id_watermarks_flattens_and_sanitizes_document() {
        let mut session = Session::new();
        let bytes = Arc::new(crate::tests::fixture(2));
        let doc = session.open("id.pdf", None, bytes, None).unwrap();
        let opts = ProtectIdOptions { reason: "Dossier location".into(), include_date: false, ..ProtectIdOptions::default() };
        let report = apply_protect_id(&mut session, doc, &opts).unwrap();
        assert_eq!(report.pages, 2);
        assert_eq!(report.watermarks_applied, 9);
        assert!(report.flattened);
        assert!(report.sanitized);
        let saved = session.save_full_bytes(doc).unwrap();
        assert!(session.check_save(doc, &saved).is_ok());
    }
}
