//! The context notice on the tail of a request.

use super::*;

pub(super) const AFTER_TWO: &str =
    "User:[mixdog-runtime] Context after compaction (estimated): 200/1000 tokens (20%). Automatic compaction: trigger 1000 tokens.";
pub(super) const AFTER_THREE: &str =
    "User:[mixdog-runtime] Context after compaction (estimated): 300/1000 tokens (30%). Automatic compaction: trigger 1000 tokens.";

#[tokio::test]
async fn the_estimate_survives_retry_until_a_recovered_tool_turn_answers() {
    let mut h = Harness::new(vec![
        Attempt::Reject(ProviderError::new(ErrorKind::Transient, DeliveryState::NotSent)),
        turn(vec![call("c1", "echo", json!({})), Step::Fail(truncated())]),
        turn(vec![text("done"), done(StopReason::EndTurn)]),
    ]);
    h.compactor = Some(Arc::new(Compactor100::default()));
    let mut cfg = config();
    cfg.compact = Some(compact_settings());
    finish(h.run(cfg, vec![Echo::tool()], eleven_messages())).await;
    let requests = h.provider.requests();
    assert_eq!(requests.len(), 3);
    for sent in &requests[..2] {
        assert_eq!(wire_dump(sent), ["User:[summary]", "User:latest", AFTER_TWO]);
    }
    assert!(!wire_dump(&requests[2]).iter().any(|s| s.contains("Context after compaction")));
}

#[tokio::test]
async fn hidden_or_stopped_runs_omit_the_estimate_even_when_history_changed() {
    for hidden in [false, true] {
        let mut h = Harness::new(vec![turn(vec![text("ok"), done(StopReason::EndTurn)])]);
        h.compactor = Some(Arc::new(Compactor100::default()));
        let mut cfg = config();
        cfg.hidden_agent = hidden;
        cfg.compact = Some(compact_settings());
        let run = h.run(cfg, vec![], eleven_messages());
        finish(if hidden { run } else { run.with_compaction_limit(1) }).await;
        assert_eq!(compact_marker(&h)[0].status, CompactStatus::Compacted);
        assert!(h.provider.requests()[0].messages.iter().all(|m| m.source != Some(MessageSource::TailReminder)));
    }
}

#[tokio::test]
async fn a_stale_rewrite_retires_the_unanswered_estimate_too() {
    use mixdog_core_api::domain::cache_tail::{TailGateHandle, TailRefusal};
    let mut h = Harness::new(vec![Attempt::Reject(ProviderError::tail_refused(TailRefusal::Stale)), turn(vec![text("ok"), done(StopReason::EndTurn)])]);
    h.compactor = Some(Arc::new(Compactor100::default()));
    let mut cfg = config();
    cfg.compact = Some(compact_settings());
    cfg.options.tail_gate = Some(TailGateHandle(Arc::new(OwnsRewrite)));
    cfg.options.tail_generation = Some(1);
    cfg.history = Some(Arc::new(AppendedSince));
    finish(h.run(cfg, vec![], eleven_messages())).await;
    let sent = h.provider.requests();
    assert_eq!(wire_dump(&sent[0]).last().unwrap(), AFTER_TWO);
    assert_eq!(wire_dump(&sent[1]), ["User:compacted: go", "Assistant:step", "User:more"]);
}

#[tokio::test]
async fn context_reading_shares_the_tail_and_leaves_the_cached_prefix_unchanged() {
    for hidden in [false, true] {
        let mut h = Harness::new(vec![turn(vec![text("ok"), done(StopReason::EndTurn)])]);
        let context = mixdog_agent::tail_rules::TailContext {
            provider: "anthropic-oauth".into(),
            language: Some(mixdog_agent::tail_rules::TailLanguage { id: "ko".into(), name: "Korean".into() }),
            role: mixdog_agent::tail_rules::TailRole::Lead,
        };
        h.tail = Some(Arc::new(mixdog_agent::tail_rules::RuleTailReminder { context, rules: crate::feature_rules::KOREAN_ON_OPUS }));
        let mut cfg = config();
        cfg.model = "claude-opus-5-5".into();
        cfg.hidden_agent = hidden;
        cfg.compact = Some(CompactSettings { context_window: Some(100_000), last_context_tokens: Some(71_000), ..Default::default() });
        finish(h.run(cfg, vec![Echo::tool()], vec![AgentMessage::user("hello")])).await;
        let sent = h.provider.requests()[0].clone();
        let last = sent.messages.last().unwrap();
        assert_eq!(last.source, Some(MessageSource::TailReminder));
        let Content::Text(text) = &last.content else { panic!("expected a text reminder") };
        assert!(text.contains("Korean"));
        assert_eq!(text.contains("Context last measured: 71000/100000 tokens (71%). Automatic compaction: off."), !hidden);
        assert_eq!(wire_dump(&mixdog_agent::without_tail_reminder(&sent)), ["User:hello"]);
    }
}

/// The Antigravity CLI gets no notice, neither of a measured context nor of a compaction: its replay is cut to a byte limit.
#[tokio::test]
async fn the_antigravity_cli_gets_no_notice() {
    let short = vec![AgentMessage::user("a"), AgentMessage::assistant("b", Vec::new()), AgentMessage::user("c")];
    for (messages, last_context_tokens) in [(eleven_messages(), None), (short, Some(850))] {
        let mut provider = Scripted::new(vec![turn(vec![text("ok"), done(StopReason::EndTurn)])]);
        Arc::get_mut(&mut provider).unwrap().id = ProviderId::from(mixdog_ai::providers::antigravity_cli::PROVIDER_ID);
        let mut h = Harness::with_adapter(provider.clone());
        h.compactor = Some(Arc::new(Compactor100::default()));
        let mut cfg = config();
        cfg.compact = Some(CompactSettings { last_context_tokens, ..compact_settings() });
        finish(h.run(cfg, vec![], messages)).await;
        assert_eq!(compact_marker(&h).len(), usize::from(last_context_tokens.is_none()), "only the long history is compacted");
        assert!(provider.requests()[0].messages.iter().all(|m| m.source != Some(MessageSource::TailReminder)));
    }
}
