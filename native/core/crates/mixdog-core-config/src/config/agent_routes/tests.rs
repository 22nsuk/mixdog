use std::sync::Arc;

use mixdog_core_api::mock::MockStatePublisher;
use serde_json::Value;
use serde_json::json;

use super::*;
use crate::config::ConfigLanes;

fn route(model: &str) -> Value {
    json!({ "provider": "openai", "model": model, "effortAuto": false })
}

fn bot_file(dir: &tempfile::TempDir, bot: &str) -> Value {
    let text = std::fs::read(dir.path().join("bots").join(bot).join("agent.json")).unwrap();
    serde_json::from_slice(&text).unwrap()
}

fn ids(value: &Value) -> Vec<&str> {
    value.as_array().unwrap().iter().map(|id| id.as_str().unwrap()).collect()
}

/// The explorer, maintainer and title hosts ask `agent_disabled` of the agent section they are
/// handed; it is the stored section, read as `effectiveDisabledAgents` reads it.
#[test]
fn a_stored_section_reads_as_the_effective_roster() {
    let section = json!({ "enabledAgents": ["maintainer"], "disabledAgents": ["Custom"] });
    let agent = section.as_object().unwrap();
    assert!(!agent_disabled(agent, " Maintainer ") && !agent_disabled(agent, "other"));
    assert!(agent_disabled(agent, "explore") && agent_disabled(agent, "worker") && agent_disabled(agent, "custom"));
    assert!(agent_disabled(&Map::new(), "maintainer"), "a section that says nothing keeps the default roster off");
}

#[test]
fn ids_normalise_like_node() {
    assert_eq!(agent_id_key("  Front_Worker x "), "front-worker-x");
    assert_eq!(agent_id_key("a__ b"), "a-b");
}

async fn routes(dir: &tempfile::TempDir, agent: Value, split: bool) -> AgentRoutes {
    let tokens = mixdog_rt::testing::tokens();
    let lanes = ConfigLanes { read: tokens.interactive_io, write: tokens.durability_io };
    let path = dir.path().join("mixdog-config.json");
    std::fs::write(&path, serde_json::to_vec(&json!({ "defaultsVersion": 2, "agent": agent, "desktop": { "zoom": 1 } })).unwrap()).unwrap();
    if split {
        let bots = dir.path().join("bots");
        std::fs::create_dir_all(bots.join("ada")).unwrap();
        std::fs::write(bots.join("migration.json"), r#"{"version":1,"bots":["moved"]}"#).unwrap();
    }
    let (config, _) = Config::open(path, Arc::new(MockStatePublisher::default()), lanes).await.unwrap();
    AgentRoutes::new(config, dir.path())
}
#[tokio::test]
async fn homes_follow_the_store_rules() {
    let dir = tempfile::tempdir().unwrap();
    let routes = routes(&dir, json!({}), true).await;
    assert_eq!(routes.home("lead").await.unwrap(), RouteHome::Mixy);
    assert_eq!(routes.home("ada").await.unwrap(), RouteHome::StoreBot);
    assert_eq!(routes.home("moved").await.unwrap(), RouteHome::StoreBot);
    assert_eq!(routes.home("mixy").await.unwrap(), RouteHome::Config);
    assert_eq!(routes.home(".hidden").await.unwrap(), RouteHome::Config);
    assert_eq!(routes.home("worker").await.unwrap(), RouteHome::Config);
    let before_split = tempfile::tempdir().unwrap();
    let routes = self::routes(&before_split, json!({}), false).await;
    assert_eq!(routes.home("ada").await.unwrap(), RouteHome::Config);
}
#[tokio::test]
async fn a_config_agent_keeps_its_route_and_off_state_apart() {
    let dir = tempfile::tempdir().unwrap();
    let routes = routes(&dir, json!({ "default": "p", "agents": { "bad": { "provider": "x" } } }), false).await;
    assert_eq!(routes.own_route("worker").await.unwrap(), json!({}));
    routes.save_route("worker", route("a"), true).await.unwrap();
    assert!(routes.is_disabled("Worker"));
    assert_eq!(routes.own_route("worker").await.unwrap(), route("a"));
    // The incomplete route and the other sections of the file are handled as Node does.
    let agent = routes.config.agent();
    assert_eq!(agent["agents"], json!({ "worker": route("a") }));
    // `worker` is off by default, so a file that keeps it off stores nothing for it.
    assert!(agent.get("disabledAgents").is_none() && agent.get("enabledAgents").is_none());
    assert_eq!(routes.config.get("desktop").unwrap(), json!({ "zoom": 1 }));
    routes.set_disabled("worker", false).await.unwrap();
    assert!(!routes.is_disabled("worker"));
    assert!(routes.config.agent().get("disabledAgents").is_none());
    assert_eq!(routes.own_route("worker").await.unwrap(), route("a"));
    routes.clear_route("worker").await.unwrap();
    assert_eq!(routes.own_route("worker").await.unwrap(), json!({}));
}
#[tokio::test]
async fn store_bots_and_mixy_write_their_own_folder() {
    let dir = tempfile::tempdir().unwrap();
    let routes = routes(&dir, json!({ "agents": { "lead": route("main") } }), true).await;
    std::fs::write(dir.path().join("bots/ada/agent.json"), r#"{"name":"Ada","route":{"provider":"x"}}"#).unwrap();
    assert_eq!(routes.own_route("ada").await.unwrap(), json!({}), "an incomplete route reads as none");
    routes.save_route("ada", route("b"), true).await.unwrap();
    assert_eq!(bot_file(&dir, "ada"), json!({ "name": "Ada", "route": route("b") }));
    assert!(routes.is_disabled("ada"));
    assert!(routes.config.agent()["agents"].as_object().unwrap().get("ada").is_none());
    // Mixy: its own folder, never the Lead's config route, and never switched off.
    routes.save_route("lead", route("m"), true).await.unwrap();
    assert_eq!(bot_file(&dir, "mixy"), json!({ "route": route("m") }));
    assert!(!routes.is_disabled("lead"));
    assert_eq!(routes.own_route("lead").await.unwrap(), route("m"));
    assert_eq!(routes.config.agent()["agents"]["lead"], route("main"));
    routes.clear_route("lead").await.unwrap();
    assert_eq!(bot_file(&dir, "mixy"), json!({}));
    assert_eq!(routes.own_route("lead").await.unwrap(), json!({}));
    // The previous content stays as the last good copy.
    assert_eq!(serde_json::from_slice::<Value>(&std::fs::read(dir.path().join("bots/mixy/agent.json.bak")).unwrap()).unwrap(), json!({ "route": route("m") }));
}
#[tokio::test]
async fn a_damaged_bot_file_reads_from_its_last_good_copy() {
    let dir = tempfile::tempdir().unwrap();
    let routes = routes(&dir, json!({}), true).await;
    routes.save_route("ada", route("b"), false).await.unwrap();
    routes.save_route("ada", route("c"), false).await.unwrap();
    std::fs::write(dir.path().join("bots/ada/agent.json"), b"\0\0").unwrap();
    assert_eq!(routes.own_route("ada").await.unwrap(), route("b"));
}
async fn routes_of(dir: &tempfile::TempDir, root: Value) -> AgentRoutes {
    let tokens = mixdog_rt::testing::tokens();
    let lanes = ConfigLanes { read: tokens.interactive_io, write: tokens.durability_io };
    let path = dir.path().join("mixdog-config.json");
    std::fs::write(&path, serde_json::to_vec(&root).unwrap()).unwrap();
    let (config, _) = Config::open(path, Arc::new(MockStatePublisher::default()), lanes).await.unwrap();
    AgentRoutes::new(config, dir.path())
}
/// A separated file stores the roster as the user's delta against the defaults: `disabledAgents` lists what
/// the user turned off beyond them, `enabledAgents` the default-off agents they turned on.
#[tokio::test]
async fn a_separated_file_holds_the_roster_as_a_delta() {
    let dir = tempfile::tempdir().unwrap();
    let routes = routes_of(&dir, json!({ "defaultsVersion": 2, "agent": { "enabledAgents": ["worker"], "disabledAgents": ["custom"] } })).await;
    assert!(!routes.is_disabled("worker") && routes.is_disabled("reviewer") && routes.is_disabled("custom") && !routes.is_disabled("other"));
    routes.set_disabled("custom", false).await.unwrap();
    routes.set_disabled("reviewer", false).await.unwrap();
    let agent = routes.config.agent();
    assert_eq!(ids(&agent["enabledAgents"]), ["reviewer", "worker"]);
    assert!(agent.get("disabledAgents").is_none());
    routes.set_disabled("worker", true).await.unwrap();
    routes.set_disabled("reviewer", true).await.unwrap();
    let agent = routes.config.agent();
    assert!(agent.get("enabledAgents").is_none() && agent.get("disabledAgents").is_none(), "the defaults alone are stored as nothing");
}

const WORKERS: [&str; 2] = ["advanced-worker-2", "senior-worker-2"];

fn stored(dir: &tempfile::TempDir) -> Value {
    serde_json::from_slice(&std::fs::read(dir.path().join("mixdog-config.json")).unwrap()).unwrap()
}

fn workers_on(routes: &AgentRoutes) -> Vec<&'static str> {
    WORKERS.into_iter().filter(|id| !routes.is_disabled(id)).collect()
}

/// What this fork's builds stored for the workers `on`: the mark, and the on ones twice.
fn fork_file(on: &[&str]) -> Value {
    let enabled = [on, &["reviewer"]].concat();
    let agents = json!({ WORKERS[0]: route("a"), WORKERS[1]: route("b") });
    let mut file = json!({ "defaultsVersion": 3, "personalWorkerRosterAdopted": true, "agent": { "agents": agents, "enabledAgents": enabled } });
    if !on.is_empty() {
        file["personalWorkerOptIns"] = json!(on);
    }
    file
}

/// A save of the agent list by an official build, which runs no pass over the fork's record.
async fn official_save(dir: &tempfile::TempDir, file: Value, toggled: &str, off: bool) -> Value {
    routes_of(dir, file).await.set_disabled(toggled, off).await.unwrap();
    stored(dir)
}

async fn booted(dir: &tempfile::TempDir, file: Value) -> AgentRoutes {
    let routes = routes_of(dir, file).await;
    routes.config.separate_defaults(1_710_000_000_000).await.unwrap();
    routes
}

/// The workers a build of this fork has on after its boot pass over `file`, with no file or route of theirs to go by.
fn on_in_a_fork_build(file: &Value) -> Vec<&'static str> {
    assert_eq!(file["personalWorkerRosterAdopted"], true);
    let [enabled, off] = ["enabledAgents", "disabledAgents"].map(|key| id_list(file["agent"].get(key)));
    let saved = id_list(file.get("personalWorkerOptIns"));
    let named = |list: &[String], id: &str| list.iter().any(|entry| entry == id);
    let rewritten = !WORKERS.iter().any(|id| named(&enabled, id));
    WORKERS.into_iter().filter(|id| named(&enabled, id) || rewritten && named(&saved, id) && !named(&off, id)).collect()
}

/// Each worker stays on or off as its user left it: from a build of this fork, straight or by way of an official build that
/// rewrote the list, and from here to an official build, to one of this fork, and back.
#[tokio::test]
async fn the_former_workers_keep_both_choices_across_builds() {
    for on in [&[][..], &WORKERS[..1], &WORKERS[1..], &WORKERS[..]] {
        for by_way_of_official in [false, true] {
            let case = format!("{on:?}, official in between: {by_way_of_official}");
            let dir = tempfile::tempdir().unwrap();
            let mut file = fork_file(on);
            if by_way_of_official {
                file = official_save(&dir, file, "security", false).await;
                assert_eq!(ids(&file["agent"]["enabledAgents"]), ["reviewer", "security"], "{case}: rewritten without the workers");
            }
            let routes = booted(&dir, file).await;
            assert_eq!(workers_on(&routes), on, "{case}");
            assert!(!routes.is_disabled("reviewer") && routes.is_disabled("advisor"), "{case}: the others are as they were");
            let settled = stored(&dir);
            assert_eq!(on_in_a_fork_build(&settled), on, "{case}: back to a build of this fork");
            let off: Vec<&str> = WORKERS.into_iter().filter(|id| !on.contains(id)).collect();
            assert_eq!(id_list(settled["agent"].get("disabledAgents")), off, "{case}");
            assert_eq!(settled["agent"]["agents"], fork_file(on)["agent"]["agents"], "{case}: their models stay");
            let bytes = std::fs::read(dir.path().join("mixdog-config.json")).unwrap();
            routes.config.separate_defaults(1_710_000_000_001).await.unwrap();
            assert_eq!(std::fs::read(dir.path().join("mixdog-config.json")).unwrap(), bytes, "{case}: settled once");

            let returned = booted(&dir, official_save(&dir, settled, "explore", false).await).await;
            assert_eq!(workers_on(&returned), on, "{case}: to an official build and back");
            for id in WORKERS {
                let was_on = on.contains(&id);
                returned.set_disabled(id, was_on).await.unwrap();
                assert_eq!(on_in_a_fork_build(&stored(&dir)).contains(&id), !was_on, "{case}: {id} switched here, then a build of this fork");
                let reopened = booted(&dir, official_save(&dir, stored(&dir), "writer", was_on).await).await;
                assert_eq!(reopened.is_disabled(id), was_on, "{case}: {id} switched here");
            }
        }
    }
}

/// A worker switched off in an official build is off on return, though the fork's record still names it.
#[tokio::test]
async fn a_former_worker_switched_off_in_an_official_build_stays_off() {
    let dir = tempfile::tempdir().unwrap();
    let file = official_save(&dir, fork_file(&WORKERS), WORKERS[0], true).await;
    assert_eq!(workers_on(&booted(&dir, file).await), WORKERS[1..]);
}

/// Without the fork's mark the two ids are any user agent's: nothing is written about them.
#[tokio::test]
async fn a_file_without_the_forks_mark_keeps_its_agents_as_stored() {
    for (disabled, on) in [(json!([]), &WORKERS[..]), (json!([WORKERS[1]]), &WORKERS[..1])] {
        let dir = tempfile::tempdir().unwrap();
        let file = json!({ "defaultsVersion": 3, "agent": { "agents": {}, "disabledAgents": disabled } });
        let routes = booted(&dir, file.clone()).await;
        assert_eq!(workers_on(&routes), on);
        assert_eq!(id_list(stored(&dir)["agent"].get("disabledAgents")), id_list(file["agent"].get("disabledAgents")));
    }
}

#[test]
fn an_agent_name_becomes_its_editor_id_the_role_aliases_collapse_and_an_unusable_name_is_empty() {
    for (given, want) in [
        ("worker", "worker"),
        ("Worker", "worker"),
        ("heavy-worker", "heavy-worker"),
        ("my agent", "my-agent"),
        ("a.b_c", "a.b-c"),
        ("custom-x", "custom-x"),
        ("memory", "maintainer"),
        ("Maint", "maintainer"),
        ("maintenance", "maintainer"),
        ("maintainer", "maintainer"),
        ("explore", "explore"),
        ("explore-agent", "explore-agent"),
        ("-bad", ""),
        ("", ""),
        ("   ", ""),
    ] {
        assert_eq!(agent_editor_id(given), want, "{given:?}");
    }
}
