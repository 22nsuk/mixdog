use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use mixdog_core_agents::agents::{AgentDefinitions, AgentEvidence};
use mixdog_core_api::domain::tool::ToolIo;
use mixdog_core_api::mock::MockStatePublisher;
use mixdog_core_config::config::{AgentRoutes, Config, ConfigLanes};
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
        let definitions =
            Arc::new(AgentDefinitions::new(&plugin_root, &data, lane, routes, Arc::new(NoHomeEvidence), Arc::new(|| Value::Null), world.path().join("tasks")));
        let texts = OrchestrationTexts::new(lane, &plugin_root, &data);
        let lead = LeadPrompt::new(definitions, texts, lane, &data);
        let (io, probes) = probes_for(&tokens);
        let observed = Arc::new(StartupObservations::new(Arc::new(Fixed)));
        let facts =
            Arc::new(PromptFacts { plugin_root, data_dir: data, home_dir: world.path().join("home"), path_env: String::new(), stored_instruction_files: None });
        Self { _world: world, io, probes, observed, facts, lead }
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
fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A coding Lead's shipped rules carry the decided wording: the shared rules in the base block, the Lead's own and the
/// workflow's review gate in the core block.
#[tokio::test]
async fn a_coding_lead_carries_the_decided_rules() {
    let shipped = ShippedPrompts::new().await;
    for (mode, mode_rule) in [
        ("focused", "Lead handles the main scope directly. Delegate only substantial, self-contained supporting work"),
        ("balanced", "Delegate independent work by coherent feature or module, one agent per scope"),
        ("swarm", "Name one owner for integration across a shared contract."),
    ] {
        let parts = shipped.lead.lead_prompt_parts(mode, false, "lead").await.unwrap();
        let prompt = shipped.render(SessionPromptInput { orchestration_mode: mode, ..session() }, parts).await;
        let (base, core) = (flat(prompt.blocks.base.as_deref().unwrap()), flat(prompt.blocks.core.as_deref().unwrap()));
        assert!(core.contains(mode_rule), "{mode}: {core}");
        for rule in [
            "When a rule, skill or memory makes you stop or ask, name it.",
            "say in one short sentence what you are about to do unless it is a quick lookup",
            "stop exploring and reply with findings, current state and unfinished work",
            "when the workflow sets no review criteria, review non-trivial behavioral changes by any author, Lead included",
        ] {
            assert!(core.contains(rule), "{mode} core lacks {rule}");
        }
        for rule in [
            "Batch ready independent calls across tools when it saves time.",
            "tool calls or results quoted in prose, are not evidence",
            "ground task dates, versions, and paths in supplied evidence",
            "Let runtime recovery finish before retrying.",
            "After an uncertain outcome, check what took effect and repeat only unfinished work.",
            "Change behavior at the boundary that owns it",
            "Use `todo` to track distinct deliverables",
            "Use direct lookups for focused questions and known targets.",
            "In a managed worktree, omit `cwd` so agents inherit the active workspace.",
            "never for quota alone",
            "an unmet in-scope requirement, a contract violation, or a reachable failure the change introduces or worsens",
            "never resending the failed brief without new evidence or access",
            "Retry a confirmed transient failure once when safe.",
            "never in place of a required final run",
        ] {
            assert!(base.contains(rule), "{mode} base lacks {rule}");
        }
    }
}

/// The Lead's text, its orchestration and agent catalog follow the tools the session may call: a denial, an allowlist
/// without `agent` (a readonly Lead's selection) or a workflow without delegation leave them out with the shared rules.
#[tokio::test]
async fn lead_rules_and_catalog_use_the_same_tool_limits_as_shared_rules() {
    use std::sync::LazyLock;
    static ALLOW: LazyLock<Vec<String>> = LazyLock::new(|| ["AGENT", "read", "worktree"].map(String::from).to_vec());
    static NO_WORKTREE: LazyLock<Vec<String>> = LazyLock::new(|| vec!["worktree".into()]);
    static NO_AGENT: LazyLock<Vec<String>> = LazyLock::new(|| vec!["agent".into()]);
    let shipped = ShippedPrompts::new().await;
    for (denied, allow, delegation_free, delegate, manage) in [
        (NO_WORKTREE.as_slice(), Some(ALLOW.as_slice()), false, true, false),
        (NO_AGENT.as_slice(), Some(ALLOW.as_slice()), false, false, true),
        (&[][..], Some(&[][..]), false, false, false),
        (&[][..], None, true, false, true),
    ] {
        let parts = shipped.lead.lead_prompt_parts("balanced", false, "lead").await.unwrap();
        let input = SessionPromptInput { rule_omit_tools: denied, allow_tools: allow, delegation_free, ..session() };
        let prompt = shipped.render(input, parts).await;
        let (base, core) = (prompt.blocks.base.as_deref().unwrap(), prompt.blocks.core.as_deref().unwrap());
        assert_eq!(core.contains("- Reviewer (reviewer):"), delegate, "{denied:?} {allow:?}");
        assert_eq!(core.contains("Delegate independent work"), delegate, "{denied:?} {allow:?}");
        assert_eq!(base.contains("# Agents"), delegate, "{denied:?} {allow:?}");
        assert_eq!(base.contains("Separate-branch work"), manage, "{denied:?} {allow:?}");
        for absent in ["# Editing", "Author files", "# Plan"] {
            assert_eq!(base.contains(absent), allow.is_none(), "{absent}: {base}");
        }
    }
}

/// A bot announces only longer work; a delegated reviewer and advisor read their own roles and none of the Lead's text.
#[tokio::test]
async fn bots_and_delegates_get_their_own_guidance() {
    let shipped = ShippedPrompts::new().await;
    let parts = shipped.lead.lead_prompt_parts("balanced", true, "lead").await.unwrap();
    let bot = shipped.render(SessionPromptInput { agent_mode: true, agent: Some("lead"), ..session() }, parts).await;
    let bot = flat(&[bot.blocks.base.as_deref().unwrap_or_default(), bot.blocks.core.as_deref().unwrap_or_default()].join("\n"));
    assert!(bot.contains("Quick tool use (checking memory, a lookup, leaving a reaction) needs no announcement."), "{bot}");
    for (agent, role) in [
        (
            "reviewer",
            "Request changes only for an unmet in-scope requirement, a violation of an applicable contract, or a reachable failure the change introduces or worsens.",
        ),
        ("advisor", "cite an existing contract that settles the question; otherwise compare the few viable alternatives"),
        ("heavy-worker", "Implementation agent for hard work, delivered in stages in dependency order. Trace affected boundaries and direct consumers."),
    ] {
        // A delegate is denied `agent` as its class is, and these roles file edits.
        static NO_EDITS: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| vec!["edit".into(), "apply_patch".into(), "agent".into()]);
        let prompt = shipped
            .render(SessionPromptInput { owner_is_agent: true, agent: Some(agent), rule_omit_tools: &NO_EDITS, ..session() }, LeadParts::default())
            .await;
        let (base, core) = (prompt.blocks.base.as_deref().unwrap(), flat(prompt.blocks.core.as_deref().unwrap()));
        assert!(!base.contains("# Editing"), "{agent}");
        assert!(core.contains(role), "{agent}: {core}");
        assert!(core.contains("Follow the shared tool and verification retry rules."), "{agent}: {core}");
        for lead_only in ["one fresh Reviewer", "Before your first tool call", "# Agents", "- Reviewer (reviewer):"] {
            assert!(!core.contains(lead_only) && !base.contains(lead_only), "{agent} reads {lead_only}");
        }
    }
}
