//! Personal Admin Pack CLI subcommands:
//! - `personal protect-id`: anti-identity-theft tiled watermark + flatten + sanitize (+ optional compression)
//! - `personal compress`: target-size compression stepping through optimizer quality/DPI tiers
//! - `personal watch`: watch an inbox directory and apply `clean`, `compress`, or `protect-id`

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use pdfcraft_engine::optimize::{Compression, ReduceQuality, Settings};
use pdfcraft_engine::personal::{ProtectIdOptions, apply_protect_id};
use pdfcraft_engine::{CopyOf, DocId, Edit, Session};
use pdfcraft_export::{AnnotationExportOptions, PageAnnotationContext, annotations_to_markdown};
use pdfcraft_render::{PageRenderer, RenderRequest, RequestKind};
use pdfcraft_search::{SearchOptions, search_folder};

use crate::commands::read;
use crate::options::{OptionSpec, positional, validate_options, value_of_flag};
use crate::{CliError, stdout_line};

const PERSONAL_USAGE: &str = "\
pdfcraft-cli personal protect-id   <input.pdf> --reason <text> [--out <out.pdf>] [--max-mb <float>] [--no-date] [--keep-metadata]
pdfcraft-cli personal compress     <input.pdf> --max-mb <float> [--out <out.pdf>]
pdfcraft-cli personal watch        <inbox_dir> --out-dir <out_dir> [--recipe clean|compress|protect-id]
                                   [--reason <text>] [--max-mb <float>] [--interval-secs <u64>] [--once]
pdfcraft-cli personal search       <folder> <query> [--no-recursive] [--case-sensitive] [--whole-word] [--max-hits <N>]
pdfcraft-cli personal export-notes <input.pdf> [--out <out.md>] [--no-frontmatter]";

const SEARCH_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--no-recursive", takes_value: false },
    OptionSpec { name: "--case-sensitive", takes_value: false },
    OptionSpec { name: "--whole-word", takes_value: false },
    OptionSpec { name: "--max-hits", takes_value: true },
];

const EXPORT_NOTES_OPTIONS: &[OptionSpec] =
    &[OptionSpec { name: "--out", takes_value: true }, OptionSpec { name: "--no-frontmatter", takes_value: false }];

const PROTECT_ID_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--reason", takes_value: true },
    OptionSpec { name: "--out", takes_value: true },
    OptionSpec { name: "--max-mb", takes_value: true },
    OptionSpec { name: "--no-date", takes_value: false },
    OptionSpec { name: "--keep-metadata", takes_value: false },
];

const COMPRESS_OPTIONS: &[OptionSpec] = &[OptionSpec { name: "--max-mb", takes_value: true }, OptionSpec { name: "--out", takes_value: true }];

const WATCH_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--out-dir", takes_value: true },
    OptionSpec { name: "--recipe", takes_value: true },
    OptionSpec { name: "--reason", takes_value: true },
    OptionSpec { name: "--max-mb", takes_value: true },
    OptionSpec { name: "--interval-secs", takes_value: true },
    OptionSpec { name: "--once", takes_value: false },
];

/// Progressive `(target_ppi, jpeg_quality)` custom compression tiers tried after Print and Screen.
const CUSTOM_TIERS: [(f64, u8); 5] = [(110.0, 45), (96.0, 35), (72.0, 28), (54.0, 20), (36.0, 12)];

const DEFAULT_WATCH_INTERVAL_SECS: u64 = 5;
const DEFAULT_WATCH_MAX_MB: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchRecipe {
    Clean,
    Compress,
    ProtectId,
}

impl WatchRecipe {
    fn parse(raw: &str) -> Result<Self, CliError> {
        match raw {
            "clean" => Ok(Self::Clean),
            "compress" => Ok(Self::Compress),
            "protect-id" => Ok(Self::ProtectId),
            other => Err(format!("personal watch: unknown --recipe {other:?} (expected clean, compress, or protect-id)").into()),
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Self::Clean => "cleaned",
            Self::Compress => "compressed",
            Self::ProtectId => "protected",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FileStamp {
    name: String,
    len: u64,
    modified: Option<SystemTime>,
}

struct WatchConfig {
    inbox_dir: PathBuf,
    out_dir: PathBuf,
    recipe: WatchRecipe,
    reason: Option<String>,
    max_bytes: Option<usize>,
    interval: Duration,
    once: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct WatchPassReport {
    processed: usize,
    skipped: usize,
    failed: usize,
}

struct CompressOutcome {
    bytes: Arc<Vec<u8>>,
    tier_label: &'static str,
    target_reached: bool,
}

pub(super) fn run(args: &[String]) -> Result<(), CliError> {
    let sub = args.first().map(String::as_str);
    match sub {
        Some("--help" | "-h" | "help") => stdout_line(format_args!("{PERSONAL_USAGE}")),
        None => Err(format!("personal: missing subcommand\n{PERSONAL_USAGE}").into()),
        Some("protect-id") => run_protect_id(&args[1..]),
        Some("compress") => run_compress(&args[1..]),
        Some("watch") => run_watch(&args[1..]),
        Some("search") => run_search(&args[1..]),
        Some("export-notes") => run_export_notes(&args[1..]),
        Some(other) => Err(format!("personal: unknown subcommand '{other}'\n{PERSONAL_USAGE}").into()),
    }
}

fn run_search(args: &[String]) -> Result<(), CliError> {
    validate_options("personal search", args, SEARCH_OPTIONS)?;
    let pos = positional(args, SEARCH_OPTIONS);
    if pos.len() != 2 {
        return Err("personal search: expected <folder> <query>".into());
    }
    let root = Path::new(pos[0]);
    let query = pos[1];
    let mut opts = SearchOptions {
        recursive: !has_flag(args, SEARCH_OPTIONS, "--no-recursive"),
        case_sensitive: has_flag(args, SEARCH_OPTIONS, "--case-sensitive"),
        whole_word: has_flag(args, SEARCH_OPTIONS, "--whole-word"),
        ..SearchOptions::default()
    };
    if let Some(raw) = value_of_flag("personal search", args, SEARCH_OPTIONS, "--max-hits")? {
        let parsed: usize = raw.parse().map_err(|_| format!("personal search: invalid --max-hits {raw:?}"))?;
        if parsed == 0 {
            return Err("personal search: --max-hits must be >= 1".into());
        }
        opts.max_total_hits = parsed;
    }

    let report = search_folder(root, query, &opts).map_err(|e| format!("personal search: {e}"))?;
    stdout_line(format_args!(
        "Searched {} PDF(s): {} matched, {} hit(s){}",
        report.files_scanned,
        report.files_matched,
        report.hits.len(),
        if report.truncated { " (truncated)" } else { "" },
    ))?;
    for hit in &report.hits {
        stdout_line(format_args!(
            "{}:p.{} ({} match{}): {}",
            hit.path.display(),
            hit.page + 1,
            hit.match_count_on_page,
            if hit.match_count_on_page == 1 { "" } else { "es" },
            hit.snippet,
        ))?;
    }
    if !report.skipped.is_empty() {
        stdout_line(format_args!("Skipped {} item(s) (encrypted/unreadable/limits)", report.skipped.len()))?;
    }
    Ok(())
}

fn run_export_notes(args: &[String]) -> Result<(), CliError> {
    validate_options("personal export-notes", args, EXPORT_NOTES_OPTIONS)?;
    let pos = positional(args, EXPORT_NOTES_OPTIONS);
    if pos.len() != 1 {
        return Err("personal export-notes: expected a single <input.pdf>".into());
    }
    let input_path = Path::new(pos[0]);
    let bytes = read(pos[0])?;
    let info = pdfcraft_render::inspect(Arc::clone(&bytes), None).map_err(|e| format!("personal export-notes: {e}"))?;
    let mut renderer = PageRenderer::new(Arc::clone(&bytes), pdfcraft_render::RenderConfig::default());

    let mut page_texts = Vec::with_capacity(info.pages.len());
    for page_index in 0..info.pages.len() {
        let has_annot = info.annotations.iter().any(|a| a.page == page_index);
        let text = if has_annot {
            renderer.render(RenderRequest { page: page_index, kind: RequestKind::Text, ..RenderRequest::default() }).text
        } else {
            None
        };
        page_texts.push(text);
    }

    let contexts: Vec<PageAnnotationContext<'_>> = info
        .pages
        .iter()
        .enumerate()
        .map(|(page_index, page_info)| PageAnnotationContext {
            page_index,
            page_info,
            page_text: page_texts.get(page_index).and_then(Option::as_deref),
        })
        .collect();

    let source_file = input_path.file_name().map(|n| n.to_string_lossy().into_owned());
    let title = info.title.clone().or_else(|| input_path.file_stem().map(|s| s.to_string_lossy().into_owned()));
    let opts = AnnotationExportOptions {
        title,
        source_file,
        include_frontmatter: !has_flag(args, EXPORT_NOTES_OPTIONS, "--no-frontmatter"),
        ..AnnotationExportOptions::default()
    };
    let markdown = annotations_to_markdown(&info.annotations, &contexts, &opts);

    if let Some(out_raw) = value_of_flag("personal export-notes", args, EXPORT_NOTES_OPTIONS, "--out")? {
        let out_path = Path::new(out_raw);
        craft::atomic::atomic_write(out_path, markdown.as_bytes())
            .map_err(|e| format!("personal export-notes: failed to write {}: {e}", out_path.display()))?;
        stdout_line(format_args!("Exported {} annotation(s) -> {}", info.annotations.len(), out_path.display()))
    } else {
        let mut out = std::io::stdout().lock();
        out.write_all(markdown.as_bytes()).map_err(|e| format!("personal export-notes: stdout write failed: {e}"))?;
        Ok(())
    }
}

fn has_flag(args: &[String], specs: &[OptionSpec], name: &str) -> bool {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if arg == name {
            return true;
        }
        match specs.iter().find(|s| s.name == arg.as_str()) {
            Some(spec) if spec.takes_value => i += 2,
            _ => i += 1,
        }
    }
    false
}

fn parse_max_bytes(raw: &str) -> Result<usize, CliError> {
    let mb: f64 = raw
        .parse()
        .ok()
        .filter(|v: &f64| v.is_finite() && *v > 0.0)
        .ok_or_else(|| format!("bad --max-mb: expected a positive number, got {raw:?}"))?;
    let bytes = (mb * 1_000_000.0).round();
    if bytes < 1.0 || bytes > (usize::MAX as f64) {
        return Err(format!("bad --max-mb: value {raw:?} is out of range").into());
    }
    Ok(bytes as usize)
}

fn default_output_path(input: &Path, suffix: &str) -> PathBuf {
    let stem = input.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("output");
    let filename = format!("{stem}_{suffix}.pdf");
    match input.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(filename),
        _ => PathBuf::from(filename),
    }
}

fn unique_output_path(out_dir: &Path, stem: &str, suffix: &str) -> PathBuf {
    let base = out_dir.join(format!("{stem}_{suffix}.pdf"));
    if !base.exists() {
        return base;
    }
    for n in 1u64.. {
        let candidate = out_dir.join(format!("{stem}_{suffix}_{n}.pdf"));
        if !candidate.exists() {
            return candidate;
        }
    }
    base
}

fn write_atomic_pdf(target: &Path, bytes: &[u8]) -> Result<(), CliError> {
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    craft::atomic::atomic_write(target, bytes).map_err(|e| format!("{}: {e}", target.display()).into())
}

fn compression_tiers() -> Vec<(&'static str, Settings)> {
    let mut tiers = vec![("print", ReduceQuality::Print.settings()), ("screen", ReduceQuality::Screen.settings())];
    let labels = ["custom-110ppi", "custom-96ppi", "custom-72ppi", "custom-54ppi", "custom-36ppi"];
    for ((ppi, quality), label) in CUSTOM_TIERS.iter().zip(labels) {
        let mut s = ReduceQuality::Screen.settings();
        for img in [&mut s.color, &mut s.gray] {
            img.downsample = true;
            img.target_ppi = *ppi;
            img.above_ppi = ppi * 1.5;
            img.compression = Compression::Jpeg(*quality);
        }
        tiers.push((label, s));
    }
    tiers
}

fn compress_session_doc(session: &Session, id: DocId, target_bytes: usize) -> Result<CompressOutcome, String> {
    let mut best: Option<CompressOutcome> = None;
    for (label, settings) in compression_tiers() {
        let (candidate, _report, check) = session.optimized_candidate(id, &settings, &[]).map_err(|e| e.to_string())?;
        if check.check(&candidate, CopyOf::Optimize).is_err() {
            continue;
        }
        let fits = candidate.len() <= target_bytes;
        let is_smaller = best.as_ref().is_none_or(|b| candidate.len() < b.bytes.len());
        if is_smaller {
            best = Some(CompressOutcome { bytes: candidate, tier_label: label, target_reached: fits });
        }
        if fits {
            break;
        }
    }
    best.ok_or_else(|| "compress: no valid optimized copy could be produced".to_owned())
}

fn format_mb(bytes: usize) -> String {
    format!("{:.2} MB", bytes as f64 / 1_000_000.0)
}

fn run_protect_id(args: &[String]) -> Result<(), CliError> {
    if args.first().map(String::as_str).is_some_and(|a| a == "--help" || a == "-h") {
        return stdout_line(format_args!("{PERSONAL_USAGE}"));
    }
    validate_options("personal protect-id", args, PROTECT_ID_OPTIONS)?;
    let input = *positional(args, PROTECT_ID_OPTIONS).first().ok_or("personal protect-id: missing input PDF")?;
    let reason =
        value_of_flag("personal protect-id", args, PROTECT_ID_OPTIONS, "--reason")?.ok_or("personal protect-id: missing --reason <text>")?.to_owned();
    let out = match value_of_flag("personal protect-id", args, PROTECT_ID_OPTIONS, "--out")? {
        Some(p) => PathBuf::from(p),
        None => default_output_path(Path::new(input), "protected"),
    };
    let max_bytes = match value_of_flag("personal protect-id", args, PROTECT_ID_OPTIONS, "--max-mb")? {
        Some(v) => Some(parse_max_bytes(v)?),
        None => None,
    };
    let opts = ProtectIdOptions {
        reason,
        include_date: !has_flag(args, PROTECT_ID_OPTIONS, "--no-date"),
        strip_hidden: !has_flag(args, PROTECT_ID_OPTIONS, "--keep-metadata"),
        ..ProtectIdOptions::default()
    };

    let raw = read(input)?;
    let before = raw.len();
    let mut session = Session::new();
    let id = session.open(input, Some(input.to_owned()), raw, None).map_err(|e| e.to_string())?;
    let report = apply_protect_id(&mut session, id, &opts)?;

    let (bytes, note) = match max_bytes {
        Some(target) => {
            let outcome = compress_session_doc(&session, id, target)?;
            let status = if outcome.target_reached {
                format!("compressed ({}, target reached)", outcome.tier_label)
            } else {
                format!("compressed ({}, target {} not reached)", outcome.tier_label, format_mb(target))
            };
            (outcome.bytes, status)
        }
        None => {
            let bytes = session.save_full_bytes(id).map_err(|e| e.to_string())?;
            session.check_save(id, &bytes).map_err(|e| e.to_string())?;
            (bytes, "saved".to_owned())
        }
    };

    write_atomic_pdf(&out, &bytes)?;
    stdout_line(format_args!(
        "protected {} -> {} ({} pages, {} watermarks, flattened={}, sanitized={}, {}, {} -> {})",
        input,
        out.display(),
        report.pages,
        report.watermarks_applied,
        report.flattened,
        report.sanitized,
        note,
        format_mb(before),
        format_mb(bytes.len()),
    ))
}

fn run_compress(args: &[String]) -> Result<(), CliError> {
    if args.first().map(String::as_str).is_some_and(|a| a == "--help" || a == "-h") {
        return stdout_line(format_args!("{PERSONAL_USAGE}"));
    }
    validate_options("personal compress", args, COMPRESS_OPTIONS)?;
    let input = *positional(args, COMPRESS_OPTIONS).first().ok_or("personal compress: missing input PDF")?;
    let max_mb_raw = value_of_flag("personal compress", args, COMPRESS_OPTIONS, "--max-mb")?.ok_or("personal compress: missing --max-mb <float>")?;
    let target_bytes = parse_max_bytes(max_mb_raw)?;
    let out = match value_of_flag("personal compress", args, COMPRESS_OPTIONS, "--out")? {
        Some(p) => PathBuf::from(p),
        None => default_output_path(Path::new(input), "compressed"),
    };

    let raw = read(input)?;
    let before = raw.len();
    let mut session = Session::new();
    let id = session.open(input, Some(input.to_owned()), raw, None).map_err(|e| e.to_string())?;
    let outcome = compress_session_doc(&session, id, target_bytes)?;
    write_atomic_pdf(&out, &outcome.bytes)?;

    let status = if outcome.target_reached { "target reached" } else { "target NOT reached (kept smallest copy)" };
    stdout_line(format_args!(
        "compressed {} -> {} ({} -> {}, tier={}, {})",
        input,
        out.display(),
        format_mb(before),
        format_mb(outcome.bytes.len()),
        outcome.tier_label,
        status,
    ))
}

fn parse_watch_config(args: &[String]) -> Result<WatchConfig, CliError> {
    validate_options("personal watch", args, WATCH_OPTIONS)?;
    let inbox = *positional(args, WATCH_OPTIONS).first().ok_or("personal watch: missing <inbox_dir>")?;
    let out_dir = value_of_flag("personal watch", args, WATCH_OPTIONS, "--out-dir")?.ok_or("personal watch: missing --out-dir <out_dir>")?;
    let recipe = match value_of_flag("personal watch", args, WATCH_OPTIONS, "--recipe")? {
        Some(r) => WatchRecipe::parse(r)?,
        None => WatchRecipe::Clean,
    };
    let reason = value_of_flag("personal watch", args, WATCH_OPTIONS, "--reason")?.map(str::to_owned);
    if recipe == WatchRecipe::ProtectId && reason.as_deref().is_none_or(|r| r.trim().is_empty()) {
        return Err("personal watch: --recipe protect-id requires --reason <text>".into());
    }
    let max_bytes = match value_of_flag("personal watch", args, WATCH_OPTIONS, "--max-mb")? {
        Some(v) => Some(parse_max_bytes(v)?),
        None if recipe == WatchRecipe::Compress => Some((DEFAULT_WATCH_MAX_MB * 1_000_000.0) as usize),
        None => None,
    };
    let interval_secs = match value_of_flag("personal watch", args, WATCH_OPTIONS, "--interval-secs")? {
        Some(raw) => raw
            .parse::<u64>()
            .ok()
            .filter(|s| *s > 0)
            .ok_or_else(|| format!("personal watch: bad --interval-secs: expected positive integer, got {raw:?}"))?,
        None => DEFAULT_WATCH_INTERVAL_SECS,
    };
    let once = has_flag(args, WATCH_OPTIONS, "--once");

    Ok(WatchConfig {
        inbox_dir: PathBuf::from(inbox),
        out_dir: PathBuf::from(out_dir),
        recipe,
        reason,
        max_bytes,
        interval: Duration::from_secs(interval_secs),
        once,
    })
}

fn process_watch_file(path: &Path, cfg: &WatchConfig) -> Result<PathBuf, String> {
    let display = path.to_string_lossy().into_owned();
    let raw = read(&display)?;
    let mut session = Session::new();
    let id = session.open(&display, Some(display.clone()), raw, None).map_err(|e| e.to_string())?;

    let bytes = match cfg.recipe {
        WatchRecipe::Clean => {
            session.apply(id, Edit::Flatten { comments: true, fields: true }).map_err(|e| e.to_string())?;
            session.apply(id, Edit::Sanitize).map_err(|e| e.to_string())?;
            let bytes = session.save_full_bytes(id).map_err(|e| e.to_string())?;
            session.check_save(id, &bytes).map_err(|e| e.to_string())?;
            bytes
        }
        WatchRecipe::Compress => {
            let target = cfg.max_bytes.unwrap_or((DEFAULT_WATCH_MAX_MB * 1_000_000.0) as usize);
            compress_session_doc(&session, id, target)?.bytes
        }
        WatchRecipe::ProtectId => {
            let opts = ProtectIdOptions { reason: cfg.reason.clone().unwrap_or_default(), ..ProtectIdOptions::default() };
            apply_protect_id(&mut session, id, &opts)?;
            if let Some(target) = cfg.max_bytes {
                compress_session_doc(&session, id, target)?.bytes
            } else {
                let bytes = session.save_full_bytes(id).map_err(|e| e.to_string())?;
                session.check_save(id, &bytes).map_err(|e| e.to_string())?;
                bytes
            }
        }
    };

    let stem = path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("document");
    let target = unique_output_path(&cfg.out_dir, stem, cfg.recipe.suffix());
    write_atomic_pdf(&target, &bytes).map_err(|e| e.to_string())?;
    Ok(target)
}

fn collect_pdf_entries(dir: &Path) -> Result<Vec<(PathBuf, FileStamp)>, CliError> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("personal watch: {}: {e}", dir.display()))?;
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_pdf = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
        if !is_pdf {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let stamp = FileStamp { name, len: meta.len(), modified: meta.modified().ok() };
        found.push((path, stamp));
    }
    found.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    Ok(found)
}

fn watch_pass(cfg: &WatchConfig, seen: &mut HashSet<FileStamp>) -> Result<WatchPassReport, CliError> {
    std::fs::create_dir_all(&cfg.out_dir).map_err(|e| format!("personal watch: --out-dir {}: {e}", cfg.out_dir.display()))?;
    let entries = collect_pdf_entries(&cfg.inbox_dir)?;
    let mut report = WatchPassReport::default();

    for (path, stamp) in entries {
        if seen.contains(&stamp) {
            report.skipped += 1;
            continue;
        }
        match process_watch_file(&path, cfg) {
            Ok(out) => {
                let _ = stdout_line(format_args!("watch [{}]: {} -> {}", cfg.recipe.suffix(), path.display(), out.display()));
                report.processed += 1;
            }
            Err(err) => {
                let _ = writeln!(std::io::stderr().lock(), "watch: failed {}: {err}", path.display());
                report.failed += 1;
            }
        }
        seen.insert(stamp);
    }
    Ok(report)
}

fn run_watch(args: &[String]) -> Result<(), CliError> {
    if args.first().map(String::as_str).is_some_and(|a| a == "--help" || a == "-h") {
        return stdout_line(format_args!("{PERSONAL_USAGE}"));
    }
    let cfg = parse_watch_config(args)?;
    if !cfg.inbox_dir.is_dir() {
        return Err(format!("personal watch: {} is not a directory", cfg.inbox_dir.display()).into());
    }
    let mut seen = HashSet::new();
    loop {
        let report = watch_pass(&cfg, &mut seen)?;
        if cfg.once {
            return stdout_line(format_args!("watch complete: {} processed, {} skipped, {} failed", report.processed, report.skipped, report.failed));
        }
        std::thread::sleep(cfg.interval);
    }
}

#[cfg(test)]
mod tests {
    use super::{WatchConfig, WatchRecipe, compression_tiers, default_output_path, parse_max_bytes, unique_output_path, watch_pass};
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("pdfcraft-personal-{tag}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn minimal_test_pdf() -> Vec<u8> {
        let mut doc = pdfcraft_cos::Document::new_empty();
        let pages_ref = doc.add(pdfcraft_cos::Object::Dict(pdfcraft_cos::Dict::new()));
        let mut page = pdfcraft_cos::Dict::new();
        page.set(b"Type".to_vec(), pdfcraft_cos::Object::name("Page"));
        page.set(b"Parent".to_vec(), pdfcraft_cos::Object::Ref(pages_ref));
        page.set(
            b"MediaBox".to_vec(),
            pdfcraft_cos::Object::Array(vec![
                pdfcraft_cos::Object::Int(0),
                pdfcraft_cos::Object::Int(0),
                pdfcraft_cos::Object::Int(595),
                pdfcraft_cos::Object::Int(842),
            ]),
        );
        let page_ref = doc.add(pdfcraft_cos::Object::Dict(page));
        let mut pages = pdfcraft_cos::Dict::new();
        pages.set(b"Type".to_vec(), pdfcraft_cos::Object::name("Pages"));
        pages.set(b"Kids".to_vec(), pdfcraft_cos::Object::Array(vec![pdfcraft_cos::Object::Ref(page_ref)]));
        pages.set(b"Count".to_vec(), pdfcraft_cos::Object::Int(1));
        doc.set(pages_ref, pdfcraft_cos::Object::Dict(pages));
        let mut catalog = pdfcraft_cos::Dict::new();
        catalog.set(b"Type".to_vec(), pdfcraft_cos::Object::name("Catalog"));
        catalog.set(b"Pages".to_vec(), pdfcraft_cos::Object::Ref(pages_ref));
        let root_ref = doc.add(pdfcraft_cos::Object::Dict(catalog));
        doc.trailer_mut().set(b"Root".to_vec(), pdfcraft_cos::Object::Ref(root_ref));
        pdfcraft_cos::write_full(&doc, &pdfcraft_cos::SaveOptions::default()).unwrap()
    }

    #[test]
    fn default_and_unique_output_paths_avoid_overwrites() {
        assert_eq!(default_output_path(Path::new("/tmp/cni.pdf"), "protected"), PathBuf::from("/tmp/cni_protected.pdf"));
        let dir = TempDir::new("unique");
        let first = unique_output_path(&dir.0, "doc", "cleaned");
        assert_eq!(first, dir.0.join("doc_cleaned.pdf"));
        std::fs::write(&first, b"existing").unwrap();
        let second = unique_output_path(&dir.0, "doc", "cleaned");
        assert_eq!(second, dir.0.join("doc_cleaned_1.pdf"));
    }

    #[test]
    fn parse_max_bytes_validates_positive_finite_numbers() {
        assert_eq!(parse_max_bytes("2.0").unwrap(), 2_000_000);
        assert_eq!(parse_max_bytes("0.5").unwrap(), 500_000);
        assert!(parse_max_bytes("0").is_err());
        assert!(parse_max_bytes("-1.5").is_err());
        assert!(parse_max_bytes("NaN").is_err());
    }

    #[test]
    fn compression_tiers_step_from_print_to_aggressive_custom() {
        let tiers = compression_tiers();
        assert_eq!(tiers.len(), 7);
        assert_eq!(tiers[0].0, "print");
        assert_eq!(tiers[1].0, "screen");
        assert!(tiers[2].1.color.target_ppi > tiers[6].1.color.target_ppi);
    }

    #[test]
    fn watch_pass_processes_once_and_never_overwrites_existing_output() {
        let dir = TempDir::new("watch");
        let inbox = dir.0.join("inbox");
        let out_dir = dir.0.join("out");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();

        let pdf_bytes = minimal_test_pdf();
        std::fs::write(inbox.join("id.pdf"), &pdf_bytes).unwrap();
        // Pre-create the default output name to ensure watch picks a unique name instead of overwriting.
        std::fs::write(out_dir.join("id_protected.pdf"), b"sentinel").unwrap();

        let cfg = WatchConfig {
            inbox_dir: inbox,
            out_dir: out_dir.clone(),
            recipe: WatchRecipe::ProtectId,
            reason: Some("Location".into()),
            max_bytes: None,
            interval: Duration::from_secs(1),
            once: true,
        };
        let mut seen = HashSet::new();
        let first = watch_pass(&cfg, &mut seen).unwrap();
        assert_eq!(first.processed, 1);
        assert_eq!(first.failed, 0);
        assert_eq!(std::fs::read(out_dir.join("id_protected.pdf")).unwrap(), b"sentinel");
        assert!(out_dir.join("id_protected_1.pdf").is_file());

        // Second pass skips the already-processed file.
        let second = watch_pass(&cfg, &mut seen).unwrap();
        assert_eq!(second.processed, 0);
        assert_eq!(second.skipped, 1);
    }
}
