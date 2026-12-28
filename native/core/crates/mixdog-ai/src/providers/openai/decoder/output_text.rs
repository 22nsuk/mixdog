//! One response's text in provider order. Deltas advance the live stream.
//! A snapshot records a complete part, never another append. A message owns
//! its phase even on routes that omit output_item.added.

use std::collections::BTreeMap;

use super::*;

#[derive(Default)]
pub(super) struct OutputText {
    items: Vec<Item>,
    active: Option<usize>,
    streamed: bool,
    changed: bool,
}

#[derive(Default)]
struct Item {
    id: String,
    index: Option<u64>,
    phase: Option<Phase>,
    tool: bool,
    parts: BTreeMap<u64, Part>,
}

#[derive(Default)]
struct Part {
    delta: String,
    snapshot: Option<String>,
}

impl Part {
    fn observe(&mut self, text: &str) -> bool {
        if !text.starts_with(&self.delta) || self.resolved() == text {
            return false;
        }
        self.snapshot = Some(text.to_owned());
        true
    }

    fn resolved(&self) -> &str {
        self.snapshot.as_deref().filter(|s| s.starts_with(&self.delta)).unwrap_or(&self.delta)
    }
}

impl OutputText {
    fn position(&mut self, id: &str, index: Option<u64>, tool: bool) -> usize {
        let found = self.items.iter().rposition(|item| {
            if item.tool != tool {
                return false;
            }
            if !id.is_empty() && !item.id.is_empty() {
                return item.id == id;
            }
            index.is_some() && item.index == index
        });
        let Some(pos) = found else {
            self.items.push(Item { id: id.to_owned(), index, tool, ..Default::default() });
            return self.items.len() - 1;
        };
        let item = &mut self.items[pos];
        if item.id.is_empty() {
            item.id = id.to_owned();
        }
        item.index = index.or(item.index);
        pos
    }

    fn part_position(&mut self, event: &Value) -> usize {
        let id = str_of(event, "item_id");
        let index = event.get("output_index").and_then(Value::as_u64);
        if id.is_empty()
            && index.is_none()
            && let Some(active) = self.active
        {
            return active;
        }
        self.position(id, index, false)
    }

    pub(super) fn delta(&mut self, event: &Value, raw: &str) -> Option<StreamEvent> {
        let pos = self.part_position(event);
        let message = &mut self.items[pos];
        let part = u64_at(event, &["content_index"]);
        self.changed |= message.parts.last_key_value().is_some_and(|(&last, _)| last > part);
        message.parts.entry(part).or_default().delta.push_str(raw);
        self.streamed = true;
        let previous = self.active.replace(pos);
        // The first unannounced delta already starts unphased. Only signal
        // a transition when there is a prior message or an explicit phase.
        if previous == Some(pos) || (previous.is_none() && message.phase.is_none()) {
            return None;
        }
        self.changed |= previous.is_some_and(|prior| prior > pos);
        Some(StreamEvent::ItemStart { kind: ItemKind::Text, phase: message.phase })
    }

    pub(super) fn part_done(&mut self, event: &Value) {
        let pos = self.part_position(event);
        let part = self.items[pos].parts.entry(u64_at(event, &["content_index"])).or_default();
        self.changed |= part.observe(str_of(event, "text"));
    }

    pub(super) fn item(&mut self, value: &Value, index: Option<u64>, snapshot: bool) {
        let kind = str_of(value, "type");
        let tool = is_tool_item(value) || ResponsesDecoder::hosted_call(kind);
        if !tool && kind != "message" {
            return;
        }
        let pos = self.position(str_of(value, "id"), index, tool);
        if !snapshot {
            self.active = (!tool).then_some(pos);
        }
        let item = &mut self.items[pos];
        if let Some(phase) = phase_of(value) {
            self.changed |= item.phase != Some(phase) && !item.parts.is_empty();
            item.phase = Some(phase);
        }
        if snapshot {
            for (i, part) in value.get("content").and_then(Value::as_array).into_iter().flatten().enumerate() {
                if str_of(part, "type") == "output_text" && !str_of(part, "text").is_empty() {
                    self.changed |= item.parts.entry(i as u64).or_default().observe(str_of(part, "text"));
                }
            }
        }
    }

    /// Build a correction only if the live stream omitted text, order or a
    /// boundary. The common all-delta path does not copy or re-scan the answer.
    fn resolve(mut self, response: &Value, compat: bool) -> Option<Vec<Item>> {
        for (index, item) in response.get("output").and_then(Value::as_array).into_iter().flatten().enumerate() {
            let before = self.items.len();
            self.item(item, Some(index as u64), true);
            self.changed |= self.items.len() > before && self.items[before].tool;
        }
        if self.items.iter().all(|item| item.index.is_some()) && !self.items.is_sorted_by_key(|item| item.index) {
            self.items.sort_by_key(|item| item.index);
            self.changed = true;
        }
        if compat
            && !self.streamed
            && let Some(top) = response.get("output_text").and_then(Value::as_str)
        {
            let same = self.items.iter().flat_map(|i| i.parts.values()).flat_map(|p| p.resolved().bytes()).eq(top.bytes());
            if !same {
                let mut item = Item::default();
                item.parts.entry(0).or_default().observe(top);
                return Some(vec![item]);
            }
        }
        self.changed.then_some(self.items)
    }
}

impl ResponsesDecoder {
    /// The sole settlement path for normal completion, limits, EOF and body
    /// faults. Never re-emit a correction as a second live answer.
    pub(super) fn settle_text(&mut self, response: &Value, out: &mut Vec<StreamEvent>) {
        self.flush_text(out);
        let compat = self.collector() == Collector::Compat;
        let Some(items) = std::mem::take(&mut self.texts).resolve(response, compat) else {
            return;
        };
        if !items.iter().any(|item| !item.parts.is_empty()) {
            return;
        }
        let live = self.content.is_empty() && compat;
        if !self.content.is_empty() {
            self.content.clear();
            out.push(StreamEvent::FinalContent(String::new()));
            self.leak.restart_text();
        }
        for item in items {
            if item.tool {
                out.push(StreamEvent::Progress(ProgressKind::Tool));
            } else if !item.parts.is_empty() {
                out.push(StreamEvent::ItemStart { kind: ItemKind::Text, phase: item.phase });
                let body: String = item.parts.values().map(Part::resolved).collect();
                let scanned = self.leak.push(&body, true);
                self.relay_leak(scanned, live, out);
            }
        }
    }
}
