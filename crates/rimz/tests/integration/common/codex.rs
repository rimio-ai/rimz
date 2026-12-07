//! Codex trust setup for tests that drive a real Codex launch: the hook
//! trust entries Codex writes after the user trusts via `/hooks`, and the
//! project trust level Codex records per checkout.

use std::path::Path;

use super::Env;

/// Write native trust hashes for every RimZ-installed Codex event.
pub fn trust_codex_hooks(env: &Env) {
    rimz::agents::trust_hook_config_for_test(&env.agent_config_path("codex"), &[])
        .expect("trust installed hooks");
}

/// Trust every hook but the forward-compatible Interrupt event, so preflight
/// sees the advisory it reports for an untrusted Interrupt hook.
pub fn trust_codex_preflight_hooks(env: &Env) {
    rimz::agents::trust_hook_config_for_test(&env.agent_config_path("codex"), &["Interrupt"])
        .expect("trust installed preflight hooks");
}

/// Record `project` as trusted in the Codex config, replacing any
/// `[projects]` table already there.
pub fn trust_codex_project(env: &Env, project: &Path) {
    trust_codex_projects_at(&env.agent_config_path("codex"), &[project]);
}

/// Record each path in `projects` as trusted in `config`, replacing any
/// `[projects]` table already there.
pub fn trust_codex_projects_at(config: &Path, projects: &[&Path]) {
    let mut table: toml::Table = std::fs::read_to_string(config)
        .expect("read codex config")
        .parse()
        .expect("parse codex config");
    let entries = projects.iter().map(|project| {
        (
            project.display().to_string(),
            toml::Value::Table(toml::Table::from_iter([(
                "trust_level".to_owned(),
                toml::Value::String("trusted".to_owned()),
            )])),
        )
    });
    table.insert(
        "projects".to_owned(),
        toml::Value::Table(toml::Table::from_iter(entries)),
    );
    std::fs::write(config, toml::to_string(&table).expect("serialize trust"))
        .expect("write project trust");
}

/// Extract the standalone command from a hook-trust refusal message.
#[track_caller]
pub fn extract_hook_trust_fix(stderr: &str) -> String {
    let Some((_, after)) = stderr.split_once("ask the user to run `") else {
        panic!("missing hook-trust fix in:\n{stderr}");
    };
    let Some((command, _)) = after.split_once("` once") else {
        panic!("unterminated hook-trust fix in:\n{stderr}");
    };
    command.to_owned()
}
