//! What the worker can omit from an answer, without changing the provider's text or replay.

/// Offsets into the original text, never into a display row or an already filtered report.
/// Notes and thoughts have their own channels and consume no bytes here.
#[derive(Clone, Debug, Default)]
pub struct ReportTrace(Vec<(usize, Boundary)>);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Boundary {
    Tool,
    Update,
}

impl ReportTrace {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn push(&mut self, at: usize, kind: Boundary) {
        if self.0.last() != Some(&(at, kind)) {
            self.0.push((at, kind));
        }
    }

    pub(crate) fn extend(&mut self, offset: usize, next: &Self) {
        self.0.extend(next.0.iter().map(|&(at, kind)| (offset + at, kind)));
    }

    /// Only remove ranges. In particular, a tool cannot end a JSON record, code line or
    /// unfinished word. A cut does not end a message either: project the reassembled text.
    pub(crate) fn project(&self, text: &str) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let end = mixdog_js::js_trim_end(text).len();
        // A note can be followed by a BOM-only display fragment. It must not supersede
        // the last real text. Keep spaces and line breaks from the answer itself.
        let through = match self.0.last() {
            Some(&(at, Boundary::Update)) if at > 0 && text[at..].chars().all(|c| c == '\u{feff}') => at,
            _ => text.len(),
        };
        let mut start = 0;
        let mut kept = 0;
        let mut report = String::new();
        for &(at, boundary) in &self.0 {
            if boundary == Boundary::Update {
                continue;
            }
            let span = &text[start..at];
            let whole_line = start == kept || text[..start].ends_with('\n') || span.contains('\n');
            if at < end
                && whole_line
                && let Some(from) = preamble(span)
            {
                report.push_str(&text[kept..start + from]);
                kept = at;
            }
            start = at;
        }
        if kept == 0 && through == text.len() {
            return None;
        }
        report.push_str(&text[kept..through]);
        Some(report)
    }
}

/// Older streams also put search narration in ordinary text. They do not label it,
/// so restrict the fallback to a complete prose sentence immediately before a tool.
/// Keep line endings, identifiers, structured data and incomplete text verbatim.
fn preamble(text: &str) -> Option<usize> {
    let body = text.strip_suffix(['.', '!', '?', '。', '！', '？'])?;
    let line = body.rsplit('\n').next()?;
    if line.contains('"') || line.starts_with(char::is_whitespace) {
        return None;
    }
    let sentence = line
        .char_indices()
        .rev()
        .find_map(|(i, ch)| {
            let prior = &line[..i];
            // A dotted initialism such as U.S. does not end the search note.
            let after_stop = ch.is_whitespace() && (prior.ends_with(['!', '?']) || (prior.ends_with('.') && prior.chars().rev().nth(2) != Some('.')));
            (after_stop || matches!(ch, '。' | '！' | '？')).then_some(&line[i + ch.len_utf8()..])
        })
        .unwrap_or(line)
        .trim_start();
    if sentence.is_empty() || !sentence.chars().all(|c| c.is_alphabetic() || matches!(c, ' ' | '-' | '.')) {
        return None;
    }
    Some(body.len() - sentence.len())
}
