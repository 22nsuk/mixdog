use serde_json::json;

use super::*;

#[test]
fn a_delegated_brief_can_nudge_a_loadable_todo_but_not_a_denied_one() {
    for key in ["tools", "deferredToolCatalog", "deferredLateToolCatalog"] {
        let mut header = json!({"owner":" Agent ", "toolSpec":"full", "tools":[{"name":"load_tool"}]}).as_object().unwrap().clone();
        header.insert(key.into(), json!([{"name":"todo"}]));
        assert!(todo_start(&header, false).is_some(), "{key}");
        header.insert("disallowedTools".into(), json!(["todo"]));
        assert!(todo_start(&header, false).is_none(), "{key}");
    }
}

/// A pending mode notice gives a Lead that cannot delegate no delegation instructions, whether its text was written at the
/// switch, before a gate closed, or is the prompt's own mode taken up again.
#[test]
fn a_mode_notice_instructs_only_a_lead_that_can_delegate() {
    for overlay in [Some("MODE-TEXT"), None] {
        for (denied, delegates) in [(json!([]), true), (json!(["agent"]), false)] {
            let mut header = json!({ "orchestrationMode": "swarm", "orchestrationModeSwitch": { "revision": 2, "from": "none", "to": "swarm" } });
            if let Some(content) = overlay {
                header["orchestrationModeOverlay"] = json!({ "prompt": "none", "mode": "swarm", "content": content });
            }
            header["disallowedTools"] = denied;
            let facts = Facts {
                header: header.as_object().unwrap(),
                prior: &[],
                prompt_text: "",
                genuine: true,
                current_agents: None,
                mode_instructions: Some("MODE-TEXT"),
                goal: None,
                hidden_agent: false,
                now_ms: 0.0,
            };
            let built = build(&facts).unwrap();
            assert_eq!(built.revisions.orchestration, Some(2));
            assert_eq!(built.block.contains("MODE-TEXT"), delegates, "{overlay:?}: {}", built.block);
            assert_eq!(built.block.contains("no agents to delegate to"), !delegates, "{overlay:?}: {}", built.block);
        }
    }
}
