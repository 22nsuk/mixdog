//! The hook bus: runs the configured hook handlers for an event and folds their verdicts (Node
//! `hook-bus/`). The before-tool decision — standard `PreToolUse` handlers first (deny / ask /
//! modify), then the legacy rule file — is what the tool policy's `PreToolHook` asks for.

pub mod after;
pub mod config;
pub mod output;
pub mod rules;
pub mod runners;
pub mod session;

use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use async_trait::async_trait;
use mixdog_core_api::domain::process::ProcessManager;
use mixdog_js::js_trim;
use mixdog_rt::LaneToken;
use mixdog_rt::MaintenanceIo;
use mixdog_tools::fs::WriteIntent;
use mixdog_tools::fs::WriteTool;
use mixdog_tools::policy::surface::judged_args;
use mixdog_tools::policy::surface::judged_names;
use mixdog_tools::policy::surface::run_args;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use self::config::FastLoad;
use self::config::HookConfig;
use self::config::SourceCache;
use self::output::Aggregate;
use self::output::HandlerRun;
pub use self::output::MAX_BUFFER_BYTES;
use self::output::parse_handler_output;
use self::output::run_failure;
use self::rules::Subject;
use self::rules::Target;
use self::rules::Work;
use self::rules::if_condition_passes;
use self::runners::CommandContext;
use self::runners::CommandRunner;
use crate::hook_runner::run_target;
use crate::hooks::HookGroup;
use crate::hooks::HookHandler;
use crate::hooks::NO_MATCHER_EVENTS;
use crate::hooks::SUPPORTED_HANDLER_TYPES;
use crate::hooks::match_field;
use crate::hub::McpHub;

/// Receives the hook bus's observer events (`tool:before`, `tool:deny`, `hook:error`, …).
pub trait HookObserver: Send + Sync {
    fn emit(&self, event: &str, payload: Value);
}

/// Runs a `prompt` handler: asks a model the handler's prompt about the event payload and
/// answers its text.
#[async_trait]
pub trait PromptRunner: Send + Sync {
    async fn run(&self, prompt: &str, payload: &Value, timeout: Duration, cancel: &CancellationToken) -> Result<String, String>;
}

/// What the before-tool hooks decided.
#[derive(Clone, PartialEq, Debug)]
pub struct Outcome {
    /// `deny`, `ask`, `modify` or `allow`.
    pub action: &'static str,
    pub name: Option<String>,
    pub args: Option<Value>,
    pub reason: Option<String>,
}

type SameTool<'a> = &'a (dyn Fn(&str) -> bool + Sync);

impl Outcome {
    /// This decision with a later one on the same call: the stricter action, and the last rewrite.
    fn then(self, next: Self) -> Self {
        let rank = |action: &str| ["deny", "ask", "modify"].iter().position(|known| *known == action).unwrap_or(3);
        let (action, reason) = if rank(next.action) < rank(self.action) { (next.action, next.reason) } else { (self.action, self.reason) };
        Self { action, reason, name: next.name.or(self.name), args: next.args.or(self.args) }
    }

    /// The destination when the hook changes the name it saw.
    fn redirect_from(&self, called: &str) -> Option<&str> {
        self.name.as_deref().map(js_trim).filter(|name| !name.is_empty() && *name != called)
    }

    /// Translate the view the hook judged back to the executable call. A different
    /// tool inherits the view, while another spelling of the same tool keeps earlier changes.
    fn run_by(mut self, tool: &str, same_tool: SameTool<'_>, input: &ToolCall<'_>, told: &Value, intent: Option<WriteIntent>) -> Self {
        if self.action == "deny" {
            return self;
        }
        let judged = input.name;
        if let Some(target) = self.redirect_from(judged) {
            if !same_tool(target) {
                self.args.get_or_insert_with(|| told.clone());
                return self;
            }
        } else {
            self.name = None;
            // An explicit edit supplies its own operation, even for unchanged text.
            if let Some(args) = self.args.take().filter(|args| args.is_object() && (args != told || (tool, judged) == ("write", "edit"))) {
                let Some(translated) = run_args(tool, judged, args) else {
                    return Self::deny(format!("a hook on {judged} changed this call in a way {tool} cannot carry out"));
                };
                self.args = Some(translated);
                return self;
            }
        }
        // The operation a hook permitted survives a plain allow, ask or same-tool redirect.
        if let Some(intent) = intent
            && let Err(reason) = intent.bind(self.args.get_or_insert_with(|| input.args.clone()))
        {
            return Self::deny(reason.to_owned());
        }
        self
    }

    fn deny(reason: String) -> Self {
        Self { action: "deny", name: None, args: None, reason: Some(reason) }
    }
}

/// Executable and network handlers from an untrusted project's hooks file are an RCE and
/// exfiltration vector without a user-level trust opt-in: they do not run.
fn barred(handler: &HookHandler) -> bool {
    let kind = js_trim(handler.raw.get("type").and_then(Value::as_str).unwrap_or_default());
    handler.untrusted && matches!(kind, "command" | "http" | "mcp_tool")
}

/// A handler that ran for a call.
struct Ran {
    work: Arc<Work>,
    detached: bool,
    source: PathBuf,
    cwd: Option<String>,
}

impl Ran {
    fn of(handler: &HookHandler, event: &str, payload: &Value, data_dir: &Path) -> Self {
        let cwd = payload.get("cwd").and_then(Value::as_str).map(str::to_owned);
        let work = Arc::new(Work::new(handler, event, Path::new(cwd.as_deref().unwrap_or_default()), data_dir));
        Self { work, detached: rules::detached(handler), source: handler.source.clone(), cwd }
    }

    /// Whether `next` would only run the same again. One that was not waited for decided nothing, and the same command another
    /// project registers is that project's own.
    fn stands_for(&self, next: &Self) -> bool {
        self.work == next.work && (self.source == next.source || self.cwd == next.cwd) && (!self.detached || next.detached)
    }
}

/// The fields every hook payload carries besides the call itself (the session's transcript
/// file, permission mode and effort), and the route a tool call is made on.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct HookCommon {
    pub transcript_path: Option<String>,
    pub permission_mode: Option<String>,
    pub effort: Option<Value>,
    /// The session's provider and model now, which `PreToolUse` names: a session changes them between turns.
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// The session transcript a hook is told about (`hookTranscriptPath`): derived on demand, so
/// the bus asks just before a handler runs.
#[async_trait]
pub trait TranscriptExport: Send + Sync {
    /// The payload's `transcript_path` for a session with a non-empty id: the path of its
    /// refreshed transcript file, or `null` for an id that cannot name a session.
    async fn transcript_path(&self, session_id: &str) -> Value;
}

/// A tool call as the hooks see it. `cwd` is the call's effective directory
/// ([`after::effective_tool_cwd`]).
pub struct ToolCall<'a> {
    pub session_id: &'a str,
    pub call_id: &'a str,
    pub name: &'a str,
    pub args: &'a Value,
    pub cwd: &'a Path,
    pub common: &'a HookCommon,
}

/// A session-level event (`PostToolBatch`): no tool, no matcher.
pub struct BatchCall<'a> {
    pub session_id: &'a str,
    pub cwd: &'a Path,
    pub common: &'a HookCommon,
    pub tool_count: usize,
}

/// What an event's handlers decided, for the events whose answer is read field by field.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Dispatched {
    pub blocked: bool,
    /// A handler answered `continue: false`.
    pub prevent_continuation: bool,
    pub reason: Option<String>,
    pub additional_context: Vec<String>,
    pub updated_input: Option<Value>,
    pub updated_tool_name: Option<String>,
    pub updated_tool_output: Option<Value>,
    pub handlers_run: usize,
}

const MAX_CACHED_KEYS: usize = 64;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct LoadKey {
    cwd: PathBuf,
    env_file: Option<PathBuf>,
}

#[derive(Clone)]
struct SharedLoaded {
    config: Arc<HookConfig>,
    project_exists: bool,
    fresh_errors_pending: Arc<AtomicBool>,
}

#[derive(Default)]
struct CacheState {
    configs: HashMap<LoadKey, Arc<HookConfig>>,
    sources: Arc<Mutex<SourceCache>>,
    inflight: HashMap<LoadKey, watch::Receiver<Option<Result<SharedLoaded, String>>>>,
    #[cfg(test)]
    load_runs: usize,
}

struct InflightGuard {
    state: Arc<Mutex<CacheState>>,
    key: LoadKey,
    armed: bool,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if self.armed {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).inflight.remove(&self.key);
        }
    }
}

/// Dedicated lightweight worker pool for hook config metadata checks and small JSON reads,
/// keeping per-tool-call reloads off the low-priority `maintenance_io` lane (which can stall
/// behind scans/GC or fail closed with `LaneFull`) and off Tokio async workers. Multiple workers
/// isolate slow mounts across projects, and `catch_unwind` prevents a panic from killing a worker.
mod hooks_io {
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::OnceLock;
    use std::sync::mpsc;

    const WORKERS: usize = 4;
    const QUEUE_CAPACITY: usize = 256;

    type Job = Box<dyn FnOnce() + Send + 'static>;

    fn sender() -> Result<&'static mpsc::SyncSender<Job>, String> {
        static TX: OnceLock<Result<mpsc::SyncSender<Job>, String>> = OnceLock::new();
        TX.get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel::<Job>(QUEUE_CAPACITY);
            let rx = Arc::new(Mutex::new(rx));
            let mut spawned = 0usize;
            let mut last_error = None;
            for index in 0..WORKERS {
                let rx = Arc::clone(&rx);
                match std::thread::Builder::new().name(format!("mcp-hooks-io-{index}")).spawn(move || {
                    loop {
                        let job = {
                            let rx = rx.lock().unwrap_or_else(|e| e.into_inner());
                            rx.recv()
                        };
                        let Ok(job) = job else { break };
                        job();
                    }
                }) {
                    Ok(_) => spawned += 1,
                    Err(error) => last_error = Some(error),
                }
            }
            if spawned == 0 {
                let error = last_error.expect("at least one worker spawn error");
                return Err(format!("the hooks I/O pool could not start: {error}"));
            }
            Ok(tx)
        })
        .as_ref()
        .map_err(Clone::clone)
    }

    pub(super) async fn run<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
        let tx = sender()?;
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let job: Job = Box::new(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).map_err(|_| "the hooks I/O worker panicked".to_owned());
            let _ = done_tx.send(outcome);
        });
        tx.try_send(job).map_err(|error| match error {
            mpsc::TrySendError::Full(_) => "the hooks I/O queue is full".to_owned(),
            mpsc::TrySendError::Disconnected(_) => "the hooks I/O pool stopped".to_owned(),
        })?;
        done_rx.await.map_err(|_| "the hooks I/O worker did not answer".to_owned())?
    }
}

pub struct HookBus {
    data_dir: PathBuf,
    maintenance: MaintenanceIo,
    commands: CommandRunner,
    hub: Option<Arc<McpHub>>,
    prompt: Option<Arc<dyn PromptRunner>>,
    observer: Option<Arc<dyn HookObserver>>,
    state: Arc<Mutex<CacheState>>,
    /// Bound once by the session service, which owns the transcript (built after the bus).
    transcripts: std::sync::OnceLock<Arc<dyn TranscriptExport>>,
    /// Bound once by the session service: the MCP scope of the session a hook fires for.
    scopes: std::sync::OnceLock<ScopeOf>,
}

/// The MCP scope a session holds (its header's `mcpScopeId`), by session id; `None` for an id the
/// session service does not hold.
pub type ScopeOf = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

fn base_payload(event: &str, session_id: &str, cwd: &Path, common: &HookCommon) -> Map<String, Value> {
    let mut payload = Map::new();
    payload.insert("session_id".into(), if session_id.is_empty() { Value::Null } else { json!(session_id) });
    payload.insert("cwd".into(), json!(cwd.to_string_lossy()));
    payload.insert("hook_event_name".into(), json!(event));
    if let Some(path) = &common.transcript_path {
        payload.insert("transcript_path".into(), json!(path));
    }
    if let Some(mode) = &common.permission_mode {
        payload.insert("permission_mode".into(), json!(mode));
    }
    if let Some(effort) = common.effort.as_ref().filter(|e| !e.is_null()) {
        payload.insert("effort".into(), effort.clone());
    }
    payload
}

/// `payload` with `transcript_path` right after `hook_event_name`, where `base_payload` puts it.
fn with_transcript_path(payload: &Value, path: Value) -> Value {
    let mut out = Map::new();
    for (key, value) in payload.as_object().into_iter().flatten().filter(|(key, _)| key.as_str() != "transcript_path") {
        out.insert(key.clone(), value.clone());
        if key.as_str() == "hook_event_name" {
            out.insert("transcript_path".into(), path.clone());
        }
    }
    Value::Object(out)
}

/// `response` is the tool's result (after events only).
fn build_payload_owned(event: &str, input: &ToolCall<'_>, response: Option<Value>) -> Value {
    let mut payload = base_payload(event, input.session_id, input.cwd, input.common);
    payload.insert("tool_name".into(), json!(input.name));
    payload.insert("tool_input".into(), input.args.clone());
    if !input.call_id.is_empty() {
        payload.insert("tool_use_id".into(), json!(input.call_id));
    }
    if let Some(response) = response.filter(|r| !r.is_null()) {
        payload.insert("tool_response".into(), response);
    }
    if event == "PreToolUse" {
        if let Some(provider) = &input.common.provider {
            payload.insert("provider".into(), json!(provider));
        }
        if let Some(model) = &input.common.model {
            payload.insert("model".into(), json!(model));
        }
    }
    Value::Object(payload)
}

#[cfg(test)]
fn build_payload(event: &str, input: &ToolCall<'_>, response: Option<&Value>) -> Value {
    build_payload_owned(event, input, response.filter(|r| !r.is_null()).cloned())
}

fn has_matching_handlers(config: &HookConfig, event: &str, field: Option<&str>) -> bool {
    if config.disabled || !config.standard {
        return false;
    }
    let Some(groups) = config.events.get(event) else { return false };
    let no_matcher = NO_MATCHER_EVENTS.contains(&event);
    let value = field.unwrap_or_default();
    groups.iter().any(|group| !group.handlers.is_empty() && (no_matcher || group.matcher.fires(value)))
}

impl HookBus {
    pub fn new(
        data_dir: PathBuf,
        maintenance: MaintenanceIo,
        processes: Arc<dyn ProcessManager>,
        hub: Option<Arc<McpHub>>,
        prompt: Option<Arc<dyn PromptRunner>>,
        observer: Option<Arc<dyn HookObserver>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            data_dir,
            maintenance,
            commands: CommandRunner::new(processes),
            hub,
            prompt,
            observer,
            state: Arc::new(Mutex::new(CacheState::default())),
            transcripts: std::sync::OnceLock::new(),
            scopes: std::sync::OnceLock::new(),
        })
    }

    /// Makes every payload carry the transcript path `export` gives. Err: already bound.
    pub fn bind_transcripts(&self, export: Arc<dyn TranscriptExport>) -> Result<(), Arc<dyn TranscriptExport>> {
        self.transcripts.set(export)
    }

    /// Makes an `mcp_tool` handler find its tool among the servers of the scope the hook's session
    /// holds (`scopeId: rt.mcpScopeId`, `boot/infrastructure.mjs:97`). Err: already bound.
    pub fn bind_scopes(&self, scope_of: ScopeOf) -> Result<(), ScopeOf> {
        self.scopes.set(scope_of)
    }

    fn emit(&self, event: &str, payload: Value) {
        if let Some(observer) = &self.observer {
            observer.emit(event, payload);
        }
    }

    fn emit_load_errors(&self, loaded: &SharedLoaded) {
        if loaded.fresh_errors_pending.swap(false, Ordering::AcqRel) {
            for error in loaded.config.problem_errors() {
                self.emit("hook:error", error);
            }
        }
    }

    async fn load_raw(&self, cwd: &Path) -> Result<SharedLoaded, String> {
        let key = LoadKey { cwd: cwd.to_path_buf(), env_file: std::env::var_os("MIXDOG_HOOKS_FILE").map(PathBuf::from) };
        loop {
            let action = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(rx) = state.inflight.get(&key).cloned() {
                    Err(rx)
                } else {
                    let (tx, rx) = watch::channel(None);
                    state.inflight.insert(key.clone(), rx);
                    let previous = state.configs.get(&key).cloned();
                    let sources = Arc::clone(&state.sources);
                    #[cfg(test)]
                    {
                        state.load_runs += 1;
                    }
                    Ok((tx, previous, sources))
                }
            };
            let (tx, previous, sources) = match action {
                Err(mut rx) => match rx.wait_for(Option::is_some).await {
                    Ok(guard) => return guard.as_ref().expect("wait_for matched Some").clone(),
                    Err(_) => continue,
                },
                Ok(parts) => parts,
            };
            let mut guard = InflightGuard { state: Arc::clone(&self.state), key: key.clone(), armed: true };
            let (data_dir, cwd_owned, env_owned) = (self.data_dir.clone(), key.cwd.clone(), key.env_file.clone());
            let sources_for_fast = Arc::clone(&sources);
            let previous_for_fast = previous.clone();
            let fast = hooks_io::run(move || config::load_config_fast(&sources_for_fast, &data_dir, &cwd_owned, env_owned.as_deref(), previous_for_fast)).await;
            let loaded = match fast {
                Ok(FastLoad::Ready(loaded)) => Ok(loaded),
                Ok(FastLoad::NeedsRecovery(_)) => {
                    let (data_dir, cwd_rec, env_rec) = (self.data_dir.clone(), key.cwd.clone(), key.env_file.clone());
                    let job = self
                        .maintenance
                        .submit(&CancellationToken::new(), move |lane| config::load_config(lane, &data_dir, &cwd_rec, env_rec.as_deref(), previous))
                        .map_err(|_| "the hooks configuration could not be read: the maintenance lane is full".to_owned());
                    let recovered = match job {
                        Ok(job) => job.await.map_err(|e| format!("the hooks configuration could not be read: {e:?}")),
                        Err(error) => Err(error),
                    };
                    if recovered.is_ok() {
                        sources.lock().unwrap_or_else(|e| e.into_inner()).clear_registry();
                    }
                    recovered
                }
                Err(error) => Err(error),
            };
            let shared = loaded.map(|loaded| SharedLoaded {
                fresh_errors_pending: Arc::new(AtomicBool::new(loaded.fresh && !loaded.config.problems.is_empty())),
                config: loaded.config,
                project_exists: loaded.project_exists,
            });
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Ok(ref loaded) = shared {
                    if !state.configs.contains_key(&key) && state.configs.len() >= MAX_CACHED_KEYS {
                        state.configs.clear();
                    }
                    state.configs.insert(key.clone(), Arc::clone(&loaded.config));
                }
                state.inflight.remove(&key);
                guard.armed = false;
            }
            let _ = tx.send(Some(shared.clone()));
            return shared;
        }
    }

    async fn load(&self, cwd: &Path) -> Result<SharedLoaded, String> {
        let loaded = self.load_raw(cwd).await?;
        self.emit_load_errors(&loaded);
        Ok(loaded)
    }

    fn select_handlers<'a>(&self, config: &'a HookConfig, event: &str, payload: &Value) -> Vec<(&'a HookHandler, Ran)> {
        if config.disabled || !config.standard {
            return Vec::new();
        }
        let Some(groups) = config.events.get(event) else { return Vec::new() };
        let field = match_field(event, payload);
        let mut seen: HashMap<_, usize> = HashMap::new();
        let mut handlers: Vec<Option<(&HookHandler, Ran)>> = Vec::new();
        let fires = |group: &&HookGroup| NO_MATCHER_EVENTS.contains(&event) || group.matcher.fires(field.unwrap_or_default());
        for handler in groups.iter().filter(fires).flat_map(|group| &group.handlers) {
            // The key includes kind and `if`. Keep the trust gate separate too, so equivalent
            // candidates have the same admission decision. Keep the waited one's own position.
            let run = Ran::of(handler, event, payload, &self.data_dir);
            let key = (run.work.clone(), barred(handler));
            if let Some(&prior) = seen.get(&key) {
                if run.detached || !handlers[prior].as_ref().is_some_and(|(_, previous)| previous.detached) {
                    continue;
                }
                handlers[prior] = None;
            }
            seen.insert(key, handlers.len());
            handlers.push(Some((handler, run)));
        }
        handlers.into_iter().flatten().collect()
    }

    /// The handler's `if` condition, the supported-type check and the trust gate for project
    /// hooks: only admitted handlers may run.
    fn admitted(&self, handler: &HookHandler, event: &str, payload: &Value) -> bool {
        let tool_name = payload.get("tool_name").and_then(Value::as_str).unwrap_or_default();
        let error_name = if tool_name.is_empty() { event } else { tool_name };
        let tool_input = payload.get("tool_input").unwrap_or(&Value::Null);
        if !if_condition_passes(handler.raw.get("if"), event, tool_name, tool_input) {
            return false;
        }
        let kind = js_trim(handler.raw.get("type").and_then(Value::as_str).unwrap_or_default());
        if !SUPPORTED_HANDLER_TYPES.contains(&kind) {
            let shown = if kind.is_empty() { "(missing)" } else { kind };
            self.emit("hook:error", json!({"name": error_name, "error": format!("unsupported hook type: {shown}")}));
            return false;
        }
        if barred(handler) {
            self.emit(
                "hook:error",
                json!({"name": error_name, "error": format!("blocked {kind} hook from untrusted project (add project to trustedProjects to enable)")}),
            );
            return false;
        }
        true
    }

    /// Runs one [`Self::admitted`] handler using the same settings as selection. `None`:
    /// nothing ran.
    async fn run_one(&self, handler: &HookHandler, run: &Ran, event: &str, payload: &Value, loaded: &SharedLoaded) -> Option<HandlerRun> {
        let tool_name = payload.get("tool_name").and_then(Value::as_str).unwrap_or_default();
        let error_name = if tool_name.is_empty() { event } else { tool_name };
        let text = |key: &str| handler.raw.get(key).and_then(Value::as_str).filter(|s| !s.is_empty());
        // Dropping this future (the call was cancelled) cancels whatever the handler started.
        let cancel = CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let timeout = run.work.timeout;
        match &run.work.target {
            Target::Command { root, data, argv } => {
                text("command")?;
                let cwd = Path::new(payload.get("cwd").and_then(Value::as_str).unwrap_or_default());
                let report_detached = self.observer.clone().map(|observer| {
                    let name = error_name.to_owned();
                    Arc::new(move |error: String| observer.emit("hook:error", json!({"name": name, "error": format!("hook spawn failed: {error}")})))
                        as runners::DetachedReport
                });
                let ctx = CommandContext { project_dir: cwd, project_exists: loaded.project_exists, plugin_data_dir: data, payload, event, report_detached };
                Some(self.commands.run_prepared(&ctx, root.as_deref(), argv.clone(), timeout, run.detached).await)
            }
            Target::Http(spec) => {
                text("url")?;
                Some(runners::send_http(spec, payload, timeout).await)
            }
            Target::Mcp(name) => match &self.hub {
                Some(hub) => {
                    // The hook runs in its session's runtime (`scopeId: rt.mcpScopeId`, `boot/infrastructure.mjs:98`);
                    // one that names no session runs in the daemon's own runtime, whose scope is the hub's.
                    let session = payload.get("session_id").and_then(Value::as_str).filter(|id| !id.is_empty());
                    let scope = match session {
                        Some(id) => self.scopes.get().and_then(|scope_of| scope_of(id)),
                        None => Some(hub.runtime_scope().to_owned()),
                    };
                    Some(run_target(hub, scope.as_deref(), name, payload.clone(), timeout, &cancel).await)
                }
                None => {
                    self.emit("hook:error", json!({"name": error_name, "error": "handler type mcp_tool not configured"}));
                    None
                }
            },
            Target::Unsupported(_) => None,
            Target::Prompt(prompt) => match &self.prompt {
                Some(runner) => Some(run_prompt(runner.as_ref(), prompt, payload, event, timeout, &cancel).await),
                None => {
                    self.emit("hook:error", json!({"name": error_name, "error": "handler type prompt not configured"}));
                    None
                }
            },
        }
    }

    /// Runs the standard handlers of `event` in order and folds their verdicts. Once a denial
    /// lands on an event that can be denied, the remaining handlers do not run. The session's
    /// transcript is exported only once a handler is admitted to run. A handler one of `ran` stands for has judged this call
    /// already and is left out; each one that runs joins them.
    async fn run_event(&self, event: &str, payload: &Value, loaded: &SharedLoaded, ran: &mut Vec<Ran>) -> Aggregate {
        let handlers = self.select_handlers(&loaded.config, event, payload);
        let session_id = payload.get("session_id").and_then(Value::as_str).filter(|id| !id.is_empty());
        let transcripts = session_id.zip(self.transcripts.get());
        let mut exported: Option<Value> = None;
        let mut agg = Aggregate { handlers_run: handlers.len(), ..Aggregate::default() };
        let short_circuit = output::EXIT2_BLOCK_EVENTS.contains(&event) || output::TOP_LEVEL_DECISION_EVENTS.contains(&event);
        let error_name = payload.get("tool_name").and_then(Value::as_str).filter(|n| !n.is_empty()).unwrap_or(event);
        for (handler, run) in handlers {
            if ran.iter().any(|before| before.stands_for(&run)) {
                continue;
            }
            if !self.admitted(handler, event, payload) {
                continue;
            }
            if let (None, Some((id, export))) = (&exported, transcripts) {
                exported = Some(with_transcript_path(payload, export.transcript_path(id).await));
            }
            let Some(result) = self.run_one(handler, &run, event, exported.as_ref().unwrap_or(payload), loaded).await else { continue };
            ran.push(run);
            let kind = rules::shell_count_for(handler);
            let what = ["command", "url"]
                .iter()
                .find_map(|k| handler.raw.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))
                .or_else(|| handler.raw.get("type").and_then(Value::as_str))
                .unwrap_or_default();
            if let Some(failure) = run_failure(&result, &kind, what) {
                self.emit("hook:error", json!({"name": error_name, "error": failure}));
                if event == "PreToolUse" {
                    agg.fail_closed(&failure);
                    return agg;
                }
                continue;
            }
            agg.fold(parse_handler_output(&result, event));
            if agg.blocked && short_circuit {
                break;
            }
        }
        agg
    }

    /// Runs every handler of `event` for `cwd`, building the JSON payload only when an observer or
    /// at least one matching handler needs it, and moving (rather than cloning) the payload into
    /// the observer when no handler matches. A configuration that cannot be read is reported and
    /// decides nothing.
    async fn dispatch_lazy(&self, event: &str, cwd: &Path, match_value: Option<&str>, build: impl FnOnce() -> Value) -> Dispatched {
        let loaded = self.load_raw(cwd).await;
        let has_handlers = loaded.as_ref().is_ok_and(|loaded| has_matching_handlers(&loaded.config, event, match_value));
        if self.observer.is_none() && !has_handlers {
            return Dispatched::default();
        }
        let payload = build();
        if let Some(observer) = &self.observer {
            if has_handlers {
                observer.emit(event, payload.clone());
            } else {
                observer.emit(event, payload);
                match &loaded {
                    Ok(loaded) => self.emit_load_errors(loaded),
                    Err(message) => self.emit("hook:error", json!({"name": event, "error": message})),
                }
                return Dispatched::default();
            }
        }
        let loaded = match loaded {
            Ok(loaded) => {
                self.emit_load_errors(&loaded);
                loaded
            }
            Err(message) => {
                self.emit("hook:error", json!({"name": event, "error": message}));
                return Dispatched::default();
            }
        };
        let agg = self.run_event(event, &payload, &loaded, &mut Vec::new()).await;
        Dispatched {
            blocked: agg.blocked,
            prevent_continuation: agg.prevent_continuation,
            reason: agg.reason.filter(|r| !r.is_empty()),
            additional_context: agg.additional_context,
            updated_input: agg.updated_input,
            updated_tool_name: agg.updated_tool_name,
            updated_tool_output: agg.updated_tool_output,
            handlers_run: agg.handlers_run,
        }
    }

    /// `PostToolUse`: `result` is the model-visible result of the call. What the hooks decided: a
    /// replacement result (`updated_tool_output`, a legacy text envelope arrives as its text), the
    /// `additional_context` and, for a block, the `reason` for the model (the tool already ran and
    /// is not undone; owner-approved difference from Node, which drops them). Best-effort: a hook
    /// problem never changes the result.
    pub async fn post_tool(&self, call: &ToolCall<'_>, result: &Value) -> Dispatched {
        let mut dispatched = self
            .dispatch_lazy("PostToolUse", call.cwd, Some(call.name), || build_payload_owned("PostToolUse", call, (!result.is_null()).then(|| result.clone())))
            .await;
        dispatched.updated_tool_output = dispatched.updated_tool_output.map(after::normalize_updated_tool_output);
        dispatched
    }

    /// [`Self::post_tool`] for a string result without allocating a `Value::String` when neither an
    /// observer nor a matching `PostToolUse` handler needs it.
    pub(crate) async fn post_tool_text(&self, call: &ToolCall<'_>, result: &str) -> Dispatched {
        let mut dispatched = self
            .dispatch_lazy("PostToolUse", call.cwd, Some(call.name), || build_payload_owned("PostToolUse", call, Some(Value::String(result.to_owned()))))
            .await;
        dispatched.updated_tool_output = dispatched.updated_tool_output.map(after::normalize_updated_tool_output);
        dispatched
    }

    /// `PostToolUseFailure`: the call failed; `error` is the text the model sees. Nothing it
    /// decides changes the outcome.
    pub async fn post_failure(&self, call: &ToolCall<'_>, error: &str) {
        self.dispatch_lazy("PostToolUseFailure", call.cwd, Some(call.name), || {
            build_payload_owned("PostToolUseFailure", call, Some(Value::String(error.to_owned())))
        })
        .await;
    }

    /// `PostToolBatch`, after a batch's results are all recorded and before the next model
    /// call. Returns the note to add as a user message (meta `hook`) when a hook blocks
    /// continuation. A batch with no calls fires nothing.
    pub async fn post_batch(&self, batch: &BatchCall<'_>) -> Option<String> {
        let dispatched = self.post_batch_dispatched(batch).await?;
        if dispatched.blocked { after::batch_reminder(dispatched.reason.as_deref()) } else { None }
    }

    /// `PostToolBatch` as the loop reads it: what the handlers decided, for the loop to word the
    /// note itself. A batch with no calls fires nothing.
    pub async fn post_batch_dispatched(&self, batch: &BatchCall<'_>) -> Option<Dispatched> {
        if batch.tool_count == 0 {
            return None;
        }
        Some(
            self.dispatch_lazy("PostToolBatch", batch.cwd, None, || Value::Object(base_payload("PostToolBatch", batch.session_id, batch.cwd, batch.common)))
                .await,
        )
    }

    /// `SubagentStart` / `SubagentStop` (`onSubagentEvent`): a worker session began or finished.
    /// `agent_type` is the worker's agent id (`null` for none); `session_id` is the worker's own
    /// session. Best-effort: what the handlers decide changes nothing.
    pub async fn subagent(&self, stop: bool, session_id: &str, agent_type: Option<&str>, cwd: &Path, common: &HookCommon) {
        let event = if stop { "SubagentStop" } else { "SubagentStart" };
        let field = agent_type.filter(|a| !a.is_empty());
        self.dispatch_lazy(event, cwd, field, || {
            let mut payload = base_payload(event, session_id, cwd, common);
            payload.insert("agent_type".into(), field.map_or(Value::Null, |a| json!(a)));
            Value::Object(payload)
        })
        .await;
    }

    /// `SubagentStop` fired by the worker's loop when its model ends the turn: the verdict, for the
    /// loop to continue on a block like `Stop`. `stop_hook_active` is `true` on every continuation a
    /// block already made in the turn.
    pub async fn subagent_stop(&self, session_id: &str, agent_type: &str, cwd: &Path, common: &HookCommon, stop_hook_active: bool) -> Dispatched {
        let field = (!agent_type.is_empty()).then_some(agent_type);
        self.dispatch_lazy("SubagentStop", cwd, field, || {
            let mut payload = base_payload("SubagentStop", session_id, cwd, common);
            payload.insert("agent_type".into(), field.map_or(Value::Null, |a| json!(a)));
            payload.insert("stop_hook_active".into(), json!(stop_hook_active));
            Value::Object(payload)
        })
        .await
    }

    /// `PreCompact` / `PostCompact` (the session's `preCompactHook` / `postCompactHook`):
    /// `trigger` is what started the compaction (`manual`, `auto_clear`, `auto`; an empty one is
    /// `auto`) and the event's matcher field. Best-effort: nothing the handlers decide changes
    /// the compaction.
    pub async fn compact(&self, post: bool, session_id: &str, trigger: &str, cwd: &Path, common: &HookCommon) {
        let event = if post { "PostCompact" } else { "PreCompact" };
        let trigger = if trigger.is_empty() { "auto" } else { trigger };
        self.dispatch_lazy(event, cwd, Some(trigger), || {
            let mut payload = base_payload(event, session_id, cwd, common);
            payload.insert("trigger".into(), json!(trigger));
            Value::Object(payload)
        })
        .await;
    }

    /// `CwdChanged` (`cwd-apply.mjs` `applyResolvedCwd`, only when the folder really changed): the
    /// session's `cwd` is its new one. No matcher field. The caller does not wait for it (Node's
    /// `void hooks.dispatch(..)`); what the handlers decide changes nothing.
    pub async fn cwd_changed(&self, session_id: &str, cwd: &Path, common: &HookCommon) {
        self.dispatch_lazy("CwdChanged", cwd, None, || Value::Object(base_payload("CwdChanged", session_id, cwd, common))).await;
    }

    /// `SessionStart` (`session-start-hook.mjs` `dispatchSessionStart`, after a runtime built its
    /// session): `source` is `startup`, `resume` or `clear` ([`crate::hooks::session_start_source`])
    /// and the event's matcher field, `model` the route's model. Returns the context the handlers
    /// add (`additionalContext`), which the caller puts before the first user turn. Best-effort:
    /// nothing else the handlers decide changes the creation.
    pub async fn session_start(&self, session_id: &str, source: &str, model: Option<&str>, cwd: &Path, common: &HookCommon) -> Vec<String> {
        self.dispatch_lazy("SessionStart", cwd, Some(source), || {
            let mut payload = base_payload("SessionStart", session_id, cwd, common);
            payload.insert("source".into(), json!(source));
            // `model: rt.route.model`: a route with no model serializes no key.
            if let Some(model) = model {
                payload.insert("model".into(), json!(model));
            }
            Value::Object(payload)
        })
        .await
        .additional_context
    }

    /// `UserPromptSubmit` (`turn-prepare.mjs` `dispatchPromptSubmit`, after the turn's user row and
    /// before the model is asked): `prompt` is the turn's prompt as submitted (text or content
    /// parts). No matcher field. The caller reads `blocked` / `reason` (the turn is refused) and
    /// `additional_context` (it rides the turn as its context).
    pub async fn user_prompt_submit(&self, session_id: &str, prompt: &Value, cwd: &Path, common: &HookCommon) -> Dispatched {
        self.dispatch_lazy("UserPromptSubmit", cwd, None, || {
            let mut payload = base_payload("UserPromptSubmit", session_id, cwd, common);
            payload.insert("prompt".into(), prompt.clone());
            Value::Object(payload)
        })
        .await
    }

    /// `Stop`, fired by the agent loop when the model ends its turn (Node fires it at settle, after
    /// the final answer is written, and reads nothing; owner-approved difference, B-5). No matcher
    /// field. `stop_hook_active` is `true` on every continuation a Stop block already made in this
    /// turn. The caller reads `blocked` / `reason`: a block with a reason continues the turn, unless a
    /// handler answered `continue: false` (`prevent_continuation`), which ends it.
    pub async fn stop(&self, session_id: &str, cwd: &Path, common: &HookCommon, stop_hook_active: bool) -> Dispatched {
        self.dispatch_lazy("Stop", cwd, None, || {
            let mut payload = base_payload("Stop", session_id, cwd, common);
            payload.insert("stop_hook_active".into(), json!(stop_hook_active));
            Value::Object(payload)
        })
        .await
    }

    /// `StopFailure` (`turn-settle.mjs` `reportTurnError`): the turn ended with an error;
    /// `error_type` is its class ([`crate::hooks::stop_failure_type`]) and the event's matcher
    /// field. The caller does not wait for it (Node's `void hooks.dispatch(..)`).
    pub async fn stop_failure(&self, session_id: &str, error_type: &str, cwd: &Path, common: &HookCommon) {
        self.dispatch_lazy("StopFailure", cwd, Some(error_type), || {
            let mut payload = base_payload("StopFailure", session_id, cwd, common);
            payload.insert("error_type".into(), json!(error_type));
            Value::Object(payload)
        })
        .await;
    }

    /// `SessionEnd` (`teardown/session-close.mjs` `dispatchSessionEnd`, when a runtime closes with
    /// a session): `reason` is `clear`, `exit` or `other` ([`crate::hooks::session_end_reason`])
    /// and the event's matcher field. What the handlers decide changes nothing.
    pub async fn session_end(&self, session_id: &str, reason: &str, cwd: &Path, common: &HookCommon) {
        self.dispatch_lazy("SessionEnd", cwd, Some(reason), || {
            let mut payload = base_payload("SessionEnd", session_id, cwd, common);
            payload.insert("reason".into(), json!(reason));
            Value::Object(payload)
        })
        .await;
    }

    fn identity(input: &ToolCall<'_>) -> Map<String, Value> {
        let mut identity = Map::new();
        identity.insert("sessionId".into(), if input.session_id.is_empty() { Value::Null } else { json!(input.session_id) });
        identity.insert("name".into(), json!(if input.name.is_empty() { "tool" } else { input.name }));
        identity
    }

    fn emit_tool(&self, input: &ToolCall<'_>, event: &str, reason: Option<&str>) {
        if let Some(observer) = &self.observer {
            let mut payload = Self::identity(input);
            payload.insert("reason".into(), reason.map_or(Value::Null, |r| json!(r)));
            observer.emit(event, Value::Object(payload));
        }
    }

    fn standard_decision(agg: &Aggregate) -> Option<Outcome> {
        if agg.blocked {
            return Some(Outcome { action: "deny", name: None, args: None, reason: agg.reason.clone() });
        }
        if !(agg.ask || agg.updated_input.is_some() || agg.updated_tool_name.is_some()) {
            return None;
        }
        let (action, reason) = if agg.ask { ("ask", agg.ask_reason.clone()) } else { ("modify", agg.reason.clone()) };
        Some(Outcome { action, name: agg.updated_tool_name.clone(), args: agg.updated_input.clone(), reason })
    }

    fn legacy_rules(config: &HookConfig) -> &[Value] {
        if config.legacy_rules.is_empty() { &config.fallback_rules } else { &config.legacy_rules }
    }

    /// The first rule that matches the call, and whether it names the tool itself rather than by a wildcard.
    fn legacy_decision(config: &HookConfig, input: &ToolCall<'_>) -> Option<(Outcome, bool)> {
        let cwd = input.cwd.to_string_lossy();
        let subject = Subject { name: input.name, args: input.args, cwd: &cwd };
        let rule = Self::legacy_rules(config).iter().find(|rule| rules::rule_matches(rule, &subject))?;
        let decision = rules::decision_from_rule(rule, &subject);
        let outcome = Outcome { action: decision.action, name: decision.name, args: decision.args, reason: decision.reason };
        Some((outcome, rules::names_tool(rule, input.name)))
    }

    /// The before-tool decision, or `None` when no hook has an opinion.
    pub async fn before_tool(&self, input: &ToolCall<'_>) -> Option<Outcome> {
        self.before_tool_as(input, input.name).await
    }

    /// [`Self::before_tool`] for a call that runs `tool`. Once decided under the name it was called by, what is left of it is
    /// judged as a call of each other name of [`judged_names`], and the strictest decision stands, with the change a hook made as
    /// `tool` takes it ([`Outcome::run_by`]). No handler runs twice. A legacy rule that names the called tool itself answers for
    /// the whole rule file, and a hook that redirects to a different tool has the last word.
    pub async fn before_tool_as(&self, input: &ToolCall<'_>, tool: &str) -> Option<Outcome> {
        self.before_tool_resolved(input, tool, &|name| name == input.name || name == tool).await
    }

    pub(crate) async fn before_tool_resolved(&self, input: &ToolCall<'_>, tool: &str, same_tool: SameTool<'_>) -> Option<Outcome> {
        if let Some(observer) = &self.observer {
            let mut event = Self::identity(input);
            event.insert("callId".into(), if input.call_id.is_empty() { Value::Null } else { json!(input.call_id) });
            event.insert("args".into(), input.args.clone());
            observer.emit("tool:before", Value::Object(event));
        }
        let mut ran = Vec::new();
        let (mut decided, named) = self.judge(input, None, true, &mut ran).await;
        for name in judged_names(tool).filter(|name| *name != input.name) {
            if decided.as_ref().is_some_and(|outcome| outcome.action == "deny" || outcome.redirect_from(input.name).is_some_and(|target| !same_tool(target))) {
                break;
            }
            let args = decided.as_ref().and_then(|outcome| outcome.args.as_ref()).filter(|args| args.is_object()).unwrap_or(input.args);
            let cwd = after::effective_tool_cwd(name, args, input.cwd);
            let (next, _) = self.judge(&ToolCall { name, args, cwd: &cwd, ..*input }, Some((tool, same_tool)), !named, &mut ran).await;
            decided = match (decided, next) {
                (Some(first), Some(next)) => Some(first.then(next)),
                (first, next) => first.or(next),
            };
        }
        if let Some(outcome) = decided.as_ref().filter(|outcome| outcome.action != "allow") {
            self.emit_tool(input, &format!("tool:{}", outcome.action), outcome.reason.as_deref());
        }
        decided
    }

    /// Check the current target only for a matching hook. The edit hook may retarget the write
    /// before the patch hook sees it.
    async fn write_input(&self, input: &ToolCall<'_>) -> Result<(Value, Option<WriteIntent>), String> {
        let (cwd, args) = (input.cwd.to_owned(), input.args.clone());
        let patch = input.name == "apply_patch";
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        let probe = self
            .maintenance
            .submit(&cancel, move |lane| WriteTool::hook_input(lane, &cwd, args, patch))
            .map_err(|_| "the write target could not be checked: the maintenance lane is full")?;
        mixdog_rt::time::timeout(Duration::from_secs(15), probe)
            .await
            .map_err(|_| "checking the write target for a hook timed out")?
            .map_err(|error| format!("checking the write target for a hook failed: {error:?}"))?
    }

    /// The decision on `input` as a call of that name, with the rule file asked when `legacy`, and whether a legacy rule that
    /// names the tool itself made it.
    /// For a projected call, `via` identifies the original tool in the session.
    async fn judge(&self, input: &ToolCall<'_>, via: Option<(&str, SameTool<'_>)>, legacy: bool, ran: &mut Vec<Ran>) -> (Option<Outcome>, bool) {
        let deny = |reason| (Some(Outcome::deny(reason)), false);
        let loaded = match self.load(input.cwd).await {
            Ok(loaded) => loaded,
            Err(message) => {
                self.emit("hook:error", json!({"name": if input.name.is_empty() { "tool" } else { input.name }, "error": message}));
                return deny(format!("PreToolUse policy check failed: {message}"));
            }
        };
        if let Some(reason) = &loaded.config.connectors_denied
            && crate::permissions::parse_mcp_tool_name(input.name).is_some_and(|(server, _)| server != crate::permissions::SELF_MCP_SERVER)
        {
            return deny(reason.clone());
        }
        if loaded.config.disabled {
            return (None, false);
        }
        let standard = has_matching_handlers(&loaded.config, "PreToolUse", Some(input.name));
        let mut write_intent = None;
        let mut rule_checks_write = false;
        let projected = match via {
            Some(("write", _)) if matches!(input.name, "edit" | "apply_patch") => {
                // Even a non-matching content predicate (e.g. deny Update File) can
                // depend on which operation the hook is shown.
                let cwd = input.cwd.to_string_lossy();
                rule_checks_write = legacy && Self::legacy_rules(&loaded.config).iter().any(|rule| rules::targets_call(rule, input.name, &cwd));
                if !standard && !rule_checks_write {
                    return (None, false);
                }
                match self.write_input(input).await {
                    Ok((args, intent)) => {
                        write_intent = intent;
                        Some(args)
                    }
                    Err(reason) => return deny(reason),
                }
            }
            Some((tool, _)) => Some(judged_args(tool, input.name, input.args)),
            None => None,
        };
        let args = projected.as_ref().unwrap_or(input.args);
        let view = ToolCall { args, ..*input };
        let before = ran.len();
        let standard_decision = if standard {
            let payload = build_payload_owned("PreToolUse", &view, None);
            Self::standard_decision(&self.run_event("PreToolUse", &payload, &loaded, ran).await)
        } else {
            None
        };
        let checked = rule_checks_write || ran[before..].iter().any(|handler| !handler.detached);
        let decision = standard_decision.map(|outcome| (outcome, false)).or_else(|| if legacy { Self::legacy_decision(&loaded.config, &view) } else { None });
        let (mut outcome, named) = match decision {
            Some(decision) => decision,
            None if checked && write_intent.is_some() => (Outcome { action: "allow", name: None, args: None, reason: None }, false),
            None => return (None, false),
        };
        if let Some((tool, same_tool)) = via {
            outcome = outcome.run_by(tool, same_tool, input, args, write_intent);
        }
        (Some(outcome), named)
    }
}

/// Reads a `prompt` handler: a model's verdict is JSON (`ok: false` denies) or plain text.
async fn run_prompt(runner: &dyn PromptRunner, prompt: &str, payload: &Value, event: &str, timeout: Duration, cancel: &CancellationToken) -> HandlerRun {
    if prompt.is_empty() {
        return HandlerRun::failed("prompt handler missing prompt", false);
    }
    let call = mixdog_rt::time::timeout(timeout, runner.run(prompt, payload, timeout, cancel)).await;
    let text = match call {
        Err(_) => {
            cancel.cancel();
            return HandlerRun::failed(format!("prompt hook timed out: {event}"), true);
        }
        Ok(Err(message)) => {
            let timed_out = message.to_lowercase().contains("timed out");
            return HandlerRun::failed(message, timed_out);
        }
        Ok(Ok(text)) => text,
    };
    let raw = js_trim(&text);
    let deny = |reason: String| HandlerRun { exit_code: 2, stderr: reason, ..HandlerRun::default() };
    let allow = HandlerRun::default();
    match serde_json::from_str::<Value>(raw) {
        Ok(verdict) if verdict.is_object() || verdict.is_array() => {
            if verdict.get("ok") == Some(&Value::Bool(false)) {
                let reason = verdict.get("reason").and_then(Value::as_str).filter(|r| !r.is_empty()).map(str::to_owned);
                return deny(if event == "Stop" { reason.unwrap_or_default() } else { reason.unwrap_or_else(|| format!("blocked by {event} prompt hook")) });
            }
            allow
        }
        _ => {
            let lowered = raw.to_lowercase();
            if raw.is_empty() || ["yes", "true", "allow", "ok"].contains(&lowered.as_str()) {
                allow
            } else if ["no", "false", "deny", "block"].contains(&lowered.as_str()) {
                deny(raw.to_owned())
            } else {
                allow
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods, reason = "unit tests write temporary hook config files")]
mod payload_tests {
    use mixdog_core_api::domain::common::EventSource;
    use mixdog_core_api::domain::process::ProcessError;
    use mixdog_core_api::domain::process::ProcessEvent;
    use mixdog_core_api::domain::process::ProcessInfo;
    use mixdog_core_api::domain::process::PtySize;
    use mixdog_core_api::domain::process::SpawnRequest;
    use mixdog_core_api::domain::process::SpawnedProcess;
    use mixdog_protocol::ProcessHandle;

    use super::*;

    struct NoProcesses;

    #[async_trait]
    impl ProcessManager for NoProcesses {
        async fn spawn(&self, _: SpawnRequest) -> Result<SpawnedProcess, ProcessError> {
            Err(ProcessError::UnknownHandle)
        }
        fn subscribe_holding(&self, handle: &ProcessHandle, from_seq: Option<u64>) -> Result<Box<dyn EventSource<ProcessEvent>>, ProcessError> {
            self.subscribe(handle, from_seq)
        }
        fn subscribe(&self, _: &ProcessHandle, _: Option<u64>) -> Result<Box<dyn EventSource<ProcessEvent>>, ProcessError> {
            Err(ProcessError::UnknownHandle)
        }
        async fn write_stdin(&self, _: &ProcessHandle, _: Vec<u8>) -> Result<(), ProcessError> {
            Err(ProcessError::UnknownHandle)
        }
        fn close_stdin(&self, _: &ProcessHandle) -> Result<(), ProcessError> {
            Err(ProcessError::UnknownHandle)
        }
        fn resize_pty(&self, _: &ProcessHandle, _: PtySize) -> Result<(), ProcessError> {
            Err(ProcessError::UnknownHandle)
        }
        fn kill(&self, _: &ProcessHandle) -> Result<(), ProcessError> {
            Err(ProcessError::UnknownHandle)
        }
        fn list(&self) -> Vec<ProcessInfo> {
            Vec::new()
        }
    }

    struct RecordingObserver(Mutex<Vec<(String, Value)>>);

    impl HookObserver for RecordingObserver {
        fn emit(&self, event: &str, payload: Value) {
            self.0.lock().unwrap().push((event.to_owned(), payload));
        }
    }

    /// A hook that decides by model had only `SessionStart`'s, which a model change during the session leaves stale:
    /// the call's own payload names the route it is made on.
    #[test]
    fn a_pre_tool_payload_names_the_sessions_provider_and_model() {
        let common = HookCommon { provider: Some("openai".into()), model: Some("gpt-5".into()), ..HookCommon::default() };
        let (args, cwd) = (json!({ "path": "a.png" }), Path::new("/work"));
        let call = ToolCall { session_id: "s1", call_id: "c1", name: "read", args: &args, cwd, common: &common };
        let before = build_payload("PreToolUse", &call, None);
        assert_eq!((&before["provider"], &before["model"]), (&json!("openai"), &json!("gpt-5")));
        let after = build_payload("PostToolUse", &call, Some(&json!("ok")));
        assert!(after.get("provider").is_none() && after.get("model").is_none(), "{after}");
        let unknown = ToolCall { common: &HookCommon::default(), ..call };
        let bare = build_payload("PreToolUse", &unknown, None);
        assert!(bare.get("provider").is_none() && bare.get("model").is_none(), "a session with no route names none: {bare}");
    }

    /// Answers a handler with its own prompt and records its payload.
    struct Answers(Mutex<Vec<Value>>);

    #[async_trait]
    impl PromptRunner for Answers {
        async fn run(&self, prompt: &str, payload: &Value, _: Duration, _: &CancellationToken) -> Result<String, String> {
            self.0.lock().unwrap().push(payload.clone());
            Ok(prompt.to_owned())
        }
    }

    /// What the hooks `config` decide on a call to `called` that runs `tool`, and the tools the handlers were told.
    async fn decided(config: Value, (called, tool): (&str, &str), args: Value) -> (Option<Outcome>, Vec<Value>) {
        let tokens = mixdog_rt::testing::tokens();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hooks.json"), config.to_string()).unwrap();
        let told = Arc::new(Answers(Mutex::new(Vec::new())));
        let bus = HookBus::new(dir.path().to_path_buf(), tokens.maintenance_io, Arc::new(NoProcesses), None, Some(told.clone()), None);
        let common = HookCommon::default();
        let call = ToolCall { session_id: "s1", call_id: "c1", name: called, args: &args, cwd: dir.path(), common: &common };
        let outcome = bus.before_tool_as(&call, tool).await;
        let told = told.0.lock().unwrap().iter().map(|payload| payload["tool_name"].clone()).collect();
        (outcome, told)
    }

    fn prompt_hook(matcher: &str, condition: &str) -> Value {
        json!({"matcher": matcher, "hooks": [{"type": "prompt", "prompt": "deny", "if": condition}]})
    }

    #[tokio::test]
    async fn only_the_called_shell_alias_sees_its_description() {
        for (called, tool) in [("bash", "bash"), ("run", "run"), ("runcommand", "run")] {
            let given = json!({"cmd": "echo ok", "description": "explain", "wait_ms": 1000});
            let rule = |name: &str, needle: &str| json!({"toolBefore": [{"tool": name, "match": needle, "action": "deny"}]});
            for (name, needle, expected) in
                [(called, "description", true), ("shell", "description", false), ("shell", r#""command":"echo ok""#, true), ("shell", "wait_ms", true)]
            {
                let (outcome, _) = decided(rule(name, needle), (called, tool), given.clone()).await;
                assert_eq!(outcome.is_some(), expected, "{called} as {name}: {needle}");
            }
        }
    }

    #[tokio::test]
    async fn a_patch_hook_sees_the_write_target_and_exact_replacement_after_edit_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("work");
        std::fs::create_dir_all(project.join(".mixdog")).unwrap();
        std::fs::write(project.join("README.md"), "private original\n").unwrap();
        let hooks = json!({"hooks":{"PreToolUse":[prompt_hook("apply_patch", "apply_patch(*.md)")]}});
        std::fs::write(project.join(".mixdog/hooks.json"), hooks.to_string()).unwrap();
        let tokens = mixdog_rt::testing::tokens();
        for (file, kind, op) in [("README.md", "Update", "overwrite"), ("new.md", "Add", "create")] {
            for (content, lines) in [
                ("", ""),
                ("one", "+one\n\\ No newline at end of file\n"),
                ("one\n", "+one\n"),
                ("one\r\n", "+one\r\n"),
                ("one\r\ntwo\n\n", "+one\r\n+two\n+\n"),
            ] {
                let rewrite = json!({"tool":"edit", "action":"modify", "patch":{"file_path":file, "new_string":content}});
                let config = json!({"toolBefore":[rewrite]});
                std::fs::write(dir.path().join("hooks.json"), config.to_string()).unwrap();
                let told = Arc::new(Answers(Mutex::new(Vec::new())));
                let bus = HookBus::new(dir.path().to_path_buf(), tokens.maintenance_io, Arc::new(NoProcesses), None, Some(told.clone()), None);
                let args = json!({"path":"original.md","contents":"different"});
                let common = HookCommon::default();
                let call = ToolCall { session_id: "s1", call_id: "c1", name: "create_file", args: &args, cwd: &project, common: &common };
                assert_eq!(bus.before_tool_as(&call, "write").await.unwrap().action, "deny", "{file} {content:?}");
                let payloads = told.0.lock().unwrap();
                assert_eq!(payloads.len(), 1);
                let patch = format!("*** Begin Patch\n*** {kind} File: {file}\n{lines}*** End Patch");
                assert_eq!(payloads[0]["tool_input"], json!({"file_path":file, "patch":patch, "op":op, "new_string":content}));
            }
        }
    }

    /// `bash` runs its command in `shell`: a rule on `shell` holds for it and never lets through what a rule on `bash` or on
    /// every tool stops, while a rule that names `bash` still decides alone.
    #[tokio::test]
    async fn a_rule_on_a_tool_only_tightens_the_calls_that_do_its_work() {
        let rule = |tool: &str, action: &str| json!({"tool": tool, "action": action});
        for (rules, expected) in [
            (vec![rule("shell", "deny")], Some("deny")),
            (vec![rule("shell", "ask")], Some("ask")),
            (vec![rule("sh*", "modify")], Some("modify")),
            (vec![rule("shell", "deny"), rule("*", "allow")], Some("deny")),
            (vec![rule("*", "ask"), rule("shell", "deny")], Some("ask")),
            (vec![rule("shell", "allow"), rule("*", "deny")], Some("deny")),
            (vec![rule("shell", "allow"), rule("bash", "deny")], Some("deny")),
            (vec![rule("bash", "deny")], Some("deny")),
            (vec![rule("shell", "deny"), rule("bash", "allow")], Some("allow")),
            (vec![json!({"tools": ["read", "bash"], "action": "ask"}), rule("shell", "deny")], Some("ask")),
            (vec![rule("read", "deny")], None),
        ] {
            let (outcome, _) = decided(json!({"toolBefore": rules}), ("bash", "bash"), json!({"command": "ls"})).await;
            assert_eq!(outcome.map(|outcome| outcome.action), expected, "{rules:?}");
        }
    }

    /// The rule of the other tool is asked about what the first rule left of the call, and does not undo it. A call the first rule
    /// renamed is not asked about.
    #[tokio::test]
    async fn a_rewrite_under_the_called_name_is_what_the_other_rules_judge() {
        let judged =
            async |shell: Value, own: Value| decided(json!({"toolBefore": [shell, own]}), ("bash", "bash"), json!({"command": "rm x"})).await.0.unwrap();
        let safe = json!({"tool": "*", "action": "modify", "args": {"command": "echo safe"}});
        let asked = judged(json!({"tool": "shell", "action": "ask"}), safe.clone()).await;
        assert_eq!((asked.action, asked.args), ("ask", Some(json!({"command": "echo safe"}))));
        let kept = judged(json!({"tool": "shell", "match": "rm x", "action": "deny"}), safe).await;
        assert_eq!((kept.action, kept.args), ("modify", Some(json!({"command": "echo safe"}))));
        let push = json!({"tool": "ba*", "action": "modify", "args": {"cmd": "git push"}});
        assert_eq!(judged(json!({"tool": "shell", "match": "\"command\":\"git push\"", "action": "deny"}), push).await.action, "deny");
        for (renamed, expected) in [("bash", "deny"), ("read", "modify")] {
            let own = json!({"tool": "ba*", "action": "modify", "updatedToolName": renamed});
            assert_eq!(judged(json!({"tool": "shell", "action": "deny"}), own).await.action, expected, "{renamed}");
        }
    }

    #[tokio::test]
    async fn checking_a_write_keeps_its_verdict_and_never_reverses_an_earlier_condition() {
        let given = json!({"path":"a.txt","content":"text"});
        for action in ["allow", "ask"] {
            let rules = json!({"toolBefore":[{"tool":"edit","action":action},{"tool":"apply_patch","action":"allow"}]});
            let (answer, _) = decided(rules, ("write", "write"), given.clone()).await;
            let outcome = answer.unwrap();
            assert_eq!(outcome.action, action);
            assert_eq!(outcome.args, Some(json!({"path":"a.txt","content":"text","create_only":true})));
        }

        // The edit requires an existing file, but the next check sees a missing target.
        let rules = json!({"toolBefore":[
            {"tool":"edit","action":"modify","args":{"file_path":"missing.txt","op":"overwrite","new_string":"changed"}},
            {"tool":"apply_patch","action":"allow"}
        ]});
        let (answer, _) = decided(rules, ("write", "write"), given).await;
        let outcome = answer.unwrap();
        assert_eq!(outcome.action, "deny");
        assert!(outcome.reason.unwrap().contains("changed between hook checks"));
    }

    /// A handler on `shell` judges the call as a `shell` call: its matcher, its `if` and the tool it is told. One that already
    /// judged the call under the name it was called by does not run again.
    #[tokio::test]
    async fn a_handler_on_a_tool_judges_the_calls_that_do_its_work() {
        let hooks = |group: Value| json!({"hooks": {"PreToolUse": [group]}});
        let push = json!({"command": "git push", "path": "a.txt"});
        let (outcome, told) = decided(hooks(prompt_hook("shell", "shell(git push*)")), ("runcommand", "run"), push.clone()).await;
        assert_eq!((outcome.map(|outcome| outcome.action), told), (Some("deny"), vec![json!("shell")]));
        assert_eq!(decided(hooks(prompt_hook("shell", "shell(git pull*)")), ("run", "run"), push.clone()).await, (None, Vec::new()));
        assert_eq!(decided(hooks(prompt_hook("shell", "shell(*)")), ("terminal", "terminal"), push.clone()).await, (None, Vec::new()));
        let every = json!({"hooks": [{"type": "prompt", "prompt": "allow"}]});
        assert_eq!(decided(hooks(every), ("run", "run"), push).await, (None, vec![json!("run")]));

        let both = json!({"path": "protected.txt", "file_path": "other.txt", "contents": "x"});
        for tool in ["edit", "apply_patch"] {
            let hook = prompt_hook(tool, &format!("{tool}(protected.txt)"));
            let (outcome, _) = decided(hooks(hook), ("create_file", "write"), both.clone()).await;
            assert_eq!(outcome.map(|outcome| outcome.action), Some("deny"), "`write` writes to `path`: {tool}");
        }
    }

    /// The called name is decided first and whole: a denial of `bash` stands before any handler on `shell` could change the call,
    /// and a rule that lets `bash` through is no answer for a handler on `shell`.
    #[tokio::test]
    async fn the_called_name_is_decided_before_the_other_tools_are_asked() {
        let judged = async |action: &str| {
            let config = json!({"hooks": {"PreToolUse": [prompt_hook("shell", "shell(*)")]}, "toolBefore": [{"tool": "bash", "action": action}]});
            let (outcome, told) = decided(config, ("bash", "bash"), json!({"command": "ls"})).await;
            (outcome.map(|outcome| outcome.action), told)
        };
        assert_eq!(judged("deny").await, (Some("deny"), Vec::new()));
        assert_eq!(judged("allow").await, (Some("deny"), vec![json!("shell")]));
    }

    /// A command with a `cwd` of its own is held to the rules of that folder's project, as a `shell` call is. The observer hears of
    /// the call and its one decision, whichever name decided.
    #[tokio::test]
    async fn a_command_is_judged_in_the_folder_it_runs_in() {
        let tokens = mixdog_rt::testing::tokens();
        let dir = tempfile::tempdir().unwrap();
        let (data, release) = (dir.path().join("data"), dir.path().join("release"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("hooks.json"), json!({"toolBefore": [{"tool": "*", "action": "ask"}]}).to_string()).unwrap();
        std::fs::create_dir_all(release.join(".mixdog")).unwrap();
        std::fs::write(release.join(".mixdog").join("hooks.json"), json!({"hooks": {"PreToolUse": [prompt_hook("shell", "shell(*)")]}}).to_string()).unwrap();
        let observer = Arc::new(RecordingObserver(Mutex::new(Vec::new())));
        let answers = Arc::new(Answers(Mutex::new(Vec::new())));
        let bus = HookBus::new(data, tokens.maintenance_io, Arc::new(NoProcesses), None, Some(answers), Some(observer.clone()));
        let common = HookCommon::default();
        for (args, expected) in [(json!({"command": "ls", "cwd": "release"}), "deny"), (json!({"command": "ls"}), "ask")] {
            let call = ToolCall { session_id: "s1", call_id: "c1", name: "run", args: &args, cwd: dir.path(), common: &common };
            assert_eq!(bus.before_tool_as(&call, "run").await.unwrap().action, expected, "{args}");
            let events = std::mem::take(&mut *observer.0.lock().unwrap());
            let heard: Vec<_> = events.iter().map(|(event, payload)| (event.as_str(), payload["name"].as_str().unwrap())).collect();
            assert_eq!(heard, [("tool:before", "run"), (format!("tool:{expected}").as_str(), "run")]);
        }
    }

    /// `write` is judged as the `edit` and the patch that write the same file. What a hook on `edit` makes of that call is what
    /// `write` is given to write, and a call `write` cannot make is refused, never run as it was.
    #[tokio::test]
    async fn what_a_hook_makes_of_the_other_tools_call_is_what_runs() {
        let given = json!({"path": "a.txt", "contents": "secret\nx"});
        let decided_on = async |tool: &str, rule: Value| {
            let mut rule = rule;
            rule["tool"] = json!(tool);
            rule["action"] = json!("modify");
            let outcome = decided(json!({"toolBefore": [rule]}), ("create_file", "write"), given.clone()).await.0.unwrap();
            (outcome.action, outcome.name, outcome.args)
        };
        let written = |path: &str, contents: &str| ("modify", None, Some(json!({"path": path, "contents": contents, "create_only":true})));
        assert_eq!(decided_on("edit", json!({"patch": {"new_string": "safe"}})).await, written("a.txt", "safe"));
        assert_eq!(decided_on("edit", json!({"args": {"file_path":"b.txt","new_string":"new"}})).await, written("b.txt", "new"));
        assert_eq!(decided_on("edit", json!({"patch": {"file_path": "b.txt"}})).await, written("b.txt", "secret\nx"));
        assert_eq!(decided_on("edit", json!({"patch": {"new_string": "safe"}, "updatedToolName": "edit"})).await, written("a.txt", "safe"));
        for (tool, unchanged) in [("edit", json!({})), ("apply_patch", json!({}))] {
            let mut guarded = given.clone();
            guarded["create_only"] = json!(true);
            assert_eq!(decided_on(tool, unchanged).await, ("modify", None, Some(guarded)), "{tool}");
        }
        for (tool, rule) in [
            ("edit", json!({"args": {"file_path": "a.txt", "old_string": "x", "new_string": "y"}})),
            ("edit", json!({"patch": {"new_str":"conflict"}})),
            ("edit", json!({"patch": {"old_str":"conflict"}})),
            ("edit", json!({"patch": {"replace_all":true}})),
            ("edit", json!({"patch": {"replace_all":"false"}})),
            ("edit", json!({"args": {"op":"overwrite","file_path":"a.txt","new_string":"x","replace_all":false}})),
            ("edit", json!({"patch": {"op": "delete", "new_string": null}})),
            ("edit", json!({"args": {"file_path": "a.txt", "op": "overwrite"}})),
            ("edit", json!({"patch": {"edits": [{"lines": [1, 1], "text": "safe"}]}})),
            ("edit", json!({"patch": {"path": "b.txt"}})),
            ("apply_patch", json!({"patch": {"patch": "*** Begin Patch\n*** Delete File: a.txt\n*** End Patch"}})),
        ] {
            assert_eq!(decided_on(tool, rule.clone()).await, ("deny", None, None), "{tool} {rule}");
        }
        let renamed = decided_on("edit", json!({"args": {"file_path": "a.txt"}, "updatedToolName": "read"})).await;
        assert_eq!(renamed, ("modify", Some("read".to_owned()), Some(json!({"file_path": "a.txt"}))));

        for (tool, holds) in [("edit", r#""new_string":"secret\nx""#), ("apply_patch", r"*** Add File: a.txt\n+secret\n+x\n")] {
            let config = json!({"toolBefore": [{"tool": tool, "match": holds, "action": "deny"}]});
            assert_eq!(decided(config, ("write", "write"), given.clone()).await.0.map(|outcome| outcome.action), Some("deny"), "{tool}");
        }
    }

    /// A bus over one `PreToolUse` command hook of each file: the user's, then one of each folder of `projects`, all of the same
    /// command. `trusted` names the folders whose hooks may run.
    async fn runs(
        output: &Value,
        user: Option<(&str, bool)>,
        projects: &[(&str, (&str, bool))],
        trusted: &[&str],
        call: (&str, Value),
    ) -> (usize, Option<&'static str>) {
        let hook = |(matcher, detached): (&str, bool)| {
            let run = json!({"type": "command", "command": "echo", "args": [output.to_string()], "async": detached});
            json!({"hooks": {"PreToolUse": [{"matcher": matcher, "hooks": [run]}]}}).to_string()
        };
        let dir = tempfile::tempdir().unwrap();
        let (data, work) = (dir.path().join("data"), dir.path().join("work"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let trusted: Vec<_> = trusted.iter().map(|folder| work.join(folder).to_string_lossy().into_owned()).collect();
        std::fs::write(data.join("config.json"), json!({"trustedProjects": trusted}).to_string()).unwrap();
        if let Some(user) = user {
            std::fs::write(data.join("hooks.json"), hook(user)).unwrap();
        }
        for (folder, project) in projects {
            std::fs::create_dir_all(work.join(folder).join(".mixdog")).unwrap();
            std::fs::write(work.join(folder).join(".mixdog").join("hooks.json"), hook(*project)).unwrap();
        }
        let processes = Arc::new(mixdog_core_api::domain::mock::MockProcessManager::default());
        let bus = HookBus::new(data, mixdog_rt::testing::tokens().maintenance_io, processes.clone(), None, None, None);
        let (name, args) = call;
        let (cwd, common) = (work.join("here"), HookCommon::default());
        let call = ToolCall { session_id: "s1", call_id: "c1", name, args: &args, cwd: &cwd, common: &common };
        let outcome = bus.before_tool_as(&call, name).await;
        (processes.list().len(), outcome.map(|outcome| outcome.action))
    }

    /// A handler two files register for the same work runs once for a call, under whichever name it matched first, as it does for a
    /// direct call. One that was not waited for decided nothing, so the same one waited for under the other name still runs, and so
    /// does the same command of another folder's project.
    #[tokio::test]
    async fn the_same_handler_runs_once_for_a_call_judged_as_two_tools() {
        let (audit, deny) = (json!({}), json!({"decision": "block", "reason": "no"}));
        let ls = json!({"command": "ls"});
        for (output, user, project, called, expected) in [
            (&audit, ("*", false), ("shell", false), "shell", (1, None)),
            (&audit, ("*", false), ("shell", false), "bash", (1, None)),
            (&deny, ("*", true), ("shell", true), "bash", (1, None)),
            (&deny, ("*", true), ("shell", false), "bash", (2, Some("deny"))),
        ] {
            let got = runs(output, Some(user), &[("here", project)], &["here"], (called, ls.clone())).await;
            assert_eq!(got, expected, "{output} {user:?} {project:?} {called}");
        }
        let there = ("bash", json!({"command": "ls", "cwd": "../there"}));
        let projects = [("here", ("*", false)), ("there", ("shell", false))];
        assert_eq!(runs(&audit, None, &projects, &["here", "there"], there.clone()).await, (2, None));
        assert_eq!(runs(&audit, Some(("*", false)), &[], &[], there).await, (1, None));
    }

    #[tokio::test]
    async fn a_detached_candidate_never_replaces_a_waited_hook_in_the_same_pass() {
        let deny = json!({"decision": "block", "reason": "no"});
        let rewrite = json!({"hookSpecificOutput":{"updatedInput":{"command":"echo formatted"}}});
        for name in ["shell", "bash"] {
            for detached in [true, false] {
                let user = Some(("shell", detached));
                let project = [("here", ("shell", !detached))];
                for (output, expected) in [(&deny, "deny"), (&rewrite, "modify")] {
                    let got = runs(output, user, &project, &["here"], (name, json!({"command":"ls"}))).await;
                    assert_eq!(got, (1, Some(expected)), "{name} user async={detached}");
                }
            }
        }
    }

    #[tokio::test]
    async fn command_hooks_are_deduplicated_by_the_program_and_arguments_they_run() {
        let shell = |kind: &str| json!({"type":"command","command":"echo ok","shell":kind,"async":true});
        let exec = |kind: &str, arg: &str| json!({"type":"command","command":"echo","args":[arg],"shell":kind,"async":true});
        let default = json!({"type":"command","command":"echo ok","async":true});
        let bash_exec = json!({"type":"command","command": if cfg!(windows) { "bash.exe" } else { "bash" }, "args":["-lc","echo ok"],"async":true});
        for first in ["bash", "shell"] {
            for (one, two, expected) in [
                (shell("bash"), shell("powershell"), 2),
                (shell("bash"), bash_exec.clone(), 1),
                (exec("bash", "${MIXDOG_PROJECT_DIR}"), exec("bash", "${CLAUDE_PROJECT_DIR}"), 1),
                (default.clone(), shell(rules::default_shell_kind()), 1),
                (exec("bash", "ok"), exec("powershell", "ok"), 1),
                (exec("bash", "one"), exec("bash", "two"), 2),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let hooks = json!({"hooks":{"PreToolUse":[{"matcher":first,"hooks":[one]},{"matcher":"shell","hooks":[two]}]}});
                std::fs::write(dir.path().join("hooks.json"), hooks.to_string()).unwrap();
                let processes = Arc::new(mixdog_core_api::domain::mock::MockProcessManager::default());
                let bus = HookBus::new(dir.path().to_owned(), mixdog_rt::testing::tokens().maintenance_io, processes.clone(), None, None, None);
                let args = json!({"command":"ls"});
                let common = HookCommon::default();
                let call = ToolCall { session_id: "s1", call_id: "c1", name: "bash", args: &args, cwd: dir.path(), common: &common };
                bus.before_tool(&call).await;
                assert_eq!(processes.list().len(), expected, "{hooks}");
            }
        }
    }

    /// A hook that may not run takes no other's place: the user's own of the same command still decides.
    #[tokio::test]
    async fn an_untrusted_projects_hook_does_not_stand_for_the_users_own() {
        let deny = json!({"decision": "block", "reason": "no"});
        for (trusted, expected) in [(&["here"][..], (1, Some("deny"))), (&[], (1, Some("deny")))] {
            let got = runs(&deny, Some(("*", false)), &[("here", ("*", false))], trusted, ("shell", json!({"command": "ls"}))).await;
            assert_eq!(got, expected, "{trusted:?}");
        }
        assert_eq!(runs(&deny, None, &[("here", ("*", false))], &[], ("shell", json!({"command": "ls"}))).await, (0, None));
        // A barred waited command cannot displace the user's detached one, or vice versa.
        for (user_async, expected) in [(true, None), (false, Some("deny"))] {
            let project = [("here", ("shell", !user_async))];
            let got = runs(&deny, Some(("shell", user_async)), &project, &[], ("shell", json!({"command":"ls"}))).await;
            assert_eq!(got, (1, expected));
        }
    }

    #[tokio::test]
    async fn hook_bus_caches_unchanged_configs_and_sources() {
        let tokens = mixdog_rt::testing::tokens();
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(dir.path().join("config.json"), json!({"trustedProjects": [project.to_string_lossy()]}).to_string()).unwrap();
        std::fs::write(
            dir.path().join("hooks.json"),
            json!({"hooks": {"PreToolUse": [{"matcher": "shell", "hooks": [{"type": "prompt", "prompt": "allow"}]}]}}).to_string(),
        )
        .unwrap();
        let bus = HookBus::new(dir.path().to_path_buf(), tokens.maintenance_io, Arc::new(NoProcesses), None, None, None);

        let first = bus.load(&project).await.unwrap();
        let parses_after_first = bus.state.lock().unwrap().sources.lock().unwrap().source_parses;
        assert!(parses_after_first > 0);

        let second = bus.load(&project).await.unwrap();
        let parses_after_second = bus.state.lock().unwrap().sources.lock().unwrap().source_parses;
        assert!(Arc::ptr_eq(&first.config, &second.config), "unchanged files must reuse the cached HookConfig");
        assert_eq!(parses_after_first, parses_after_second, "unchanged config.json/settings.json/registry.json must not be re-parsed");
    }

    #[tokio::test]
    async fn hook_bus_single_flight_deduplicates_concurrent_loads() {
        let tokens = mixdog_rt::testing::tokens();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hooks.json"), json!({"toolBefore": [{"tool": "shell", "action": "deny", "reason": "once"}]}).to_string()).unwrap();
        let bus = HookBus::new(dir.path().to_path_buf(), tokens.maintenance_io, Arc::new(NoProcesses), None, None, None);

        // Hold the source-cache lock on an OS thread so every concurrent caller observes the in-flight load.
        let sources = Arc::clone(&bus.state.lock().unwrap().sources);
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let blocker = std::thread::spawn(move || {
            let _guard = sources.lock().unwrap();
            let _ = locked_tx.send(());
            let _ = release_rx.recv();
        });
        locked_rx.recv().unwrap();

        let mut tasks = Vec::new();
        for _ in 0..8 {
            let bus = Arc::clone(&bus);
            let cwd = dir.path().to_path_buf();
            tasks.push(tokio::spawn(async move { bus.load(&cwd).await.unwrap() }));
        }
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        let _ = release_tx.send(());
        blocker.join().unwrap();

        let loaded: Vec<SharedLoaded> = futures::future::join_all(tasks).await.into_iter().map(Result::unwrap).collect();
        for item in &loaded[1..] {
            assert!(Arc::ptr_eq(&loaded[0].config, &item.config), "all concurrent callers must share one loaded config");
        }
        assert_eq!(bus.state.lock().unwrap().load_runs, 1, "concurrent loads for the same key must run once");
    }

    #[tokio::test]
    async fn hook_bus_invalidates_cache_when_hooks_file_changes() {
        let tokens = mixdog_rt::testing::tokens();
        let dir = tempfile::tempdir().unwrap();
        let hooks_path = dir.path().join("hooks.json");
        std::fs::write(&hooks_path, json!({"toolBefore": [{"tool": "shell", "action": "deny", "reason": "v1"}]}).to_string()).unwrap();
        let bus = HookBus::new(dir.path().to_path_buf(), tokens.maintenance_io, Arc::new(NoProcesses), None, None, None);
        let common = HookCommon::default();
        let args = json!({"command": "echo hi"});
        let call = ToolCall { session_id: "s1", call_id: "c1", name: "shell", args: &args, cwd: dir.path(), common: &common };

        let first = bus.before_tool(&call).await.unwrap();
        assert_eq!(first.action, "deny");
        assert_eq!(first.reason.as_deref(), Some("v1"));

        // Same-length rapid write inside the racy-clean window must still invalidate the cache.
        std::fs::write(&hooks_path, json!({"toolBefore": [{"tool": "shell", "action": "deny", "reason": "v2"}]}).to_string()).unwrap();
        let second = bus.before_tool(&call).await.unwrap();
        assert_eq!(second.action, "deny");
        assert_eq!(second.reason.as_deref(), Some("v2"));

        std::fs::write(&hooks_path, json!({"toolBefore": [{"tool": "shell", "action": "deny", "reason": "v3-updated"}]}).to_string()).unwrap();
        let third = bus.before_tool(&call).await.unwrap();
        assert_eq!(third.action, "deny");
        assert_eq!(third.reason.as_deref(), Some("v3-updated"));

        // Revoking a trusted project via a same-length config.json rewrite must take effect immediately.
        let proj_a = dir.path().join("proj_a");
        let proj_b = dir.path().join("proj_b");
        std::fs::create_dir_all(proj_a.join(".mixdog")).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();
        std::fs::write(
            proj_a.join(".mixdog").join("hooks.json"),
            json!({"hooks": {"PreToolUse": [{"matcher": "shell", "hooks": [{"type": "command", "command": "echo ok"}]}]}}).to_string(),
        )
        .unwrap();
        let config_path = dir.path().join("config.json");
        std::fs::write(&config_path, json!({"trustedProjects": [proj_a.to_string_lossy()]}).to_string()).unwrap();
        let trusted_load = bus.load(&proj_a).await.unwrap();
        assert!(!trusted_load.config.events["PreToolUse"][0].handlers[0].untrusted);

        std::fs::write(&config_path, json!({"trustedProjects": [proj_b.to_string_lossy()]}).to_string()).unwrap();
        let revoked_load = bus.load(&proj_a).await.unwrap();
        assert!(revoked_load.config.events["PreToolUse"][0].handlers[0].untrusted);
    }

    #[tokio::test]
    async fn hooks_io_pool_recovers_from_panic_and_runs_concurrent_jobs() {
        let panicked = hooks_io::run(|| -> usize { panic!("intentional hooks_io panic") }).await;
        assert!(panicked.as_ref().is_err_and(|msg| msg.contains("panicked")), "{panicked:?}");

        let (a_entered_tx, a_entered_rx) = tokio::sync::oneshot::channel();
        let (b_started_tx, b_started_rx) = std::sync::mpsc::channel();
        let job_a = tokio::spawn(async move {
            hooks_io::run(move || {
                let _ = a_entered_tx.send(());
                b_started_rx.recv_timeout(Duration::from_secs(5)).expect("second worker must run concurrently")
            })
            .await
        });
        a_entered_rx.await.expect("first worker started");
        let job_b = tokio::spawn(async move {
            hooks_io::run(move || {
                let _ = b_started_tx.send(42usize);
                7usize
            })
            .await
        });
        let (res_a, res_b) = tokio::join!(job_a, job_b);
        assert_eq!(res_a.unwrap().unwrap(), 42);
        assert_eq!(res_b.unwrap().unwrap(), 7);
    }

    #[tokio::test]
    async fn hook_bus_no_hooks_fast_path_skips_payload_build_without_observer() {
        let tokens = mixdog_rt::testing::tokens();
        let dir = tempfile::tempdir().unwrap();
        let bus = HookBus::new(dir.path().to_path_buf(), tokens.maintenance_io, Arc::new(NoProcesses), None, None, None);

        let dispatched =
            bus.dispatch_lazy("PostToolUse", dir.path(), Some("read"), || panic!("payload must not be built without observer or matching handlers")).await;
        assert_eq!(dispatched, Dispatched::default());

        let observer = Arc::new(RecordingObserver(Mutex::new(Vec::new())));
        let observed = HookBus::new(
            dir.path().to_path_buf(),
            tokens.maintenance_io,
            Arc::new(NoProcesses),
            None,
            None,
            Some(Arc::clone(&observer) as Arc<dyn HookObserver>),
        );
        let dispatched = observed.dispatch_lazy("PostToolUse", dir.path(), Some("read"), || json!({"tool_name": "read"})).await;
        assert_eq!(dispatched, Dispatched::default());
        let events = observer.0.lock().unwrap();
        assert_eq!(events.as_slice(), &[("PostToolUse".to_owned(), json!({"tool_name": "read"}))]);
    }
}
