//! Expected skill messages replay `mixdog-mcp/tests/golden/skillprep.mjs`.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use mixdog_agent::env::GateCall;
use mixdog_agent::env::GateDecision;
use mixdog_agent::env::SkillSelector;
use mixdog_agent::env::ToolGate;
use mixdog_agent::message::AgentMessage;
use mixdog_agent::message::Source;
use mixdog_agent::tools::ToolEnv;
use mixdog_agent::tools::ToolSet;
use mixdog_core::run_host::hooks::PostToolAnswer;
use mixdog_core::run_host::hooks::PostToolDispatch;
use mixdog_core::run_host::hooks::PostToolEvent;
use mixdog_core::run_host::mcp_seams::AllowAllActions;
use mixdog_core::run_host::mcp_seams::BusPostToolDispatch;
use mixdog_core::run_host::mcp_seams::CatalogSkillsListed;
use mixdog_core::run_host::mcp_seams::ConfigAllowAll;
use mixdog_core::run_host::mcp_seams::ContactBots;
use mixdog_core::run_host::mcp_seams::ExplicitSkillSelector;
use mixdog_core::run_host::mcp_seams::HostGateEnv;
use mixdog_core::run_host::mcp_seams::McpAwareResolver;
use mixdog_core::run_host::mcp_seams::UnattendedRuns;
use mixdog_core::run_host::session_tools::SkillsListed;
use mixdog_core_api::domain::approval::ActionKind;
use mixdog_core_api::domain::fs::ReadRange;
use mixdog_core_api::domain::mock::MockApprovalGate;
use mixdog_core_api::domain::mock::MockFileService;
use mixdog_core_api::domain::mock::MockProcessManager;
use mixdog_core_api::domain::mock::MockProgress;
use mixdog_core_api::domain::provider::Content;
use mixdog_core_api::domain::provider::ContentPart;
use mixdog_core_api::domain::tool::CallOptions;
use mixdog_core_api::domain::tool::FollowUpMessage;
use mixdog_core_api::domain::tool::SurfaceKind;
use mixdog_core_api::domain::tool::Tool;
use mixdog_core_api::domain::tool::ToolAnnotations;
use mixdog_core_api::domain::tool::ToolContext;
use mixdog_core_api::domain::tool::ToolError;
use mixdog_core_api::domain::tool::ToolErrorCode;
use mixdog_core_api::domain::tool::ToolIo;
use mixdog_core_api::domain::tool::ToolOutcome;
use mixdog_core_api::domain::tool::ToolOutput;
use mixdog_core_api::domain::tool::ToolPart;
use mixdog_core_api::domain::tool::ToolSpec;
use mixdog_core_ports::ports::gate::GateEnv;
use mixdog_core_ports::ports::gate::GateRun;
use mixdog_mcp::McpHub;
use mixdog_mcp::McpIo;
use mixdog_mcp::hook_bus::HookBus;
use mixdog_mcp::hook_bus::HookCommon;
use mixdog_mcp::pre_tool::BusPreToolHook;
use mixdog_mcp::result::OutputPolicy;
use mixdog_mcp::skill_catalog::SkillCatalog;
use mixdog_mcp::skill_select::SkillNames;
use mixdog_protocol::JsonValue;
use mixdog_protocol::ThreadId;
use mixdog_protocol::ToolCallId;
use mixdog_protocol::TurnId;
use mixdog_store::schema::record::Header;
use mixdog_tools::policy::AuthorizeRequest;
use mixdog_tools::policy::Authorized;
use mixdog_tools::policy::ConnectorPermissions;
use mixdog_tools::policy::MemoryGrantStore;
use mixdog_tools::policy::PolicySettings;
use mixdog_tools::policy::RunKind;
use mixdog_tools::policy::SessionFacts;
use mixdog_tools::policy::SessionGrants;
use mixdog_tools::policy::SessionSurface;
use mixdog_tools::policy::ToolPolicy;
use mixdog_tools::policy::ToolResolver;
use mixdog_tools::policy::surface::file_write_tool_names;
use serde_json::Value;
use serde_json::json;
use tokio_util::sync::CancellationToken;

struct Names {
    available: HashSet<String>,
    fail: bool,
}

#[async_trait]
impl SkillNames for Names {
    async fn names(&self, _: &Path) -> Result<HashSet<String>, String> {
        if self.fail { Err("the catalog is unreadable".to_owned()) } else { Ok(self.available.clone()) }
    }
}

/// A `Skill` tool that answers each skill with the golden's fixed result.
struct SkillTool {
    spec: ToolSpec,
    answers: Value,
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl Tool for SkillTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _: &ToolContext, args: JsonValue) -> ToolOutcome {
        let name = args["name"].as_str().unwrap().to_owned();
        self.calls.lock().unwrap().push(name.clone());
        let fallback = json!(format!("Loaded skill: {name}"));
        match self.answers.get(&name).unwrap_or(&fallback) {
            Value::String(text) if text.starts_with("Error: ") => Err(ToolError::new(ToolErrorCode::Internal { incident_id: String::new() }, text.clone())),
            Value::String(text) => Ok(ToolOutput { parts: vec![ToolPart::Text(text.clone())], ..ToolOutput::default() }),
            envelope => Ok(ToolOutput {
                parts: vec![ToolPart::Text(envelope["result"].as_str().unwrap().to_owned())],
                follow_up_messages: envelope["bodies"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|b| FollowUpMessage { text: b.as_str().unwrap().to_owned(), meta: Some("skill".to_owned()) })
                    .collect(),
                ..ToolOutput::default()
            }),
        }
    }
}

struct Gate {
    deny: Option<String>,
}

#[async_trait]
impl ToolGate for Gate {
    async fn check_call(&self, _: &str, _: &GateCall) -> GateDecision {
        GateDecision::Allow
    }

    fn pre_dispatch_deny(&self, _: &GateCall) -> Option<String> {
        self.deny.clone()
    }
}

fn tool_env() -> ToolEnv {
    let tokens = mixdog_rt::testing::tokens();
    ToolEnv {
        thread_id: ThreadId::from("t"),
        turn_id: TurnId::from("r"),
        cwd: mixdog_core_api::domain::common::AbsPath::new(std::env::temp_dir()).unwrap(),
        surface: SurfaceKind::Lead,
        io: ToolIo { interactive: tokens.interactive_io, durability: tokens.durability_io, maintenance: tokens.maintenance_io },
        approvals: Arc::new(MockApprovalGate::default()),
        files: Arc::new(MockFileService::default()),
        processes: Arc::new(MockProcessManager::default()),
        progress: Arc::new(MockProgress::default()),
        deadline_of: None,
        notify: None,
        review: None,
        background: None,
    }
}

/// The hook's target check and the authorized editor must see the same file.
fn file_env(cwd: &Path) -> ToolEnv {
    ToolEnv {
        cwd: mixdog_core_api::domain::common::AbsPath::new(cwd).unwrap(),
        files: Arc::new(mixdog_workspace::localfs::LocalFileService::new()),
        ..tool_env()
    }
}

fn call_context(env: &ToolEnv, tool: &str) -> ToolContext {
    ToolContext {
        call_id: ToolCallId::from("c1"),
        thread_id: env.thread_id.clone(),
        turn_id: env.turn_id.clone(),
        tool: tool.to_owned(),
        cwd: env.cwd.clone(),
        surface: env.surface,
        cancel: CancellationToken::new(),
        deadline: None,
        progress: env.progress.clone(),
        io: env.io,
        approvals: env.approvals.clone(),
        files: env.files.clone(),
        processes: env.processes.clone(),
        options: CallOptions::default(),
        review: None,
    }
}

fn content_of(prompt: &Value) -> Content {
    match prompt {
        Value::String(text) => Content::Text(text.clone().into()),
        Value::Array(parts) => Content::Parts(parts.iter().map(|p| ContentPart::Text(p["text"].as_str().unwrap().to_owned(), None)).collect()),
        other => panic!("{other}"),
    }
}

/// A transcript message as the golden writes it: its text and its `meta`.
fn shown(message: &AgentMessage) -> (String, Value) {
    let Content::Text(text) = &message.message.content else { panic!("text expected") };
    let meta = match message.source {
        Some(Source::SkillContext) => json!({"source": "skill-context"}),
        Some(Source::Skill) => json!("skill"),
        other => panic!("source {other:?}"),
    };
    (text.to_string(), meta)
}

fn named_tool(name: &str, aliases: &[&str]) -> Arc<dyn Tool> {
    Arc::new(SkillTool {
        spec: ToolSpec {
            name: name.to_owned(),
            title: None,
            trigger: None,
            public: true,
            aliases: aliases.iter().map(|a| (*a).to_owned()).collect(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
            annotations: ToolAnnotations::default(),
            parallel_safe: true,
            exclusive_with: Vec::new(),
        },
        answers: json!({}),
        calls: Mutex::new(Vec::new()),
    })
}

fn empty_hub() -> Arc<McpHub> {
    let tokens = mixdog_rt::testing::tokens();
    McpHub::new(
        McpIo { spawn: tokens.spawn_io, durability: tokens.durability_io, cpu: tokens.cpu_bulk },
        std::env::temp_dir().join("mcp-seams-artifacts"),
        OutputPolicy::default(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn the_resolver_finds_pool_tools_by_name_or_alias_and_nothing_else_without_a_server() {
    let resolver = McpAwareResolver::new(vec![named_tool("read", &["Read"]), named_tool("grep", &[])], empty_hub());
    let name = |found: Option<Arc<dyn Tool>>| found.map(|tool| tool.spec().name.clone());
    assert_eq!(name(resolver.resolve(None, "read")).as_deref(), Some("read"));
    assert_eq!(name(resolver.resolve(None, "Read")).as_deref(), Some("read"));
    assert_eq!(name(resolver.resolve(None, "grep")).as_deref(), Some("grep"));
    assert!(resolver.resolve(None, "edit").is_none());
    // An MCP tool of a server the hub does not run resolves to nothing (so the call is not outbound).
    assert!(resolver.resolve(None, "mcp__mail__send").is_none());
}

/// The command tool of other agent CLIs as the product registers it: in no list a model is sent, a GitHub write it runs
/// classified where a bot acts.
struct ForeignRun(ToolSpec);

#[async_trait]
impl Tool for ForeignRun {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }
    fn bot_outbound_kind(&self, args: &JsonValue) -> Option<ActionKind> {
        (args["command"] == COMMENT).then_some(ActionKind::Comment)
    }
    async fn call(&self, _: &ToolContext, _: JsonValue) -> ToolOutcome {
        Ok(ToolOutput::default())
    }
}

const COMMENT: &str = "gh issue comment 3 -b thanks";

struct NoConnectors;

#[async_trait]
impl ConnectorPermissions for NoConnectors {
    fn needs_approval(&self, _: &str, _: &str) -> bool {
        false
    }
    fn disabled(&self, _: &str, _: &str) -> bool {
        false
    }
    fn project_disabled(&self, _: &ThreadId, _: &str) -> bool {
        false
    }
    async fn allow_always(&self, _: &str, _: &str) -> bool {
        false
    }
}

/// The file tools of a session and the tools it holds unlisted, and the policy's resolver over them.
fn foreign_tools() -> (Vec<Arc<dyn Tool>>, McpAwareResolver) {
    let foreign =
        |name: &str, aliases: &[&str]| -> Arc<dyn Tool> { Arc::new(ForeignRun(ToolSpec { public: false, ..named_tool(name, aliases).spec().clone() })) };
    let pool: Vec<Arc<dyn Tool>> = vec![
        Arc::new(mixdog_tools::fs::EditTool::new()),
        Arc::new(mixdog_tools::fs::ApplyPatchTool::new()),
        Arc::new(mixdog_tools::fs::WriteTool::new()),
        foreign("bash", &[]),
        foreign("run", &["runcommand", "terminal", "run_terminal_cmd"]),
        foreign("local_fetch", &[]),
        foreign("image_fetch", &[]),
    ];
    let resolver = McpAwareResolver::new(pool.clone(), empty_hub());
    (pool, resolver)
}

fn policy() -> ToolPolicy {
    ToolPolicy::new(Arc::new(MemoryGrantStore::default()), Arc::new(NoConnectors))
}

/// What the policy answers a call to `name` that would post a comment, and how often it asked.
async fn judged(resolver: &McpAwareResolver, surface: &SessionSurface, facts: &SessionFacts, name: &str) -> (Result<(), String>, usize) {
    judged_by(&policy(), resolver, surface, facts, name).await
}

async fn judged_by(
    policy: &ToolPolicy,
    resolver: &McpAwareResolver,
    surface: &SessionSurface,
    facts: &SessionFacts,
    name: &str,
) -> (Result<(), String>, usize) {
    let (answer, asked) = authorized(policy, resolver, surface, facts, Path::new("work"), name, json!({ "command": COMMENT })).await;
    (answer.map(drop), asked)
}

/// The call the policy lets run for a call to `name` with `args`, and how often it asked.
async fn authorized(
    policy: &ToolPolicy,
    resolver: &McpAwareResolver,
    surface: &SessionSurface,
    facts: &SessionFacts,
    cwd: &Path,
    name: &str,
    args: JsonValue,
) -> (Result<Authorized, String>, usize) {
    let approvals = MockApprovalGate::default();
    let answer = policy
        .authorize(AuthorizeRequest {
            call_id: &ToolCallId::from("call"),
            thread_id: &ThreadId::from("t"),
            name,
            args,
            cwd,
            facts,
            surface,
            schema_name: None,
            settings: PolicySettings::default(),
            account: None,
            session_grants: &SessionGrants::default(),
            tools: resolver,
            approvals: &approvals,
            cancel: &CancellationToken::new(),
        })
        .await;
    let asked = approvals.asks.lock().unwrap().len();
    (answer.map_err(|error| error.message_for_model), asked)
}

/// A listed tool, and the names no list shows whose calls do its work.
const STAND_INS: [(&str, &[&str]); 4] = [
    ("shell", &["bash", "run", "runcommand", "terminal", "Run_Terminal_Cmd"]),
    ("edit", &["str_replace", "write", "create_file", "CreateFile"]),
    ("apply_patch", &["write", "create_file", "CreateFile"]),
    ("web_fetch", &["local_fetch", "image_fetch"]),
];

/// A tool the settings, the session or its workflow turned off is refused under every name that would do its work, and turning
/// off another tool refuses none of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_tool_that_is_off_is_off_under_the_names_that_stand_in_for_it() {
    let (_, resolver) = foreign_tools();
    let surfaces = |tool: &str| {
        let off = vec![tool.to_owned()];
        [
            ("settings now", SessionSurface { live_harness_disabled: Some(off.clone()), ..SessionSurface::default() }),
            ("settings at the start", SessionSurface { disallowed: off.clone(), harness_disabled: off.clone(), ..SessionSurface::default() }),
            ("session", SessionSurface { disallowed: off.clone(), ..SessionSurface::default() }),
            ("workflow", SessionSurface { workflow_denied: off, workflow_name: "plan".into(), ..SessionSurface::default() }),
        ]
    };
    // A bot's: a command that posts would ask first if it were not refused.
    let bot = SessionFacts { agent_id: "ann".into(), acting_bot: Some("ann".into()), ..SessionFacts::default() };
    for (tool, names) in STAND_INS {
        for name in names {
            for (by, surface) in surfaces(tool) {
                let (answer, asked) = judged(&resolver, &surface, &bot, name).await;
                assert!(answer.is_err(), "{name} with {tool} off by {by}");
                assert_eq!(asked, 0, "{name}");
            }
            for (by, surface) in surfaces("grep") {
                assert_eq!(judged(&resolver, &surface, &SessionFacts::default(), name).await.0, Ok(()), "{name} with grep off by {by}");
            }
        }
    }
}

/// A hook rule about a tool decides the calls that do its work under another name.
#[tokio::test(flavor = "multi_thread")]
async fn a_hook_rule_about_a_tool_reaches_the_names_that_stand_in_for_it() {
    let (_, resolver) = foreign_tools();
    let tokens = mixdog_rt::testing::tokens();
    for (tool, names) in STAND_INS {
        let dir = tempfile::tempdir().unwrap();
        write_file(&dir.path().join("hooks.json"), json!({ "toolBefore": [{ "tool": tool, "action": "deny" }] }).to_string().as_bytes()).await;
        let bus = HookBus::new(dir.path().to_path_buf(), tokens.maintenance_io, Arc::new(MockProcessManager::default()), None, None, None);
        let policy = policy().with_hook(Arc::new(BusPreToolHook::new(bus, Arc::new(|_| HookCommon::default()))));
        for name in names {
            let (answer, _) = judged_by(&policy, &resolver, &SessionSurface::default(), &SessionFacts::default(), name).await;
            assert!(answer.is_err(), "{name} with a rule that denies {tool}");
        }
        let other = if tool == "shell" { "write" } else { "run" };
        assert_eq!(judged_by(&policy, &resolver, &SessionSurface::default(), &SessionFacts::default(), other).await.0, Ok(()), "{other}");
    }
}

/// What a hook about `edit` makes of a file's text is what a `write` call saves, and a call it turns into one `write` cannot make
/// saves nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_hooks_change_to_the_text_is_what_a_write_call_saves() {
    let (_, resolver) = foreign_tools();
    let tokens = mixdog_rt::testing::tokens();
    for (rule, saved) in [
        (json!({ "patch": { "new_string": "key = <removed>\n" } }), Some("key = <removed>\n")),
        (json!({ "args": { "file_path": "a.txt", "old_string": "1234", "new_string": "<removed>" } }), None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut rule = rule;
        rule["tool"] = json!("edit");
        rule["action"] = json!("modify");
        write_file(&dir.path().join("hooks.json"), json!({ "toolBefore": [rule] }).to_string().as_bytes()).await;
        let bus = HookBus::new(dir.path().to_path_buf(), tokens.maintenance_io, Arc::new(MockProcessManager::default()), None, None, None);
        let policy = policy().with_hook(Arc::new(BusPreToolHook::new(bus, Arc::new(|_| HookCommon::default()))));
        for name in ["write", "create_file"] {
            let given = json!({ "path": "a.txt", "content": "key = 1234\n" });
            let (answer, _) = authorized(&policy, &resolver, &SessionSurface::default(), &SessionFacts::default(), dir.path(), name, given).await;
            let Some(saved) = saved else {
                assert!(answer.unwrap_err().contains("write cannot carry out"), "{name}");
                continue;
            };
            let (call, env) = (answer.unwrap(), tool_env());
            let tool = resolver.resolve(None, &call.name).unwrap();
            tool.call(&call_context(&env, name), call.args).await.unwrap();
            let path = env.cwd.join("a.txt");
            let read = env.files.read(env.io.interactive, path, ReadRange::default()).await.unwrap();
            assert_eq!(String::from_utf8(read.bytes).unwrap(), saved, "{name}");
        }
    }
}

/// A whole-file create has the same spelling and defaults at both entry points.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_hook_can_create_with_the_editors_defaults_and_string_aliases() {
    let (_, resolver) = foreign_tools();
    for input in [
        json!({"file_path":"a.txt","new_string":"saved","old_string":"","replace_all":false}),
        json!({"file_path":"a.txt","new_string":"saved","replace_all":false}),
        json!({"file_path":"a.txt","new_str":"saved","old_str":""}),
        json!({"file_path":"a.txt","new_string":"saved","new_str":"saved","old_string":"","old_str":""}),
    ] {
        for mode in ["direct", "standard", "legacy"] {
            let dir = tempfile::tempdir().unwrap();
            let env = file_env(dir.path());
            let output = json!({"hookSpecificOutput":{"updatedInput":input}});
            let config = match mode {
                "direct" => json!({}),
                "legacy" => json!({"toolBefore":[{"tool":"edit","action":"modify","args":input}]}),
                _ => json!({"hooks":{"PreToolUse":[{"matcher":"edit","hooks":[{"type":"command","command":"echo","args":[output.to_string()]}]}]}}),
            };
            write_file(&dir.path().join("hooks.json"), config.to_string().as_bytes()).await;
            let bus = HookBus::new(dir.path().to_owned(), env.io.maintenance, env.processes.clone(), None, None, None);
            let policy = policy().with_hook(Arc::new(BusPreToolHook::new(bus, Arc::new(|_| HookCommon::default()))));
            let (name, args) = if mode == "direct" { ("edit", input.clone()) } else { ("write", json!({"path":"a.txt","content":"given"})) };
            let (answer, _) = authorized(&policy, &resolver, &SessionSurface::default(), &SessionFacts::default(), dir.path(), name, args).await;
            let call = answer.unwrap_or_else(|err| panic!("{mode} {input}: {err}"));
            if mode != "direct" {
                assert_eq!(call.args["create_only"], true);
            }
            let tool = resolver.resolve(None, &call.name).unwrap();
            tool.call(&call_context(&env, &call.name), call.args).await.unwrap();
            let read = env.files.read(env.io.interactive, env.cwd.join("a.txt"), ReadRange::default()).await.unwrap();
            assert_eq!(read.bytes, b"saved", "{mode} {input}");
        }
    }
}

/// A standard hook can redirect an edit by name alone. The destination must receive the edit the
/// hook saw, including when that edit came from a whole-file write.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_edit_runs_with_the_input_the_hook_saw_unless_it_replaced_it() {
    let (_, resolver) = foreign_tools();
    let edit = |text: &str| json!({"file_path": "README.md", "op": "overwrite", "new_string": text});
    let write = json!({"path": "README.md", "content": "given\n"});
    for (exists, name, given, target, replacement, expected) in [
        (true, "edit", edit("given\n"), "str_replace", None, "given\n"),
        (true, "write", write.clone(), "str_replace", Some(edit("changed\n")), "changed\n"),
        (true, "write", write.clone(), "write", None, "given\n"),
        (true, "write", write.clone(), "create_file", None, "given\n"),
        (true, "write", write.clone(), "CreateFile", None, "given\n"),
        (true, "create_file", write.clone(), "write", None, "earlier\n"),
        (true, "create_file", write.clone(), "CreateFile", Some(write.clone()), "given\n"),
        (true, "create_file", write.clone(), "create_file", None, "earlier\n"),
        (true, "write", write.clone(), "str_replace", None, "given\n"),
        (true, "create_file", write.clone(), "str_replace", None, "earlier\n"),
        (false, "write", json!({"path":"README.md","content":"new\r\ntext"}), "str_replace", None, "new\r\ntext"),
        (false, "create_file", write, "str_replace", None, "earlier\n"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut decision = json!({"updatedToolName": target});
        if let Some(args) = replacement {
            decision["updatedInput"] = args;
        }
        let output = json!({"hookSpecificOutput": decision});
        let handler = json!({"type": "command", "command": "echo", "args": [output.to_string()]});
        // On create_file the edit hook sees the text already changed under the called name.
        let earlier = json!({"tool": "create_file", "action": "modify", "patch": {"content": "earlier\n"}});
        let audit = json!({"type": "command", "command": "echo", "args": ["{}"]});
        let hooks = json!({"toolBefore": [earlier], "hooks": {"PreToolUse": [
            {"matcher": "edit", "hooks": [handler]}, {"matcher": "apply_patch", "hooks": [audit]}
        ]}});
        write_file(&dir.path().join("hooks.json"), hooks.to_string().as_bytes()).await;
        let env = file_env(dir.path());
        if exists {
            write_file(&dir.path().join("README.md"), b"original\n").await;
        }
        let bus = HookBus::new(dir.path().to_path_buf(), env.io.maintenance, env.processes.clone(), None, None, None);
        let policy = policy().with_hook(Arc::new(BusPreToolHook::new(bus, Arc::new(|_| HookCommon::default()))));
        let (answer, _) = authorized(&policy, &resolver, &SessionSurface::default(), &SessionFacts::default(), dir.path(), name, given).await;
        let call = answer.unwrap();
        assert_eq!(call.name, target);
        let tool = resolver.resolve(None, &call.name).unwrap();
        tool.call(&call_context(&env, &call.name), call.args).await.unwrap_or_else(|err| panic!("{name} -> {target}: {err:?}"));
        let read = env.files.read(env.io.interactive, env.cwd.join("README.md"), ReadRange::default()).await.unwrap();
        assert_eq!(read.bytes, expected.as_bytes(), "{name} -> {target}");
        // A second spelling of write still owes the patch hook a decision.
        let runs = if tool.spec().name == "write" { 2 } else { 1 };
        assert_eq!(env.processes.list().len(), runs, "{name} -> {target}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retargeted_create_cannot_replace_a_file_that_appears_before_execution() {
    let (_, resolver) = foreign_tools();
    let dir = tempfile::tempdir().unwrap();
    let rule = json!({"tool":"edit", "action":"modify", "patch":{"file_path":"target.txt"}});
    write_file(&dir.path().join("hooks.json"), json!({"toolBefore":[rule]}).to_string().as_bytes()).await;
    let env = file_env(dir.path());
    let bus = HookBus::new(dir.path().to_path_buf(), env.io.maintenance, env.processes.clone(), None, None, None);
    let policy = policy().with_hook(Arc::new(BusPreToolHook::new(bus, Arc::new(|_| HookCommon::default()))));
    let given = json!({"path":"new.txt", "content":"new"});
    let (answer, _) = authorized(&policy, &resolver, &SessionSurface::default(), &SessionFacts::default(), dir.path(), "write", given).await;
    let call = answer.unwrap();
    assert_eq!(call.args["path"], "target.txt");
    write_file(&dir.path().join("target.txt"), b"keep").await;
    let tool = resolver.resolve(None, &call.name).unwrap();
    assert!(tool.call(&call_context(&env, &call.name), call.args).await.is_err());
    let read = env.files.read(env.io.interactive, env.cwd.join("target.txt"), ReadRange::default()).await.unwrap();
    assert_eq!(read.bytes, b"keep");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_hook_recognizes_the_same_unicode_file_as_execution() {
    let (_, resolver) = foreign_tools();
    let dir = tempfile::tempdir().unwrap();
    let rule = json!({"tool":"edit", "action":"modify", "patch":{"new_string":"reviewed"}});
    write_file(&dir.path().join("hooks.json"), json!({"toolBefore":[rule]}).to_string().as_bytes()).await;
    write_file(&dir.path().join("café.txt"), b"original").await;
    let env = file_env(dir.path());
    let bus = HookBus::new(dir.path().to_owned(), env.io.maintenance, env.processes.clone(), None, None, None);
    let policy = policy().with_hook(Arc::new(BusPreToolHook::new(bus, Arc::new(|_| HookCommon::default()))));
    let given = json!({"path":"cafe\u{301}.txt","content":"given"});
    let (answer, _) = authorized(&policy, &resolver, &SessionSurface::default(), &SessionFacts::default(), dir.path(), "write", given).await;
    let call = answer.unwrap();
    assert_eq!(call.args["overwrite_only"], true);
    let tool = resolver.resolve(None, &call.name).unwrap();
    tool.call(&call_context(&env, &call.name), call.args).await.unwrap();
    let read = env.files.read(env.io.interactive, env.cwd.join("café.txt"), ReadRange::default()).await.unwrap();
    assert_eq!(read.bytes, b"reviewed");
}

/// No sleeps or races: change the filesystem after the hook has answered, before the authorized write runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_keeps_the_operation_its_hooks_allowed_even_without_a_rewrite() {
    let (_, resolver) = foreign_tools();
    for matcher in ["edit", "apply_patch"] {
        for mode in ["allow", "legacy", "predicate", "echo_patch", "alias", "unmatched", "no_hooks"] {
            if mode == "echo_patch" && matcher != "apply_patch" {
                continue;
            }
            for exists in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let env = file_env(dir.path());
                let file = env.cwd.join("a.txt");
                let path = dir.path().join("a.txt");
                if exists {
                    write_file(&path, b"before").await;
                }
                let mut reply = json!({"permissionDecision":"allow"});
                if mode == "alias" {
                    reply["updatedToolName"] = json!("create_file");
                }
                if mode == "echo_patch" {
                    let (kind, op) = if exists { ("Update", "overwrite") } else { ("Add", "create") };
                    reply["updatedInput"] = json!({"file_path":"a.txt","new_string":"given\n","op":op,
                    "patch":format!("*** Begin Patch\n*** {kind} File: a.txt\n+given\n*** End Patch")});
                }
                let output = json!({"hookSpecificOutput":reply});
                let mut handler = json!({"type":"command","command":"echo","args":[output.to_string()]});
                if mode == "unmatched" {
                    handler["if"] = json!("*(other.txt)");
                }
                let config = match mode {
                    "legacy" => json!({"toolBefore":[{"tool":matcher,"action":"allow"}]}),
                    "predicate" => {
                        let opposite = if exists { if matcher == "edit" { r#""old_string":"""# } else { "Add File" } } else { "overwrite" };
                        json!({"toolBefore":[{"tool":matcher,"action":"deny","contains":opposite}]})
                    }
                    "no_hooks" => json!({}),
                    _ => json!({"hooks":{"PreToolUse":[{"matcher":matcher,"hooks":[handler]}]}}),
                };
                write_file(&dir.path().join("hooks.json"), config.to_string().as_bytes()).await;
                let bus = HookBus::new(dir.path().to_owned(), env.io.maintenance, env.processes.clone(), None, None, None);
                let policy = policy().with_hook(Arc::new(BusPreToolHook::new(bus, Arc::new(|_| HookCommon::default()))));
                let given = json!({"path":"a.txt","content":"given\n"});
                let (answer, _) = authorized(&policy, &resolver, &SessionSurface::default(), &SessionFacts::default(), dir.path(), "write", given).await;
                let call = answer.unwrap();
                if exists {
                    env.files.remove(env.io.durability, file.clone(), false).await.unwrap();
                } else {
                    write_file(&path, b"other").await;
                }
                let tool = resolver.resolve(None, &call.name).unwrap();
                let result = tool.call(&call_context(&env, &call.name), call.args).await;
                let guarded = !matches!(mode, "no_hooks" | "unmatched");
                assert_eq!(result.is_err(), guarded, "{matcher} {mode} existed={exists}: {result:?}");
                let read = env.files.read(env.io.interactive, file, ReadRange::default()).await;
                if guarded && exists {
                    assert_eq!(read.unwrap_err().kind, mixdog_core_api::domain::fs::FsErrorKind::NotFound);
                } else {
                    assert_eq!(read.unwrap().bytes, if guarded { b"other".as_slice() } else { b"given\n" });
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hook_rewriting_an_overwrite_still_requires_an_existing_target() {
    let (_, resolver) = foreign_tools();
    for (target, remove, text) in [("a.txt", false, "safe\r\ntext"), ("a.txt", true, "safe"), ("a.txt", true, "given"), ("missing/b.txt", false, "safe")] {
        let dir = tempfile::tempdir().unwrap();
        let rule = json!({"tool":"edit", "action":"modify", "patch":{"file_path":target, "new_string":text}});
        write_file(&dir.path().join("hooks.json"), json!({"toolBefore":[rule]}).to_string().as_bytes()).await;
        write_file(&dir.path().join("a.txt"), b"original\n").await;
        let env = file_env(dir.path());
        let bus = HookBus::new(dir.path().to_path_buf(), env.io.maintenance, env.processes.clone(), None, None, None);
        let policy = policy().with_hook(Arc::new(BusPreToolHook::new(bus, Arc::new(|_| HookCommon::default()))));
        let given = json!({"path":"a.txt","contents":"given"});
        let (answer, _) = authorized(&policy, &resolver, &SessionSurface::default(), &SessionFacts::default(), dir.path(), "create_file", given).await;
        let call = answer.unwrap();
        if remove {
            env.files.remove(env.io.durability, env.cwd.join("a.txt"), false).await.unwrap();
        }
        let tool = resolver.resolve(None, &call.name).unwrap();
        let result = tool.call(&call_context(&env, &call.name), call.args).await;
        if remove || target != "a.txt" {
            assert!(matches!(result.unwrap_err().code, ToolErrorCode::NotFound { .. }));
            for path in [target, "missing"] {
                let err = env.files.stat(env.io.interactive, env.cwd.join(path)).await.unwrap_err();
                assert_eq!(err.kind, mixdog_core_api::domain::fs::FsErrorKind::NotFound);
            }
        } else {
            result.unwrap();
            let read = env.files.read(env.io.interactive, env.cwd.join(target), ReadRange::default()).await.unwrap();
            assert_eq!(read.bytes, text.as_bytes());
        }
    }
}

/// An exact tool name wins over another tool's alias, even for a hook's destination.
#[tokio::test(flavor = "multi_thread")]
async fn a_hook_redirect_uses_the_session_resolver_for_colliding_names() {
    let (mut pool, _) = foreign_tools();
    let dir = tempfile::tempdir().unwrap();
    let rule = json!({"tool":"shell", "action":"modify", "updatedToolName":"terminal"});
    write_file(&dir.path().join("hooks.json"), json!({"toolBefore":[rule]}).to_string().as_bytes()).await;
    let env = tool_env();
    let bus = HookBus::new(dir.path().to_path_buf(), env.io.maintenance, env.processes.clone(), None, None, None);
    let policy = policy().with_hook(Arc::new(BusPreToolHook::new(bus, Arc::new(|_| HookCommon::default()))));
    let given = json!({"command":"ls", "description":"only on run"});
    for separate in [false, true] {
        if separate {
            pool.push(named_tool("terminal", &[]));
        }
        let resolver = McpAwareResolver::new(pool.clone(), empty_hub());
        let (answer, _) = authorized(&policy, &resolver, &SessionSurface::default(), &SessionFacts::default(), dir.path(), "run", given.clone()).await;
        let call = answer.unwrap();
        assert_eq!(call.name, "terminal");
        assert_eq!(call.args.get("description").is_none(), separate);
    }
}

/// A session's tool set answers to a tool's aliases in any case, and the policy judges the tool it finds: both find the same.
#[tokio::test(flavor = "multi_thread")]
async fn the_resolver_and_a_sessions_tool_set_find_the_same_tool_for_every_spelling_of_an_alias() {
    let (mut pool, _) = foreign_tools();
    // An alias that differs from another tool's alias, or from its name, in case alone.
    pool.extend([named_tool("exact", &["RunCommand"]), named_tool("Terminal", &["WRITE"])]);
    let resolver = McpAwareResolver::new(pool.clone(), empty_hub());
    let set = ToolSet::new(pool.clone());
    for alias in pool.iter().flat_map(|tool| &tool.spec().aliases) {
        let capitalized = format!("{}{}", alias[..1].to_uppercase(), &alias[1..]);
        for spelled in [alias.clone(), alias.to_uppercase(), capitalized] {
            let runs = set.get(&spelled).expect("a tool of the set").spec().name.clone();
            assert_eq!(resolver.resolve(None, &spelled).map(|tool| tool.spec().name.clone()), Some(runs), "{spelled}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bots_command_that_posts_asks_however_its_tool_is_spelled() {
    let (_, resolver) = foreign_tools();
    let bot = SessionFacts { agent_id: "ann".into(), acting_bot: Some("ann".into()), ..SessionFacts::default() };
    for name in ["run", "runcommand", "RunCommand", "Terminal", "RUN_TERMINAL_CMD"] {
        assert_eq!(judged(&resolver, &SessionSurface::default(), &bot, name).await.1, 1, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_edits_no_files_is_refused_the_file_tools_however_they_are_spelled() {
    let (pool, resolver) = foreign_tools();
    let surface = SessionSurface { disallowed: file_write_tool_names(&pool), agent_owned: true, ..SessionSurface::default() };
    for name in ["write", "create_file", "CreateFile", "Str_Replace", "SEARCH_REPLACE"] {
        let (answer, asked) = judged(&resolver, &surface, &SessionFacts::default(), name).await;
        assert!(answer.expect_err(name).contains("its definition allows no file edits"), "{name}");
        assert_eq!(asked, 0, "{name}");
    }
}

struct Runs(Option<GateRun>);
#[async_trait]
impl UnattendedRuns for Runs {
    async fn run_of(&self, thread: &ThreadId) -> Option<GateRun> {
        (thread.as_str() == "sess_task").then(|| self.0.clone()).flatten()
    }
}

struct Contacts;
#[async_trait::async_trait]
impl ContactBots for Contacts {
    async fn is_contact_bot(&self, agent_id: &str) -> bool {
        agent_id == "ann"
    }
}

struct AllowAll(bool);
impl AllowAllActions for AllowAll {
    fn allow_all_actions(&self) -> bool {
        self.0
    }
}

/// The gate's connector account is the hub's choice among the connector's accounts (`resolveMcpToolAccount`).
#[tokio::test(flavor = "multi_thread")]
async fn the_gate_env_binds_a_connector_call_to_the_hubs_account_choice() {
    use mixdog_mcp::McpServerConfig;
    use mixdog_mcp::connector_accounts::AccountHealth;
    use mixdog_mcp::connector_accounts::AccountReport;
    use mixdog_mcp::connector_accounts::AccountSeed;
    use mixdog_mcp::connector_accounts::ConnectorAccounts;

    let tokens = mixdog_rt::testing::tokens();
    let dir = tempfile::tempdir().unwrap();
    let hub = empty_hub();
    // The server never starts (no such program), but it is known: a call resolves to it.
    let missing = dir.path().join("no-such-program");
    hub.apply(vec![McpServerConfig::from_entry("linear", &json!({"command": missing.to_string_lossy()}), &std::env::vars().collect()).unwrap()]);
    let seeds = [("linear", "a@example.com"), ("linear-2", "b@example.com")]
        .map(|(name, email)| AccountSeed { name: name.to_owned(), id: format!("{name}|{email}"), email: email.to_owned() })
        .to_vec();
    let accounts = ConnectorAccounts::new("linear", seeds, Arc::new(AccountHealth::default()), dir.path().to_path_buf(), tokens.maintenance_io).unwrap();
    for name in ["linear", "linear-2"] {
        accounts.note_tools(name, vec!["search".to_owned()]);
        accounts.record(name, &AccountReport::default());
    }
    accounts.set_listed(vec!["search".to_owned()]);
    hub.set_connector_accounts("linear", accounts);

    let run = GateRun { kind: RunKind::Schedule, agent_id: "ann".to_owned() };
    let env = HostGateEnv::new(Arc::new(Runs(Some(run))), Arc::new(Contacts), Arc::new(AllowAll(true)), hub);
    let header = Header::new();
    let bound = |args: Value| {
        let call = GateCall::new("mcp__linear__search", args);
        let (env, header) = (&env, &header);
        async move { env.connector_account(&ThreadId::from("sess_a"), header, &call).await }
    };
    // The account the call names; without one, the connector's default.
    let named = bound(json!({"account": "linear-2"})).await.unwrap().unwrap();
    assert_eq!((named.name.as_str(), named.label.as_str()), ("linear-2", "b@example.com"));
    let default = bound(json!({})).await.unwrap().unwrap();
    assert_eq!((default.name.as_str(), default.label.as_str()), ("linear", "a@example.com"));
    // An account that does not exist is the refusal, with the usable ones listed.
    let refusal = bound(json!({"account": "nobody"})).await.unwrap_err();
    assert_eq!(refusal, "No connected Linear account is \"nobody\". Usable Linear accounts: a@example.com, b@example.com. Pass one as `account`.");
    // A session of another MCP scope has none of this scope's accounts (`resolveMcpToolAccount` reads its `scopeId`).
    let mut elsewhere = Header::new();
    elsewhere.insert("mcpScopeId".to_owned(), json!("agent-runtime-7"));
    let search = GateCall::new("mcp__linear__search", json!({}));
    assert_eq!(env.connector_account(&ThreadId::from("sess_a"), &elsewhere, &search).await, Ok(None));
    // A tool of a server the hub does not know is bound to nothing.
    let other = GateCall::new("mcp__other__search", json!({}));
    assert_eq!(env.connector_account(&ThreadId::from("sess_a"), &header, &other).await, Ok(None));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_gate_env_takes_the_run_the_contact_bots_and_allow_all_from_their_owners() {
    let run = GateRun { kind: RunKind::Schedule, agent_id: "ann".to_owned() };
    let env = HostGateEnv::new(Arc::new(Runs(Some(run.clone()))), Arc::new(Contacts), Arc::new(AllowAll(true)), empty_hub());
    assert_eq!(env.run_of(&ThreadId::from("sess_task")).await, Some(run));
    assert_eq!(env.run_of(&ThreadId::from("sess_a")).await, None);
    assert!(env.is_contact_bot("ann").await && !env.is_contact_bot("bob").await);
    assert!(env.allow_all_actions());
}

/// "Allow all actions" is on only when the stored option is `true` (`developerOptionEnabledStrict`).
/// Writes `body` to `path` (parent directories made) as a durability-lane job.
async fn write_file(path: &Path, body: &[u8]) {
    use mixdog_rt::LaneToken;
    let (path, body) = (path.to_owned(), body.to_vec());
    mixdog_rt::testing::tokens()
        .durability_io
        .submit(&tokio_util::sync::CancellationToken::new(), move |lane| mixdog_statefile::write_file(lane, &path, &body, &mixdog_statefile::Opts::default()))
        .unwrap()
        .await
        .unwrap()
        .unwrap();
}

/// `std::fs::remove_dir_all(path).unwrap()` as a durability-lane job.
async fn remove_dir_all(path: &Path) {
    use mixdog_rt::LaneToken;
    let path = path.to_owned();
    mixdog_rt::testing::tokens()
        .durability_io
        .submit(&tokio_util::sync::CancellationToken::new(), move |lane| mixdog_statefile::remove_dir_all(lane, &path))
        .unwrap()
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn allow_all_actions_is_on_only_for_a_stored_true() {
    use mixdog_core_api::mock::MockStatePublisher;
    use mixdog_core_config::config::Config;
    use mixdog_core_config::config::ConfigLanes;

    let tokens = mixdog_rt::testing::tokens();
    let dir = tempfile::tempdir().unwrap();
    for (index, (stored, expected)) in [
        (json!({"agent": {"developer": {"allowAllActions": true}}}), true),
        (json!({"agent": {"developer": {"allowAllActions": "true"}}}), false),
        (json!({"agent": {"developer": {"allowAllActions": false}}}), false),
        (json!({"agent": {"developer": {}}}), false),
        (json!({"agent": {}}), false),
    ]
    .into_iter()
    .enumerate()
    {
        let path = dir.path().join(format!("config-{index}.json"));
        write_file(&path, &serde_json::to_vec(&stored).unwrap()).await;
        let lanes = ConfigLanes { read: tokens.interactive_io, write: tokens.durability_io };
        let (config, _) = Config::open(path, Arc::new(MockStatePublisher::default()), lanes).await.unwrap();
        assert_eq!(ConfigAllowAll(config).allow_all_actions(), expected, "{stored}");
    }
}

/// `developerOptionEnabledStrict`: the answer is the file's, not the document the core loaded. A file deleted or damaged after
/// the open, and an edit not reloaded yet, are off; the loaded document still says on.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::disallowed_methods, reason = "test setup: removes the file the gate reads")]
async fn allow_all_actions_fails_closed_on_what_the_file_holds_now() {
    use mixdog_core_api::mock::MockStatePublisher;
    use mixdog_core_config::config::Config;
    use mixdog_core_config::config::ConfigLanes;

    let tokens = mixdog_rt::testing::tokens();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mixdog-config.json");
    let on = serde_json::to_vec(&json!({"agent": {"developer": {"allowAllActions": true}}})).unwrap();
    write_file(&path, &on).await;
    let lanes = ConfigLanes { read: tokens.interactive_io, write: tokens.durability_io };
    let (config, _) = Config::open(path.clone(), Arc::new(MockStatePublisher::default()), lanes).await.unwrap();
    let gate = ConfigAllowAll(config.clone());
    assert!(gate.allow_all_actions());
    assert!(config.agent()["developer"]["allowAllActions"] == json!(true));
    for (what, bytes) in [
        ("an edit that turned it off", Some(serde_json::to_vec(&json!({"agent": {"developer": {"allowAllActions": false}}})).unwrap())),
        ("a damaged file", Some(b"{\"agent\": {\"developer\": {\"allowAllActions\": tr".to_vec())),
        ("a file that is not an object", Some(b"[]".to_vec())),
        ("a missing file", None),
    ] {
        write_file(&path, &on).await;
        assert!(gate.allow_all_actions(), "{what}: on again");
        match bytes {
            Some(bytes) => write_file(&path, &bytes).await,
            None => std::fs::remove_file(&path).unwrap(),
        }
        assert!(!gate.allow_all_actions(), "{what}");
        assert!(config.agent()["developer"]["allowAllActions"] == json!(true), "{what}: the loaded document is not what the gate reads");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_skill_listing_answers_from_the_catalog() {
    use mixdog_mcp::skill_catalog::SkillSettings;
    use mixdog_mcp::skill_catalog::SkillSettingsSource;
    use mixdog_mcp::skills::SkillRoot;
    use mixdog_mcp::skills::SkillSource;
    use mixdog_mcp::skills_watch::SkillsWatch;

    struct NoSettings;
    impl SkillSettingsSource for NoSettings {
        fn current(&self) -> SkillSettings {
            SkillSettings::default()
        }
    }

    let tokens = mixdog_rt::testing::tokens();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("skills");
    write_file(&root.join("alpha").join("SKILL.md"), b"---\nname: alpha\ndescription: Use when alpha.\n---\n\nbody\n").await;
    let skill_root = SkillRoot { dir: root, source: SkillSource::Global, plugin: None };
    let catalog = SkillCatalog::new(
        dir.path().to_path_buf(),
        tokens.maintenance_io,
        Arc::new(move |_lane| vec![skill_root.clone()]),
        Arc::new(NoSettings),
        &SkillsWatch::new(),
    );
    let listed = CatalogSkillsListed(Arc::clone(&catalog));
    // A cold start collects before it answers.
    assert_eq!(listed.any_for(dir.path()).await, Ok(true));
    // A skill added since, after invalidation, is listed on the very next read.
    remove_dir_all(&dir.path().join("skills").join("alpha")).await;
    catalog.invalidate();
    assert_eq!(listed.any_for(dir.path()).await, Ok(false));
    write_file(&dir.path().join("skills").join("beta").join("SKILL.md"), b"---\nname: beta\ndescription: Use when beta.\n---\n\nbody\n").await;
    catalog.invalidate();
    assert_eq!(listed.any_for(dir.path()).await, Ok(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_post_tool_dispatch_asks_the_bus_with_the_sessions_common_fields() {
    let tokens = mixdog_rt::testing::tokens();
    let dir = tempfile::tempdir().unwrap();
    let bus = HookBus::new(dir.path().to_path_buf(), tokens.maintenance_io, Arc::new(MockProcessManager::default()), None, None, None);
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&asked);
    let dispatch = BusPostToolDispatch::new(
        bus,
        Arc::new(move |session: &str| {
            assert_eq!(session, "s1");
            counter.fetch_add(1, Ordering::SeqCst);
            HookCommon::default()
        }),
    );
    let event = PostToolEvent {
        call_id: "c1".to_owned(),
        name: "edit".to_owned(),
        args: json!({"file_path": "a"}),
        cwd: dir.path().to_string_lossy().into_owned(),
        session_id: "s1".to_owned(),
        result: "ok".to_owned(),
    };
    // No hooks are configured: nothing replaces the result and nothing blocks.
    assert_eq!(dispatch.post_tool(&event).await, PostToolAnswer::default());
    dispatch.post_failure(&event).await;
    let decision = dispatch.post_batch("s1", &event.cwd, 2).await.expect("a batch with calls is dispatched");
    assert!(!decision.blocked);
    assert!(dispatch.post_batch("s1", &event.cwd, 0).await.is_none());
    // Every dispatch reads the session's common fields first (an empty batch included).
    assert_eq!(asked.load(Ordering::SeqCst), 4);
}

/// The live settings gates bound to the env are read at every call: a switch flipped between two reads shows in the second,
/// and an env nothing is bound to switches nothing off.
#[test]
fn the_env_reads_the_live_settings_gates_at_each_use() {
    struct Moving(std::sync::Mutex<Vec<String>>);
    impl mixdog_core::run_host::mcp_seams::SettingGates for Moving {
        fn setting_denied(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }
    let env = HostGateEnv::new(Arc::new(Runs(None)), Arc::new(Contacts), Arc::new(AllowAll(false)), empty_hub());
    assert!(env.live_setting_denied().is_empty(), "nothing bound");
    let gates = Arc::new(Moving(std::sync::Mutex::new(Vec::new())));
    assert!(env.bind_feature_gates(gates.clone()));
    assert!(env.live_setting_denied().is_empty());
    gates.0.lock().unwrap().push("git".to_owned());
    assert_eq!(env.live_setting_denied(), ["git"]);
}

/// The skills installed and what the `Skill` tool answers for the ones a test loads.
fn golden() -> Value {
    json!({
        "available": ["a", "alpha", "beta-two", "path", "pptx", "skill-1", "skill-2", "skill-3", "skill-4", "skill-5", "skill-6", "x1", "image", "setup"],
        "answers": {
            "alpha": { "result": "Loaded skill: alpha", "bodies": ["<skill>\n<name>alpha</name>\nBody of alpha\n</skill>"] },
            "pptx": "Loaded built-in skill: pptx",
            "beta-two": "Error: skill \"beta-two\" not found",
            "path": "Error: skill \"path\" is turned off",
            "a": { "result": "Loaded skill: a (already active; instructions unchanged \u{2014} follow them without calling Skill again)", "bodies": [] },
            "x1": { "result": "Loaded skill: x1", "bodies": ["<skill>\n<name>x1</name>\nBody of x1\n</skill>", "second"] },
        },
    })
}
fn selector(golden: &Value, deny: Option<&str>, fail: bool) -> (ExplicitSkillSelector, Arc<SkillTool>) {
    let available = golden["available"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_owned()).collect();
    let tool = Arc::new(SkillTool {
        spec: ToolSpec {
            name: "Skill".to_owned(),
            title: None,
            trigger: None,
            public: true,
            aliases: Vec::new(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
            annotations: ToolAnnotations::default(),
            parallel_safe: true,
            exclusive_with: Vec::new(),
        },
        answers: golden["answers"].clone(),
        calls: Mutex::new(Vec::new()),
    });
    let selector = ExplicitSkillSelector::new(
        Arc::new(Names { available, fail }),
        tool.clone(),
        Arc::new(Gate { deny: deny.map(str::to_owned) }),
        tool_env(),
        CancellationToken::new(),
    );
    (selector, tool)
}
#[tokio::test(flavor = "multi_thread")]
async fn explicit_selection_loads_each_mentioned_skill_and_adds_its_result_and_body_to_the_transcript() {
    let golden = golden();
    let skill_context =
        |result: &str| (format!("<system-reminder>\nExplicit skill selection result:\n{result}\n</system-reminder>"), json!({ "source": "skill-context" }));
    let body = |name: &str| (format!("<skill>\n<name>{name}</name>\nBody of {name}\n</skill>"), json!("skill"));
    let second = || ("second".to_owned(), json!("skill"));
    let cases: Vec<(Value, Vec<&str>, Vec<&str>, Vec<(String, Value)>)> = vec![
        (json!("$alpha"), vec!["alpha"], vec!["alpha"], vec![skill_context("Loaded skill: alpha"), body("alpha")]),
        (json!("$pptx"), vec!["pptx"], vec!["pptx"], vec![skill_context("Loaded built-in skill: pptx")]),
        (json!("$beta-two"), vec!["beta-two"], vec![], vec![skill_context("Error: skill \"beta-two\" not found")]),
        (json!("$path"), vec![], vec![], vec![]),
        (json!("nothing selected here"), vec![], vec![], vec![]),
        (json!("$x1"), vec!["x1"], vec!["x1"], vec![skill_context("Loaded skill: x1"), body("x1"), second()]),
        (
            json!("Skill: \"pptx\"\n\nuse $alpha then $pptx"),
            vec!["pptx", "alpha"],
            vec!["pptx", "alpha"],
            vec![skill_context("Loaded built-in skill: pptx"), skill_context("Loaded skill: alpha"), body("alpha")],
        ),
        (
            json!([{ "type": "text", "text": "Skill: \"alpha\"\n\nrun" }, { "type": "text", "text": "$x1" }]),
            vec!["alpha", "x1"],
            vec!["alpha", "x1"],
            vec![skill_context("Loaded skill: alpha"), body("alpha"), skill_context("Loaded skill: x1"), body("x1"), second()],
        ),
    ];
    for (prompt, calls, applied, messages) in cases {
        let label = format!("{prompt}");
        let (selector, tool) = selector(&golden, None, false);
        let mut transcript = Vec::new();
        let got_applied = selector.select(&content_of(&prompt), true, true, &mut transcript).await;
        assert_eq!(*tool.calls.lock().unwrap(), calls, "{label}: skills loaded");
        assert_eq!(got_applied, applied, "{label}: skills applied");
        let got: Vec<(String, Value)> = transcript.iter().map(shown).collect();
        assert_eq!(got, messages, "{label}: transcript");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_more_than_five_skills_are_loaded_for_one_prompt() {
    let golden = golden();
    let (selector, tool) = selector(&golden, None, false);
    let mut transcript = Vec::new();
    let applied = selector.select(&Content::Text("$skill-1 $skill-2 $skill-3 $skill-4 $skill-5 $skill-6".to_owned().into()), true, true, &mut transcript).await;
    assert_eq!(applied, ["skill-1", "skill-2", "skill-3", "skill-4", "skill-5"]);
    assert_eq!(tool.calls.lock().unwrap().len(), 5);
}

/// A native tool-search provider's Skill result (`{"nativeToolSearch": ..}`) is a paired call and result carrying the
/// deferred tools, never the raw payload as text, and its summary says the skill loaded (`prepareExplicitSkills`).
#[tokio::test(flavor = "multi_thread")]
async fn a_native_tool_search_skill_result_loads_the_deferred_tools() {
    let mut golden = golden();
    let payload = json!({"nativeToolSearch": {"provider": "openai", "toolReferences": ["mcp__x__y"], "summary": "Loaded skill: alpha"}}).to_string();
    golden["answers"] = json!({ "alpha": payload });
    let (selector, _) = selector(&golden, None, false);
    let mut transcript = Vec::new();
    let applied = selector.select(&Content::Text("$alpha".to_owned().into()), true, true, &mut transcript).await;
    assert_eq!(applied, ["alpha"]);
    assert_eq!(transcript.len(), 2);
    assert_eq!(transcript[0].message.tool_calls[0].name, "Skill");
    let result = &transcript[1];
    assert_eq!(result.message.content, Content::Text("Loaded skill: alpha".to_owned().into()));
    let native = result.message.native_tool_search.as_ref().expect("the payload rides the result");
    assert_eq!(native["toolReferences"], json!(["mcp__x__y"]));
    assert_ne!(transcript[0].message.tool_calls[0].id, "skill-selection-0");

    // Once the history defines those tools, a later selection is the summary as a reminder (`nativeDefinitionsPresent`).
    let applied = selector.select(&Content::Text("$alpha".to_owned().into()), true, true, &mut transcript).await;
    assert_eq!(applied, ["alpha"]);
    assert_eq!(transcript.len(), 3);
    assert_eq!(
        transcript[2].message.content,
        Content::Text(
            ("<system-reminder>
Explicit skill selection result:
Loaded skill: alpha
</system-reminder>"
                .to_owned())
            .into()
        )
    );
}
/// `selection`, when given (even empty), is read instead of the prompt (`prepareExplicitSkills`).
#[tokio::test(flavor = "multi_thread")]
async fn a_trusted_selection_replaces_the_prompt_even_when_empty() {
    let golden = golden();
    let (selector, tool) = selector(&golden, None, false);
    let selector = selector.with_selection(Some("$alpha".to_owned()));
    let mut transcript = Vec::new();
    selector.select(&Content::Text("no mention here".to_owned().into()), true, true, &mut transcript).await;
    assert_eq!(*tool.calls.lock().unwrap(), ["alpha"]);

    let (selector, tool) = self::selector(&golden, None, false);
    let selector = selector.with_selection(Some(String::new()));
    let mut transcript = Vec::new();
    selector.select(&Content::Text("$alpha".to_owned().into()), true, true, &mut transcript).await;
    assert!(transcript.is_empty() && tool.calls.lock().unwrap().is_empty());
}
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_cannot_call_skill_selects_nothing() {
    let golden = golden();
    let (selector, tool) = selector(&golden, Some("Skill is not available here"), false);
    let mut transcript = Vec::new();
    selector.select(&Content::Text("$alpha".to_owned().into()), false, true, &mut transcript).await;
    assert!(transcript.is_empty() && tool.calls.lock().unwrap().is_empty());
}
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_catalog_selects_nothing() {
    let golden = golden();
    let (selector, tool) = selector(&golden, None, true);
    let mut transcript = Vec::new();
    selector.select(&Content::Text("$alpha".to_owned().into()), false, true, &mut transcript).await;
    assert!(transcript.is_empty() && tool.calls.lock().unwrap().is_empty());
}
/// `appendSkillUpdateNotices` (`skill-update-notice.mjs`) over the real skill catalog: a turn's selector compares the body
/// the transcript holds with what the Skill tool would deliver at the folder now, and tells each change of state once: the
/// file edited, the skill removed, the skill back unchanged.
#[tokio::test(flavor = "multi_thread")]
async fn a_loaded_skills_changes_are_announced_from_the_catalog() {
    use mixdog_core::run_host::mcp_seams::SkillDeliveries;
    use mixdog_mcp::skill_catalog::SkillSettings;
    use mixdog_mcp::skill_catalog::SkillSettingsSource;
    use mixdog_mcp::skills::SkillRoot;
    use mixdog_mcp::skills::SkillSource;
    use mixdog_mcp::skills_watch::SkillsWatch;

    struct NoSettings;
    impl SkillSettingsSource for NoSettings {
        fn current(&self) -> SkillSettings {
            SkillSettings::default()
        }
    }

    const V1: &[u8] = b"---\nname: alpha\ndescription: Use when alpha.\n---\n\nbody one\n";
    const V2: &[u8] = b"---\nname: alpha\ndescription: Use when alpha.\n---\n\nbody two\n";
    let tokens = mixdog_rt::testing::tokens();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("skills").join("alpha").join("SKILL.md");
    write_file(&file, V1).await;
    let skill_root = SkillRoot { dir: dir.path().join("skills"), source: SkillSource::Global, plugin: None };
    let catalog = SkillCatalog::new(
        dir.path().to_path_buf(),
        tokens.maintenance_io,
        Arc::new(move |_lane| vec![skill_root.clone()]),
        Arc::new(NoSettings),
        &SkillsWatch::new(),
    );
    let env = tool_env();
    let cwd = env.cwd.as_path().to_path_buf();
    let (selector, _tool) = selector(&golden(), None, false);
    let selector = selector.with_deliveries(Some(catalog.clone() as Arc<dyn SkillDeliveries>));

    // The body the Skill tool delivered when the skill was loaded.
    let loaded = catalog.delivery("alpha", &cwd).await.expect("the catalog reads").expect("alpha loads");
    assert!(loaded.starts_with("<skill>\n<name>alpha</name>\n") && loaded.contains("body one"), "{loaded}");
    let mut transcript = vec![AgentMessage::user("hi"), AgentMessage::sourced(Source::Skill, loaded)];
    async fn told_in(selector: &ExplicitSkillSelector, transcript: &mut Vec<AgentMessage>) -> Vec<Value> {
        let notices = selector.update_notices(transcript).await;
        let rows: Vec<Value> = notices.iter().map(mixdog_agent::message_row::row_of).collect();
        transcript.extend(notices);
        rows
    }
    assert!(told_in(&selector, &mut transcript).await.is_empty(), "the loaded body is current");

    write_file(&file, V2).await;
    catalog.invalidate();
    let told = told_in(&selector, &mut transcript).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(
        told[0]["content"],
        json!("[mixdog-runtime] Skill \"alpha\" was updated since it was loaded. Reload it with the Skill tool before relying on it.")
    );
    assert_eq!(told[0]["meta"]["source"], json!("skill-update-notice"));
    assert_eq!(told[0]["meta"]["skill"], json!("alpha"));
    assert_eq!(told[0]["meta"]["version"].as_str().map(str::len), Some(16), "{told:?}");
    assert!(told_in(&selector, &mut transcript).await.is_empty(), "told once");

    remove_dir_all(&dir.path().join("skills").join("alpha")).await;
    catalog.invalidate();
    let told = told_in(&selector, &mut transcript).await;
    assert_eq!(
        told,
        [json!({
            "role": "user",
            "content": "[mixdog-runtime] Skill \"alpha\" is no longer available in this session (switched off, removed, or outside this project's scope). Do not rely on its instructions.",
            "meta": { "source": "skill-update-notice", "synthetic": true, "skill": "alpha", "version": "unavailable" },
        })]
    );
    assert!(told_in(&selector, &mut transcript).await.is_empty(), "told once");

    write_file(&file, V1).await;
    catalog.invalidate();
    let told = told_in(&selector, &mut transcript).await;
    assert_eq!(
        told,
        [json!({
            "role": "user",
            "content": "[mixdog-runtime] Skill \"alpha\" is available again, unchanged; its loaded instructions apply again.",
            "meta": { "source": "skill-update-notice", "synthetic": true, "skill": "alpha", "version": "current" },
        })]
    );
    assert!(told_in(&selector, &mut transcript).await.is_empty());
}

/// A skill whose SKILL.md sets `disable-model-invocation: true` is missing from the model's skill list, its name and text with
/// it; the model's own call and a message the person did not type (another agent's, the runtime's) naming it are refused with
/// the reason, while the user's explicit selection in a message they typed loads it through the real `Skill` tool, after which
/// the model may reload it in that conversation. An unmarked skill is listed as before.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_only_skill_loads_only_on_the_users_explicit_invocation() {
    use mixdog_core::run_host::prompt_rebuild::CatalogPromptSkills;
    use mixdog_core::run_host::prompt_rebuild::PromptSkills;
    use mixdog_mcp::skill_catalog::SkillSettings;
    use mixdog_mcp::skill_catalog::SkillSettingsSource;
    use mixdog_mcp::skill_deps::SkillToolDependencies;
    use mixdog_mcp::skill_port::CatalogSkillPort;
    use mixdog_mcp::skill_port::DeferredToolArm;
    use mixdog_mcp::skill_port::TranscriptTexts;
    use mixdog_mcp::skill_port::UserInvocations;
    use mixdog_mcp::skills::SkillRoot;
    use mixdog_mcp::skills::SkillSource;
    use mixdog_mcp::skills_watch::SkillsWatch;
    use mixdog_tools::orch::skill::ArmNotice;
    use mixdog_tools::orch::util::PortError;

    struct NoSettings;
    impl SkillSettingsSource for NoSettings {
        fn current(&self) -> SkillSettings {
            SkillSettings::default()
        }
    }
    struct NoArm;
    #[async_trait]
    impl DeferredToolArm for NoArm {
        async fn arm(&self, _: &ThreadId, _: &SkillToolDependencies) -> Result<ArmNotice, PortError> {
            Ok(ArmNotice::default())
        }
    }
    struct NoTranscript;
    #[async_trait]
    impl TranscriptTexts for NoTranscript {
        async fn user_texts(&self, _: &ThreadId) -> Result<Vec<String>, PortError> {
            Ok(Vec::new())
        }
    }
    #[derive(Default)]
    struct Invoked(std::sync::Mutex<Vec<String>>);
    #[async_trait]
    impl UserInvocations for Invoked {
        async fn invoked(&self, _: &ThreadId) -> Result<Vec<String>, PortError> {
            Ok(self.0.lock().unwrap().clone())
        }
        async fn record(&self, _: &ThreadId, name: &str, _: &mixdog_protocol::TurnId) -> Result<(), PortError> {
            self.0.lock().unwrap().push(name.to_owned());
            Ok(())
        }
    }

    let tokens = mixdog_rt::testing::tokens();
    let dir = tempfile::tempdir().unwrap();
    let skills = dir.path().join("skills");
    write_file(
        &skills.join("deploy").join("SKILL.md"),
        b"---\nname: deploy\ndescription: Ships the release.\ndisable-model-invocation: true\n---\n\nShip it.\n",
    )
    .await;
    write_file(&skills.join("lint").join("SKILL.md"), b"---\nname: lint\ndescription: Checks the style.\n---\n\nLint it.\n").await;
    let skill_root = SkillRoot { dir: skills, source: SkillSource::Global, plugin: None };
    let catalog = SkillCatalog::new(
        dir.path().to_path_buf(),
        tokens.maintenance_io,
        Arc::new(move |_lane| vec![skill_root.clone()]),
        Arc::new(NoSettings),
        &SkillsWatch::new(),
    );
    let env = tool_env();
    let manifest = CatalogPromptSkills(catalog.clone()).manifest(&env.cwd.as_path().to_string_lossy()).await.unwrap();
    assert!(manifest.contains("- lint: Checks the style.") && !manifest.contains("deploy") && !manifest.contains("Ships the release"), "{manifest}");

    let port = Arc::new(CatalogSkillPort::new(catalog.clone(), Arc::new(NoArm), Arc::new(NoTranscript), Arc::new(Invoked::default())));
    let tool: Arc<dyn Tool> = Arc::new(mixdog_tools::orch::skill::SkillTool::new(port));
    let selector = ExplicitSkillSelector::new(catalog.clone(), tool.clone(), Arc::new(Gate { deny: None }), tool_env(), CancellationToken::new());
    let refusal = "Error: skill \"deploy\" runs only when the user invokes it";
    let model_call = call_context(&env, "Skill");
    assert_eq!(tool.call(&model_call, json!({"name": "deploy"})).await.expect_err("refused").message_for_model, refusal);
    assert!(tool.call(&model_call, json!({"name": "lint"})).await.is_ok(), "an unmarked skill loads for the model");

    let mut transcript = Vec::new();
    assert!(selector.select(&Content::Text("use $deploy".to_owned().into()), true, false, &mut transcript).await.is_empty());
    assert!(transcript.iter().any(|message| message.text().contains(refusal)), "a message the person did not type does not invoke it");

    let mut transcript = Vec::new();
    let applied = selector.select(&Content::Text("Skill: \"deploy\"\n\nship it".to_owned().into()), true, true, &mut transcript).await;
    assert_eq!(applied, ["deploy"]);
    assert!(transcript.iter().any(|message| message.text().contains("<name>deploy</name>") && message.text().contains("Ship it.")), "the body joins the turn");
    assert!(tool.call(&model_call, json!({"name": "deploy"})).await.is_ok(), "the model reloads what the user invoked in this conversation");
}
