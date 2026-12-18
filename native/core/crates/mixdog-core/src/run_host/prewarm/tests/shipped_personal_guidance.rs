use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use mixdog_core_agents::agents::{AgentDefinitions, AgentEvidence};
use mixdog_core_api::domain::tool::ToolIo;
use mixdog_core_api::mock::MockStatePublisher;
use mixdog_core_config::config::{AgentRoutes, Config, ConfigLanes};
use mixdog_core_prompt::prompt::compose::PART_SEPARATOR;
use mixdog_core_prompt::prompt::probes::StartupObservations;
use mixdog_core_prompt::prompt::real_sources::RealSources;
use mixdog_rt::CancellationToken;
use serde_json::Value;

use super::{ComposeJob, Fixed, PromptFacts, StartupProbes, compose, probes_for, write_world};
use crate::run_host::prompt_session::{
    PromptPaths, SessionPrompt, SessionPromptInput, compose_session_prompt, read_session_prompt_files, session_prompt_wants,
};
use crate::run_host::workflow_surface::catalog::{LeadParts, LeadPrompt};
use crate::run_host::workflow_surface::instructions::OrchestrationTexts;

const REVIEWER_DESCRIPTION: &str =
    "Analyze a named code scope or independently review an integrated change for missed requirements, reachable regressions and material verification gaps.";
const REVIEWER_GATE: &str = "when Reviewer is listed and the workflow and orchestration mode permit delegation. Otherwise Lead reviews it directly.";
const CODING_REPORT: &str = "When a review is due, assess findings against the brief.";
const BOT_REPORT: &str = "Relay agent reports faithfully, including failures and material gaps.";

struct NoHomeEvidence;

#[async_trait]
impl AgentEvidence for NoHomeEvidence {
    async fn home_greeted(&self, _: &str) -> bool {
        false
    }

    async fn home_chatted(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }

    async fn mixy_owns_routines(&self) -> Result<bool, String> {
        Ok(false)
    }
}

struct ShippedPrompts {
    _world: tempfile::TempDir,
    io: ToolIo,
    probes: Arc<StartupProbes>,
    observed: Arc<StartupObservations>,
    facts: Arc<PromptFacts>,
    routes: AgentRoutes,
    definitions: Arc<AgentDefinitions>,
    lead: LeadPrompt,
}

impl ShippedPrompts {
    async fn new() -> Self {
        let world = tempfile::tempdir().unwrap();
        let plugin_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../src");
        let data = world.path().join("data");
        write_world(
            world.path(),
            &[
                ("config.json", r#"{"defaultsVersion":3,"agent":{"enabledAgents":["reviewer","advisor"]}}"#),
                ("data/bots/migration.json", r#"{"version":1,"bots":["helper"]}"#),
                ("data/bots/helper/AGENT.md", "---\nkind: bot\n---\nHelp with chores."),
                ("data/bots/helper/agent.json", r#"{"name":"Helper Bot","description":"Helps out."}"#),
            ],
        );
        let tokens = mixdog_rt::testing::tokens();
        let lane = tokens.interactive_io;
        let lanes = ConfigLanes { read: lane, write: tokens.durability_io };
        let (config, _) = Config::open(world.path().join("config.json"), Arc::new(MockStatePublisher::default()), lanes).await.unwrap();
        let routes = AgentRoutes::new(config, &data);
        let definitions = Arc::new(AgentDefinitions::new(
            &plugin_root,
            &data,
            lane,
            routes.clone(),
            Arc::new(NoHomeEvidence),
            Arc::new(|| Value::Null),
            world.path().join("tasks"),
        ));
        let texts = OrchestrationTexts::new(lane, &plugin_root, &data);
        let lead = LeadPrompt::new(definitions.clone(), texts, lane, &data);
        let (io, probes) = probes_for(&tokens);
        let observed = Arc::new(StartupObservations::new(Arc::new(Fixed)));
        let facts =
            Arc::new(PromptFacts { plugin_root, data_dir: data, home_dir: world.path().join("home"), path_env: String::new(), stored_instruction_files: None });
        Self { _world: world, io, probes, observed, facts, routes, definitions, lead }
    }

    async fn render(&self, input: SessionPromptInput<'static>, parts: LeadParts) -> SessionPrompt {
        let wants = session_prompt_wants(&with_parts(input, &parts));
        let parts = Arc::new(parts);
        let read_parts = parts.clone();
        let job = ComposeJob {
            wants,
            reads: Arc::new(move |paths: PromptPaths<'_>| read_session_prompt_files(&with_parts(input, &read_parts), &paths)),
            assemble: Arc::new(move |paths: PromptPaths<'_>, sources: &RealSources<'_>| compose_session_prompt(&with_parts(input, &parts), &paths, sources)),
        };
        compose(&self.io, &self.probes, &self.observed, self.facts.clone(), &CancellationToken::new(), job).await.unwrap()
    }
}

fn with_parts<'a>(input: SessionPromptInput<'static>, parts: &'a LeadParts) -> SessionPromptInput<'a> {
    SessionPromptInput {
        orchestration_context: &parts.orchestration_context,
        agent_catalog_context: &parts.agent_catalog_context,
        contact_catalog_context: &parts.contact_catalog_context,
        ..input
    }
}

fn session() -> SessionPromptInput<'static> {
    SessionPromptInput { session_id: "guidance", provider: "anthropic", model: "claude-sonnet-4-5", instruction_files_context: Some(""), ..Default::default() }
}

fn progress_and_reports(core: &str) -> String {
    core.split(PART_SEPARATOR)
        .find(|part| part.starts_with("# Progress and Reports\n\n"))
        .expect("mode-specific progress and reports")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn assert_reviewer_catalog_entry(core: &str) {
    let row = format!("- Reviewer (reviewer): {REVIEWER_DESCRIPTION}");
    assert!(core.lines().any(|line| line == row.as_str()), "{core}");
    assert_eq!(core.matches("one fresh Reviewer").count(), 1, "{core}");
    assert!(core.split_whitespace().collect::<Vec<_>>().join(" ").contains(REVIEWER_GATE), "{core}");
}

#[tokio::test]
async fn coding_modes_keep_their_delegation_rules_and_one_reviewer_instruction() {
    let shipped = ShippedPrompts::new().await;
    for (mode, mode_rule) in [
        ("none", "Only when the user explicitly asks for delegation"),
        ("focused", "Lead executes the main scope directly."),
        ("balanced", "Delegate independent work by coherent feature or module"),
        ("swarm", "Name one owner for integration across a shared contract."),
    ] {
        let parts = shipped.lead.lead_prompt_parts(mode, false, "lead").await.unwrap();
        let prompt = shipped.render(SessionPromptInput { orchestration_mode: mode, ..session() }, parts).await;
        let core = prompt.blocks.core.as_deref().unwrap();
        let base = prompt.blocks.base.as_deref().unwrap();
        assert!(core.contains(mode_rule), "{mode}: {core}");
        let common = core.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(common.contains("stop exploring and reply with findings, current state and unfinished work"), "{mode}: {core}");
        assert!(common.contains("If it gives none, review non-trivial behavioral changes by any author"), "{mode}: {core}");
        let reports = progress_and_reports(core);
        assert!(reports.contains(CODING_REPORT), "{mode}: {reports}");
        assert!(
            reports.contains("an unmet in-scope requirement, a violation of an applicable contract, or a reachable failure the change introduces or worsens."),
            "{mode}: {reports}"
        );
        assert!(reports.contains("Send only the fixes to the same reviewer"), "{mode}: {reports}");
        assert!(reports.contains("never report it as done."), "{mode}: {reports}");
        assert!(!reports.contains(BOT_REPORT), "{mode}: {reports}");
        assert_reviewer_catalog_entry(core);
        assert!(!base.contains("one fresh Reviewer"), "{mode}: {base}");
        assert!(base.contains("test their shared assumption"), "{mode}: {base}");
        assert!(common.contains("If the user specifies only reasoning effort, pass only `effort`."), "{mode}: {core}");
        assert!(common.contains("In a managed worktree, omit `cwd`"), "{mode}: {core}");
        assert!(common.contains("Omit route overrides unless the user requests a change."), "{mode}: {core}");
        let retry = base.split_whitespace().collect::<Vec<_>>().join(" ");
        for rule in [
            "Keep requested services and apps running for their intended lifetime",
            "Trust what a successful edit confirms.",
            "Correct invalid fields or types from the schema error.",
            "Use `todo` to track distinct deliverables",
            "Skip it for focused lookups or a localized change and its checks",
            "Use direct lookups for focused questions",
            "Ground task dates, versions and paths in supplied evidence.",
            "avoid interference, excessive output and wasted work",
            "It holds until the user asks for that action again",
            "Rely on notifications, never poll or launch a duplicate",
            "Repeat an external write only once you confirm it did not land.",
            "stop that approach, try viable alternatives",
            "Respect configured fallbacks.",
            "Let runtime recovery finish before retrying.",
            "Tool calls or results quoted in prose do not establish execution.",
            "did not start and asks for another call",
            "Check what took effect after an uncertain outcome",
        ] {
            assert!(retry.contains(rule), "{mode} missing {rule}: {retry}");
        }
    }
}

#[tokio::test]
async fn lead_rules_and_catalog_use_the_same_tool_limits_as_shared_rules() {
    use std::sync::LazyLock;
    static ALLOW: LazyLock<Vec<String>> = LazyLock::new(|| ["AGENT", "grep", "worktree"].map(String::from).to_vec());
    static NO_WORKTREE: LazyLock<Vec<String>> = LazyLock::new(|| vec!["worktree".into()]);
    static NO_AGENT: LazyLock<Vec<String>> = LazyLock::new(|| vec!["agent".into()]);
    let shipped = ShippedPrompts::new().await;
    for (denied, allow, delegate, manage) in [
        (NO_WORKTREE.as_slice(), Some(ALLOW.as_slice()), true, false),
        (NO_AGENT.as_slice(), Some(ALLOW.as_slice()), false, true),
        (&[], Some(&[][..]), false, false),
    ] {
        let parts = shipped.lead.lead_prompt_parts("balanced", false, "lead").await.unwrap();
        let prompt = shipped.render(SessionPromptInput { rule_omit_tools: denied, allow_tools: allow, ..session() }, parts).await;
        let core = prompt.blocks.core.as_deref().unwrap();
        let base = prompt.blocks.base.as_deref().unwrap();
        assert_eq!(core.contains("In a managed worktree"), delegate && manage);
        assert_eq!(core.contains("isolation: \"worktree\""), delegate);
        assert_eq!(core.contains("one fresh Reviewer"), delegate);
        assert_eq!(core.contains("- Reviewer (reviewer):"), delegate);
        assert_eq!(core.contains("Delegate independent work"), delegate);
        assert_eq!(base.contains("Separate-branch work"), manage);
        assert_eq!(base.contains("`grep`"), delegate || manage);
        for absent in ["`code_graph`", "`glob`", "`find`", "`list`", "`read`", "# Editing", "Author files", "Trust what a successful edit"] {
            assert!(!base.contains(absent), "{absent}: {base}");
        }
    }
}

#[tokio::test]
async fn turning_off_reviewer_keeps_each_leads_report_guidance() {
    let shipped = ShippedPrompts::new().await;
    shipped.routes.set_disabled("reviewer", true).await.unwrap();
    for (agent_mode, report) in [(false, CODING_REPORT), (true, BOT_REPORT)] {
        let parts = shipped.lead.lead_prompt_parts("balanced", agent_mode, "lead").await.unwrap();
        let input = SessionPromptInput { agent_mode, agent: agent_mode.then_some("lead"), orchestration_mode: "balanced", ..session() };
        let prompt = shipped.render(input, parts).await;
        let core = prompt.blocks.core.as_deref().unwrap();
        assert!(core.contains("- Advisor (advisor):"), "{core}");
        assert!(!core.contains("- Reviewer (reviewer):"), "{core}");
        assert!(core.split_whitespace().collect::<Vec<_>>().join(" ").contains(REVIEWER_GATE), "{core}");
        assert!(progress_and_reports(core).contains(report), "{core}");

        let parts = shipped.lead.lead_prompt_parts("balanced", agent_mode, "lead").await.unwrap();
        let no_delegation = shipped.render(SessionPromptInput { delegation_free: true, ..input }, parts).await;
        let no_delegation = no_delegation.blocks.core.as_deref().unwrap();
        assert!(no_delegation.contains("Before committing or reporting, check the integrated result"), "{no_delegation}");
        assert!(!no_delegation.contains("one fresh Reviewer"), "{no_delegation}");
    }
}

#[tokio::test]
async fn bots_use_bot_report_guidance_with_the_available_agent_catalog() {
    let shipped = ShippedPrompts::new().await;
    for (agent, identity) in [("lead", "You are Mixy, the user's assistant in Mixdog."), ("helper", "You are Helper Bot. Your role: Helps out.")] {
        let parts = shipped.lead.lead_prompt_parts("balanced", true, agent).await.unwrap();
        let prompt = shipped.render(SessionPromptInput { agent_mode: true, agent: Some(agent), ..session() }, parts).await;
        let core = prompt.blocks.core.as_deref().unwrap();
        assert!(core.contains(identity), "{agent}: {core}");
        assert!(core.contains("`notify: false`"), "{agent}: {core}");
        let reports = progress_and_reports(core);
        assert!(reports.contains("Quick tool use"), "{agent}: {reports}");
        assert!(reports.contains(BOT_REPORT), "{agent}: {reports}");
        assert!(!core.contains("When a review is due,") && !core.contains("Before your first tool call"), "{agent}: {core}");
        assert_reviewer_catalog_entry(core);
    }
}

#[tokio::test]
async fn worker_tiers_reach_the_lead_and_delegates_without_user_copies() {
    let shipped = ShippedPrompts::new().await;
    let tiers = [
        ("worker", "do not require components to change together", "Default implementation agent."),
        ("advanced-worker-2", "implementation approach are already clear", "Coordinated implementation agent."),
        ("senior-worker-2", "material design choice open within the existing architecture", "Subsystem-level implementation agent."),
        ("heavy-worker", "interacting state or lifetime invariants", "Own high-complexity implementation through staged delivery."),
    ];
    let defaults = shipped.lead.lead_prompt_parts("balanced", false, "lead").await.unwrap();
    for (id, _, _) in tiers {
        assert!(!defaults.agent_catalog_context.contains(&format!("({id}):")), "enabled by default: {id}");
        shipped.routes.set_disabled(id, false).await.unwrap();
    }
    let parts = shipped.lead.lead_prompt_parts("balanced", false, "lead").await.unwrap();
    for (id, criterion, role) in tiers {
        assert!(parts.agent_catalog_context.lines().any(|line| line.contains(&format!("({id}):")) && line.contains(criterion)), "missing tier: {id}");
        let prompt = shipped.render(SessionPromptInput { owner_is_agent: true, agent: Some(id), ..session() }, LeadParts::default()).await;
        assert!(prompt.blocks.core.as_deref().unwrap().contains(&format!("## {id}\n\n{role}")), "missing delegate instructions: {id}");
    }
}

#[tokio::test]
async fn delegated_reviewer_and_advisor_keep_their_own_roles() {
    let shipped = ShippedPrompts::new().await;
    let reviewer = shipped.definitions.load("reviewer").await.unwrap().unwrap();
    assert_eq!(reviewer.description, REVIEWER_DESCRIPTION);
    for (agent, role_text) in [("reviewer", "## reviewer\n\nFor analysis,"), ("advisor", "## advisor\n\nIndependent technical advisor.")] {
        assert!(shipped.definitions.load(agent).await.unwrap().unwrap().no_file_edits, "{agent} must exclude file editing tools");
        static NO_EDITS: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| vec!["edit".into(), "apply_patch".into()]);
        let prompt = shipped
            .render(SessionPromptInput { owner_is_agent: true, agent: Some(agent), rule_omit_tools: &NO_EDITS, ..session() }, LeadParts::default())
            .await;
        assert!(!prompt.blocks.base.as_deref().unwrap().contains("# Editing"));
        let core = prompt.blocks.core.as_deref().unwrap();
        assert!(core.contains(role_text), "{agent}: {core}");
        assert!(core.contains("Follow the shared tool and verification retry rules."), "{agent}: {core}");
        assert!(core.contains("Use shell and service tools to gather evidence"), "{agent}: {core}");
        assert!(!core.contains("# Progress and Reports"), "{agent}: {core}");
        assert!(!core.contains("one fresh Reviewer"), "{agent}: {core}");
        let role = core.split_whitespace().collect::<Vec<_>>().join(" ");
        if agent == "reviewer" {
            assert!(
                role.contains("an unmet in-scope requirement, a violation of an applicable contract, or a reachable failure the change introduces or worsens."),
                "{core}"
            );
            assert!(core.contains("Separate material verification gaps from defects."), "{core}");
            assert!(!core.contains("Independent technical advisor."), "{core}");
        } else {
            assert!(role.contains("Lead owns implementation, delegation, approvals and final verification."), "{core}");
            assert!(!core.contains("## reviewer"), "{core}");
        }
    }
}
