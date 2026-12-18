//! Bounded model feedback from an edit's resolved splice or a patch's committed snapshots.
use std::sync::LazyLock;

use regex::Regex;

use super::patch_guard::Snapshot;
use super::patch_guard::decode_patch_target;

const LIMIT: usize = 1536;
static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)secret|pass(?:word|wd|phrase)|token|api[._ -]?key|authorization|bearer|private[ _-]?key|credential|cookie|://[^/\s]+@|sk-[a-z0-9_-]{12}|gh[pousr]_|github_pat_|AKIA[A-Z0-9]{16}").unwrap()
});

fn render(path: &str, row: usize, old: &str, new: &str, label: &str) -> Option<String> {
    if old.len() + new.len() > LIMIT || old.lines().eq(new.lines()) || mixdog_workspace::sensitive::matches_sensitive_path(path, &[]) {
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

pub(super) fn replacement(path: &str, before: &str, after: &str, splices: &[(usize, usize, usize)]) -> Option<String> {
    let &(start, end, len) = splices.first()?;
    let old = before.get(start..end)?;
    let new = after.get(start..start.checked_add(len)?)?;
    // Look for credential labels on the affected line without returning neighboring fields.
    let prefix = before[..start].rsplit('\n').next()?;
    let suffix = before[end..].split('\n').next()?;
    if prefix.len() + suffix.len() > LIMIT || CREDENTIAL.is_match(prefix) || CREDENTIAL.is_match(suffix) {
        return None;
    }
    let row = before[..start].bytes().filter(|&b| b == b'\n').count() + 1;
    let label = if splices.len() > 1 {
        " (first replacement)"
    } else if !prefix.is_empty() || !suffix.is_empty() {
        " (fragment)"
    } else {
        ""
    };
    render(path, row, old, new, label)
}

pub(super) fn patch(before: &[Snapshot], after: &[Snapshot]) -> Option<String> {
    let ([old], [new]) = (before, after) else { return None };
    if old.path != new.path {
        return None;
    }
    let decode = |s: &Snapshot| {
        let bytes = s.bytes()?;
        if bytes.len() > 64 * 1024 {
            return None;
        }
        decode_patch_target(bytes).ok().map(|(text, _)| text)
    };
    let (before, after) = (decode(old)?, decode(new)?);
    let mut row = 1;
    let mut start = 0;
    for (a, b) in before.split_inclusive('\n').zip(after.split_inclusive('\n')) {
        if a != b {
            break;
        }
        start += a.len();
        row += 1;
    }
    let mut tail = 0;
    for (a, b) in before[start..].split_inclusive('\n').rev().zip(after[start..].split_inclusive('\n').rev()) {
        if a != b {
            break;
        }
        tail += a.len();
    }
    let removed = &before[start..before.len() - tail];
    let added = &after[start..after.len() - tail];
    // Separate hunks would include unrelated context. Keep the existing summary instead.
    if removed.len() + added.len() > LIMIT || removed.lines().any(|line| added.lines().any(|other| line == other)) {
        return None;
    }
    render(&old.path.as_path().to_string_lossy(), row, removed, added, "")
}
