//! The rules a conversation carries follow its tools and its route, and are composed again only when their text changes.

use super::super::super::rule_tools::for_held_tools;
use super::*;
use crate::run_host::rules::build_base_rules;
use crate::run_host::tool_surface::unused_model_edit_tool_name;

/// Base rules composed from a rule tree of its own, through the lightweight sections a shipped composer offers too.
struct RoutedRules(tempfile::TempDir);

impl RoutedRules {
    fn new() -> Arc<Self> {
        let rules = Self(tempfile::tempdir().unwrap());
        for (file, text) in [
            ("shared/10-common.md", "COMMON"),
            ("shared/20-search.md", "---\ntools: web_search\n---\nSEARCH"),
            ("shared/30-explore.md", "---\ntools: explore\n---\nEXPLORE"),
            ("shared/40-edit.md", "---\ntools: edit\n---\nEDIT"),
            ("shared/50-patch.md", "---\ntools: apply_patch\n---\nPATCH"),
            ("shared/60-agents.md", "---\ntools: agent\n---\nAGENTS"),
            ("routes/openai.md", "---\nproviders: openai\n---\n<!-- tools: browser, browser_devtools -->\nBROWSER"),
        ] {
            rules.write(file, text);
        }
        Arc::new(rules)
    }

    #[allow(clippy::disallowed_methods, reason = "the test writes its rules on the test thread")]
    fn write(&self, file: &str, text: &str) {
        let path = self.0.path().join("rules").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

#[async_trait]
impl PromptRebuild for RoutedRules {
    async fn rebuild(&self, mut request: RebuildRequest) -> Result<SessionPrompt, String> {
        let mut prompt = Composed("core").rebuild(request.clone()).await?;
        request.denied.push(unused_model_edit_tool_name(&request.model).into());
        prompt.blocks.base = Some(build_base_rules(
            &mixdog_core_prompt::prompt::source_files::LiveFiles,
            self.0.path(),
            None,
            &request.provider,
            &request.model,
            &request.denied,
            request.allow.as_deref(),
            false,
            false,
        ));
        Ok(prompt)
    }

    async fn sections(&self, _: &RebuildRequest) -> Result<Option<OwnedSections>, String> {
        Ok(Some(OwnedSections::default()))
    }
}

/// The rules of the fixture tree `header`'s prompt carries.
fn rules(header: &Header) -> Vec<&'static str> {
    let text = prompt_text(header);
    ["COMMON", "SEARCH", "EXPLORE", "EDIT", "PATCH", "AGENTS", "BROWSER"].into_iter().filter(|rule| text.lines().any(|line| line == *rule)).collect()
}

fn thread() -> ThreadId {
    ThreadId::from("t")
}

fn stored(store: &Store) -> Header {
    store.0.lock().unwrap().clone()
}

/// A warm conversation composed from `composer`'s rules for `tools`, whose settings `gates` are all open.
async fn warm(composer: &Arc<impl PromptRebuild>, tools: &[&str], marks: Value) -> (Arc<Store>, Arc<ScriptedGates>, Arc<LeadSurfaceHost>) {
    let schema = json!({ "type": "object", "properties": {} });
    let doc = |name: &&str| json!({ "name": name, "description": format!("{name}."), "inputSchema": schema });
    let mut header = compacted(marks);
    header.insert("tools".into(), tools.iter().map(doc).collect());
    header.insert("compactionFoldPending".into(), json!(true));
    let store = Arc::new(Store(Mutex::new(header)));
    let gates = ScriptedGates::new(GateSnapshot::default());
    let host = host_with_harness(store.clone(), composer.clone(), gates.clone(), tools.iter().map(|name| stub_tool(name)).collect());
    host.reconcile(&thread(), true).await.unwrap();
    // The turn it started was sent.
    store.0.lock().unwrap().retain(|key, _| !matches!(key.as_str(), "pendingCacheBreakIntent" | "thinkingRebindPending"));
    (store, gates, host)
}

fn closed(tools: &[&str]) -> GateSnapshot {
    GateSnapshot { feature_only: tools.iter().map(|name| (*name).to_owned()).collect(), ..GateSnapshot::default() }
}

fn route_to(store: &Store, provider: &str, model: &str) {
    let mut header = store.0.lock().unwrap();
    header.insert("provider".into(), json!(provider));
    header.insert("model".into(), json!(model));
}

/// A feature tool switched off takes its rules with it at the next turn start and brings them back when it is switched on
/// again, each once.
#[tokio::test]
async fn a_feature_tool_switched_off_or_on_moves_its_rules_once_at_the_next_turn() {
    let composer = RoutedRules::new();
    let (store, gates, host) = warm(&composer, &["read", "web_search", "explore"], json!({ "toolMode": "lead" })).await;
    let before = stored(&store);
    assert_eq!(rules(&before), ["COMMON", "SEARCH", "EXPLORE"]);
    for (off, left) in [(&["web_search"][..], &["COMMON", "EXPLORE"][..]), (&["web_search", "explore"], &["COMMON"]), (&[], &["COMMON", "SEARCH", "EXPLORE"])] {
        gates.set(closed(off));
        let moved = host.reconcile(&thread(), true).await.unwrap();
        assert_eq!(rules(&moved), left, "{off:?} switched off");
        assert_eq!(prefix(&host.reconcile(&thread(), true).await.unwrap()), prefix(&moved), "{off:?}: composed once");
    }
    assert_eq!(stored(&store)["promptBase"], before["promptBase"], "the rules are the ones they were");
}

/// A tool no rule is for moves nothing the provider has cached, whether or not a rule file was edited since the prompt was
/// composed.
#[tokio::test]
async fn a_tool_no_rule_is_for_keeps_the_prefix() {
    let composer = RoutedRules::new();
    let (store, gates, host) = warm(&composer, &["read", "tidy", "web_search"], json!({ "toolMode": "lead" })).await;
    let before = stored(&store);
    composer.write("shared/10-common.md", "EDITED SINCE");
    for off in [&["tidy"][..], &[], &["tidy"]] {
        gates.set(closed(off));
        let after = host.reconcile(&thread(), true).await.unwrap();
        assert_eq!(strings(after.get("disallowedTools")), off, "the gate moved");
        assert_eq!(prefix(&after), prefix(&before), "{off:?} switched off");
    }
}

/// A thread stored before the variant named the denied tools keeps its prefix, and its tools' rules follow the gates from
/// then on.
#[tokio::test]
async fn a_thread_stored_with_the_older_variant_is_rebuilt_only_when_its_rules_move() {
    let composer = RoutedRules::new();
    let (store, gates, _) = warm(&composer, &["read", "tidy", "web_search", "edit"], json!({ "toolMode": "lead" })).await;
    let older = json!({ "provider": "anthropic-oauth", "model": "claude-opus-5-5", "edit": "edit", "browser": false, "explore": false });
    store.0.lock().unwrap()["promptIdentity"]["ruleVariant"] = older;
    let before = stored(&store);
    let resumed = host_with_harness(store.clone(), composer, gates.clone(), vec![stub_tool("read"), stub_tool("web_search")]);
    assert_eq!(prefix(&resumed.reconcile(&thread(), true).await.unwrap()), prefix(&before), "resumed with nothing changed");
    gates.set(closed(&["tidy"]));
    assert_eq!(prefix(&resumed.reconcile(&thread(), true).await.unwrap()), prefix(&before), "a tool no rule is for");
    gates.set(closed(&["tidy", "web_search"]));
    assert_eq!(rules(&resumed.reconcile(&thread(), true).await.unwrap()), ["COMMON", "EDIT"]);
}

/// The older variant tells which of `edit`, `browser` and `explore` its prompt has rules for, and the header which tools a
/// workflow switch opened: where the switch rewrote the denials before the first turn since, the prompt is composed again
/// once if its rules are wrong and stays if they are right.
#[tokio::test]
async fn an_older_variant_is_judged_by_what_it_tells_after_a_workflow_switch_rewrote_the_denials() {
    for (composed_without, denied, opened, expected) in [
        (&["explore"][..], &[][..], &[][..], Some(&["COMMON", "SEARCH", "EXPLORE", "EDIT"][..])),
        (&["edit"], &[], &[], Some(&["COMMON", "SEARCH", "EXPLORE", "EDIT"])),
        (&["web_search"], &[], &["web_search"], Some(&["COMMON", "SEARCH", "EXPLORE", "EDIT"])),
        (&[], &["explore"], &[], Some(&["COMMON", "SEARCH", "EDIT"])),
        (&["explore"], &["explore"], &[], None),
        (&["web_search"], &["web_search"], &["web_search"], None),
        (&[], &[], &[], None),
    ] {
        let case = format!("{composed_without:?} -> {denied:?}");
        let composer = RoutedRules::new();
        let tools = ["read", "web_search", "explore", "edit"];
        let (store, gates, host) = warm(&composer, &tools, json!({ "toolMode": "lead" })).await;
        let held = stored(&store)["tools"].clone();
        gates.set(closed(composed_without));
        host.reconcile(&thread(), true).await.unwrap();
        gates.set(closed(denied));
        {
            let mut header = store.0.lock().unwrap();
            header.retain(|key, _| !matches!(key.as_str(), "pendingCacheBreakIntent" | "thinkingRebindPending"));
            let shown = |tool: &str| !composed_without.contains(&tool);
            header["promptIdentity"]["ruleVariant"] = json!({
                "provider": "anthropic-oauth", "model": "claude-opus-5-5",
                "edit": shown("edit").then_some("edit"), "browser": false, "explore": shown("explore"),
            });
            header.insert("disallowedTools".into(), json!(denied));
            header.insert("workflowOpenedTools".into(), json!(opened));
            // The switch brings the definitions of the tools it opens.
            header.insert("tools".into(), held);
        }
        // Text the prompt was not composed from: a rebuild without need would take it.
        composer.write("shared/60-agents.md", "NEWER");
        let before = stored(&store);
        let resumed = host_with_harness(store.clone(), composer, gates, tools.iter().map(|name| stub_tool(name)).collect());
        let after = resumed.reconcile(&thread(), true).await.unwrap();
        match expected {
            Some(expected) => assert_eq!(rules(&after), expected, "{case}"),
            None => assert_eq!(prefix(&after), prefix(&before), "{case}"),
        }
        assert_eq!(prefix(&resumed.reconcile(&thread(), true).await.unwrap()), prefix(&after), "{case}: once");
    }
}

/// A passage a role file marks for a tool, which the prompt carries in `core`, follows that tool as a shared rule does.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::disallowed_methods, reason = "the test writes its rules on the test thread")]
async fn a_role_files_passage_follows_its_tool() {
    for (file, marks) in [("lead/LEAD.md", json!({ "toolMode": "lead" })), ("bot-mode/MIXY.md", json!({ "toolMode": "lead", "sessionMode": "agent" }))] {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("rules").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "ROLE\n<!-- tools: tidy -->\nTIDY").unwrap();
        let composer = Arc::new(crate::run_host::prompt_rebuild::tests::composer_with(data.path(), json!({})));
        let (store, gates, host) = warm(&composer, &["read", "tidy"], marks).await;
        let passages = |header: &Header| prompt_text(header).lines().filter(|line| ["ROLE", "TIDY"].contains(line)).map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(passages(&stored(&store)), ["ROLE", "TIDY"], "{file}");
        for (off, left) in [(&["tidy"][..], &["ROLE"][..]), (&[], &["ROLE", "TIDY"])] {
            gates.set(closed(off));
            assert_eq!(passages(&host.reconcile(&thread(), true).await.unwrap()), left, "{file}: {off:?} switched off");
        }
    }
}

/// A workflow switch applies the gates as well, so the turn start finds them already moved: a feature tool's rules still
/// follow it, while `agent`, which the workflow decides and its notice tells of, moves no prefix.
#[tokio::test]
async fn a_gate_a_workflow_switch_applied_moves_its_rules_and_agent_does_not() {
    let composer = RoutedRules::new();
    let (store, gates, host) = warm(&composer, &["read", "agent", "web_search"], json!({ "toolMode": "lead" })).await;
    let before = stored(&store);
    let switched = |denied: Value| store.0.lock().unwrap().insert("disallowedTools".into(), denied);
    switched(json!(["agent"]));
    assert_eq!(prefix(&host.reconcile(&thread(), true).await.unwrap()), prefix(&before));
    switched(json!(["agent", "web_search"]));
    gates.set(closed(&["web_search"]));
    assert!(!rules(&host.reconcile(&thread(), true).await.unwrap()).contains(&"SEARCH"));
}

/// A warm conversation moved to a model of the other edit dialect is refolded at its turn start with that dialect's rules,
/// once: the next turn start keeps the prefix.
#[tokio::test]
async fn a_route_change_refolds_the_rules_once_for_the_new_edit_dialect() {
    let (store, _, host) = warm(&RoutedRules::new(), &["edit", "apply_patch", "read"], json!({})).await;
    for (provider, model, dialect) in [("openai", "gpt-6.2-sol", "PATCH"), ("anthropic-oauth", "claude-opus-5-5", "EDIT")] {
        route_to(&store, provider, model);
        let next = host.reconcile(&thread(), true).await.unwrap();
        assert_eq!(rules(&next), ["COMMON", dialect], "{model}");
        let resumed = host_with(store.clone(), Arc::new(Composed("unexpected refresh")), Arc::new(PlainWorkflow));
        assert_eq!(prefix(&next), prefix(&resumed.reconcile(&thread(), true).await.unwrap()), "{model}");
    }
}

/// A recompose whose text is unchanged moves no prefix: the cached prefix is rewritten only for new text.
#[tokio::test]
async fn a_provider_change_with_the_same_rules_keeps_the_prefix() {
    let (store, _, host) = warm(&RoutedRules::new(), &["edit"], json!({})).await;
    let first = stored(&store);
    route_to(&store, "anthropic", "claude-opus-5-5");
    let second = host.reconcile(&thread(), true).await.unwrap();
    assert_eq!(second["promptIdentity"]["ruleVariant"]["provider"], "anthropic");
    assert_eq!(prefix(&first), prefix(&second));
}

/// A fallback inside a turn leaves the prefix while tool calls are unanswered; the next request takes its route's rules
/// once and tags its own send.
#[tokio::test]
async fn a_fallback_request_takes_its_routes_rules_once_its_calls_are_answered() {
    let (store, _, host) = warm(&RoutedRules::new(), &["edit", "apply_patch", "read"], json!({})).await;
    route_to(&store, "openai", "gpt-6.2-sol");
    assert!(host.migrate_exposure_with_pending(&thread(), true).await.unwrap().is_none(), "unanswered calls keep the prefix");
    let next = host.migrate_exposure_with_pending(&thread(), false).await.unwrap().expect("the fallback adopts its route's rules");
    assert_eq!(rules(&next), ["COMMON", "PATCH"]);
    assert_eq!(next.get("pendingCacheBreakIntent"), None, "the fallback's own send carries the break");
    assert!(host.migrate_exposure_with_pending(&thread(), false).await.unwrap().is_none());
}

/// Entering and leaving readonly refreshes a warm conversation's rules once each way.
#[tokio::test]
async fn a_warm_conversation_refreshes_its_rules_once_per_readonly_transition() {
    let store = Arc::new(Store(Mutex::new(compacted(json!({ "toolSpec": "full", "tools": [{ "name": "read" }] })))));
    for (mode, content) in [("readonly", "restricted core"), ("full", "unrestricted core")] {
        store.0.lock().unwrap().insert("toolMode".into(), json!(mode));
        let host = host_with(store.clone(), Arc::new(Composed(content)), Arc::new(PlainWorkflow));
        let refreshed = host.reconcile(&thread(), true).await.unwrap();
        assert_eq!(refreshed["bp3CoreContext"], content);
        assert_eq!(refreshed["promptIdentity"].get("readonlyTools").is_some(), mode == "readonly");
        let resumed = host_with(store.clone(), Arc::new(Composed("unexpected refresh")), Arc::new(PlainWorkflow));
        assert_eq!(prefix(&refreshed), prefix(&resumed.reconcile(&thread(), true).await.unwrap()), "{mode}");
    }
}

/// An empty Lead started with a tool switched off in the harness and switched on again before its first message regains the
/// tool with its rules: the next reconcile, with nothing changed, keeps the prefix.
#[tokio::test]
async fn an_empty_lead_that_regains_a_tool_takes_its_rules_with_its_definition() {
    for (tool, provider, model, rule) in [
        ("edit", "anthropic", "claude-opus-5-5", "EDIT"),
        ("web_search", "anthropic", "claude-opus-5-5", "SEARCH"),
        ("browser", "openai", "gpt-6.3-astra", "BROWSER"),
    ] {
        let store = Arc::new(Store(Mutex::new(Header::new())));
        let gates = ScriptedGates::new(GateSnapshot { harness: vec![tool.into()], ..GateSnapshot::default() });
        let host = host_with_harness(store.clone(), RoutedRules::new(), gates.clone(), vec![stub_tool("read"), stub_tool(tool)]);
        let lead: Header = json!({ "toolMode": "lead", "callerDisallowedTools": [] }).as_object().cloned().unwrap();
        *store.0.lock().unwrap() = host.seed_imported(&thread(), &lead).await.unwrap();
        route_to(&store, provider, model);
        host.reconcile_empty(&thread()).await.unwrap();
        assert_eq!(rules(&stored(&store)), ["COMMON"], "{tool}: switched off");

        gates.set(GateSnapshot::default());
        host.reconcile_empty(&thread()).await.unwrap();
        let regained = stored(&store);
        assert!(names(&regained, "tools").iter().chain(&names(&regained, "deferredToolCatalog")).any(|name| name == tool), "{tool}: restored");
        assert_eq!(rules(&regained), ["COMMON", rule], "{tool}: its rules come back with it");
        host.reconcile_empty(&thread()).await.unwrap();
        assert_eq!(prefix(&stored(&store)), prefix(&regained), "{tool}: nothing changed, nothing rebuilt");
    }
}

/// The rules name the tools the thread holds a definition of and its caller allows, at creation (the deferred ones still
/// apart) as after it; in a readonly thread only those its readonly selection keeps.
#[test]
fn rules_name_the_held_tools_the_caller_and_the_mode_allow() {
    let allow = |header: &Header, extra: &[Value], allow: Option<&[&str]>| {
        let request = RebuildRequest {
            header: header.clone(),
            target: WorkflowTarget {
                summary: Value::Null,
                orchestration_mode: String::new(),
                pack_context: String::new(),
                orchestration_context: String::new(),
                agent_catalog_context: String::new(),
                contact_catalog_context: String::new(),
            },
            denied: Vec::new(),
            allow: allow.map(|names| names.iter().map(|name| (*name).to_owned()).collect()),
            provider: String::new(),
            model: String::new(),
            git_context: false,
            project: None,
            preview: false,
        };
        for_held_tools(request, header, extra).allow
    };
    let mut header = json!({ "toolSpec": ["tools:readonly"], "tools": [{ "name": "read" }, { "name": "todo" }] }).as_object().unwrap().clone();
    let extra = [json!({ "name": "recall" }), json!({ "name": "browser", "annotations": { "readOnlyHint": true } }), json!({ "name": "agent" })];
    let caller = Some(&["read", "browser", "todo", "agent"][..]);
    assert_eq!(allow(&header, &extra, caller).unwrap(), ["read", "browser"]);
    header.insert("deferredLateToolCatalog".into(), json!(extra));
    assert_eq!(allow(&header, &[], caller).unwrap(), ["read", "browser"]);
    assert_eq!(allow(&header, &[], Some(&[])), Some(Vec::new()));
    header.insert("toolSpec".into(), json!("full"));
    assert_eq!(allow(&header, &[], None).unwrap(), ["read", "todo", "recall", "browser", "agent"]);
    assert_eq!(allow(&Header::new(), &[], None), None, "a thread without a surface yet has only its denials");
}

/// The agent list a turn's reminder announces follows the gates that let the Lead delegate; a blocked Lead gets an empty
/// list, which withdraws an earlier announcement.
#[tokio::test]
async fn agent_listing_follows_delegation_policy() {
    struct Catalog;
    #[async_trait]
    impl WorkflowSurface for Catalog {
        async fn target(&self, header: &Header, _: &str, _: Option<&str>) -> Result<WorkflowTarget, SurfaceFailure> {
            Ok(WorkflowTarget {
                summary: header.get("workflow").cloned().unwrap_or_default(),
                orchestration_mode: String::new(),
                pack_context: String::new(),
                orchestration_context: String::new(),
                agent_catalog_context: "# Available Agents\n\n- Reviewer (reviewer): Review.".into(),
                contact_catalog_context: String::new(),
            })
        }
        async fn live_denied_tools(&self, _: &Header, _: &Value) -> Result<Vec<String>, SurfaceFailure> {
            Ok(Vec::new())
        }
        async fn internal_tools(&self, _: &Header) -> Result<Vec<Value>, SurfaceFailure> {
            Ok(Vec::new())
        }
        async fn orchestration_instructions(&self, _: &str) -> Result<String, SurfaceFailure> {
            Ok(String::new())
        }
    }
    for (marks, listed) in [
        (json!({"schemaAllowedTools":["agent"]}), true),
        (json!({"toolProfile":"headless","headlessDelegation":true}), true),
        (json!({"toolProfile":"headless"}), false),
        (json!({"toolMode":"readonly"}), false),
        (json!({"workflowOverlay":{"deniedTools":["agent"]}}), false),
        (json!({"workflowOverlay":{"unavailableTools":["agent"]}}), false),
        (json!({"callerDisallowedTools":["agent"]}), false),
        (json!({"disallowedTools":["agent"]}), false),
        (json!({"schemaAllowedTools":["read"]}), false),
        (json!({"workflow":{"agentsConfigured":true,"agents":[]}}), false),
    ] {
        let header = compacted(marks.clone());
        let host = host_with(Arc::new(Store(Mutex::new(header.clone()))), Arc::new(NoPrompt), Arc::new(Catalog));
        let agents = host.current_agents(&thread(), &header).await.unwrap().expect("a coding Lead lists agents");
        assert_eq!(!agents.is_empty(), listed, "{marks}");
    }
}
