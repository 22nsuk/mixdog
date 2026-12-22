pub(crate) mod clock;
pub(crate) mod deferred;
pub(crate) mod listing;
mod retained;
mod zone_names;

use mixdog_core_prompt::prompt::notice;
use mixdog_core_session::session::prompt_notice::Revisions;
use mixdog_core_session::session::reminders;
use mixdog_core_session::session::session_options::has_todo_tool;
use mixdog_core_session::session::thread_switches::can_delegate;
use mixdog_core_session::session::thread_switches::mode_notice_text;
use mixdog_store::schema::record::Header;
use serde_json::Value;

pub use self::clock::prompt_content_text;
pub use self::listing::AgentEntry;
pub use self::listing::agent_list_entries;
pub use self::retained::is_retained;
pub use self::retained::resubmit;

/// What the turn's reminders are read from.
pub struct Facts<'a> {
    /// The session record at the turn's start, after its settings were reconciled.
    pub header: &'a Header,
    /// The conversation's stored rows before this turn (the system prefix is the header's).
    pub prior: &'a [Value],
    /// `promptContentText(input.prompt)`: the human's words as text, before any reminder.
    pub prompt_text: &'a str,
    /// `!turnPromptSource?.source`: a real prompt, not a Goal turn or a task notification.
    pub genuine: bool,
    /// `currentAgents`: the agents enabled at the turn's start; `None` for a session that gets no agent list reminder.
    pub current_agents: Option<&'a [AgentEntry]>,
    /// `orchestrationInstructions(mode)` of [`carried_mode`], when a pending mode notice needs it.
    pub mode_instructions: Option<&'a str>,
    /// The Goal reminder's text (`snapshotPendingGoalReminder`), read by the actor at the turn's start.
    pub goal: Option<&'a str>,
    /// The session's role is a hidden agent.
    pub hidden_agent: bool,
    /// `Date.now()` at the turn's preparation.
    pub now_ms: f64,
}

/// The block a turn carries and what it leaves on the user message.
#[derive(Clone, Debug, PartialEq)]
pub struct Reminders {
    /// The reminders joined by a blank line; empty when the turn carries none.
    pub block: String,
    /// `meta.agentListing`.
    pub agent_listing: Option<Value>,
    /// What the actor acknowledges once the turn is accepted.
    pub revisions: Revisions,
}

/// The mode whose notice text the host must supply: a pending orchestration mode switch with no overlay holding the
/// text (`orchestrationModeNoticeContent({ mode, carried: true })` needs `orchestrationInstructions(mode)`).
pub fn carried_mode(header: &Header) -> Option<String> {
    reminders::orchestration_notice(header).filter(|pending| pending.overlay.is_none()).map(|pending| pending.mode)
}

/// `todoStartReminder(session)` of a genuine prompt: a delegated agent's brief with no open list asks for one.
fn todo_start(header: &Header, hidden_agent: bool) -> Option<String> {
    let delegated = mixdog_store::agent_mode::is_agent_owner(header);
    let open = mixdog_core_ports::ports::todo_list::list_of(header).open_items().len();
    mixdog_core_run::run_host::guards::todo_start_reminder(delegated, hidden_agent, has_todo_tool(header), open)
}

#[test]
fn a_delegated_brief_can_nudge_a_loadable_todo_but_not_a_denied_one() {
    use serde_json::json;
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
    use serde_json::json;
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

impl Reminders {
    /// `withRuntimeUserContext(message, { suffix: suffixUserTurnReminders('', block) })` over the reminders' meta;
    /// `None` for content that is neither text nor blocks.
    pub fn carry(&self, message: &Value) -> Option<Value> {
        notice::carry_reminders(message, &self.block, self.agent_listing.as_ref(), self.revisions.settings)
    }
}

/// The turn's reminder block, in Node's order.
pub fn build(facts: &Facts<'_>) -> Result<Reminders, String> {
    let header = facts.header;
    let mut parts: Vec<String> = Vec::new();
    let mut revisions = Revisions::default();
    let mut push = |content: String| {
        if !content.is_empty() {
            parts.push(content);
        }
    };

    if let Some(workflow) = reminders::workflow_notice(header) {
        revisions.workflow = workflow.revision;
        push(workflow.content);
    }
    if let Some((revision, content)) = notice::snapshot_pending(header) {
        revisions.settings = Some(revision);
        push(content);
    }
    if let Some(mode) = reminders::orchestration_notice(header) {
        revisions.orchestration = mode.revision;
        let delegates = can_delegate(header);
        match mode.overlay {
            Some(content) if delegates => push(content),
            overlay => {
                let missing = || format!("the {} orchestration mode notice has no instructions to carry", mode.mode);
                let instructions = if delegates { Some(facts.mode_instructions.ok_or_else(missing)?) } else { None };
                push(mode_notice_text(&mode.mode, overlay.is_none(), &[], instructions));
            }
        }
    }
    let listed = listing::notice(header, facts.prior, facts.current_agents);
    if let Some(listed) = &listed {
        push(listed.content.clone());
    }
    if let Some(workspace) = reminders::workspace_notice(header) {
        revisions.workspace = workspace.revision;
        push(workspace.content);
    }
    if let Some(setup) = reminders::setup_notice(header) {
        revisions.setup = setup.revision;
        push(setup.content);
    }
    let time = clock::block(facts.prompt_text, facts.now_ms);
    if !time.is_empty() {
        push(format!("<system-reminder>\n# Current Time\n{time}\n</system-reminder>"));
    }
    if let Some(delta) = deferred::notice(header) {
        revisions.deferred = Some(delta.revision);
        push(delta.content);
    }
    if let Some(goal) = facts.goal {
        push(goal.to_owned());
    }
    if facts.genuine
        && let Some(start) = todo_start(header, facts.hidden_agent)
    {
        push(start);
    }
    Ok(Reminders { block: parts.join("\n\n"), agent_listing: listed.map(|listed| listed.meta), revisions })
}
