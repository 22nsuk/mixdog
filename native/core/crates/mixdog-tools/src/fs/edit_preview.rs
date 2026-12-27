//! Only show resolved content when a single replacement differed from the requested text.
use std::sync::LazyLock;

use regex::Regex;

const LIMIT: usize = 1536;
static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)secret|pass(?:word|wd|phrase)|token|api[._ -]?key|authorization|bearer|private[ _-]?key|credential|cookie|://[^/\s]+@|sk-[a-z0-9_-]{12}|gh[pousr]_|github_pat_|AKIA[A-Z0-9]{16}").unwrap()
});

fn render(row: usize, old: &str, new: &str, label: &str) -> Option<String> {
    if old.len() + new.len() > LIMIT || old.lines().eq(new.lines()) {
        return None;
    }
    let mut block = format!("\n@@ {row}{label}");
    for (sign, text) in [('-', old), ('+', new)] {
        if CREDENTIAL.is_match(text) || text.chars().any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t')) {
            return None;
        }
        for line in text.lines() {
            block.push('\n');
            block.push(sign);
            block.push_str(line);
        }
    }
    (block.len() <= LIMIT).then_some(block)
}

pub(super) fn replacement(path: &str, before: &str, replaced: &super::edit_plan::Replaced, requested_old: &str, requested_new: &str) -> Option<String> {
    let splices = &replaced.splices;
    // Composing sequential edits can merge their ranges. Only report positions with one range per match.
    if splices.len() != replaced.count {
        return None;
    }
    let &(start, end, len) = splices.first()?;
    if replaced.count > 1 {
        if mixdog_workspace::sensitive::matches_sensitive_path(path, &[]) {
            return None;
        }
        // Positions are in the original file, even when earlier replacements shifted later rows.
        let mut lines = Vec::new();
        let (mut cursor, mut row) = (0, 1);
        for &(at, _, _) in splices.iter().take(8) {
            row += before.get(cursor..at)?.matches('\n').count();
            lines.push(row);
            cursor = at;
        }
        return Some(super::edit_plan::format_line_hint(&lines, splices.len()));
    }
    let old = before.get(start..end)?;
    let new = replaced.text.get(start..start.checked_add(len)?)?;
    // A rendered diff cannot convey line-ending normalization or an absorbed final line break.
    if old.lines().eq(requested_old.lines()) && new.lines().eq(requested_new.lines()) {
        return None;
    }
    if mixdog_workspace::sensitive::matches_sensitive_path(path, &[]) {
        return None;
    }
    // Check credential labels without returning neighboring fields.
    let prefix = before[..start].rsplit('\n').next()?;
    let suffix = before[end..].split('\n').next()?;
    if prefix.len() + suffix.len() > LIMIT || CREDENTIAL.is_match(prefix) || CREDENTIAL.is_match(suffix) {
        return None;
    }
    let row = before[..start].matches('\n').count() + 1;
    let label = if !prefix.is_empty() || !suffix.is_empty() { " (fragment)" } else { "" };
    render(row, old, new, label)
}
