//! The rules a conversation carries follow its tools and its route, and are composed again only when their text changes.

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
            ("shared/65-memory.md", "---\ntools: memory\n---\nMEMORY"),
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

/// The rules of the fixture tree `header`'s prompt carries, and TICKETS, which a test adds for a connected server's tool.
fn rules(header: &Header) -> Vec<&'static str> {
    let text = prompt_text(header);
    let known = ["COMMON", "SEARCH", "EXPLORE", "EDIT", "PATCH", "AGENTS", "MEMORY", "BROWSER", "TICKETS"];
    known.into_iter().filter(|rule| text.lines().any(|line| line == *rule)).collect()
}

/// The product's own tools, registered whatever a thread holds of them.
fn pool() -> Vec<Arc<dyn Tool>> {
    ["read", "edit", "apply_patch", "web_search", "explore", "agent", "memory", "browser", "browser_devtools", "tidy"].into_iter().map(stub_tool).collect()
}

/// A rule for the tool of a server that may connect at any time ([`mcp_ping`]).
fn ticket_rules() -> Arc<RoutedRules> {
    let rules = RoutedRules::new();
    rules.write("shared/70-tickets.md", "---\ntools: mcp__demo__ping\n---\nTICKETS");
    rules
}

/// The tools of the servers connected so far.
#[derive(Default)]
struct Servers(Mutex<Vec<Arc<dyn Tool>>>);

impl SessionMcp for Servers {
    fn tools(&self, _: Option<&str>, _: &std::path::Path) -> Vec<Arc<dyn Tool>> {
        self.0.lock().unwrap().clone()
    }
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
    let host = host_with_harness(store.clone(), composer.clone(), gates.clone(), pool());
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
    let resumed = host_with_harness(store.clone(), composer, gates.clone(), pool());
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
        let resumed = host_with_harness(store.clone(), composer, gates, pool());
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
    for (tools, provider, model, rule) in [
        (&["edit"][..], "anthropic", "claude-opus-5-5", "EDIT"),
        (&["web_search"], "anthropic", "claude-opus-5-5", "SEARCH"),
        (&["browser", "browser_devtools"], "openai", "gpt-6.3-astra", "BROWSER"),
    ] {
        let store = Arc::new(Store(Mutex::new(Header::new())));
        let gates = ScriptedGates::new(GateSnapshot { harness: tools.iter().map(|tool| (*tool).to_owned()).collect(), ..GateSnapshot::default() });
        let host = host_with_harness(store.clone(), RoutedRules::new(), gates.clone(), pool());
        let lead: Header = json!({ "toolMode": "lead", "callerDisallowedTools": [] }).as_object().cloned().unwrap();
        *store.0.lock().unwrap() = host.seed_imported(&thread(), &lead).await.unwrap();
        route_to(&store, provider, model);
        host.reconcile_empty(&thread()).await.unwrap();
        assert!(!rules(&stored(&store)).contains(&rule), "{tools:?}: switched off");

        gates.set(GateSnapshot::default());
        host.reconcile_empty(&thread()).await.unwrap();
        let regained = stored(&store);
        let held = [names(&regained, "tools"), names(&regained, "deferredToolCatalog")].concat();
        assert!(tools.iter().all(|tool| held.iter().any(|name| name == tool)), "{tools:?}: restored");
        assert!(rules(&regained).contains(&rule), "{tools:?}: its rules come back with it");
        host.reconcile_empty(&thread()).await.unwrap();
        assert_eq!(prefix(&stored(&store)), prefix(&regained), "{tools:?}: nothing changed, nothing rebuilt");
    }
}

/// A server's tool has its rules before its server connected, so connecting moves no prefix, in the running host or after a
/// resume; only a denial takes them away.
#[tokio::test]
async fn a_servers_tool_has_its_rules_before_its_server_connects() {
    let composer = ticket_rules();
    let (store, gates, _) = warm(&composer, &["read"], json!({ "toolMode": "lead" })).await;
    let before = stored(&store);
    assert_eq!(rules(&before), ["COMMON", "TICKETS"], "composed before the server connected");
    let servers = Arc::new(Servers::default());
    let host = host_with_servers(store.clone(), composer.clone(), gates.clone(), pool(), servers.clone());
    host.reconcile(&thread(), true).await.unwrap();
    servers.0.lock().unwrap().push(mcp_ping());
    host.reconcile(&thread(), true).await.unwrap();
    assert_eq!(names(&stored(&store), "deferredLateToolCatalog"), ["mcp__demo__ping"], "the server connected");
    let resumed = host_with_servers(store.clone(), composer, gates.clone(), pool(), servers);
    assert_eq!(prefix(&resumed.reconcile(&thread(), true).await.unwrap()), prefix(&before), "and moved nothing");
    for (off, left) in [(&["mcp__demo__ping"][..], &["COMMON"][..]), (&[], &["COMMON", "TICKETS"])] {
        gates.set(GateSnapshot { harness: off.iter().map(|name| (*name).to_owned()).collect(), ..GateSnapshot::default() });
        assert_eq!(rules(&resumed.reconcile(&thread(), true).await.unwrap()), left, "{off:?} switched off");
    }
}

/// A server's tool a readonly thread refuses once it connects takes its rules with it at the next turn start, once.
#[tokio::test]
async fn a_readonly_thread_drops_the_rules_of_a_servers_tool_it_refuses() {
    let composer = ticket_rules();
    let (store, gates, _) = warm(&composer, &["read"], json!({ "toolMode": "readonly" })).await;
    let servers = Arc::new(Servers::default());
    let host = host_with_servers(store.clone(), composer, gates, pool(), servers.clone());
    host.reconcile(&thread(), true).await.unwrap();
    assert_eq!(rules(&stored(&store)), ["COMMON", "TICKETS"], "composed before the server connected");
    servers.0.lock().unwrap().push(mcp_ping());
    host.reconcile(&thread(), true).await.unwrap();
    assert_eq!(names(&stored(&store), "deferredLateToolCatalog"), ["mcp__demo__ping"], "the server connected");
    let after = host.reconcile(&thread(), true).await.unwrap();
    assert_eq!(rules(&after), ["COMMON"]);
    assert_eq!(prefix(&host.reconcile(&thread(), true).await.unwrap()), prefix(&after), "once");
}

/// A tool of a server that a readonly thread may call.
fn readonly_ping() -> Arc<dyn Tool> {
    let mut ping = mcp_ping().spec().clone();
    ping.annotations.read_only_hint = Some(true);
    Arc::new(McpPing(ping))
}

/// The variant builds stored before it named the denied tools.
fn older_variant() -> Value {
    json!({ "provider": "anthropic-oauth", "model": "claude-opus-5-5", "edit": null, "browser": false, "explore": false })
}

/// A readonly thread stored before the variant named the denied tools was composed without the rules of a server's tool it did
/// not hold: it gains them once after a resume, whether the server connects then or had connected under the older build, and
/// one no such rule is for keeps its prefix. The build in between (#94) named the denied tools in the older variant, composing
/// nothing, when a workflow switch had opened a tool no rule is for: which rules such a prompt has is not known, so it is
/// composed again once.
#[tokio::test]
async fn an_older_readonly_thread_gains_the_rules_of_its_servers_tools_once() {
    for (connected_before, named_between, ruled) in
        [(false, false, true), (true, false, true), (false, true, true), (true, true, true), (true, false, false), (true, true, false)]
    {
        let case = format!("connected before: {connected_before}, denied named in between: {named_between}, a rule for it: {ruled}");
        let composer = RoutedRules::new();
        let (store, gates, _) = warm(&composer, &["read", "web_search", "web_fetch"], json!({ "toolMode": "readonly" })).await;
        let servers = Arc::new(Servers::default());
        if connected_before {
            servers.0.lock().unwrap().push(readonly_ping());
            host_with_servers(store.clone(), composer.clone(), gates.clone(), pool(), servers.clone()).reconcile(&thread(), true).await.unwrap();
            assert_eq!(names(&stored(&store), "deferredLateToolCatalog"), ["mcp__demo__ping"], "{case}");
        }
        store.0.lock().unwrap()["promptIdentity"]["ruleVariant"] = older_variant();
        if named_between {
            store.0.lock().unwrap().insert("workflowOpenedTools".into(), json!(["web_fetch"]));
            host_with_servers(store.clone(), composer.clone(), gates.clone(), pool(), servers.clone()).reconcile(&thread(), true).await.unwrap();
            // That build left the older fields beside the list.
            let mut mixed = older_variant();
            mixed["denied"] = stored(&store)["promptIdentity"]["ruleVariant"]["denied"].clone();
            assert!(mixed["denied"].is_array(), "{case}: {mixed}");
            store.0.lock().unwrap()["promptIdentity"]["ruleVariant"] = mixed;
        }
        let before = stored(&store);
        assert_eq!(rules(&before), ["COMMON", "SEARCH"], "{case}");
        if ruled {
            composer.write("shared/70-tickets.md", "---\ntools: mcp__demo__ping\n---\nTICKETS");
        } else {
            // Text only a prompt composed again takes.
            composer.write("shared/10-common.md", "COMMON\nNEWER");
        }
        let resumed = host_with_servers(store.clone(), composer, gates, pool(), servers.clone());
        let first = resumed.reconcile(&thread(), true).await.unwrap();
        if !connected_before {
            servers.0.lock().unwrap().push(readonly_ping());
            resumed.reconcile(&thread(), true).await.unwrap();
        }
        let next = resumed.reconcile(&thread(), true).await.unwrap();
        assert_eq!(names(&next, "deferredLateToolCatalog"), ["mcp__demo__ping"], "{case}");
        assert_eq!(prefix(&next), prefix(&first), "{case}: composed at most once");
        if ruled {
            assert_eq!(rules(&next), ["COMMON", "SEARCH", "TICKETS"], "{case}");
        } else {
            assert_eq!(prompt_text(&next).contains("NEWER"), named_between, "{case}");
            assert_eq!(prefix(&next) == prefix(&before), !named_between, "{case}");
        }
        let variant = next["promptIdentity"]["ruleVariant"].as_object().unwrap();
        assert_eq!(variant.keys().collect::<Vec<_>>(), ["provider", "model", "denied"], "{case}: judged once");
    }
}

/// The prompt says which mode it was composed for: a switch out of readonly that is taken back before its fold lands leaves
/// an older readonly prompt owing the rules it lacks, also a rule a tool readonly refuses (`tidy`) shares.
#[tokio::test]
async fn an_older_readonly_prompt_still_owes_its_rules_when_a_mode_switch_is_taken_back() {
    for tools in ["mcp__demo__ping", "tidy, mcp__demo__ping"] {
        let composer = RoutedRules::new();
        let (store, gates, _) = warm(&composer, &["read", "web_search", "web_fetch", "tidy"], json!({ "toolMode": "readonly" })).await;
        let mode = |mode: &str| store.0.lock().unwrap().insert("toolMode".into(), json!(mode));
        store.0.lock().unwrap()["promptIdentity"]["ruleVariant"] = older_variant();
        store.0.lock().unwrap().insert("workflowOpenedTools".into(), json!(["web_fetch"]));
        composer.write("shared/70-tickets.md", &format!("---\ntools: {tools}\n---\nTICKETS"));
        let host = host_with_servers(store.clone(), composer, gates, pool(), Arc::new(Servers::default()));
        mode("lead");
        host.stage(&thread(), true, None).await.unwrap();
        mode("readonly");
        assert_eq!(rules(&host.reconcile(&thread(), true).await.unwrap()), ["COMMON", "SEARCH", "TICKETS"], "{tools}");
    }
}

/// A new thread is composed before its servers connect: a Lead and a delegate read the rules of their tools, and the
/// delegate, which no gate denies `agent` or `memory`, none of the tools its kind never holds.
#[tokio::test]
async fn a_new_thread_reads_the_rules_of_its_servers_and_a_delegate_none_for_the_leads_tools() {
    let store = Arc::new(Store(Mutex::new(Header::new())));
    let host = host_with_harness(store, ticket_rules(), ScriptedGates::new(GateSnapshot::default()), pool());
    let lead: Header = json!({ "toolMode": "lead", "callerDisallowedTools": [] }).as_object().cloned().unwrap();
    let lead = host.seed_imported(&thread(), &lead).await.unwrap();
    let delegate: Header = json!({ "id": "t", "owner": "agent", "model": "claude-opus-5-5", "callerDisallowedTools": [] }).as_object().cloned().unwrap();
    let seeded = host.seed_agent(&thread(), &delegate).await.unwrap();
    let (change, _) = host.empty_surface_change(&thread(), &seeded, None).await.unwrap();
    let read = |header: &Header| ["AGENTS", "MEMORY", "TICKETS"].map(|rule| rules(header).contains(&rule));
    assert_eq!(read(&lead), [true, true, true]);
    assert_eq!(read(&with_change(seeded, change)), [false, false, true]);
}

/// A built-in the thread was composed without though no gate denied it can still reach it (a resume hands over the ones its
/// surface gained): its rules come with it, once, and one no rule is for moves nothing.
#[tokio::test]
async fn a_built_in_that_arrives_without_a_gate_brings_its_rules_once() {
    let composer = RoutedRules::new();
    let (store, gates, _) = warm(&composer, &["read"], json!({ "toolMode": "lead" })).await;
    let before = stored(&store);
    assert_eq!(rules(&before), ["COMMON"]);
    for (arrived, left) in [("tidy", &["COMMON"][..]), ("web_search", &["COMMON", "SEARCH"])] {
        store.0.lock().unwrap()["deferredToolCatalog"].as_array_mut().unwrap().push(json!({ "name": arrived, "description": "", "inputSchema": {} }));
        let resumed = host_with_harness(store.clone(), composer.clone(), gates.clone(), pool());
        let after = resumed.reconcile(&thread(), true).await.unwrap();
        assert_eq!(rules(&after), left, "{arrived}");
        assert_eq!(prefix(&after) == prefix(&before), arrived == "tidy", "{arrived}: only new text moves the prefix");
        assert_eq!(prefix(&resumed.reconcile(&thread(), true).await.unwrap()), prefix(&after), "{arrived}: once");
    }
}

/// The rules leave out the product's tools the thread holds no definition of, at creation (the deferred ones still apart) as
/// after it, and in a readonly thread the held ones its readonly selection refuses; a server's tool only there.
#[tokio::test]
async fn rules_leave_out_the_products_tools_a_thread_cannot_reach() {
    let host = host_with_harness(Arc::new(Store(Mutex::new(Header::new()))), Arc::new(NoPrompt), ScriptedGates::new(GateSnapshot::default()), pool());
    let (request, _) = host.rebuild_request(&thread(), &compacted(json!({}))).await.unwrap();
    assert_eq!(request.denied, Vec::<String>::new(), "a thread without a surface yet has only its denials");
    let left_out = |header: &Header, extra: &[Value]| host.for_held_tools(request.clone(), header, extra).denied;
    let read_only = json!({ "readOnlyHint": true });
    let mut header = compacted(json!({ "toolSpec": ["tools:readonly"], "tools": [{ "name": "read" }, { "name": "tidy" }] }));
    let extra = [
        json!({ "name": "Agent" }),
        json!({ "name": "browser", "annotations": read_only }),
        json!({ "name": "mcp__demo__list", "annotations": read_only }),
        json!({ "name": "mcp__demo__ping" }),
    ];
    let refused = ["tidy", "Agent", "mcp__demo__ping", "edit", "apply_patch", "web_search", "explore", "agent", "memory", "browser_devtools"];
    assert_eq!(left_out(&header, &extra), refused);
    header.insert("deferredLateToolCatalog".into(), json!(extra));
    assert_eq!(left_out(&header, &[]), refused);
    header.insert("toolSpec".into(), json!("full"));
    assert_eq!(left_out(&header, &[]), ["edit", "apply_patch", "web_search", "explore", "memory", "browser_devtools"]);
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
