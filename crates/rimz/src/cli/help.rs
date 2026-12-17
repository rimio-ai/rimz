use std::collections::BTreeMap;

use clap::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Heading {
    OpenAndConnect,
    WorkWithAgents,
    HooksAndTrust,
    ConfigureAndMaintain,
}

impl Heading {
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "palette-commands consumes this")
    )]
    pub(crate) const ALL: [Self; 4] = [
        Self::OpenAndConnect,
        Self::WorkWithAgents,
        Self::HooksAndTrust,
        Self::ConfigureAndMaintain,
    ];

    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::OpenAndConnect => "Open and connect rooms",
            Self::WorkWithAgents => "Work with agents",
            Self::HooksAndTrust => "Hooks and trust",
            Self::ConfigureAndMaintain => "Configure and maintain",
        }
    }
}

const GROUP_COMMANDS: [(Heading, &[&str]); 4] = [
    (
        Heading::OpenAndConnect,
        &[
            "start", "attach", "sessions", "remote", "web", "list", "stats", "accounts", "setup",
            "doctor",
        ],
    ),
    (
        Heading::WorkWithAgents,
        &[
            "agents",
            "subagents",
            "shell",
            "watch",
            "teams",
            "asks",
            "answer",
            "submit",
            "message",
            "transcript",
            "notes",
            "events",
            "pane",
            "palette",
            "sidebar",
            "tab",
            "worktree",
            "lsp",
            "mcp",
            "loop",
            "workflow",
            "budget",
        ],
    ),
    (Heading::HooksAndTrust, &["hooks", "trust"]),
    (
        Heading::ConfigureAndMaintain,
        &[
            "config",
            "middleware",
            "keys",
            "packs",
            "coverage",
            "list-pets",
            "list-themes",
            "workspace",
            "paths",
            "update",
            "reload",
            "reset",
            "gc",
            "uninstall",
            "ping",
        ],
    ),
];

pub(crate) const GROUPS: [(&str, &[&str]); 4] = [
    (GROUP_COMMANDS[0].0.title(), GROUP_COMMANDS[0].1),
    (GROUP_COMMANDS[1].0.title(), GROUP_COMMANDS[1].1),
    (GROUP_COMMANDS[2].0.title(), GROUP_COMMANDS[2].1),
    (GROUP_COMMANDS[3].0.title(), GROUP_COMMANDS[3].1),
];

pub(crate) fn heading_of(top: &str) -> Option<Heading> {
    GROUP_COMMANDS
        .iter()
        .find_map(|(heading, names)| names.contains(&top).then_some(*heading))
}

pub(crate) fn top_level_order(top: &str) -> Option<(Heading, usize)> {
    GROUP_COMMANDS.iter().find_map(|(heading, names)| {
        names
            .iter()
            .position(|&name| name == top)
            .map(|index| (*heading, index))
    })
}

/// `rimz agents` verbs by what they are for, as the orientation shows them.
pub(crate) const AGENTS_GROUPS: [(&str, &[&str]); 4] = [
    (
        "See",
        &["list", "show", "logs", "history", "top", "attribution"],
    ),
    (
        "Drive",
        &[
            "focus",
            "wait",
            "stop",
            "restart",
            "compact",
            "refresh",
            "mark",
            "fork",
            "molt",
            "tune",
            "hibernate",
        ],
    ),
    ("Start", &["launch", "resume", "profiles", "explain"]),
    ("Define", &["validate", "register", "check"]),
];

const TEAMS_GROUPS: [(&str, &[&str]); 3] = [
    ("See", &["list", "show", "wait"]),
    ("Drive", &["focus", "stop", "restart", "flip", "record"]),
    ("Start", &["launch", "resume", "profiles"]),
];

/// A scene whose bare form orients instead of launching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scene {
    Agents,
    Teams,
}

impl Scene {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Teams => "teams",
        }
    }

    fn examples(self) -> [&'static str; 2] {
        match self {
            Self::Agents => [
                "  rimz agents list ['#lane']     agent cards (this lane; --all for the room)",
                "  rimz agents <SPEC> [PROMPT]    launch (same as `rimz agents launch`)",
            ],
            Self::Teams => [
                "  rimz teams list                 configured teams and live cohorts",
                "  rimz teams <TEAM[#LANE]> [PROMPT]  launch (same as `rimz teams launch`)",
            ],
        }
    }

    fn groups(self) -> &'static [(&'static str, &'static [&'static str])] {
        match self {
            Self::Agents => &AGENTS_GROUPS,
            Self::Teams => &TEAMS_GROUPS,
        }
    }
}

/// A scene's orientation, shared by help and its no-verb refusal.
pub(crate) fn scene_orientation(scene: Scene) -> String {
    let mut lines = scene.examples().map(str::to_owned).to_vec();
    lines.push(String::new());
    for (heading, verbs) in scene.groups() {
        let mut current = format!("{:<9}", format!("{heading}:"));
        let mut first_on_line = true;
        for verb in *verbs {
            let sep = if first_on_line { "" } else { "  " };
            if !first_on_line && current.len() + sep.len() + verb.len() > 80 {
                lines.push(current);
                current = format!("{:<9}{verb}", "");
            } else {
                current.push_str(sep);
                current.push_str(verb);
            }
            first_on_line = false;
        }
        lines.push(current);
    }
    lines.join("\n")
}

pub(crate) fn customize(cmd: Command) -> Command {
    let commands = visible_commands(&cmd);
    let grouped = grouped_commands(&commands);
    let command_help = render_grouped_commands(&cmd, &grouped);
    let template = format!(
        "{{about-with-newline}}Run `rimz` in a project to open (or return to) its room.\n\n\
         {{usage-heading}} {{usage}}\n\n\
         {command_help}\
         {{all-args}}{{after-help}}"
    );

    cmd.help_template(template)
        .after_help("Run `rimz <command> --help` for full flags and defaults.")
        .override_usage("rimz [OPTIONS] [COMMAND]")
        .mut_subcommand(Scene::Agents.name(), |cmd| {
            customize_scene(cmd, Scene::Agents)
        })
        .mut_subcommand(Scene::Teams.name(), |cmd| {
            customize_scene(cmd, Scene::Teams)
        })
        .mut_subcommands(|subcmd| subcmd.hide(true))
}

/// Scene help is the orientation; launch flags live under `launch --help`.
fn customize_scene(mut cmd: Command, scene: Scene) -> Command {
    let orientation = scene_orientation(scene);
    assert_no_braces(&orientation);
    if scene == Scene::Teams {
        cmd = cmd.mut_subcommand("launch", |cmd| {
            cmd.mut_arg("worktree", |arg| {
                arg.help("Same as #LANE. Bare flag creates a fresh worktree.")
                    .long_help("Same as #LANE. Bare flag creates a fresh worktree.")
            })
        });
    }
    cmd.help_template(format!(
        "{{about-with-newline}}\n{orientation}{{after-help}}"
    ))
    .after_help(format!(
        "Launch flags: rimz {scene} launch --help\nOne verb:     rimz {scene} <verb> --help",
        scene = scene.name()
    ))
}

fn visible_commands(cmd: &Command) -> BTreeMap<&str, &Command> {
    cmd.get_subcommands()
        .filter(|subcmd| subcmd.get_name() != "help" && !subcmd.is_hide_set())
        .map(|subcmd| (subcmd.get_name(), subcmd))
        .collect()
}

fn grouped_commands<'a>(
    commands: &BTreeMap<&'a str, &'a Command>,
) -> [(&'static str, Vec<&'a Command>); 4] {
    GROUPS.map(|(heading, names)| {
        let commands = names
            .iter()
            .filter_map(|name| commands.get(name).copied())
            .collect();
        (heading, commands)
    })
}

fn render_grouped_commands(cmd: &Command, grouped: &[(&str, Vec<&Command>)]) -> String {
    let styles = cmd.get_styles();
    let header = styles.get_header();
    let literal = styles.get_literal();
    let name_width = grouped
        .iter()
        .flat_map(|(_, commands)| commands)
        .map(|cmd| cmd.get_name().len())
        .max()
        .unwrap_or(0)
        + 2;

    let mut out = String::new();
    for (heading, commands) in grouped {
        assert_no_braces(heading);
        out.push_str(&format!("{header}{heading}:{header:#}\n"));
        for cmd in commands {
            let name = cmd.get_name();
            let about = about_line(cmd);
            assert_no_braces(name);
            assert_no_braces(&about);
            out.push_str("  ");
            out.push_str(&format!("{literal}{name}{literal:#}"));
            out.push_str(&" ".repeat(name_width.saturating_sub(name.len())));
            out.push_str(&about);
            let aliases = cmd.get_visible_aliases().collect::<Vec<_>>();
            if !aliases.is_empty() {
                out.push_str(" [alias: ");
                out.push_str(&aliases.join(", "));
                out.push(']');
            }
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

fn about_line(cmd: &Command) -> String {
    cmd.get_about()
        .map(|about| about.to_string())
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn assert_no_braces(value: &str) {
    assert!(
        !value.contains(['{', '}']),
        "top-level help text contains a clap template brace: {value:?}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    use clap::CommandFactory;
    use unicode_width::UnicodeWidthStr;

    use crate::cli::Cli;

    fn command() -> Command {
        <Cli as CommandFactory>::command()
    }

    #[test]
    fn attach_help_scopes_the_questions_it_skips() {
        let cmd = command();
        let attach = cmd.find_subcommand("attach").unwrap();
        assert_eq!(
            about_line(attach),
            "Enter a room by name; no first-run questions"
        );
    }

    #[test]
    fn global_options_follow_command_options() {
        let mut cmd = command();
        cmd.build();
        for path in [&["pane", "send"][..], &["transcript"][..]] {
            let mut selected = &cmd;
            for name in path {
                selected = selected.find_subcommand(name).unwrap();
            }
            let help = selected.clone().render_long_help().to_string();
            let options = help.find("Options:").expect("command options");
            let globals = help.find("Global options:");
            assert!(globals.is_some(), "{help}");
            let globals = globals.unwrap();
            assert!(globals > options, "{help}");
            for flag in ["--mux", "--zellij", "--tmux", "--root", "--color"] {
                assert!(help[globals..].contains(flag), "{flag}: {help}");
                assert!(!help[options..globals].contains(flag), "{flag}: {help}");
            }
            if path == ["pane", "send"] {
                for flag in ["--enter", "--key"] {
                    assert!(help[options..globals].contains(flag), "{flag}: {help}");
                }
            }
        }
        fn check(cmd: &Command) {
            for arg in cmd.get_arguments().filter(|arg| {
                arg.is_global_set()
                    && matches!(
                        arg.get_id().as_str(),
                        "mux" | "zellij" | "tmux" | "root" | "color"
                    )
            }) {
                assert_eq!(
                    arg.get_help_heading(),
                    Some("Global options"),
                    "{}: {}",
                    cmd.get_name(),
                    arg.get_id()
                );
            }
            for subcommand in cmd.get_subcommands() {
                check(subcommand);
            }
        }
        check(&cmd);
    }

    fn visible_names(cmd: &Command) -> BTreeSet<String> {
        cmd.get_subcommands()
            .filter(|subcmd| subcmd.get_name() != "help" && !subcmd.is_hide_set())
            .map(|subcmd| subcmd.get_name().to_owned())
            .collect()
    }

    fn grouped_names() -> BTreeSet<String> {
        GROUPS
            .iter()
            .flat_map(|(_, names)| names.iter().copied())
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn visible_commands_are_grouped_exactly_once() {
        let cmd = command();
        let visible = visible_names(&cmd);
        let grouped = grouped_names();

        assert_eq!(visible, grouped);

        let mut seen = BTreeSet::new();
        for (_, names) in GROUPS {
            for name in names {
                assert!(
                    seen.insert(name),
                    "`{name}` appears in more than one help group"
                );
            }
        }
    }

    #[test]
    fn rendered_help_has_grouped_visible_commands_only() {
        let source = command();
        let visible = visible_names(&source);
        let hidden: BTreeSet<_> = source
            .get_subcommands()
            .filter(|subcmd| subcmd.is_hide_set())
            .map(|subcmd| subcmd.get_name().to_owned())
            .collect();
        let mut cmd = customize(source);
        let help = cmd.render_help().to_string();

        let mut cursor = 0;
        for (heading, _) in GROUPS {
            let next = help[cursor..]
                .find(heading)
                .unwrap_or_else(|| panic!("missing help group heading `{heading}`"));
            cursor += next + heading.len();
        }

        for name in visible {
            assert!(
                command_line_count(&help, &name) > 0,
                "missing visible command `{name}` from rendered help"
            );
            assert_eq!(
                command_line_count(&help, &name),
                1,
                "visible command `{name}` rendered more than once"
            );
        }
        for name in hidden {
            assert!(
                command_line_count(&help, &name) == 0,
                "hidden command `{name}` leaked into rendered help"
            );
        }
        let message_line = help
            .lines()
            .find(|line| {
                line.starts_with("  ") && line.split_whitespace().next() == Some("message")
            })
            .expect("message command line");
        assert!(message_line.ends_with(" [alias: msg]"));
        let list_line = help
            .lines()
            .find(|line| line.starts_with("  ") && line.split_whitespace().next() == Some("list"))
            .expect("list command line");
        assert!(list_line.ends_with(" [alias: ls]"), "{list_line}");
        assert!(help.contains("Run `rimz <command> --help` for full flags and defaults."));
    }

    #[test]
    fn agents_verbs_are_grouped_exactly_once() {
        let cmd = command();
        let agents = cmd.find_subcommand("agents").expect("agents");
        let mut seen = BTreeSet::new();
        for (heading, verbs) in AGENTS_GROUPS {
            for verb in verbs {
                assert!(
                    seen.insert(verb.to_string()),
                    "`{verb}` repeats in {heading}"
                );
            }
        }
        assert_eq!(visible_names(agents), seen);
    }

    #[test]
    fn agents_help_leads_with_the_orientation_and_drops_launch_flags() {
        let mut cmd = customize(command());
        cmd.build();
        let agents = cmd.find_subcommand_mut("agents").expect("agents");
        for help in [
            agents.render_help().to_string(),
            agents.render_long_help().to_string(),
        ] {
            let orientation = scene_orientation(Scene::Agents);
            assert!(
                help.starts_with(&format!(
                    "See and drive the room's agents; launch new ones\n\n{orientation}\n"
                )),
                "{help}"
            );
            assert!(!help.contains("--description"), "{help}");
            assert!(help.contains("rimz agents launch --help"), "{help}");
            assert!(help.contains("rimz agents <verb> --help"), "{help}");
            for line in help.lines() {
                assert!(UnicodeWidthStr::width(line) <= 80, "{line}");
            }
        }
        let launch = agents.find_subcommand_mut("launch").expect("launch");
        assert!(
            launch
                .render_long_help()
                .to_string()
                .contains("--description")
        );
    }

    #[test]
    fn agents_verb_positionals_are_described() {
        fn undescribed(cmd: &Command, path: &str, missing: &mut Vec<String>) {
            missing.extend(
                cmd.get_positionals()
                    .filter(|arg| {
                        arg.get_help()
                            .is_none_or(|help| help.to_string().is_empty())
                    })
                    .map(|arg| format!("{path} <{}>", arg.get_id())),
            );
            for subcmd in cmd
                .get_subcommands()
                .filter(|subcmd| subcmd.get_name() != "help" && !subcmd.is_hide_set())
            {
                undescribed(subcmd, &format!("{path} {}", subcmd.get_name()), missing);
            }
        }
        let mut cmd = command();
        cmd.build();
        let mut missing = Vec::new();
        for scene in ["agents", "teams"] {
            let agents = cmd.find_subcommand(scene).expect("scene");
            for verb in agents
                .get_subcommands()
                .filter(|verb| verb.get_name() != "help" && !verb.is_hide_set())
            {
                undescribed(
                    verb,
                    &format!("rimz {scene} {}", verb.get_name()),
                    &mut missing,
                );
            }
        }
        assert!(missing.is_empty(), "undescribed positionals: {missing:#?}");
    }

    #[test]
    fn teams_help_is_grouped_without_launch_flags() {
        let mut cmd = customize(command());
        cmd.build();
        let teams = cmd.find_subcommand_mut("teams").unwrap();
        let groups = [
            ("See", "list show wait"),
            ("Drive", "focus stop restart flip record"),
            ("Start", "launch resume profiles"),
        ];
        let mut seen = BTreeSet::new();
        let help = teams.render_long_help().to_string();
        for (heading, verbs) in groups {
            assert!(help.contains(&format!("{heading}:")), "{help}");
            for verb in verbs.split_whitespace() {
                assert!(seen.insert(verb.to_owned()));
            }
        }
        assert_eq!(visible_names(teams), seen);
        assert!(!help.contains("--isolation"), "{help}");
        assert!(help.contains("rimz teams launch --help"), "{help}");
        assert!(
            teams
                .find_subcommand_mut("launch")
                .unwrap()
                .render_long_help()
                .to_string()
                .contains("--isolation")
        );
    }

    fn command_line_count(help: &str, name: &str) -> usize {
        help.lines()
            .filter(|line| line.starts_with("  ") && line.split_whitespace().next() == Some(name))
            .count()
    }

    #[test]
    fn top_level_command_lines_fit_eighty_column_help() {
        let source = command();
        let visible = visible_names(&source);
        let mut cmd = customize(source);
        let help = cmd.render_help().to_string();

        for name in visible {
            let line = help
                .lines()
                .find(|line| {
                    line.starts_with("  ") && line.split_whitespace().next() == Some(name.as_str())
                })
                .unwrap_or_else(|| panic!("missing visible command `{name}`"));
            assert!(
                UnicodeWidthStr::width(line) <= 80,
                "`{name}` exceeds 80 columns in grouped help: {line}"
            );
        }
    }

    #[test]
    fn heading_of_and_top_level_order_agree_with_rendered_help() {
        let source = command();
        let mut cmd = customize(source);
        let help = cmd.render_help().to_string();

        let mut rendered_groups: Vec<(Heading, Vec<String>)> = Vec::new();
        let mut current: Option<Heading> = None;
        for line in help.lines() {
            if let Some(heading) = Heading::ALL
                .into_iter()
                .find(|heading| line == format!("{}:", heading.title()))
            {
                rendered_groups.push((heading, Vec::new()));
                current = Some(heading);
                continue;
            }
            if line.is_empty() || !line.starts_with("  ") {
                if !line.starts_with("  ") {
                    current = None;
                }
                continue;
            }
            if let Some(heading) = current
                && let Some(name) = line.split_whitespace().next()
                && let Some((last_heading, names)) = rendered_groups.last_mut()
                && *last_heading == heading
            {
                names.push(name.to_owned());
            }
        }

        assert_eq!(rendered_groups.len(), Heading::ALL.len());
        for (heading, names) in &rendered_groups {
            assert!(!names.is_empty(), "empty heading {:?}", heading);
            for (index, name) in names.iter().enumerate() {
                assert_eq!(heading_of(name), Some(*heading), "{name}");
                assert_eq!(top_level_order(name), Some((*heading, index)), "{name}");
            }
        }
        assert_eq!(heading_of("does-not-exist"), None);
        assert_eq!(top_level_order("does-not-exist"), None);
    }
}
