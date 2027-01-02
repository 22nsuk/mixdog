//! Persistent reasoning's deadline through the agent loop and the product's OpenAI adapter: a turn that reached its
//! deadline sends nothing more, only a refusal of late tool results is renewed, once, and a reminder after the results
//! changes neither.

use mixdog_agent::todo::TodoGuards;
use mixdog_agent::todo::TodoView;
use mixdog_ai::catalog::ListingLookup;
use mixdog_ai::providers::openai::adapter::AdapterLinks;
use mixdog_ai::providers::openai::adapter::Attempt as Login;
use mixdog_ai::providers::openai::adapter::Credential;
use mixdog_ai::providers::openai::adapter::CredentialSource;
use mixdog_ai::providers::openai::adapter::OpenAiAdapter;
use mixdog_ai::providers::openai::adapter::SessionContext;
use mixdog_ai::providers::openai::codec::OpenAiCodec;
use mixdog_ai::providers::openai::config::ModelFacts;
use mixdog_ai::providers::openai::config::ModelFactsSource;
use mixdog_ai::providers::openai::config::OpenAiConfig;
use mixdog_ai::providers::openai::config::REPLAY_OWNER;
use mixdog_ai::providers::openai::persistent::DEADLINE_REACHED;
use mixdog_ai::providers::openai::scripted::Dialed;
use mixdog_ai::providers::openai::scripted::ScriptedDial;
use mixdog_ai::providers::openai::scripted::ScriptedHttp as Api;
use mixdog_ai::providers::openai::scripted::Wire as SocketWire;
use mixdog_ai::providers::openai::switch::TransportMode;
use mixdog_core_api::domain::keepalive::TransportKind;
use mixdog_core_api::domain::provider::ProviderReplay;

use super::*;

const DEADLINE_AT: &str = "2026-12-08T14:00:00Z";
const HOUR_MS: u64 = 60 * 60 * 1000;
const LATE: &str = "The reasoning deadline has passed.";

fn deadline_ms() -> u64 {
    mixdog_js::time::date_parse(DEADLINE_AT) as u64
}

struct Persistent;

impl ModelFactsSource for Persistent {
    fn facts(&self, _: &str) -> ModelFacts {
        ModelFacts { reasoning: Some(true), persistent_reasoning: true, ..ModelFacts::default() }
    }
}

struct Key;

#[async_trait]
impl CredentialSource for Key {
    async fn current(&self) -> Result<Login, ProviderError> {
        Ok(Credential { bearer: "fixture-key".into(), account_id: None }.into())
    }
    async fn after_rejection(&self, _: &Login) -> Result<Option<Login>, ProviderError> {
        Ok(None)
    }
}

/// The public API's adapter for a model that takes persistent reasoning, its clock at `now_ms`, over `api` or `dial`.
fn adapter(now_ms: u64, api: Arc<Api>, dial: Option<Arc<ScriptedDial>>) -> Arc<dyn ProviderAdapter> {
    let context = Arc::new(SessionContext::with_sources(move || now_ms, || "request-id".into()));
    let transport = if dial.is_some() { TransportKind::WebSocket } else { TransportKind::Http1 };
    let mode = if dial.is_some() { TransportMode::WsDelta } else { TransportMode::Auto };
    Arc::new(
        OpenAiAdapter::new(
            ProviderId::from("openai"),
            OpenAiCodec::new(OpenAiConfig::api_key(true, Arc::new(Persistent), context.clone()), transport),
            AdapterLinks {
                http: api,
                dial: dial.unwrap_or_else(|| ScriptedDial::with(Vec::new())),
                compress_lane: mixdog_rt::testing::tokens().cpu_bulk,
                credentials: Arc::new(Key),
                context,
                listing: ListingLookup::new(),
            },
        )
        .with_mode(mode),
    )
}

fn persistent() -> RunConfig {
    let mut config = config();
    config.options.effort = Some("persistent".into());
    config
}

fn sse(records: &[String]) -> (u16, String) {
    (200, records.iter().map(|record| format!("data: {record}\n\n")).collect())
}

fn refusal(message: &str, param: Option<&str>) -> String {
    json!({"type": "invalid_request_error", "message": message, "param": param}).to_string()
}

fn refused(message: &str, param: Option<&str>) -> (u16, String) {
    (400, format!(r#"{{"error":{}}}"#, refusal(message, param)))
}

fn created() -> String {
    r#"{"type":"response.created","response":{"id":"r","model":"m"}}"#.into()
}

fn said(text: &str) -> String {
    json!({"type": "response.output_text.delta", "item_id": "msg", "delta": text}).to_string()
}

fn done() -> String {
    r#"{"type":"response.completed","response":{"id":"r","status":"completed","output":[]}}"#.into()
}

fn out_of_time() -> String {
    r#"{"type":"response.incomplete","response":{"id":"r","status":"incomplete","incomplete_details":{"reason":"reasoning_deadline_exceeded"},"output":[]}}"#
        .into()
}

fn item(item: JsonValue) -> String {
    json!({"type": "response.output_item.done", "item": item}).to_string()
}

fn echo_call(n: usize) -> String {
    item(
        json!({"type": "function_call", "id": format!("fc_{n}"), "call_id": format!("c{n}"), "name": "echo", "arguments": format!(r#"{{"n":{n}}}"#), "status": "completed"}),
    )
}

fn reasoning_deadline() -> JsonValue {
    json!({"type": "reasoning_deadline", "id": "rd_1", "deadline": DEADLINE_AT, "reason": "turn_start"})
}

fn answer(text: &str) -> (u16, String) {
    sse(&[created(), said(text), done()])
}

/// The history of a turn whose model called `echo` and got its result; `deadline` adds the cutoff its response reported.
fn after_a_call(deadline: bool) -> Vec<AgentMessage> {
    let call = ToolCall { id: "c1".into(), name: "echo".into(), arguments: json!({}), native_type: None };
    let mut assistant = AgentMessage::assistant("", vec![call]);
    let mut items: Vec<JsonValue> = deadline.then(reasoning_deadline).into_iter().collect();
    items.push(json!({"type": "function_call", "id": "fc_1", "call_id": "c1", "name": "echo", "arguments": "{}"}));
    assistant.message.push_replay(ProviderReplay { owner: ProviderId::from(REPLAY_OWNER), items: JsonValue::Array(items) });
    vec![AgentMessage::user("migrate the schema"), assistant, AgentMessage::tool_text("c1", "42", ToolKind::Normal)]
}

fn kinds(body: &JsonValue) -> Vec<String> {
    body["input"].as_array().unwrap().iter().map(|item| item["role"].as_str().or(item["type"].as_str()).unwrap_or_default().to_owned()).collect()
}

fn renewal() -> JsonValue {
    json!({"type": "configuration_update", "reasoning": {"experimental": {"persistent": {"deadline": "24h"}}}})
}

/// A closed todo list whose Goal is still active: the Goal audit continues the turn.
struct Audited;

#[async_trait]
impl TodoView for Audited {
    async fn all_closed(&self) -> bool {
        true
    }
    async fn open_steps(&self) -> Vec<String> {
        Vec::new()
    }
    async fn goal_active(&self) -> bool {
        true
    }
    async fn awaiting_background_work(&self) -> bool {
        false
    }
    async fn user_waiting(&self) -> bool {
        false
    }
    fn is_mutation(&self, _: &ToolCall) -> bool {
        false
    }
    async fn genuine_prompt(&self) {}
}

/// The run of `h` whose end the Goal audit guards.
async fn audited(h: &Harness, tools: Vec<Arc<dyn Tool>>, messages: Vec<AgentMessage>) -> Run {
    let guards = TodoGuards::new(Arc::new(Audited), false);
    guards.start_turn(true).await;
    let mut env = h.run_env();
    env.guards = Arc::new(guards);
    let (provider, _) = h.real.clone().expect("the product's adapter");
    let names = tools.iter().map(|tool| tool.spec().name.clone()).collect();
    Run::new(env, h.cancel.clone(), provider, ToolSet::with_builtins(tools, names), h.tool_env(), persistent(), messages, RunCarry::default())
}

#[tokio::test]
async fn an_explicit_message_phase_takes_precedence_over_a_hosted_search() {
    let added =
        |id: &str, phase: &str| json!({"type":"response.output_item.added","item":{"type":"message","id":id,"role":"assistant","phase":phase}}).to_string();
    let delta = |id: &str, text: &str| json!({"type":"response.output_text.delta","item_id":id,"delta":text}).to_string();
    let untagged = json!({"type":"response.output_item.added","item":{"type":"message","id":"b","role":"assistant"}}).to_string();
    for last in [added("b", "final_answer"), untagged] {
        let api = Api::with(vec![sse(&[
            created(),
            added("a", "final_answer"),
            delta("a", "First."),
            item(json!({"type":"web_search_call","id":"ws_1","status":"completed"})),
            added("n", "commentary"),
            delta("n", "Still checking"),
            last,
            delta("b", " Second."),
            done(),
        ])]);
        let h = Harness::with_adapter(adapter(deadline_ms(), api.clone(), None));
        let response = finish(h.run(persistent(), vec![], vec![AgentMessage::user("go")])).await.response;
        assert_eq!(api.requests().len(), 1);
        assert_eq!(response.history_text(), "First.Still checking Second.");
        assert_eq!(response.report_content.as_deref(), Some("First. Second."));
    }
}

/// The message phase belongs to its text, even when it arrives late or a tool guard holds back the last byte.
async fn check_message_phases(note: &str, answer: &str, deltas: bool, announce: bool) {
    let message =
        |id: &str, phase: &str, text: &str| json!({"type":"message","id":id,"role":"assistant","phase":phase,"content":[{"type":"output_text","text":text}]});
    let mut messages = [message("n", "commentary", note), message("a", "final_answer", answer)];
    for _ in 0..2 {
        let mut frames = vec![created()];
        let mut history = String::new();
        for msg in &messages {
            let text = msg["content"][0]["text"].as_str().unwrap();
            history.push_str(text);
            if announce {
                let mut start = msg.clone();
                start["content"] = json!([]);
                frames.push(json!({"type":"response.output_item.added","item":start}).to_string());
                if deltas {
                    frames.push(json!({"type":"response.output_text.delta","item_id":msg["id"],"delta":text}).to_string());
                }
                frames.push(item(msg.clone()));
            }
        }
        frames.push(json!({"type":"response.completed","response":{"id":"r","status":"completed","output":messages}}).to_string());
        let socket = Dialed::Socket { frames: frames.clone(), close: (1000, String::new()) };
        for dial in [None, Some(ScriptedDial::with(vec![socket]))] {
            let api = if dial.is_some() { Api::with(vec![]) } else { Api::with(vec![sse(&frames)]) };
            let h = Harness::with_adapter(adapter(deadline_ms(), api, dial));
            let response = finish(h.run(persistent(), vec![Echo::tool()], vec![AgentMessage::user("go")])).await.response;
            assert_eq!(response.history_text(), history);
            assert_eq!(response.report_content.as_deref(), Some(answer), "{history:?}");
        }
        messages.reverse();
    }
}

#[test]
fn compatible_terminal_frames_keep_the_same_message_boundaries() {
    use mixdog_agent::repair::ToolCallIds;
    use mixdog_agent::response::ResponseBuilder;
    use mixdog_ai::providers::openai::decoder::{Framing, ResponsesDecoder};
    use mixdog_core_api::domain::provider::WireDecoder;

    for kind in ["response.completed", "response.done", "top-level", "", " ", "\n"] {
        let mut frame = json!({"type":kind,"response":{"status":"completed","output":[
            {"type":"message","id":"n","phase":"commentary","content":[{"type":"output_text","text":"Looking."}]},
            {"type":"message","id":"a","phase":"final_answer","content":[{"type":"output_text","text":"Answer."}]}
        ]}});
        let mut decoder = ResponsesDecoder::new(Framing::Sse, Arc::new(SessionContext::default()), ProviderId::from("openai")).compat_events();
        let mut builder = ResponseBuilder::new("m", ToolCallIds::new(&[]));
        if kind.trim().is_empty() {
            frame["type"] = json!("response.completed");
            frame["response"]["output_text"] = json!(kind);
        }
        if kind == "top-level" {
            frame["type"] = json!("response.done");
            frame["response"]["output_text"] = json!("Answer.");
            frame["response"]["output"].as_array_mut().unwrap().reverse();
            for msg in frame["response"]["output"].as_array().unwrap() {
                let start = json!({"type":"response.output_item.added","item":msg});
                let mut snapshot = msg.clone();
                if snapshot["phase"] == "final_answer" {
                    snapshot["content"][0]["text"] = json!("Stale.");
                }
                let done = item(snapshot);
                for event in decoder.feed(format!("data: {start}\n\ndata: {done}\n\n").as_bytes()).unwrap() {
                    builder.push(event);
                }
            }
        }
        for event in decoder.feed(format!("data: {frame}\n\n").as_bytes()).unwrap() {
            builder.push(event);
        }
        let response = builder.finish();
        assert_eq!(response.history_text(), if kind == "top-level" { "Answer." } else { "Looking.Answer." });
        assert_eq!(response.report_content.as_deref().unwrap_or(&response.content), "Answer.", "{kind}");
    }
}

#[tokio::test]
async fn completed_parts_keep_their_wire_order_even_when_an_earlier_delta_was_missing() {
    let answer = r#"{"a":1, "b":2}"#;
    let part = |v: &str| json!({"type":"output_text","text":v});
    let msg = |id: &str, content: Vec<JsonValue>| json!({"type":"message","id":id,"content":content});
    let delta =
        |i: usize, j: usize, v: &str| json!({"type":"response.output_text.delta","output_index":i,"content_index":j,"item_id":"a","delta":v}).to_string();
    let note = "Checking the records.";
    for (mut frames, output, history) in [
        (
            vec![delta(2, 0, answer)],
            json!([msg("n",vec![part(note)]),{"type":"web_search_call","id":"w"},msg("a",vec![part(answer)])]),
            format!("{note}{answer}"),
        ),
        (vec![delta(0, 0, r#"{"a":1"#), delta(0, 1, "}")], json!([msg("a", vec![part(r#"{"a":1, "b":2"#), part("}")])]), answer.to_owned()),
    ] {
        frames.insert(0, created());
        frames.push(json!({"type":"response.completed","response":{"status":"completed","output":output}}).to_string());
        let h = Harness::with_adapter(adapter(deadline_ms(), Api::with(vec![sse(&frames)]), None));
        let response = finish(h.run(persistent(), vec![Echo::tool()], vec![AgentMessage::user("go")])).await.response;
        assert_eq!(response.history_text(), history);
        assert_eq!(response.report_content.as_deref().unwrap_or(&response.content), answer);
    }
}

#[test]
fn confirmed_snapshots_survive_a_cut_and_never_share_bytes_across_messages() {
    use mixdog_agent::repair::ToolCallIds;
    use mixdog_agent::response::ResponseBuilder;
    use mixdog_ai::providers::openai::decoder::{Framing, ResponsesDecoder};
    use mixdog_core_api::domain::provider::WireDecoder;
    let answer = r#"{"n":3}"#;
    let final_item = json!({"type":"message","id":"a","phase":"final_answer","content":[{"type":"output_text","text":answer}]});
    for stop in ["completed", "max_output_tokens", "reasoning_deadline_exceeded", "eof"] {
        let mut decoder = ResponsesDecoder::new(Framing::Sse, Arc::new(SessionContext::default()), ProviderId::from("openai"));
        let mut builder = ResponseBuilder::new("m", ToolCallIds::new(&[]));
        let mut frames = vec![created(), json!({"type":"response.output_item.added","item":{"type":"message","id":"a","phase":"final_answer"}}).to_string()];
        let delta = if stop == "completed" { answer } else { r#"{"n":"# };
        frames.push(json!({"type":"response.output_text.delta","item_id":"a","delta":delta}).to_string());
        frames.push(item(final_item.clone()));
        match stop {
            "completed" => frames.push(
                json!({"type":"response.completed","response":{"status":"completed","output":[
                    {"type":"message","id":"n","phase":"commentary","content":[{"type":"output_text","text":format!("{answer} (preliminary)")}]},final_item
                ]}})
                .to_string(),
            ),
            "eof" => {}
            _ => frames.push(json!({"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":stop}}}).to_string()),
        }
        for event in decoder.feed(sse(&frames).1.as_bytes()).unwrap() {
            builder.push(event);
        }
        if stop == "eof" {
            for event in decoder.finish().unwrap() {
                builder.push(event);
            }
            assert!(decoder.feed(&[]).is_err(), "keep the transport error");
        }
        let response = builder.finish();
        let expected = if stop == "reasoning_deadline_exceeded" { format!("{answer}\n\n{DEADLINE_REACHED}") } else { answer.to_owned() };
        assert_eq!(response.report_content.as_deref().unwrap_or(&response.content), expected, "{stop}");
    }
}

#[tokio::test]
async fn the_next_stateless_request_replays_the_confirmed_message() {
    let message = |value: &str| json!({"type":"message","role":"assistant","id":"a","phase":"final_answer","content":[{"type":"output_text","text":value}]});
    let reply = sse(&[
        created(),
        item(message("count=3")),
        json!({"type":"response.completed","response":{"status":"completed","output":[message("count=7")]}}).to_string(),
    ]);
    let api = Api::with(vec![reply, answer("ok")]);
    let h = Harness::with_adapter(adapter(deadline_ms(), api.clone(), None));
    let output = finish(h.run(persistent(), vec![], vec![AgentMessage::user("go")])).await;
    assert_eq!(output.response.history_text(), "count=7");
    let mut history = output.transcript;
    history.extend(mixdog_agent::response::intermediate_message(&output.response));
    history.push(AgentMessage::user("continue"));
    finish(h.run(persistent(), vec![], history)).await;
    let requests = api.requests();
    assert_eq!(requests[1]["input"][1]["content"][0]["text"], "count=7");
}

#[tokio::test]
async fn a_partial_or_repartitioned_bundle_preserves_message_text_and_phase_on_replay() {
    let value = r#"{"count":7}"#;
    let message = |words: &[&str]| {
        let parts = words.iter().map(|text| json!({"type":"output_text","text":text})).collect::<Vec<_>>();
        json!({"type":"message","role":"assistant","id":"a","content":parts})
    };
    for at in 1..value.len() {
        let (left, right) = value.split_at(at);
        let mut original = message(&[left, right]);
        original["phase"] = json!("final_answer");
        for terminal in [message(&[left]), message(&[value]), message(&[left, right])] {
            let reply = sse(&[
                created(),
                json!({"type":"response.output_text.delta","item_id":"a","content_index":0,"delta":left}).to_string(),
                json!({"type":"response.output_text.delta","item_id":"a","content_index":1,"delta":right}).to_string(),
                item(original.clone()),
                json!({"type":"response.completed","response":{"status":"completed","output":[terminal]}}).to_string(),
            ]);
            let api = Api::with(vec![reply, answer("ok")]);
            let h = Harness::with_adapter(adapter(deadline_ms(), api.clone(), None));
            let output = finish(h.run(persistent(), vec![], vec![AgentMessage::user("go")])).await;
            assert_eq!(output.response.history_text(), value);
            let mut history = output.transcript;
            history.extend(mixdog_agent::response::intermediate_message(&output.response));
            history.push(AgentMessage::user("continue"));
            finish(h.run(persistent(), vec![], history)).await;
            let requests = api.requests();
            let replay = &requests[1]["input"][1];
            assert_eq!(replay["phase"], "final_answer");
            let text: String = replay["content"].as_array().unwrap().iter().map(|part| part["text"].as_str().unwrap()).collect();
            assert_eq!(text, value, "{at}: {replay}");
        }
    }
}

#[tokio::test]
async fn a_hosted_call_does_not_change_the_phase_of_a_continued_message() {
    let frames = [
        created(),
        json!({"type":"response.output_item.added","item":{"type":"message","id":"n","phase":"commentary"}}).to_string(),
        json!({"type":"response.output_text.delta","item_id":"n","delta":"Checking"}).to_string(),
        item(json!({"type":"web_search_call","id":"ws","status":"completed"})),
        json!({"type":"response.output_text.delta","item_id":"n","delta":" the records."}).to_string(),
        json!({"type":"response.output_text.delta","item_id":"a","delta":"Result"}).to_string(),
        done(),
    ];
    let h = Harness::with_adapter(adapter(deadline_ms(), Api::with(vec![sse(&frames)]), None));
    let response = finish(h.run(persistent(), vec![], vec![AgentMessage::user("go")])).await.response;
    assert_eq!(response.history_text(), "Checking the records.Result");
    assert_eq!(response.report_content.as_deref(), Some("Result"));
}

/// A delta is a hint. Only a complete message owns the partition and annotations.
/// The next request must see the same value even if the live fragments had gaps.
#[tokio::test]
async fn completed_messages_replace_incomplete_deltas_and_stale_metadata_together() {
    let message = |parts: Vec<JsonValue>| json!({"id":"a","role":"assistant","type":"message","phase":"final_answer","content":parts});
    let part = |s: &str| json!({"type":"output_text","text":s});
    let old = message(vec![part(r#"{"count":"#), part("7}")]);
    let final_text = r#"{"count":8}"#;
    let mut previous = part("Earlier, unconfirmed estimate.");
    previous["annotations"] = json!([{"type":"url_citation","start_index":10,"end_index":19,"url":"https://old.example/"}]);
    let mut corrected = part("Japan: 7.");
    corrected["annotations"] = json!([{"type":"url_citation","start_index":0,"end_index":5,"url":"https://new.example/"}]);
    for (deltas, first, confirmed) in [
        (vec!["8}"], message(vec![part(final_text)]), part(final_text)),
        (vec![r#"{"cou"#, "8}"], message(vec![part(final_text)]), part(final_text)),
        (vec![], old, part(final_text)),
        (vec![], message(vec![previous]), corrected),
    ] {
        let mut frames = vec![created()];
        for delta in deltas {
            frames.push(json!({"type":"response.output_text.delta","item_id":"a","delta":delta}).to_string());
        }
        frames.push(item(first));
        frames.push(json!({"type":"response.completed","response":{"status":"completed","output":[message(vec![confirmed.clone()])]}}).to_string());
        let api = Api::with(vec![sse(&frames), answer("ok")]);
        let h = Harness::with_adapter(adapter(deadline_ms(), api.clone(), None));
        let output = finish(h.run(persistent(), vec![], vec![AgentMessage::user("go")])).await;
        let expected = confirmed["text"].as_str().unwrap();
        assert_eq!(output.response.history_text(), expected);
        assert_eq!(output.response.report_content.as_deref().unwrap_or(&output.response.content), expected);
        let mut history = output.transcript;
        history.extend(mixdog_agent::response::intermediate_message(&output.response));
        history.push(AgentMessage::user("continue"));
        finish(h.run(persistent(), vec![], history)).await;
        assert_eq!(api.requests()[1]["input"][1]["content"], json!([confirmed]));
    }
}

/// The same messages and hosted search, independently omitted announcements,
/// deltas and snapshots. The terminal bundle always contains all three items.
#[tokio::test]
async fn response_delivery_does_not_change_the_worker_answer() {
    let answer = r#"{"count":7}"#;
    for phase in [Some("commentary"), None] {
        let mut note = json!({"type":"message","id":"n","role":"assistant","content":[{"type":"output_text","text":"Checking the records."}]});
        if let Some(phase) = phase {
            note["phase"] = json!(phase);
        }
        let body = json!({"type":"message","id":"a","role":"assistant","content":[{"type":"output_text","text":answer}]});
        let tool = json!({"type":"web_search_call","id":"ws","status":"completed"});
        for search in [false, true] {
            if !search && phase.is_none() {
                continue;
            }
            for mask in 0..64 {
                let mut frames = vec![created()];
                let mut output = Vec::new();
                for (i, mut msg) in [note.clone(), body.clone()].into_iter().enumerate() {
                    if i == 1 && search {
                        if mask & 1 != 0 {
                            frames.push(item(tool.clone()));
                        }
                        output.push(tool.clone());
                    }
                    let index = output.len();
                    if i == 0 || mask & 2 != 0 {
                        let mut start = msg.clone();
                        start["content"] = json!([]);
                        frames.push(json!({"type":"response.output_item.added","item":start,"output_index":index}).to_string());
                    }
                    let text = msg["content"][0]["text"].as_str().unwrap().to_owned();
                    let (part, delta) = match (mask >> (2 + 2 * i)) & 3 {
                        0 => (0, ""),
                        1 => (0, &text[..3]),
                        2 => {
                            msg["content"] = json!([{"type":"output_text","text":&text[..3]},{"type":"output_text","text":&text[3..]}]);
                            (1, &text[3..])
                        }
                        _ => (0, text.as_str()),
                    };
                    if !delta.is_empty() {
                        frames.push(
                            json!({"type":"response.output_text.delta","item_id":msg["id"],"output_index":index,"content_index":part,"delta":delta})
                                .to_string(),
                        );
                    }
                    output.push(msg);
                }
                frames.push(json!({"type":"response.completed","response":{"status":"completed","output":output}}).to_string());
                let h = Harness::with_adapter(adapter(deadline_ms(), Api::with(vec![sse(&frames)]), None));
                let response = finish(h.run(persistent(), vec![Echo::tool()], vec![AgentMessage::user("go")])).await.response;
                assert_eq!(response.history_text(), format!("Checking the records.{answer}"), "{phase:?} {search} {mask}");
                assert_eq!(response.report_content.as_deref().unwrap_or(&response.content), answer, "{phase:?} {search} {mask}");
            }
        }
    }
}

#[tokio::test]
async fn completion_bundle_keeps_message_phases_without_text_deltas() {
    for announce in [false, true] {
        check_message_phases("Looking.", r#"{"count":7}"#, false, announce).await;
    }
}

#[tokio::test]
async fn a_partial_stream_recovers_only_the_missing_message_bytes() {
    let note = json!({"id":"n","type":"message","phase":"commentary","content":[{"type":"output_text","text":"Checking."}]});
    let answer = json!({"id":"a","type":"message","phase":"final_answer","content":[
        {"type":"output_text","text":"{\"count\":"},{"type":"output_text","text":"7}"}]});
    let added = |id: &str, phase: &str| json!({"type":"response.output_item.added","item":{"id":id,"type":"message","phase":phase}}).to_string();
    for source in ["bundle", "item", "part", "partial", "search"] {
        let mut frames = vec![created(), added("n", "commentary"), json!({"type":"response.output_text.delta","item_id":"n","delta":"Checking."}).to_string()];
        if source == "search" {
            frames.push(json!({"type":"response.output_text.delta","item_id":"n","delta":" <"}).to_string());
            frames.push(item(json!({"type":"web_search_call","id":"ws","status":"completed"})));
        }
        frames.push(added("a", "final_answer"));
        if source == "partial" || source == "search" {
            frames.push(json!({"type":"response.output_text.delta","item_id":"a","content_index":0,"delta":"{\"count\":"}).to_string());
            frames
                .push(json!({"type":"response.output_text.delta","item_id":"a","content_index":1,"delta":if source=="partial" {"7"} else {"7}"}}).to_string());
        }
        if source == "part" {
            for (i, part) in answer["content"].as_array().unwrap().iter().enumerate() {
                frames.push(json!({"type":"response.output_text.done","item_id":"a","content_index":i,"text":part["text"]}).to_string());
            }
        }
        if source == "item" {
            frames.push(item(answer.clone()));
        }
        if source == "item" || source == "part" {
            frames.push(done());
        } else {
            frames.push(json!({"type":"response.completed","response":{"status":"completed","output":[note,answer]}}).to_string());
        }
        let h = Harness::with_adapter(adapter(deadline_ms(), Api::with(vec![sse(&frames)]), None));
        let response = finish(h.run(persistent(), vec![Echo::tool()], vec![AgentMessage::user("go")])).await.response;
        let prefix = if source == "search" { "Checking. <" } else { "Checking." };
        assert_eq!(response.history_text(), format!("{prefix}{{\"count\":7}}"), "{source}");
        assert_eq!(response.report_content.as_deref(), Some(r#"{"count":7}"#), "{source}");
    }
}

#[tokio::test]
async fn guarded_text_finishes_in_its_own_message() {
    check_message_phases("Looking <", r#"{"count":7}"#, true, true).await;
    check_message_phases("Looking.", "Outcome <", true, true).await;
}

#[tokio::test]
async fn commentary_does_not_label_a_resumed_request_that_starts_with_a_delta() {
    let partial = sse(&[
        created(),
        json!({"type":"response.output_item.added","item":{"id":"msg","type":"message","role":"assistant","phase":"commentary"}}).to_string(),
        said("Checking."),
        json!({"type":"response.incomplete","response":{"id":"r","status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[]}})
            .to_string(),
    ]);
    let api = Api::with(vec![partial, answer("Answer.")]);
    let h = Harness::with_adapter(adapter(deadline_ms(), api.clone(), None));
    let response = finish(h.run(persistent(), vec![], vec![AgentMessage::user("go")])).await.response;
    assert_eq!(api.requests().len(), 2);
    assert_eq!(response.content, "Checking.Answer.");
    assert_eq!(response.history_text(), "Answer.");
    assert_eq!(response.report_content.as_deref(), Some("Answer."));
}

/// The deadline ends a turn the Goal audit would continue: the statement is its answer and no audit is sent.
#[tokio::test]
async fn a_turn_at_its_deadline_ends_with_an_active_goal_and_sends_nothing_more() {
    let api = Api::with(vec![sse(&[created(), said("Half migrated."), out_of_time()]), answer("more")]);
    let h = Harness::with_adapter(adapter(deadline_ms(), api.clone(), None));
    let output = finish(audited(&h, vec![Echo::tool()], vec![AgentMessage::user("migrate the schema")]).await).await;
    assert_eq!(api.requests().len(), 1, "no audit went out");
    assert_eq!(output.response.content, format!("Half migrated.\n\n{DEADLINE_REACHED}"));
    assert_eq!(output.termination, None);
    assert!(output.transcript.iter().all(|m| !m.text().contains("Goal is still active")), "{:?}", dump(&output.transcript));
}

/// A refusal the deadline response carries does not outrank the deadline: its recovery would be a request.
#[tokio::test]
async fn a_refusal_at_the_deadline_sends_nothing_more() {
    let refusal = item(json!({"type": "message", "id": "msg_1", "role": "assistant", "content": [{"type": "refusal", "refusal": "I can't continue."}]}));
    let api = Api::with(vec![sse(&[created(), refusal, out_of_time()]), answer("retried")]);
    let h = Harness::with_adapter(adapter(deadline_ms(), api.clone(), None));
    let output = finish(h.run(persistent(), vec![], vec![AgentMessage::user("migrate the schema")])).await;
    assert_eq!(api.requests().len(), 1, "no refusal recovery went out");
    assert_eq!(output.response.stop, Some(StopReason::Other("reasoning_deadline_exceeded".into())));
    assert_eq!(output.response.content, DEADLINE_REACHED);
}

/// Calls the deadline response made are the step the deadline let finish: they run and their results stay in the
/// transcript, then the turn ends saying so; nothing is sent with them, and the statement comes after they ran. The host
/// commits the statement as the turn's answer (`run_host/factory/drive.rs`): the next turn sends each call once, its
/// result, the renewal right after the results, and the statement as the assistant's text.
#[tokio::test]
async fn calls_of_the_deadline_response_run_and_the_next_turn_sends_them_once_renewed() {
    let api =
        Api::with(vec![sse(&[created(), item(reasoning_deadline()), said("Checking."), echo_call(1), out_of_time()]), answer("continued"), answer("more")]);
    let h = Harness::with_adapter(adapter(deadline_ms(), api.clone(), None));
    let output = finish(h.run(persistent(), vec![Echo::tool()], vec![AgentMessage::user("migrate the schema")])).await;
    assert_eq!(api.requests().len(), 1, "the results wait for the next turn");
    assert_eq!(output.response.content, DEADLINE_REACHED);
    assert!(output.response.tool_calls.is_empty());
    assert_eq!(dump(&output.transcript), ["user:migrate the schema", "assistant[echo#c1]:Checking.", "tool#c1(Normal):echo:{\"n\":1}"]);

    // The host's terminal commit: `historyContent ?? content` as an intermediate message.
    let mut terminal = output.response.clone();
    if let Some(segment) = &output.response.history_content {
        terminal.content.clone_from(segment);
    }
    let mut history = output.transcript.clone();
    history.extend(mixdog_agent::response::intermediate_message(&terminal));
    history.push(AgentMessage::user("go on"));
    finish(h.run(persistent(), vec![Echo::tool()], history)).await;
    let requests = api.requests();
    let body = &requests[1];
    assert_eq!(kinds(body), ["user", "reasoning_deadline", "function_call", "function_call_output", "configuration_update", "assistant", "user"], "{body}");
    assert_eq!(body["input"][4], renewal());
    assert_eq!(body["input"][5]["content"][0]["text"], DEADLINE_REACHED);
}

/// A report the Goal audit cut short stands when the turn then reaches its deadline with no text of the model's, whether
/// the deadline ends the response with its todo call or the one after: the statement follows the report and does not
/// replace it.
#[tokio::test]
async fn a_report_the_audit_cut_short_stands_before_the_deadline_statement() {
    let todo_call = || item(json!({"type": "function_call", "id": "fc_t", "call_id": "t1", "name": "todo", "arguments": "{}", "status": "completed"}));
    for (name, script) in [
        (
            "after the settle",
            vec![answer("Status: done. Report A."), sse(&[created(), said("Closing todos."), todo_call(), done()]), sse(&[created(), out_of_time()])],
        ),
        ("on the settle", vec![answer("Status: done. Report A."), sse(&[created(), said("Closing todos."), todo_call(), out_of_time()])]),
    ] {
        let sent = script.len();
        let api = Api::with(script);
        let h = Harness::with_adapter(adapter(deadline_ms(), api.clone(), None));
        let output = finish(audited(&h, vec![Echo::named("todo")], vec![AgentMessage::user("go")]).await).await;
        assert_eq!(api.requests().len(), sent, "{name}");
        let report = output.response.report_content.as_deref().unwrap_or(&output.response.content);
        assert_eq!(report, format!("Status: done. Report A.\n\nClosing todos.\n\n{DEADLINE_REACHED}"), "{name}");
        assert_eq!(output.termination, None, "{name}");
    }
}

/// An unrelated refusal of tool results is the error it is, before any renewal and after one (the request's own, or the
/// one a late refusal made): it is never sent again with a renewal, nor called a deadline the turn reached.
#[tokio::test]
async fn an_unrelated_refusal_of_tool_results_surfaces_before_and_after_a_renewal() {
    // Names the deadline, and an item of the request that is no tool result.
    let bad_item = "Item 'fc_1' was provided after its reasoning_deadline item.";
    for (name, known, replies, sent, surfaced) in [
        ("no signal", false, vec![refused("Invalid request.", None), refused("Invalid request.", None)], 1, "Invalid request."),
        ("another item", false, vec![refused(bad_item, Some("input[1]")), refused(bad_item, Some("input[1]"))], 1, bad_item),
        ("renewed from half way", true, vec![refused("Invalid request.", None), answer("more")], 1, "Invalid request."),
        ("renewed after a late refusal", false, vec![refused(LATE, None), refused("Invalid request.", None), answer("more")], 2, "Invalid request."),
    ] {
        let api = Api::with(replies);
        let h = Harness::with_adapter(adapter(deadline_ms() - HOUR_MS, api.clone(), None));
        let failure = h.run(persistent(), vec![Echo::tool()], after_a_call(known)).run().await.expect_err(name);
        let AgentError::Provider(error) = failure.error else { panic!("{name}: a provider failure") };
        assert_eq!((error.status, error.kind), (Some(400), ErrorKind::InvalidRequest), "{name}");
        assert!(error.message.ends_with(surfaced), "{name}: {}", error.message);
        let requests = api.requests();
        assert_eq!(requests.len(), sent, "{name}");
        let renewals = |body: &JsonValue| kinds(body).iter().filter(|kind| *kind == "configuration_update").count();
        assert_eq!(renewals(&requests[0]), usize::from(known), "{name}: the request renews only a known cutoff half spent");
        assert!(requests.iter().all(|body| renewals(body) <= 1), "{name}");
    }
}

/// On the WebSocket, a refusal of the renewed request that names the renewal is that request's answer: not a refused
/// effort update, which would send the request once more without it.
#[tokio::test]
async fn a_refusal_naming_the_renewal_on_the_websocket_surfaces_after_one_renewal() {
    let socket = |frames: Vec<String>| Dialed::Socket { frames, close: (1000, String::new()) };
    let error_frame = |message: &str, param: Option<&str>| format!(r#"{{"type":"error","status":400,"error":{}}}"#, refusal(message, param));
    let named = "Unsupported configuration_update item.";
    let dial = ScriptedDial::with(vec![
        socket(vec![error_frame(LATE, None)]),
        socket(vec![error_frame(named, Some("input[3]"))]),
        socket(vec![created(), said("more"), done()]),
    ]);
    let h = Harness::with_adapter(adapter(deadline_ms() + HOUR_MS, Api::with(Vec::new()), Some(dial.clone())));
    let failure = h.run(persistent(), vec![Echo::tool()], after_a_call(false)).run().await.expect_err("the second refusal surfaces");
    let AgentError::Provider(error) = failure.error else { panic!("a provider failure") };
    assert_eq!(error.status, Some(400));
    assert!(error.message.contains(named), "{}", error.message);
    let wire = dial.wire();
    assert_eq!(wire.iter().filter(|event| matches!(event, SocketWire::Upgrade { .. })).count(), 2, "one renewal, then nothing");
    let frames: Vec<JsonValue> = wire
        .iter()
        .filter_map(|event| match event {
            SocketWire::Frame(text) => Some(serde_json::from_str(text).unwrap()),
            SocketWire::Upgrade { .. } => None,
        })
        .collect();
    assert_eq!(frames.len(), 2);
    assert_eq!(kinds(&frames[1]), ["user", "function_call", "function_call_output", "configuration_update"]);
    assert_eq!(frames[1]["input"][3], renewal());
}

/// A runtime notice after the tool results leaves them a continuation of the turn: the renewal goes right after the
/// results, from half way through the deadline and after a refusal of late results alike.
#[tokio::test]
async fn a_notice_after_the_results_keeps_the_renewal_after_them() {
    let calls = |deadline: bool| {
        let mut records = vec![created()];
        records.extend(deadline.then(|| item(reasoning_deadline())));
        records.push(echo_call(1));
        records.push(done());
        sse(&records)
    };
    for (name, deadline, now, replies, renewed_at) in [
        ("half way", true, deadline_ms() - 11 * HOUR_MS, vec![calls(true), answer("done")], 1),
        ("late refusal", false, deadline_ms() + HOUR_MS, vec![calls(false), refused(LATE, None), answer("done")], 2),
    ] {
        let api = Api::with(replies);
        let h = Harness::with_adapter(adapter(now, api.clone(), None));
        let mut config = persistent();
        config.limits = Some(TurnLimits { max_tool_calls: Some(1), ..TurnLimits::default() });
        finish(h.run(config, vec![Echo::tool()], vec![AgentMessage::user("migrate the schema")])).await;
        let requests = api.requests();
        let body = &requests[renewed_at];
        let input = body["input"].as_array().unwrap();
        let results = input.iter().rposition(|item| item["type"] == "function_call_output").expect("the results");
        assert_eq!(input[results + 1], renewal(), "{name}: {:?}", kinds(body));
        assert!(input[results + 2]["content"].to_string().contains("tool-call or time limit"), "{name}: {:?}", kinds(body));
        assert_eq!(input.len(), results + 3, "{name}");
        assert_eq!(input.iter().filter(|item| **item == renewal()).count(), 1, "{name}");
        if !deadline {
            let mut first = requests[1]["input"].as_array().unwrap().clone();
            first.insert(results + 1, renewal());
            assert_eq!(&first, input, "{name}: the refused request again, renewed and otherwise unchanged");
        }
    }
}
