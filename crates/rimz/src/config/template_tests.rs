use std::collections::BTreeSet;

use super::*;
use MachineConfigFileKind as Kind;

const ACTIVE_ZELLIJ_DEFAULTS: &[&str] = &[
    "mouse_click_through",
    "focus_follows_mouse",
    "session_serialization",
    "disable_session_metadata",
];

const ACTIVE_TMUX_DEFAULTS: &[&str] = &[
    "mouse",
    "focus_events",
    "history_limit",
    "allow_passthrough",
    "set_clipboard",
    "extended_keys",
    "extended_keys_format",
    "escape_time_ms",
    "renumber_windows",
    "aggressive_resize",
    "pane_border_status",
];

#[test]
fn stale_card_threshold_defaults_and_round_trips() {
    let default = toml::Value::try_from(DisplayConfig::default()).unwrap();
    assert_eq!(
        default
            .get("stale_after_secs")
            .and_then(toml::Value::as_integer),
        Some(86400)
    );
    for secs in [0, 15, 86400] {
        let parsed: DisplayConfig = toml::from_str(&format!("stale_after_secs = {secs}")).unwrap();
        let round_trip = toml::Value::try_from(parsed).unwrap();
        assert_eq!(round_trip["stale_after_secs"].as_integer(), Some(secs));
    }
}

#[test]
fn template_defaults_deserialize_to_machine_defaults() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("config.toml"),
        uncomment_default_lines(Kind::Core.template()),
    )
    .expect("write config template");
    std::fs::write(
        dir.path().join("theme.toml"),
        uncomment_default_lines(Kind::Theme.template()),
    )
    .expect("write theme template");
    std::fs::write(
        dir.path().join("loop.toml"),
        uncomment_default_lines(MachineConfig::template_loop()),
    )
    .expect("write loop template");
    let parsed = MachineConfig::load_from(
        &dir.path().join("config.toml"),
        &dir.path().join("missing-agents-home"),
    )
    .expect("template defaults parse");

    let parsed = MachineConfig {
        definition_contexts: super::definitions::LoadContexts::default(),
        ..parsed
    };
    assert_eq!(
        parsed,
        template_comparison_defaults(MachineConfig::default())
    );
}

#[test]
fn template_lists_room_keymap_settings() {
    let template = Kind::Core.template();
    for setting in [
        "[room]",
        "[keys]",
        "# keymap = \"rimz\"",
        "## prefix = \"Ctrl+a\"",
        "unset: the keymap's own",
        "rimz, tmux, zellij, or vim",
        "rimz Alt+p, tmux Ctrl+b, zellij Ctrl+g, vim Alt+w",
        "status_bar = \"on\"",
    ] {
        assert!(template.contains(setting), "template must list {setting}");
    }
}

#[test]
fn template_covers_serialized_default_leaves() {
    assert!(Kind::Core.template().contains("# typing_hold = \"30s\""));
    let mut defaults = template_comparison_defaults(MachineConfig::default());
    defaults.agents.teams.0.clear();
    let serialized = toml::to_string(&defaults).expect("serialize defaults");
    let value: toml::Value = toml::from_str(&serialized).expect("parse serialized defaults");
    let mut expected = BTreeSet::new();
    collect_leaf_paths("", &value, &mut expected);

    let template = all_template_default_paths();
    for path in &expected {
        assert!(
            template.contains(path),
            "template is missing commented default for {path}"
        );
    }

    let mut allowed_template_only = BTreeSet::from([
        "web.auth_header".to_owned(),
        "web.auth_users".to_owned(),
        "web.base_url".to_owned(),
        "web.font_source".to_owned(),
        "web.share_base_url".to_owned(),
        "web.trusted_proxies".to_owned(),
    ]);
    allowed_template_only.extend(
        THROTTLE_EXAMPLE_KEYS
            .iter()
            .map(|key| format!("throttle.{key}")),
    );
    for path in template.difference(&expected) {
        assert!(
            allowed_template_only.contains(path),
            "template default {path} is not a serialized default leaf"
        );
    }
}

fn template_comparison_defaults(mut config: MachineConfig) -> MachineConfig {
    config.r#loop.default_timeout =
        Some(crate::harness::schedule::shell_task::SCHEDULED_RUN_DEFAULT_TIMEOUT_LABEL.to_owned());
    config
}

#[test]
fn template_lists_optional_sidebar_theme_slots() {
    let template = Kind::Theme.template();
    for setting in ["mode", "scheme"] {
        assert!(
            template.contains(&format!("## {setting} = ")),
            "template is missing optional theme setting {setting}"
        );
    }
    for slot in [
        "good",
        "warn",
        "caution",
        "alarm",
        "accent",
        "cool",
        "meta",
        "body",
        "muted",
        "faint",
        "rule",
        "selection",
        "selection_bg",
    ] {
        assert!(
            template.contains(&format!("## {slot} = ")),
            "template is missing optional theme slot {slot}"
        );
    }
    assert!(
        template.contains("## cell_aspect = "),
        "template is missing optional pet cell aspect"
    );
}

#[test]
fn template_middleware_data_example_loads_as_a_source() {
    let template = Kind::Core.template();
    let snippet: String = template
        .lines()
        .skip_while(|line| *line != "## [middleware.data.billing]")
        .take(4)
        .map(|line| line.strip_prefix("## ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, &snippet).unwrap();
    let loaded = MachineConfig::load_from(&path, &dir.path().join("agents")).unwrap();
    assert_eq!(
        loaded.middleware.data,
        std::collections::BTreeMap::from([(
            "billing".to_owned(),
            crate::config::MiddlewareDataSource {
                command: vec!["my-billing-probe".to_owned(), "--json".to_owned()],
                every: std::time::Duration::from_secs(300),
                timeout: std::time::Duration::from_secs(10),
            }
        )]),
        "{snippet}"
    );
}

#[test]
fn template_lists_capacity_override_examples() {
    let template = Kind::Core.template();
    for line in [
        "## [accounts.capacity.codex]",
        "## team_standard = { units = 160, until = \"2026-12-31\" }",
        "## [accounts.capacity.antigravity]",
        "## ultra = { units = 500 }",
    ] {
        assert!(template.contains(line), "template must list {line}");
    }
    let snippet: String = template
        .lines()
        .skip_while(|line| *line != "## [accounts.capacity.codex]")
        .take(4)
        .map(|line| line.strip_prefix("## ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, snippet).unwrap();
    let loaded = MachineConfig::load_from(&path, &dir.path().join("agents")).unwrap();
    assert!(loaded.accounts.capacity_warnings().is_empty());
    let utc = jiff::tz::TimeZone::UTC;
    let now: jiff::Timestamp = "2026-06-01T00:00:00Z".parse().unwrap();
    assert!(
        loaded
            .accounts
            .capacity
            .active_for("codex", "team_standard", now, &utc)
            .is_some()
    );
    assert!(
        loaded
            .accounts
            .capacity
            .active_for("antigravity", "ultra", now, &utc)
            .is_some()
    );
}

#[test]
fn template_lists_model_entry_examples() {
    let template = Kind::Core.template();
    for line in [
        "## [models.antigravity]",
        "## xenon = { id = \"gemini-xenon\", effort = \"high\" }",
        "## argon = { tier = \"principal\" }",
        "## [models.codex]",
        "## sol = { id = \"gpt-6.1-sol\" }",
        "## [models.opencode]",
        "## \"deepseek-v4.1-flash\" = { tier = \"junior\" }",
    ] {
        assert!(template.contains(line), "template must list {line}");
    }
    let snippet: String = template
        .lines()
        .skip_while(|line| *line != "## [models.antigravity]")
        .take(7)
        .map(|line| line.strip_prefix("## ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, snippet).unwrap();
    let loaded = MachineConfig::load_from(&path, &dir.path().join("agents")).unwrap();
    assert_eq!(
        loaded
            .models()
            .resolve_id("antigravity", "xenon")
            .as_deref(),
        Some("gemini-xenon")
    );
    assert_eq!(
        loaded
            .models()
            .user_entry("antigravity", "argon")
            .and_then(|entry| entry.tier),
        Some(tiers::ModelTier::Principal)
    );
    assert_eq!(
        loaded.models().resolve_id("codex", "sol").as_deref(),
        Some("gpt-6.1-sol")
    );
    assert_eq!(
        loaded
            .models()
            .user_entry("opencode", "deepseek-v4.1-flash")
            .and_then(|entry| entry.tier),
        Some(tiers::ModelTier::Junior)
    );
}

#[test]
fn template_lists_palette_pin_examples() {
    let template = Kind::Core.template();
    for line in [
        "[palette]",
        "## [[palette.pins]]",
        "## profile = \"coder\"",
        "## profile = \"brainstormer\"",
        "## model = \"neon\"",
        "## effort = \"high\"",
        "## mode = \"yolo\"",
    ] {
        assert!(template.contains(line), "template must list {line}");
    }
    let snippet: String = template
        .lines()
        .skip_while(|line| *line != "## [[palette.pins]]")
        .take_while(|line| line.starts_with("## "))
        .map(|line| line.strip_prefix("## ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, snippet).unwrap();
    let loaded = MachineConfig::load_from(&path, &dir.path().join("agents")).unwrap();
    assert!(
        loaded.palette.invalid_pins().is_empty(),
        "{:?}",
        loaded.palette.invalid_pins()
    );
    assert_eq!(loaded.palette.pins().len(), 2);
    assert_eq!(loaded.palette.pins()[0].profile(), "coder");
    assert_eq!(
        loaded.palette.pins()[1].display_text(),
        "brainstormer · neon · high · yolo"
    );
}

#[test]
fn template_lists_every_animation_role() {
    let sections = template_optional_sections(Kind::Theme.template());
    let listed: Vec<&str> = sections
        .iter()
        .filter_map(|(header, _)| header.strip_prefix("theme.animations."))
        .collect();
    let expected: Vec<&str> = AnimationRole::ALL
        .iter()
        .map(|role| role.config_key())
        .collect();

    assert_eq!(
        listed, expected,
        "the theme template must show every animation role, in catalog order"
    );
}

#[test]
fn template_lists_every_glyph_role_in_both_sets() {
    let sections = template_optional_sections(Kind::Theme.template());
    for set in ["unicode", "nerd_font"] {
        let prefix = format!("theme.glyphs.{set}.");
        let mut namespaces = Vec::new();
        for (header, keys) in &sections {
            let Some(namespace) = header.strip_prefix(&prefix) else {
                continue;
            };
            namespaces.push(namespace);
            let expected: Vec<&str> = GlyphRole::ALL
                .iter()
                .filter(|role| role.namespace() == namespace)
                .map(|role| role.name())
                .collect();
            assert_eq!(
                keys.iter().map(String::as_str).collect::<Vec<_>>(),
                expected,
                "[theme.glyphs.{set}.{namespace}] must show every role of that group, in catalog order"
            );
        }
        for role in GlyphRole::ALL {
            assert!(
                namespaces.contains(&role.namespace()),
                "the theme template has no [theme.glyphs.{set}.{}] group",
                role.namespace()
            );
        }
    }
}

fn template_optional_sections(template: &str) -> Vec<(String, Vec<String>)> {
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    for line in template.lines() {
        let line = line.trim();
        let uncommented = line.strip_prefix("## ").unwrap_or(line);
        if let Some(header) = uncommented
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            sections.push((header.to_owned(), Vec::new()));
            continue;
        }
        if let Some((key, _)) = uncommented.split_once(" = ")
            && line.starts_with("## ")
            && let Some((_, keys)) = sections.last_mut()
        {
            keys.push(key.to_owned());
        }
    }
    sections
}

fn all_template_default_paths() -> BTreeSet<String> {
    let mut out = template_default_paths(Kind::Core.template());
    out.extend(
        template_default_paths(Kind::Theme.template())
            .into_iter()
            .map(|path| {
                path.strip_prefix("colors.")
                    .map(|rest| format!("theme.colors.{rest}"))
                    .unwrap_or(path)
            }),
    );
    out.extend(
        template_default_paths(MachineConfig::template_loop())
            .into_iter()
            .map(|path| format!("loop.{path}")),
    );
    out
}

const THROTTLE_EXAMPLE_KEYS: &[&str] = &[
    "max-parallel-agents",
    "max-parallel-automation",
    "stagger",
    "min-memory",
];

fn uncomment_default_lines(template: &str) -> String {
    let mut out = String::new();
    let mut section = "";
    for line in template.lines() {
        let trimmed = line.trim();
        if let Some(header) = trimmed
            .strip_prefix("# ")
            .unwrap_or(trimmed)
            .strip_prefix('[')
            .and_then(|raw| raw.strip_suffix(']'))
        {
            section = header;
        }
        if section == "throttle"
            && commented_default_key(line).is_some_and(|key| THROTTLE_EXAMPLE_KEYS.contains(&key))
        {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if commented_default_key(line).is_some() || line.trim_start().starts_with("# [") {
            let trimmed = line.trim_start();
            let indent_len = line.len() - trimmed.len();
            out.push_str(&line[..indent_len]);
            out.push_str(trimmed.strip_prefix("# ").expect("comment prefix"));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

fn template_default_paths(template: &str) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    let mut section: Vec<String> = Vec::new();
    for line in template.lines() {
        let trimmed = line.trim();
        let trimmed = trimmed
            .strip_prefix("# [")
            .map_or(trimmed, |_| &trimmed[2..]);
        if let Some(raw) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = raw.split('.').map(ToOwned::to_owned).collect();
            continue;
        }
        let assignment = commented_default_assignment(line).or_else(|| {
            if section.len() == 1 && section[0] == "zellij" {
                active_default_assignment(line)
                    .filter(|(key, _)| ACTIVE_ZELLIJ_DEFAULTS.contains(key))
            } else if section.len() == 1 && section[0] == "tmux" {
                active_default_assignment(line)
                    .filter(|(key, _)| ACTIVE_TMUX_DEFAULTS.contains(key))
            } else {
                None
            }
        });
        let Some((key, value)) = assignment else {
            continue;
        };
        let mut path = section.clone();
        path.push(key.to_owned());
        let snippet = format!("value = {value}");
        let parsed = toml::from_str::<toml::Value>(&snippet).expect("template value parses");
        let value = parsed.get("value").expect("template value key");
        collect_leaf_paths(&path.join("."), value, &mut paths);
    }
    if template.contains("[agents.teams.peer]") && template.contains("layout = \"claude,codex\"") {
        paths.insert("agents.teams.peer.layout".to_owned());
        paths.insert("agents.teams.peer.roles".to_owned());
    }
    paths
}

fn commented_default_key(line: &str) -> Option<&str> {
    commented_default_assignment(line).map(|(key, _)| key)
}

fn commented_default_assignment(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim_start().strip_prefix("# ")?;
    default_assignment(rest)
}

fn active_default_assignment(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim_start();
    if rest.starts_with('#') {
        return None;
    }
    default_assignment(rest)
}

fn default_assignment(rest: &str) -> Option<(&str, &str)> {
    let (key, value) = rest.split_once(" = ")?;
    if !key
        .chars()
        .all(|ch| ch == '-' || ch == '_' || ch.is_ascii_alphanumeric())
    {
        return None;
    }
    let value = value.split_once(" #").map_or(value, |(value, _)| value);
    Some((key, value.trim_end()))
}

fn collect_leaf_paths(prefix: &str, value: &toml::Value, out: &mut BTreeSet<String>) {
    match value {
        toml::Value::Table(table) => {
            for (key, value) in table {
                let next = if prefix.is_empty() {
                    key.to_owned()
                } else {
                    format!("{prefix}.{key}")
                };
                collect_leaf_paths(&next, value, out);
            }
        }
        _ => {
            out.insert(prefix.to_owned());
        }
    }
}
