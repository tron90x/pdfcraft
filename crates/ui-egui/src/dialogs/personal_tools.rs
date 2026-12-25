//! Personal Tools dialogs: Anti-Identity-Theft Watermark, Compress to Target Size,
//! Export Annotations to Markdown, and Search PDF Folder.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use craft::ui::contract::Bind;
use craft::ui::dialog::{DialogResult, dialog_id};
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind};
use pdfcraft_engine::{Edit, Watermark};
use pdfcraft_export::{AnnotationExportOptions, PageAnnotationContext, annotations_to_markdown};
use pdfcraft_render::{PageRenderer, RenderConfig, RenderRequest, RequestKind};
use pdfcraft_search::{SearchOptions, SearchReport, search_folder};

use crate::PdfCraftApp;

const PROTECT_ID_KEY: &str = "personal.protect_id";
const COMPRESS_TARGET_KEY: &str = "personal.compress_target";
const SEARCH_FOLDER_KEY: &str = "personal.search_folder";

const FIELD_REASON: &str = "reason";
const FIELD_INCLUDE_DATE: &str = "include_date";
const FIELD_OPACITY: &str = "opacity";
const FIELD_SANITIZE: &str = "sanitize";
const FIELD_TARGET_MB: &str = "target_mb";
const FIELD_FOLDER: &str = "folder";
const FIELD_QUERY: &str = "query";
const FIELD_CASE_SENSITIVE: &str = "case_sensitive";
const FIELD_WHOLE_WORD: &str = "whole_word";

const DEFAULT_REASON: &str = "Uniquement pour dossier location";
const DEFAULT_OPACITY: i64 = 25;
const DEFAULT_TARGET_MB: f64 = 2.0;

/// State for the movable PDF Folder Search results window.
pub(crate) struct FolderSearchWindow {
    pub(crate) root: PathBuf,
    pub(crate) report: SearchReport,
}

fn build_protect_id(fields: &mut DialogFields) -> ParamDialog<'_> {
    let params = vec![
        Param::new(FIELD_REASON, tl!("Reason / Purpose"), ParamKind::text(DEFAULT_REASON)),
        Param::new(FIELD_INCLUDE_DATE, tl!("Include today's date"), ParamKind::bool(true)),
        Param::new(FIELD_OPACITY, tl!("Opacity (%)"), ParamKind::int(Some(5), Some(100), DEFAULT_OPACITY)),
        Param::new(FIELD_SANITIZE, tl!("Strip hidden metadata and flatten"), ParamKind::bool(true)),
    ];
    ParamDialog::command(PROTECT_ID_KEY, tl!("Anti-Identity-Theft Watermark"), params)
        .values(Bind::bound(fields))
        .ok_label(tl!("Apply Watermark").into())
}

fn build_compress_target(fields: &mut DialogFields) -> ParamDialog<'_> {
    let params = vec![Param::new(FIELD_TARGET_MB, tl!("Target size (MB)"), ParamKind::number(Some(0.05), Some(500.0), DEFAULT_TARGET_MB, 0.1, 2))];
    ParamDialog::command(COMPRESS_TARGET_KEY, tl!("Compress to Target Size"), params).values(Bind::bound(fields)).ok_label(tl!("Compress").into())
}

fn build_search_folder(fields: &mut DialogFields) -> ParamDialog<'_> {
    let params = vec![
        Param::new(FIELD_FOLDER, tl!("Folder path (leave empty to pick)"), ParamKind::text("")),
        Param::new(FIELD_QUERY, tl!("Search text"), ParamKind::text("")),
        Param::new(FIELD_CASE_SENSITIVE, tl!("Case sensitive"), ParamKind::bool(false)),
        Param::new(FIELD_WHOLE_WORD, tl!("Whole word"), ParamKind::bool(false)),
    ];
    ParamDialog::command(SEARCH_FOLDER_KEY, tl!("Search PDF Folder"), params).values(Bind::bound(fields)).ok_label(tl!("Search").into())
}

/// Builds a 3x3 diagonal grid of watermarks covering the page.
fn tiled_watermarks(text: &str, opacity: f64, width: f64, height: f64) -> Vec<Watermark> {
    let dx = width * 0.32;
    let dy = height * 0.32;
    let mut marks = Vec::with_capacity(9);
    for row in [-1.0_f64, 0.0, 1.0] {
        for col in [-1.0_f64, 0.0, 1.0] {
            marks.push(Watermark {
                text: text.to_owned(),
                font_size: 16.0,
                color: [0.55, 0.55, 0.55],
                opacity,
                rotation: 45.0,
                behind: false,
                offset: [col * dx, row * dy],
                ..Watermark::default()
            });
        }
    }
    marks
}

impl PdfCraftApp {
    /// Opens the Anti-Identity-Theft Watermark dialog.
    pub(crate) fn open_protect_id_dialog(&mut self, ctx: &egui::Context) {
        let mut fields = DialogFields::new();
        fields.set(FIELD_REASON, DEFAULT_REASON);
        fields.set(FIELD_INCLUDE_DATE, true);
        fields.set(FIELD_OPACITY, DEFAULT_OPACITY);
        fields.set(FIELD_SANITIZE, true);
        let dialog = HostedParamDialog::new(ctx, PROTECT_ID_KEY, fields, build_protect_id);
        crate::dialogs::host::open(self, dialog);
    }

    /// Opens the Compress to Target Size dialog.
    pub(crate) fn open_compress_target_dialog(&mut self, ctx: &egui::Context) {
        let mut fields = DialogFields::new();
        fields.set(FIELD_TARGET_MB, DEFAULT_TARGET_MB);
        let dialog = HostedParamDialog::new(ctx, COMPRESS_TARGET_KEY, fields, build_compress_target);
        crate::dialogs::host::open(self, dialog);
    }

    /// Opens the Search PDF Folder dialog.
    pub(crate) fn open_folder_search_dialog(&mut self, ctx: &egui::Context) {
        let default_folder = self.default_search_folder();
        let mut fields = DialogFields::new();
        fields.set(FIELD_FOLDER, default_folder.as_str());
        fields.set(FIELD_QUERY, "");
        fields.set(FIELD_CASE_SENSITIVE, false);
        fields.set(FIELD_WHOLE_WORD, false);
        let dialog = HostedParamDialog::new(ctx, SEARCH_FOLDER_KEY, fields, build_search_folder);
        crate::dialogs::host::open(self, dialog);
    }

    /// Exports annotations and highlights of the active document to an Obsidian-ready Markdown file.
    pub(crate) fn export_annotations_markdown(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            self.notify_tr("Markdown annotation export is only available on desktop");
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some((_, id)) = self.active_ids() else { return };
            let Some(doc) = self.session.get(id) else { return };
            let bytes = Arc::clone(&doc.bytes);
            let pages_info = doc.info.pages.clone();
            let annotations = doc.info.annotations.clone();
            let doc_title = doc.info.title.clone();
            let doc_name = doc.name.clone();
            let stem = Path::new(&doc_name).file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("annotations");
            let suggested = format!("{stem}_notes.md");

            let Some(out_path) = rfd::FileDialog::new().add_filter("Markdown", &["md"]).set_file_name(&suggested).save_file() else {
                return;
            };

            let mut renderer = PageRenderer::new(bytes, RenderConfig::default());
            let mut page_texts = Vec::with_capacity(pages_info.len());
            for page_index in 0..pages_info.len() {
                let has_annot = annotations.iter().any(|a| a.page == page_index);
                let text = if has_annot {
                    renderer.render(RenderRequest { page: page_index, kind: RequestKind::Text, ..RenderRequest::default() }).text
                } else {
                    None
                };
                page_texts.push(text);
            }
            let contexts: Vec<PageAnnotationContext<'_>> = pages_info
                .iter()
                .enumerate()
                .map(|(page_index, page_info)| PageAnnotationContext {
                    page_index,
                    page_info,
                    page_text: page_texts.get(page_index).and_then(Option::as_deref),
                })
                .collect();
            let opts = AnnotationExportOptions {
                title: doc_title.or_else(|| Some(stem.to_owned())),
                source_file: Some(doc_name),
                ..AnnotationExportOptions::default()
            };
            let markdown = annotations_to_markdown(&annotations, &contexts, &opts);
            match craft::atomic::atomic_write(&out_path, markdown.as_bytes()) {
                Ok(()) => self.notify(format!("Exported {} annotation(s) to {}", annotations.len(), out_path.display())),
                Err(err) => self.notify(format!("Failed to write Markdown: {err}")),
            }
        }
    }

    /// Polls Personal Tools dialogs and executes confirmed actions.
    pub(crate) fn personal_tools_pass(&mut self, ctx: &egui::Context) {
        if let Some(DialogResult::Ok(result)) = self.dialogs.take_by_id::<HostedParamDialog>(dialog_id(PROTECT_ID_KEY)) {
            self.apply_protect_id(ctx, &result.fields);
        }
        if let Some(DialogResult::Ok(result)) = self.dialogs.take_by_id::<HostedParamDialog>(dialog_id(COMPRESS_TARGET_KEY)) {
            let mb = result.fields.number(FIELD_TARGET_MB).unwrap_or(DEFAULT_TARGET_MB).max(0.05);
            let target_bytes = (mb * 1_048_576.0).round() as usize;
            self.run_optimize_to_target(ctx, target_bytes);
        }
        if let Some(DialogResult::Ok(result)) = self.dialogs.take_by_id::<HostedParamDialog>(dialog_id(SEARCH_FOLDER_KEY)) {
            self.run_folder_search(&result.fields);
        }
    }

    /// Draws the movable PDF Folder Search results window when open.
    pub(crate) fn show_folder_search_window(&mut self, ui: &mut egui::Ui) {
        let Some(state) = self.folder_search_results.as_ref() else { return };
        let title = format!("PDF Folder Search — \"{}\"", state.report.query);
        let mut open = true;
        let mut to_open: Option<PathBuf> = None;

        egui::Window::new(title).id(egui::Id::unique("personal_folder_search_window")).open(&mut open).default_size([560.0, 420.0]).show(
            ui.ctx(),
            |ui| {
                ui.label(format!(
                    "Folder: {} — {} PDF(s) scanned, {} matched, {} hit(s){}",
                    state.root.display(),
                    state.report.files_scanned,
                    state.report.files_matched,
                    state.report.hits.len(),
                    if state.report.truncated { " (truncated)" } else { "" }
                ));
                ui.separator();
                if state.report.hits.is_empty() {
                    ui.label(tl!("No matches found."));
                } else {
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        for hit in &state.report.hits {
                            let name =
                                hit.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| hit.path.display().to_string());
                            let label = format!(
                                "{name} — Page {} ({} match{})",
                                hit.page + 1,
                                hit.match_count_on_page,
                                if hit.match_count_on_page == 1 { "" } else { "es" }
                            );
                            if ui.link(label).on_hover_text(hit.path.display().to_string()).clicked() {
                                to_open = Some(hit.path.clone());
                            }
                            ui.small(&hit.snippet);
                            ui.add_space(6.0);
                        }
                    });
                }
            },
        );

        if !open {
            self.folder_search_results = None;
        }
        if let Some(path) = to_open {
            let path_str = path.to_string_lossy().into_owned();
            let _ = self.open_path(&path_str);
        }
    }

    fn default_search_folder(&self) -> String {
        if let Some((_, id)) = self.active_ids()
            && let Some(doc) = self.session.get(id)
            && let Some(path) = doc.path.as_deref()
            && let Some(parent) = Path::new(path).parent()
        {
            return parent.to_string_lossy().into_owned();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(home) = std::env::var("HOME") {
            let docs = PathBuf::from(&home).join("Documents");
            if docs.is_dir() {
                return docs.to_string_lossy().into_owned();
            }
            return home;
        }
        String::new()
    }

    fn run_folder_search(&mut self, fields: &DialogFields) {
        let query = fields.text(FIELD_QUERY).unwrap_or("").trim().to_owned();
        if query.is_empty() {
            self.notify_tr("Enter search text to search a folder");
            return;
        }
        let raw_folder = fields.text(FIELD_FOLDER).unwrap_or("").trim().to_owned();
        let folder = if !raw_folder.is_empty() {
            PathBuf::from(raw_folder)
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let Some(picked) = rfd::FileDialog::new().pick_folder() else { return };
                picked
            }
            #[cfg(target_arch = "wasm32")]
            {
                self.notify_tr("Folder search is only available on desktop");
                return;
            }
        };
        let opts = SearchOptions {
            case_sensitive: fields.bool(FIELD_CASE_SENSITIVE).unwrap_or(false),
            whole_word: fields.bool(FIELD_WHOLE_WORD).unwrap_or(false),
            ..SearchOptions::default()
        };
        match search_folder(&folder, &query, &opts) {
            Ok(report) => {
                self.folder_search_results = Some(FolderSearchWindow { root: folder, report });
            }
            Err(err) => self.notify(format!("Folder search failed: {err}")),
        }
    }

    fn apply_protect_id(&mut self, ctx: &egui::Context, fields: &DialogFields) {
        let Some((_, id)) = self.active_ids() else { return };
        let Some(doc) = self.session.get(id) else { return };
        let page_count = doc.info.pages.len();
        if page_count == 0 {
            return;
        }
        let (width, height) = doc.info.pages.first().map_or((595.0, 842.0), |p| (f64::from(p.width), f64::from(p.height)));
        let raw_reason = fields.text(FIELD_REASON).unwrap_or(DEFAULT_REASON).trim();
        let base = if raw_reason.is_empty() { "CONFIDENTIAL" } else { raw_reason };
        let include_date = fields.bool(FIELD_INCLUDE_DATE).unwrap_or(true);
        let text = if include_date {
            let today = chrono::Local::now().format("%Y-%m-%d");
            format!("{base} - {today}")
        } else {
            base.to_owned()
        };
        let opacity_pct = fields.int(FIELD_OPACITY).unwrap_or(DEFAULT_OPACITY).clamp(5, 100);
        let opacity = opacity_pct as f64 / 100.0;
        let sanitize = fields.bool(FIELD_SANITIZE).unwrap_or(true);

        let pages: Vec<usize> = (0..page_count).collect();
        let mut edits: Vec<Edit> = tiled_watermarks(&text, opacity, width, height)
            .into_iter()
            .map(|settings| Edit::AddWatermark { pages: pages.clone(), settings, file: None, replace: false })
            .collect();
        if sanitize {
            edits.push(Edit::Flatten { comments: true, fields: true });
            edits.push(Edit::Sanitize);
        }
        let batch = Edit::Batch { label: "Add watermark".into(), edits };
        if self.apply_edit(ctx, batch) {
            if sanitize {
                self.notify_tr("Anti-identity-theft watermark applied, flattened and sanitized");
            } else {
                self.notify_tr("Anti-identity-theft watermark applied");
            }
        }
    }
}
