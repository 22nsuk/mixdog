use std::sync::Arc;

use mixdog_core_api::mock::MockStatePublisher;
use serde_json::Value;
use serde_json::json;

use super::*;
use crate::config::ConfigLanes;

async fn boot(config: &Config) {
    config.separate_defaults(1_710_000_000_000).await.unwrap();
    config.separate_desktop_defaults(1_710_000_000_001).await.unwrap();
}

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
async fn importing_a_worker_before_first_boot_keeps_other_starters_off() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("agents/advanced-worker-2");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("AGENT.md"), "my role").unwrap();
    let config = super::super::separation::tests::open(dir.path()).await;
    boot(&config).await;
    assert_eq!(config.agent()["enabledAgents"], json!(["advanced-worker-2"]));
}

#[tokio::test]
async fn worker_opt_ins_survive_an_official_roster_save_without_reviving_disabled_or_archived_roles() {
    let [advanced, senior] = PERSONAL_WORKERS;
    let models = json!({advanced: {"provider":"p","model":"a","account":"pinned","effort":"high","fallbacks":[route("other")]}, senior:route("s")});
    for scenario in ["enabled", "turned-off", "archived", "explicit-off", "old-off"] {
        let dir = tempfile::tempdir().unwrap();
        let old = json!({
            "defaultsVersion":3, "personalWorkerRosterAdopted":true,
            "agent":{"agents":models,"enabledAgents":if scenario == "old-off" {json!([])} else {json!([advanced, "reviewer"])}}
        });
        let first = routes_of(&dir, old).await;
        boot(&first.config).await;
        if scenario == "turned-off" {
            first.set_disabled(advanced, true).await.unwrap();
        }
        let mut official = (*first.config.full()).clone();
        drop(first);
        official["agent"]["enabledAgents"] = json!(["reviewer"]);
        if scenario == "explicit-off" {
            official["agent"]["disabledAgents"] = json!([advanced]);
        }
        if scenario == "archived" {
            let folder = dir.path().join("agents").join(advanced);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(".deleted"), "").unwrap();
        }
        let returned = routes_of(&dir, Value::Object(official)).await;
        boot(&returned.config).await;
        let once = returned.config.full();
        boot(&returned.config).await;
        assert_eq!(returned.config.full(), once);
        assert_eq!(returned.is_disabled(advanced), scenario != "enabled", "{scenario}");
        assert!(returned.is_disabled(senior));
        assert!(!returned.is_disabled("reviewer"));
        assert_eq!(returned.config.agent()["agents"], models);
    }
}

/// During the user-role releases both IDs were saved together. Only disabledAgents distinguished 3-A from four workers.
#[tokio::test]
async fn user_role_releases_keep_their_worker_choices_when_the_roles_ship_again() {
    let [advanced, senior] = PERSONAL_WORKERS;
    let models = json!({advanced:route("advanced"), senior:route("senior")});
    for off in [vec![], vec![advanced], vec![senior], vec![advanced, senior]] {
        let dir = tempfile::tempdir().unwrap();
        let stored = json!({
            "defaultsVersion":3, "desktop":{"defaultsSeparationVersion":2}, "personalWorkerRosterAdopted":true,
            "personalWorkerOptIns":PERSONAL_WORKERS,
            "agent":{"enabledAgents":["reviewer"], "disabledAgents":off, "agents":models}
        });
        let routes = routes_of(&dir, stored).await;
        boot(&routes.config).await;
        let once = routes.config.full();
        boot(&routes.config).await;
        assert_eq!(routes.config.full(), once);
        assert_eq!(routes.config.agent()["agents"], models);
        for id in PERSONAL_WORKERS {
            assert_eq!(routes.is_disabled(id), off.contains(&id), "{id} in {off:?}");
        }
        assert!(!routes.is_disabled("reviewer"));
    }
}

#[tokio::test]
async fn restoring_worker_choices_preserves_desktop_retention_and_checkpoint_settings() {
    let [advanced, senior] = PERSONAL_WORKERS;
    for (desktop, days, cleanup) in [
        (json!({"defaultsSeparationVersion":1}), 90, true),
        (json!({"defaultsSeparationVersion":1,"sessionAutoDeleteDays":0,"sessionAutoDeleteCheckpoints":false}), 0, false),
        (json!({"defaultsSeparationVersion":2,"sessionAutoDeleteCheckpoints":false}), 30, false),
        (json!({"defaultsSeparationVersion":2,"sessionAutoDeleteDays":90}), 90, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let stored = json!({
            "defaultsVersion":3, "desktop":desktop, "personalWorkerRosterAdopted":true,
            "personalWorkerOptIns":[advanced, senior],
            "agent":{"enabledAgents":["reviewer"], "agents":{advanced:route("advanced"), senior:route("senior")}}
        });
        let restored = routes_of(&dir, stored).await;
        boot(&restored.config).await;
        let file = dir.path().join("mixdog-config.json");
        let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved["desktop"]["defaultsSeparationVersion"], 2);
        let reopened = routes_of(&dir, saved).await;
        assert_eq!(reopened.config.session_retention().unwrap().auto_delete_days, days);
        assert_eq!(reopened.config.session_auto_delete_checkpoints(), cleanup);
        for id in [advanced, senior, "reviewer"] {
            assert!(!reopened.is_disabled(id), "{id}");
        }
    }
}

#[tokio::test]
async fn personal_workers_preserve_the_defaults_backup_and_pre_delta_opt_outs() {
    let [advanced, senior] = PERSONAL_WORKERS;
    for version in [0, 2, 3] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mixdog-config.json");
        let models = json!({advanced:route("active"), senior:route("off")});
        let original = json!({"defaultsVersion":version, "agent":{"agents":models,"disabledAgents":[senior]}, "desktop":{"zoomFactor":1}});
        let routes = routes_of(&dir, original.clone()).await;
        let raw = std::fs::read(&file).unwrap();
        boot(&routes.config).await;
        let stamp = if version == 3 { "001" } else { "000" };
        let backup = dir.path().join(format!("backups/defaults-separation-2024-03-09T16-00-00-{stamp}Z/mixdog-config.json"));
        let bytes = std::fs::read(backup).unwrap();
        if version == 3 {
            assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), original);
        } else {
            assert_eq!(bytes, raw);
        }
        let restarted = super::super::separation::tests::open(dir.path()).await;
        boot(&restarted).await;
        let roles = AgentRoutes::new(restarted, dir.path());
        assert_eq!(roles.config.agent()["agents"], models);
        assert!(!roles.is_disabled(advanced));
        assert!(roles.is_disabled(senior));
    }
}

#[tokio::test]
async fn a_failed_desktop_backup_keeps_saved_opt_ins_through_the_rest_of_boot() {
    let dir = tempfile::tempdir().unwrap();
    let routes = routes_of(
        &dir,
        json!({"defaultsVersion":3,"personalWorkerRosterAdopted":true,"personalWorkerOptIns":["advanced-worker-2"],"desktop":{"zoomFactor":1}}),
    )
    .await;
    let config = &routes.config;
    config.separate_defaults(1_710_000_000_000).await.unwrap();
    let blocked = dir.path().join("backups");
    std::fs::write(&blocked, "not a directory").unwrap();
    assert!(config.separate_desktop_defaults(1_710_000_000_001).await.is_err());
    assert!(routes.is_disabled("advanced-worker-2"));
    config.stamp_notifications(1_710_000_000_000).await.unwrap();
    std::fs::remove_file(blocked).unwrap();
    let restarted = super::super::separation::tests::open(dir.path()).await;
    boot(&restarted).await;
    assert!(!AgentRoutes::new(restarted, dir.path()).is_disabled("advanced-worker-2"));
}

#[tokio::test]
async fn personal_workers_keep_legacy_choices_and_routes_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let [advanced, senior] = PERSONAL_WORKERS;
    let old_routes = json!({ advanced: route("advanced"), senior: route("senior"), "senior-worker": route("archived") });
    let routes = routes(&dir, json!({ "agents": old_routes, "disabledAgents": [senior], "enabledAgents": ["reviewer"] }), false).await;
    boot(&routes.config).await;
    assert_eq!(routes.config.full()["defaultsVersion"], json!(3));
    assert!(!mixdog_ai::service::admin_route::config_default_auto_effort(&routes.config.agent()));
    assert!(!routes.is_disabled(advanced));
    assert!(routes.is_disabled(senior));
    assert!(!routes.is_disabled("reviewer"));
    assert_eq!(routes.config.agent()["agents"], old_routes);
    routes.set_disabled(advanced, true).await.unwrap();
    let config = super::super::separation::tests::open(dir.path()).await;
    boot(&config).await;
    let reopened = AgentRoutes::new(config, dir.path());
    assert!(reopened.is_disabled(advanced));
    assert_eq!(reopened.own_route(advanced).await.unwrap(), route("advanced"));
}

#[tokio::test]
async fn personal_workers_keep_live_custom_definitions_without_reviving_archives() {
    let dir = tempfile::tempdir().unwrap();
    let routes = routes(&dir, json!({ "agents": { "senior-worker-2": route("archived") } }), false).await;
    for id in PERSONAL_WORKERS {
        let folder = dir.path().join("agents").join(id);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("AGENT.md"), "my role").unwrap();
    }
    std::fs::write(dir.path().join("agents/senior-worker-2/.deleted"), "").unwrap();
    boot(&routes.config).await;
    assert!(!routes.is_disabled("advanced-worker-2"));
    assert!(routes.is_disabled("senior-worker-2"));
    assert_eq!(routes.own_route("senior-worker-2").await.unwrap(), route("archived"));
}

#[tokio::test]
async fn fresh_personal_workers_stay_off_until_enabled() {
    for desktop_writes_first in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let config = super::super::separation::tests::open(dir.path()).await;
        config.separate_defaults(1_710_000_000_000).await.unwrap();
        assert!(!dir.path().join("mixdog-config.json").exists());
        if desktop_writes_first {
            config.separate_desktop_defaults_stamping(1_710_000_000_000, Some(42)).await.unwrap();
        } else {
            config
                .update_agent(|agent| {
                    agent.insert("aiSessionTitles".into(), Value::Bool(false));
                    Ok(())
                })
                .await
                .unwrap();
        }
        let routes = AgentRoutes::new(config, dir.path());
        assert_eq!(routes.config.full()["defaultsVersion"], json!(3));
        for id in PERSONAL_WORKERS {
            assert!(routes.is_disabled(id));
        }
        routes.save_route("advanced-worker-2", route("saved-while-off"), true).await.unwrap();
        let restarted = super::super::separation::tests::open(dir.path()).await;
        boot(&restarted).await;
        let routes = AgentRoutes::new(restarted, dir.path());
        assert!(routes.is_disabled("advanced-worker-2"));
        routes.set_disabled("advanced-worker-2", false).await.unwrap();
        assert!(!routes.is_disabled("advanced-worker-2"));
    }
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
