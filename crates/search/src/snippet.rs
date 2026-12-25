//! Readable single-line snippet extraction around a matched byte range.

use std::ops::Range;

/// Collapse any run of whitespace into a single ASCII space.
/// Preserves whether there was leading or trailing whitespace.
fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

/// Take at most `max_chars` characters from the end of `text`, preferring a word boundary.
/// Returns `(slice, was_trimmed)`.
fn take_tail(text: &str, max_chars: usize) -> (&str, bool) {
    let total = text.chars().count();
    if total <= max_chars {
        return (text, false);
    }
    if max_chars == 0 {
        return ("", true);
    }
    let skip = total.saturating_sub(max_chars);
    let start_byte = text.char_indices().nth(skip).map_or(text.len(), |(idx, _)| idx);
    let candidate = text.get(start_byte..).unwrap_or("");
    // If we cut in the middle of a word, try to advance to the next space so we start cleanly.
    let cut_in_word = text.get(..start_byte).and_then(|prefix| prefix.chars().next_back()).is_some_and(|c| !c.is_whitespace())
        && candidate.chars().next().is_some_and(|c| !c.is_whitespace());
    if cut_in_word && let Some(space_idx) = candidate.find(char::is_whitespace) {
        let trimmed = candidate.get(space_idx..).unwrap_or(candidate).trim_start();
        if !trimmed.is_empty() {
            return (trimmed, true);
        }
    }
    (candidate.trim_start(), true)
}

/// Take at most `max_chars` characters from the start of `text`, preferring a word boundary.
/// Returns `(slice, was_trimmed)`.
fn take_head(text: &str, max_chars: usize) -> (&str, bool) {
    let total = text.chars().count();
    if total <= max_chars {
        return (text, false);
    }
    if max_chars == 0 {
        return ("", true);
    }
    let end_byte = text.char_indices().nth(max_chars).map_or(text.len(), |(idx, _)| idx);
    let candidate = text.get(..end_byte).unwrap_or("");
    let cut_in_word = candidate.chars().next_back().is_some_and(|c| !c.is_whitespace())
        && text.get(end_byte..).and_then(|suffix| suffix.chars().next()).is_some_and(|c| !c.is_whitespace());
    if cut_in_word && let Some(space_idx) = candidate.rfind(char::is_whitespace) {
        let trimmed = candidate.get(..space_idx).unwrap_or(candidate).trim_end();
        if !trimmed.is_empty() {
            return (trimmed, true);
        }
    }
    (candidate.trim_end(), true)
}

/// Build a clean, single-line snippet centered around `match_range` in `text`,
/// bounded to roughly `max_chars` characters.
pub(crate) fn build_snippet(text: &str, match_range: Range<usize>, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let before_raw = text.get(..match_range.start).unwrap_or("");
    let matched_raw = text.get(match_range.start..match_range.end).unwrap_or("");
    let after_raw = text.get(match_range.end..).unwrap_or("");

    let before = collapse_whitespace(before_raw);
    let matched = collapse_whitespace(matched_raw);
    let after = collapse_whitespace(after_raw);

    let before_trimmed = before.trim_start();
    let after_trimmed = after.trim_end();
    let matched_chars = matched.chars().count();

    if matched_chars >= max_chars {
        let (head, truncated) = take_head(&matched, max_chars);
        return if truncated { format!("{head}…") } else { head.to_owned() };
    }

    let remaining = max_chars.saturating_sub(matched_chars);
    let before_len = before_trimmed.chars().count();
    let after_len = after_trimmed.chars().count();

    let half = remaining / 2;
    let before_budget = if after_len < remaining.saturating_sub(half) { remaining.saturating_sub(after_len) } else { half };
    let after_budget = remaining.saturating_sub(before_len.min(before_budget));

    let (before_slice, clipped_start) = take_tail(before_trimmed, before_budget);
    let (after_slice, clipped_end) = take_head(after_trimmed, after_budget);

    let mut out = String::with_capacity(max_chars.saturating_add(8));
    if clipped_start {
        out.push('…');
    }
    out.push_str(before_slice);
    out.push_str(&matched);
    out.push_str(after_slice);
    if clipped_end {
        out.push('…');
    }
    out.trim().to_owned()
}
