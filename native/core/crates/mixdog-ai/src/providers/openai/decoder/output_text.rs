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
    /// A completed message owns its parts, including citation ranges. It is
    /// never spliced into the previous message's part map: two producers can
    /// use different partitions of the same output. A strict prefix of the
    /// known body is an incomplete copy, not a correction.
    snapshot: Option<Vec<Value>>,
}

#[derive(Default)]
struct Part {
    delta: String,
    snapshot: Option<Value>,
}

impl Part {
    fn observe(&mut self, text: &str, part: Option<&Value>) -> bool {
        let current = self.resolved();
        if current.len() > text.len() && current.starts_with(text) {
            return false;
        }
        let changed = current != text;
        if changed || part.is_some() {
            self.snapshot = Some(part.cloned().unwrap_or_else(|| json!({"type":"output_text","text":text})));
        }
        changed
    }

    fn resolved(&self) -> &str {
        self.snapshot.as_ref().map_or(&self.delta, |p| str_of(p, "text"))
    }
}

fn output_parts(parts: &[Value]) -> impl Iterator<Item = &str> {
    parts.iter().filter(|p| str_of(p, "type") == "output_text").map(|p| str_of(p, "text"))
}

impl Item {
    fn body(&self) -> String {
        match &self.snapshot {
            Some(parts) => output_parts(parts).collect(),
            None => self.parts.values().map(Part::resolved).collect(),
        }
    }

    fn has_text(&self) -> bool {
        self.snapshot.is_some() || !self.parts.is_empty()
    }

    fn observe(&mut self, parts: &[Value]) -> bool {
        let next: String = output_parts(parts).collect();
        if next.is_empty() {
            return false;
        }
        let current = self.body();
        if current.len() > next.len() && current.starts_with(&next) {
            return false;
        }
        let changed = current != next;
        if changed || self.snapshot.is_none() || parts.iter().any(|p| p.get("annotations").is_some()) {
            self.snapshot = Some(parts.to_vec());
        }
        changed
    }

    fn align_replay(&self, replay: &mut [Value]) {
        if self.tool || self.id.is_empty() {
            return;
        }
        let Some(message) = replay.iter_mut().find(|m| str_of(m, "type") == "message" && str_of(m, "id") == self.id) else {
            return;
        };
        if let Some(phase) = self.phase {
            message["phase"] = json!(match phase {
                Phase::FinalAnswer => "final_answer",
                Phase::Commentary => "commentary",
            });
        }
        if let Some(parts) = &self.snapshot {
            if message.get("content").and_then(Value::as_array) != Some(parts) {
                message["content"] = Value::Array(parts.clone());
            }
        } else if !self.parts.is_empty() {
            let content = message["content"].as_array().into_iter().flatten().filter(|p| str_of(p, "type") != "output_text").cloned();
            let text = self.parts.values().map(|p| p.snapshot.clone().unwrap_or_else(|| json!({"type":"output_text","text":p.resolved()})));
            message["content"] = Value::Array(content.chain(text).collect());
        }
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

    pub(super) fn part_done(&mut self, event: &Value, text: &str) {
        if text.is_empty() {
            return;
        }
        let pos = self.part_position(event);
        let part = self.items[pos].parts.entry(u64_at(event, &["content_index"])).or_default();
        self.changed |= part.observe(text, event.get("part"));
    }

    pub(super) fn item(&mut self, value: &Value, index: Option<u64>, snapshot: bool) {
        let kind = str_of(value, "type");
        let tool = is_tool_item(value) || ResponsesDecoder::hosted_call(kind);
        if !tool && kind != "message" {
            return;
        }
        let pos = self.position(str_of(value, "id"), index, tool);
        if tool || !snapshot {
            self.active = (!tool).then_some(pos);
        }
        let item = &mut self.items[pos];
        if let Some(phase) = phase_of(value) {
            self.changed |= item.phase != Some(phase) && item.has_text();
            item.phase = Some(phase);
        }
        if snapshot && let Some(parts) = value.get("content").and_then(Value::as_array) {
            self.changed |= item.observe(parts);
        }
    }

    /// Build a correction only if the live stream omitted text, order or a
    /// boundary. Unchanged live content is never emitted a second time.
    fn resolve(mut self, response: &Value, compat: bool, replay: &mut [Value]) -> Option<Vec<Item>> {
        for (index, item) in response.get("output").and_then(Value::as_array).into_iter().flatten().enumerate() {
            let before = self.items.len();
            self.item(item, Some(index as u64), true);
            self.changed |= self.items.len() > before && self.items[before].tool;
        }
        if self.items.iter().all(|item| item.index.is_some()) && !self.items.is_sorted_by_key(|item| item.index) {
            self.items.sort_by_key(|item| item.index);
            self.changed = true;
        }
        for item in &self.items {
            item.align_replay(replay);
        }
        if compat
            && !self.streamed
            && let Some(top) = response.get("output_text").and_then(Value::as_str)
        {
            let body: String = self.items.iter().map(Item::body).collect();
            if top != body && (body.is_empty() || !mixdog_js::js_trim(top).is_empty()) {
                // A standalone aggregate has no part-local annotations. When
                // it corrects one final message, use that value for replay too.
                let mut candidates = self.items.into_iter().filter(|i| !i.tool && i.phase != Some(Phase::Commentary));
                let mut item = Item::default();
                if let Some(target) = candidates.next()
                    && candidates.next().is_none()
                {
                    if target.body() == top {
                        return Some(vec![target]);
                    }
                    item.id = target.id;
                    item.phase = target.phase;
                }
                item.snapshot = Some(vec![json!({"type":"output_text","text":top})]);
                item.align_replay(replay);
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
        let Some(items) = std::mem::take(&mut self.texts).resolve(response, compat, &mut self.outcome.output_items) else {
            return;
        };
        if !items.iter().any(Item::has_text) {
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
            } else if item.has_text() {
                out.push(StreamEvent::ItemStart { kind: ItemKind::Text, phase: item.phase });
                let body = item.body();
                let scanned = self.leak.push(&body, true);
                self.relay_leak(scanned, live, out);
            }
        }
    }
}
