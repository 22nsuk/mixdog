//! What the worker can omit from an answer, without changing the provider's text or replay.

use mixdog_core_api::domain::provider::Phase;

/// Offsets into the original text, never into a display row or an already filtered report.
/// Notes and thoughts have their own channels and consume no bytes here.
#[derive(Clone, Debug, Default)]
pub struct ReportTrace(Vec<(usize, Boundary)>);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Boundary {
    Tool,
    Update,
    Message(Option<Phase>),
}

/// Display rows and the named answer within the same text used by the worker.
/// Offsets are exclusive byte ends, in increasing order.
#[derive(Clone, Debug, PartialEq)]
pub struct TextLayout {
    pub ends: Vec<usize>,
    pub answer: Option<usize>,
}

impl ReportTrace {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn layout(&self, text: &str, restated: bool) -> Option<TextLayout> {
        // Signed progress has its own displayed bytes. Its live rows already
        // account for them. Unchanged untyped streams keep their native rows.
        if text.is_empty()
            || self.0.iter().any(|(_, b)| *b == Boundary::Update)
            || !(restated || self.0.iter().any(|(_, b)| matches!(b, Boundary::Message(Some(_)))))
        {
            return None;
        }
        let mut layout = TextLayout { ends: Vec::new(), answer: None };
        let mut start = 0;
        let mut phase = None;
        for (end, boundary) in self.0.iter().copied().chain([(text.len(), Boundary::Tool)]) {
            if end > start {
                if phase != Some(Phase::Commentary) && !mixdog_js::js_trim(&text[start..end]).is_empty() {
                    layout.answer = Some(layout.ends.len());
                }
                layout.ends.push(end);
            }
            start = end;
            phase = match boundary {
                Boundary::Message(p) => p,
                _ => None,
            };
        }
        Some(layout)
    }

    pub(super) fn push(&mut self, at: usize, kind: Boundary) {
        if self.0.last() != Some(&(at, kind)) {
            self.0.push((at, kind));
        }
    }

    pub(crate) fn extend(&mut self, offset: usize, next: &Self) {
        // A phase describes one provider message. A resumed request can start
        // directly with text, without announcing an item or a phase.
        self.push(offset, Boundary::Message(None));
        self.0.extend(next.0.iter().map(|&(at, kind)| (offset + at, kind)));
    }

    /// Only remove ranges. In particular, a tool cannot end a JSON record, code line or
    /// unfinished word. A cut does not end a message either: project the reassembled text.
    pub(crate) fn project(&self, text: &str, deadline: bool) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        // A deadline statement is a runtime suffix, never evidence that a search
        // produced an answer. Keep it even when the last message was commentary.
        let model = if deadline { text.strip_suffix(mixdog_ai::providers::openai::persistent::DEADLINE_REACHED).unwrap_or(text) } else { text };
        let end = mixdog_js::js_trim_end(model).len();
        // A note can be followed by a BOM-only display fragment. It must not supersede
        // the last real text. Keep spaces and line breaks from the answer itself.
        let through = match self.0.last() {
            Some(&(at, Boundary::Update)) if at > 0 && text[at..].chars().all(|c| c == '\u{feff}') => at,
            _ => text.len(),
        };
        let mut phase = None;
        let mut start = 0;
        let mut update = None;
        let mut searched = false;
        let mut kept = 0;
        let mut report = String::new();
        for &(at, boundary) in &self.0 {
            // A separate update protects earlier prose from a later search.
            // Keep the span intact until we know what the search returned.
            if boundary == Boundary::Update {
                update = Some(at);
                continue;
            }
            if phase.is_none() && boundary == Boundary::Message(None) {
                continue;
            }
            let omit = match phase {
                Some(Phase::Commentary) => Some(start),
                Some(Phase::FinalAnswer) => None,
                None if boundary == Boundary::Tool && at < end => {
                    let prior = &text[start..at];
                    let structured = prior.trim_end().ends_with(['.', '!', '?', '。', '！', '？']) && structured_answer(&text[at..end]);
                    // After a search the preceding sentence can itself be a
                    // result. Keep it across an explicit update unless there is
                    // positive evidence of narration before a complete record.
                    let from = if structured && (!searched || search_narration(prior)) { start } else { update.unwrap_or(start) };
                    let span = &text[from..at];
                    let whole_line = from == kept || text[..from].ends_with('\n') || span.contains('\n');
                    if whole_line { preamble(span, structured).map(|i| from + i) } else { None }
                }
                None => None,
            };
            if let Some(from) = omit
                && from < at
            {
                report.push_str(&text[kept..from]);
                kept = at;
            }
            searched |= boundary == Boundary::Tool;
            phase = match boundary {
                Boundary::Tool | Boundary::Update => None,
                Boundary::Message(next) => next,
            };
            start = at;
            update = None;
        }
        if phase == Some(Phase::Commentary) {
            report.push_str(&text[kept..start]);
            if model.len() < text.len() {
                report.push_str(&text[end.max(start)..]);
            }
        } else if kept != 0 || through != text.len() {
            report.push_str(&text[kept..through]);
        } else {
            return None;
        }
        Some(report)
    }
}

/// A conservative tie-breaker for unlabelled prose between two searches.
/// Unknown phrasing keeps the earlier result, regardless of language.
fn search_narration(text: &str) -> bool {
    let line = text.trim_end().rsplit('\n').next().unwrap_or_default();
    ["Checking ", "Searching ", "Looking up ", "I'll check ", "I’ll check "].iter().any(|prefix| line.starts_with(prefix))
}

/// Only a complete sequence of JSON objects or arrays gives stronger evidence
/// than a progress boundary. Never rebuild records from parsed values.
fn structured_answer(tail: &str) -> bool {
    let tail = tail.trim_start();
    tail.starts_with(['{', '['])
        && tail.ends_with(['}', ']'])
        && serde_json::Deserializer::from_str(tail)
            .into_iter::<serde_json::Value>()
            .all(|v| matches!(v, Ok(serde_json::Value::Object(_) | serde_json::Value::Array(_))))
}

/// Older streams also put search narration in ordinary text. They do not label it,
/// so restrict the fallback to a complete prose sentence immediately before a tool.
/// Trailing whitespace belongs to the note. Preserve earlier lines and reject
/// identifiers, structured data and incomplete text.
fn preamble(text: &str, structured: bool) -> Option<usize> {
    let body = text.trim_end().strip_suffix(['.', '!', '?', '。', '！', '？'])?;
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
    // Counts can occur as words in prose. Digits embedded in an identifier
    // (QP-4729) or a number at the start of a result (7 passed) are different.
    let word = |s: &str| s.chars().all(char::is_numeric) || s.chars().all(|c| c.is_alphabetic() || matches!(c, '-' | '.' | '\'' | '’'));
    let prose = if structured { sentence.split([' ', ',', ';', ':']).all(word) } else { sentence.split(' ').all(word) };
    if !sentence.starts_with(char::is_alphabetic) || !prose {
        return None;
    }
    Some(body.len() - sentence.len())
}
