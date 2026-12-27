//! The skill selection text shared by the prompt and the catalog.
#![allow(clippy::disallowed_methods, reason = "test fixtures lay out skill folders")]

use std::path::Path;
use std::path::PathBuf;

use mixdog_mcp::skills::SkillRoot;
use mixdog_mcp::skills::SkillSource;
use mixdog_mcp::skills::build_manifest;
use mixdog_mcp::skills::collect_skills;
use mixdog_rt::LaneToken;
use tokio_util::sync::CancellationToken;

fn write(root: &Path, relative: &str, text: &str) {
    let file = root.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

fn document(name: &str, description: &str, extra: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n{extra}---\n\nBody of {name}\n")
}

async fn collected(data: PathBuf, roots: Vec<SkillRoot>) -> Vec<mixdog_mcp::skills::Skill> {
    let tokens = mixdog_rt::testing::tokens();
    tokens.maintenance_io.submit(&CancellationToken::new(), move |lane| collect_skills(lane, &data, &roots)).unwrap().await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn skill_selection_preserves_250_graphemes_and_clips_longer_text() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("skills");
    let exact = format!("{}🎮", "가".repeat(249));
    let prefix = "나".repeat(246);
    write(&root, "fallback/SKILL.md", &document("fallback", &exact, ""));
    write(&root, "specific/SKILL.md", &document("specific", "UI", &format!("when_to_use: {exact}\n")));
    write(&root, "long/SKILL.md", &document("long", &format!("{prefix}🎮abcd"), ""));
    let skills = collected(dir.path().to_path_buf(), vec![SkillRoot { dir: root, source: SkillSource::Global, plugin: None }]).await;
    let manifest = build_manifest(&skills.iter().collect::<Vec<_>>());
    let entries: Vec<_> = manifest.lines().filter(|line| line.starts_with("- ")).collect();
    assert_eq!(entries, [format!("- fallback: {exact}"), format!("- long: {prefix}🎮..."), format!("- specific: {exact}")]);
}
