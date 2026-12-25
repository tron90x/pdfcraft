//! Export PDF annotations and text highlights to Obsidian-friendly Markdown.

use pdfcraft_render::{Annotation, MAX_GROUP_DEPTH, PageInfo, PageText, quad_contains};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;

/// Options controlling how annotations and highlights are formatted as Markdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnotationExportOptions {
    /// Document title included in YAML frontmatter and as a top-level heading.
    pub title: Option<String>,
    /// Source file path or name included in YAML frontmatter.
    pub source_file: Option<String>,
    /// Emit Obsidian-friendly YAML frontmatter at the top of the document.
    pub include_frontmatter: bool,
    /// Include export and annotation timestamps when available.
    pub include_timestamps: bool,
    /// Include annotation author names when available.
    pub include_authors: bool,
}

impl Default for AnnotationExportOptions {
    fn default() -> Self {
        Self { title: None, source_file: None, include_frontmatter: true, include_timestamps: true, include_authors: true }
    }
}

/// Per-page geometry and extracted text needed to resolve highlighted passages.
#[derive(Clone, Copy, Debug)]
pub struct PageAnnotationContext<'a> {
    /// Zero-based page index matching [`Annotation::page`].
    pub page_index: usize,
    /// Page geometry for converting PDF user-space coordinates into view space.
    pub page_info: &'a PageInfo,
    /// Extracted page text layer, if available.
    pub page_text: Option<&'a PageText>,
}

/// Extract the underlying text passage covered by `annotation` on a page.
///
/// Converts [`Annotation::quads`] (ISO 32000-2 `/QuadPoints`) from PDF user space into view space
/// via [`PageInfo::user_to_view`] and matches glyphs whose center falls inside any quad. When
/// `quads` is empty, falls back to [`Annotation::rect`]. Returns `None` if no non-whitespace text
/// is covered.
pub fn extract_annotation_text(annotation: &Annotation, page_info: &PageInfo, page_text: &PageText) -> Option<String> {
    if page_text.is_empty() {
        return None;
    }
    let indices = if annotation.quads.is_empty() {
        let view_rect = rect_user_to_view(annotation.rect, page_info);
        page_text.glyphs_in(view_rect)
    } else {
        let view_quads: Vec<[f32; 8]> = annotation.quads.iter().map(|q| quad_user_to_view(q, page_info)).collect();
        glyphs_in_quads(page_text, &view_quads)
    };
    reconstruct_text(page_text, &indices)
}

/// Export PDF annotations and highlights to Markdown grouped by page with nested replies.
pub fn annotations_to_markdown(annotations: &[Annotation], pages: &[PageAnnotationContext<'_>], options: &AnnotationExportOptions) -> String {
    let top_level: Vec<&Annotation> = annotations.iter().filter(|a| is_exportable_top_level(a)).collect();
    let replies = collect_replies(annotations);
    let page_map: HashMap<usize, &PageAnnotationContext<'_>> = pages.iter().map(|ctx| (ctx.page_index, ctx)).collect();

    let mut out = String::new();
    if options.include_frontmatter {
        write_frontmatter(&mut out, options, top_level.len());
    }
    if let Some(title) = options.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        let _ = writeln!(out, "# {title}\n");
    }

    if top_level.is_empty() {
        out.push_str("_No annotations found._\n");
        return out;
    }

    let mut by_page: BTreeMap<usize, Vec<&Annotation>> = BTreeMap::new();
    for annot in top_level {
        by_page.entry(annot.page).or_default().push(annot);
    }

    let writer = ReplyWriter { replies: &replies, options };
    for (page_idx, page_annots) in by_page {
        let _ = writeln!(out, "## Page {}\n", page_idx + 1);
        let page_ctx = page_map.get(&page_idx).copied();
        for annot in page_annots {
            write_annotation(&mut out, annot, page_ctx, &writer);
        }
    }

    out
}

/// Convert a PDF user-space quadrilateral `[x1, y1, ..., x4, y4]` into view space.
fn quad_user_to_view(quad: &[f32; 8], page_info: &PageInfo) -> [f32; 8] {
    let p0 = page_info.user_to_view(quad[0], quad[1]);
    let p1 = page_info.user_to_view(quad[2], quad[3]);
    let p2 = page_info.user_to_view(quad[4], quad[5]);
    let p3 = page_info.user_to_view(quad[6], quad[7]);
    [p0[0], p0[1], p1[0], p1[1], p2[0], p2[1], p3[0], p3[1]]
}

/// Convert a PDF user-space rectangle `[x0, y0, x1, y1]` into a normalized view-space rectangle.
fn rect_user_to_view(rect: [f32; 4], page_info: &PageInfo) -> [f32; 4] {
    let a = page_info.user_to_view(rect[0], rect[1]);
    let b = page_info.user_to_view(rect[2], rect[3]);
    [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]
}

/// Return reading-order glyph indices whose center lies inside any of `view_quads`.
fn glyphs_in_quads(page_text: &PageText, view_quads: &[[f32; 8]]) -> Vec<usize> {
    page_text
        .glyphs
        .iter()
        .enumerate()
        .filter(|(_, g)| {
            let cx = (g.rect[0] + g.rect[2]) / 2.0;
            let cy = (g.rect[1] + g.rect[3]) / 2.0;
            view_quads.iter().any(|q| quad_contains(q, cx, cy))
        })
        .map(|(idx, _)| idx)
        .collect()
}

/// Reconstruct clean text from reading-order glyph indices using `line_of` and `space_before`.
fn reconstruct_text(page_text: &PageText, indices: &[usize]) -> Option<String> {
    let mut s = String::new();
    let mut prev_line: Option<u32> = None;
    let mut prev_idx: Option<usize> = None;

    for &i in indices {
        let Some(glyph) = page_text.glyphs.get(i) else {
            continue;
        };
        let line = page_text.line_of.get(i).copied().unwrap_or(0);
        if let Some(pl) = prev_line {
            if pl != line {
                s.push('\n');
            } else {
                let needs_space = page_text.space_before.get(i).copied().unwrap_or(false) || prev_idx.and_then(|p| p.checked_add(1)) != Some(i);
                if needs_space && !s.ends_with(' ') && !glyph.text.starts_with(' ') {
                    s.push(' ');
                }
            }
        }
        s.push_str(&glyph.text);
        prev_line = Some(line);
        prev_idx = Some(i);
    }

    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn is_exportable_top_level(annot: &Annotation) -> bool {
    annot.subtype != "Popup" && annot.is_comment()
}

fn is_text_markup(subtype: &str) -> bool {
    matches!(subtype, "Highlight" | "Underline" | "StrikeOut" | "Squiggly")
}

fn subtype_label(subtype: &str) -> &str {
    match subtype {
        "Text" => "Note",
        "FreeText" => "Free Text",
        "StrikeOut" => "Strikethrough",
        other => other,
    }
}

fn collect_replies(annotations: &[Annotation]) -> HashMap<(usize, usize), Vec<&Annotation>> {
    let mut by_parent: HashMap<(usize, usize), Vec<&Annotation>> = HashMap::new();
    for annot in annotations {
        if annot.subtype == "Popup" || annot.is_group_member() || annot.state.is_some() {
            continue;
        }
        if let Some(parent) = annot.parent {
            by_parent.entry(parent).or_default().push(annot);
        }
    }
    by_parent
}

fn escape_yaml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn current_utc_timestamp() -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        Some(chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string())
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

fn write_frontmatter(out: &mut String, options: &AnnotationExportOptions, count: usize) {
    out.push_str("---\n");
    if let Some(title) = options.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        let _ = writeln!(out, "title: {}", escape_yaml_string(title));
    }
    if let Some(source) = options.source_file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let _ = writeln!(out, "source: {}", escape_yaml_string(source));
    }
    if options.include_timestamps
        && let Some(ts) = current_utc_timestamp()
    {
        let _ = writeln!(out, "exported_at: {}", escape_yaml_string(&ts));
    }
    let _ = writeln!(out, "annotations_count: {count}");
    out.push_str("---\n\n");
}

fn format_metadata(annot: &Annotation, options: &AnnotationExportOptions) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    if options.include_authors
        && let Some(author) = annot.author.as_deref().map(str::trim).filter(|a| !a.is_empty())
    {
        parts.push(author);
    }
    if options.include_timestamps
        && let Some(modified) = annot.modified.as_deref().map(str::trim).filter(|m| !m.is_empty())
    {
        parts.push(modified);
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn write_blockquote(out: &mut String, text: &str) {
    for line in text.lines() {
        let _ = writeln!(out, "> {line}");
    }
    out.push('\n');
}

struct ReplyWriter<'a> {
    replies: &'a HashMap<(usize, usize), Vec<&'a Annotation>>,
    options: &'a AnnotationExportOptions,
}

impl ReplyWriter<'_> {
    fn write_nested(&self, out: &mut String, parent_key: (usize, usize), depth: usize, visited: &mut HashSet<(usize, usize)>) {
        if depth >= MAX_GROUP_DEPTH {
            return;
        }
        let Some(children) = self.replies.get(&parent_key) else {
            return;
        };
        let indent = "  ".repeat(depth + 1);
        for reply in children {
            let key = (reply.page, reply.index);
            if !visited.insert(key) {
                continue;
            }
            self.write_reply_line(out, reply, &indent);
            self.write_nested(out, key, depth + 1, visited);
        }
    }

    fn write_reply_line(&self, out: &mut String, reply: &Annotation, indent: &str) {
        let body = reply.contents.as_deref().map(str::trim).unwrap_or("");
        let author = self.options.include_authors.then(|| reply.author.as_deref().map(str::trim).filter(|a| !a.is_empty())).flatten();
        let modified = self.options.include_timestamps.then(|| reply.modified.as_deref().map(str::trim).filter(|m| !m.is_empty())).flatten();

        let _ = write!(out, "{indent}- ");
        match (author, modified) {
            (Some(a), Some(m)) => {
                let _ = write!(out, "**{a}** *({m})*: ");
            }
            (Some(a), None) => {
                let _ = write!(out, "**{a}**: ");
            }
            (None, Some(m)) => {
                let _ = write!(out, "*({m})*: ");
            }
            (None, None) => {}
        }

        let mut lines = body.lines();
        if let Some(first) = lines.next() {
            let _ = writeln!(out, "{first}");
            for cont in lines {
                let _ = writeln!(out, "{indent}  {cont}");
            }
        } else {
            out.push('\n');
        }
    }
}

fn write_annotation(out: &mut String, annot: &Annotation, page_ctx: Option<&PageAnnotationContext<'_>>, writer: &ReplyWriter<'_>) {
    let label = subtype_label(&annot.subtype);
    let _ = writeln!(out, "### {label}\n");

    let quoted = if is_text_markup(&annot.subtype) || !annot.quads.is_empty() {
        page_ctx.and_then(|ctx| ctx.page_text.and_then(|text| extract_annotation_text(annot, ctx.page_info, text)))
    } else {
        None
    };

    if let Some(quote) = quoted {
        write_blockquote(out, &quote);
    }

    if let Some(comment) = annot.contents.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        let _ = writeln!(out, "{comment}\n");
    }

    if let Some(meta) = format_metadata(annot, writer.options) {
        let _ = writeln!(out, "*— {meta}*\n");
    }

    let key = (annot.page, annot.index);
    if writer.replies.contains_key(&key) {
        let mut visited = HashSet::from([key]);
        writer.write_nested(out, key, 0, &mut visited);
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::{AnnotationExportOptions, PageAnnotationContext, annotations_to_markdown, extract_annotation_text};
    use pdfcraft_render::{Annotation, PageInfo, PageText, TextGlyph};

    fn sample_page_info() -> PageInfo {
        PageInfo { width: 612.0, height: 792.0, label: "1".into(), crop: [0.0, 0.0, 612.0, 792.0], rotation: 0 }
    }

    fn make_glyph(ch: &str, x0: f32, y0: f32, x1: f32, y1: f32) -> TextGlyph {
        TextGlyph { text: ch.into(), rect: [x0, y0, x1, y1], quad: [[x0, y1], [x1, y1], [x1, y0], [x0, y0]], direction: [1.0, 0.0] }
    }

    /// Build a two-line `PageText` in view space (y down):
    /// line 0 (y = 100..112): "Hello world"
    /// line 1 (y = 120..132): "Second line"
    fn sample_page_text() -> PageText {
        let mut glyphs = Vec::new();
        let mut line_of = Vec::new();
        let mut space_before = Vec::new();

        let add_line = |glyphs: &mut Vec<TextGlyph>, line_of: &mut Vec<u32>, space_before: &mut Vec<bool>, words: &[&str], line_idx: u32, y0: f32| {
            let mut x = 72.0_f32;
            for (wi, word) in words.iter().enumerate() {
                for (ci, ch) in word.chars().enumerate() {
                    glyphs.push(make_glyph(&ch.to_string(), x, y0, x + 8.0, y0 + 12.0));
                    line_of.push(line_idx);
                    space_before.push(wi > 0 && ci == 0);
                    x += 8.0;
                }
                x += 6.0;
            }
        };

        add_line(&mut glyphs, &mut line_of, &mut space_before, &["Hello", "world"], 0, 100.0);
        add_line(&mut glyphs, &mut line_of, &mut space_before, &["Second", "line"], 1, 120.0);

        PageText { glyphs, line_of, space_before, truncated: false }
    }

    fn blank_annotation(page: usize, index: usize, subtype: &str) -> Annotation {
        Annotation {
            page,
            subtype: subtype.into(),
            author: None,
            contents: None,
            modified: None,
            modified_pdf: None,
            name: None,
            in_reply_to: None,
            parent: None,
            grouped: false,
            rect: [0.0; 4],
            color: None,
            index,
            state: None,
            quads: Vec::new(),
            locked: false,
            intent: None,
            fill_sign: false,
            no_rotate: false,
            points: Vec::new(),
            text_box: None,
            popup: None,
        }
    }

    #[test]
    fn extracts_text_from_user_space_quads_across_lines() {
        let info = sample_page_info();
        let text = sample_page_text();

        // View space y=100..112 corresponds to user space y=680..692 (height 792).
        // View space y=120..132 corresponds to user space y=660..672.
        // ISO 32000-2 Z-order: top-left, top-right, bottom-left, bottom-right.
        let q1 = [72.0, 692.0, 170.0, 692.0, 72.0, 680.0, 170.0, 680.0];
        let q2 = [72.0, 672.0, 122.0, 672.0, 72.0, 660.0, 122.0, 660.0];

        let mut hl = blank_annotation(0, 0, "Highlight");
        hl.quads = vec![q1, q2];

        let extracted = extract_annotation_text(&hl, &info, &text);
        assert_eq!(extracted.as_deref(), Some("Hello world\nSecond"));
    }

    #[test]
    fn extracts_text_falling_back_to_rect_when_quads_empty() {
        let info = sample_page_info();
        let text = sample_page_text();

        // Covers "world" on line 0: x = 72 + 5*8 + 6 = 118 .. 158, view y = 100..112 => user y = 680..692.
        let mut hl = blank_annotation(0, 0, "Highlight");
        hl.rect = [118.0, 680.0, 160.0, 692.0];

        let extracted = extract_annotation_text(&hl, &info, &text);
        assert_eq!(extracted.as_deref(), Some("world"));
    }

    #[test]
    fn extracts_text_on_rotated_page() {
        // 90-degree clockwise rotation: view (width=792, height=612), crop [0,0,612,792].
        let info = PageInfo { width: 792.0, height: 612.0, label: "1".into(), crop: [0.0, 0.0, 612.0, 792.0], rotation: 90 };
        let text = sample_page_text();

        // Convert the view-space rectangle covering "Hello" into a user-space quad via PageInfo.
        let q_f64 = info.view_rect_to_quad([72.0, 100.0, 114.0, 112.0]);
        let q_f32 = q_f64.map(|v| v as f32);

        let mut hl = blank_annotation(0, 0, "Highlight");
        hl.quads = vec![q_f32];

        let extracted = extract_annotation_text(&hl, &info, &text);
        assert_eq!(extracted.as_deref(), Some("Hello"));
    }

    #[test]
    fn groups_by_page_and_nests_replies_under_parent() {
        let info = sample_page_info();
        let text = sample_page_text();

        let mut hl = blank_annotation(0, 0, "Highlight");
        hl.quads = vec![[72.0, 692.0, 114.0, 692.0, 72.0, 680.0, 114.0, 680.0]];
        hl.author = Some("Alice".into());
        hl.contents = Some("Key definition.".into());
        hl.modified = Some("2026-01-10".into());

        let mut reply = blank_annotation(0, 1, "Text");
        reply.parent = Some((0, 0));
        reply.author = Some("Bob".into());
        reply.contents = Some("Agreed, matches section 3.".into());
        reply.modified = Some("2026-01-11".into());

        let mut nested_reply = blank_annotation(0, 2, "Text");
        nested_reply.parent = Some((0, 1));
        nested_reply.author = Some("Alice".into());
        nested_reply.contents = Some("Good catch!".into());

        let mut page2_note = blank_annotation(2, 0, "Text");
        page2_note.author = Some("Carol".into());
        page2_note.contents = Some("Check appendix.".into());

        let pages = [PageAnnotationContext { page_index: 0, page_info: &info, page_text: Some(&text) }];
        let opts = AnnotationExportOptions { include_frontmatter: false, ..AnnotationExportOptions::default() };

        let md = annotations_to_markdown(&[page2_note, reply, nested_reply, hl], &pages, &opts);

        // Page 1 comes before Page 3 even though input was unsorted.
        let p1_pos = md.find("## Page 1");
        let p3_pos = md.find("## Page 3");
        assert!(p1_pos.is_some() && p3_pos.is_some());
        assert!(p1_pos < p3_pos);

        // Highlight text is blockquoted, followed by comment and author/date metadata.
        assert!(md.contains("> Hello\n"));
        assert!(md.contains("Key definition.\n"));
        assert!(md.contains("*— Alice · 2026-01-10*\n"));

        // Replies are nested under the parent and not emitted as top-level headings.
        assert!(md.contains("  - **Bob** *(2026-01-11)*: Agreed, matches section 3.\n"));
        assert!(md.contains("    - **Alice**: Good catch!\n"));
        assert_eq!(md.matches("### Note").count(), 1);
    }

    #[test]
    fn emits_frontmatter_and_handles_empty_annotations() {
        let opts = AnnotationExportOptions {
            title: Some("Reading Notes: \"Paper\"".into()),
            source_file: Some("docs/paper.pdf".into()),
            include_frontmatter: true,
            include_timestamps: true,
            include_authors: true,
        };

        let md = annotations_to_markdown(&[], &[], &opts);
        assert!(md.starts_with("---\n"));
        assert!(md.contains("title: \"Reading Notes: \\\"Paper\\\"\"\n"));
        assert!(md.contains("source: \"docs/paper.pdf\"\n"));
        assert!(md.contains("annotations_count: 0\n"));
        assert!(md.contains("# Reading Notes: \"Paper\"\n"));
        assert!(md.contains("_No annotations found._\n"));
    }

    #[test]
    fn respects_author_and_timestamp_flags() {
        let mut note = blank_annotation(0, 0, "Text");
        note.author = Some("Alice".into());
        note.modified = Some("2026-02-01".into());
        note.contents = Some("Standalone note.".into());

        let opts =
            AnnotationExportOptions { title: None, source_file: None, include_frontmatter: true, include_timestamps: false, include_authors: false };

        let md = annotations_to_markdown(&[note], &[], &opts);
        assert!(md.contains("annotations_count: 1\n"));
        assert!(!md.contains("exported_at:"));
        assert!(!md.contains("Alice"));
        assert!(!md.contains("2026-02-01"));
        assert!(md.contains("Standalone note.\n"));
    }
}
