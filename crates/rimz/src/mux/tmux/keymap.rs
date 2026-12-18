use std::path::Path;

use crate::config::keys::registry::{display_chord_path, mode_entry_path};
use crate::config::keys::{
    KeyAction, KeyActionName, KeyChord, KeyDirection, KeyMode, KeyPaletteMode, KeyScrollback,
    KeySplitDirection, RoomKeymap,
};

use super::{TmuxBackend, join_commands, quote_word};
use crate::mux::{KeymapBind, Result};

impl TmuxBackend {
    pub(super) fn apply_keymap(&self, keymap: &RoomKeymap, rimz_bin: &Path) -> Result<KeymapBind> {
        let output = self
            .batch_spec(&[
                words(&["show-options", "-s"]),
                words(&["show-options", "-gw", "mode-keys"]),
                words(&["show-options", "-g", "prefix"]),
                words(&["show-options", "-g", "prefix2"]),
            ])
            .run()?;
        let options: Vec<_> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(shlex::split)
            .collect();
        let lines = keymap_commands(keymap, rimz_bin, &options);
        let script: Vec<_> = lines
            .iter()
            .map(|line| {
                std::iter::once(line.command.clone())
                    .chain(line.then.clone())
                    .collect()
            })
            .collect();
        let output = self.run_script(&script)?;
        let mut failed: Vec<String> = Vec::new();
        for (line, ran) in lines.into_iter().zip(&output.lines) {
            if !ran.completed
                && let Some(name) = line.name
                && !failed.contains(&name)
            {
                failed.push(name);
            }
        }
        Ok(KeymapBind { failed })
    }
}

fn option<'a>(options: &'a [Vec<String>], key: &str) -> Option<&'a str> {
    options
        .iter()
        .find(|row| row.first().is_some_and(|name| name == key))
        .and_then(|row| row.get(1))
        .map(String::as_str)
}

fn words(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

fn table(mode: KeyMode) -> &'static str {
    match mode {
        KeyMode::Normal => "root",
        KeyMode::Prefix => "rimz-prefix",
        KeyMode::Pane => "rimz-pane",
        KeyMode::Tab => "rimz-tab",
        KeyMode::Resize => "rimz-resize",
        KeyMode::Move => "rimz-move",
    }
}

fn keys(key: KeyChord) -> Vec<String> {
    match key {
        KeyChord::Alt(key) if key.is_ascii_uppercase() || key == '?' => {
            vec![format!("M-{key}"), format!("M-S-{key}")]
        }
        KeyChord::Alt(key) => vec![format!("M-{key}")],
        KeyChord::Ctrl(key) => vec![format!("C-{key}")],
        KeyChord::Character(key) if key.is_ascii_uppercase() => {
            vec![key.to_string(), format!("S-{key}")]
        }
        KeyChord::Character(key) => vec![key.to_string()],
        KeyChord::Esc => vec!["Escape".into()],
        KeyChord::Enter => vec!["Enter".into()],
        KeyChord::Arrow(direction) => vec![arrow_key(direction).into()],
        KeyChord::AltArrow(direction) => vec![format!("M-{}", arrow_key(direction))],
        KeyChord::CtrlArrow(direction) => vec![format!("C-{}", arrow_key(direction))],
    }
}

fn arrow_key(direction: KeyDirection) -> &'static str {
    match direction {
        KeyDirection::Left => "Left",
        KeyDirection::Right => "Right",
        KeyDirection::Up => "Up",
        KeyDirection::Down => "Down",
    }
}

const COPY_TABLES: [&str; 2] = ["copy-mode", "copy-mode-vi"];

struct KeymapLine {
    command: Vec<String>,
    then: Option<Vec<String>>,
    name: Option<String>,
}

impl KeymapLine {
    fn chained(command: Vec<String>, then: Vec<String>) -> Self {
        Self {
            then: Some(then),
            ..command.into()
        }
    }
}

impl From<Vec<String>> for KeymapLine {
    fn from(command: Vec<String>) -> Self {
        Self {
            name: Some(command.join(" ")),
            command,
            then: None,
        }
    }
}

fn keymap_commands(
    keymap: &RoomKeymap,
    rimz_bin: &Path,
    options: &[Vec<String>],
) -> Vec<KeymapLine> {
    let prior_mode_keys = option(options, "@rimz_mode_keys");
    let prior_copy_keys = option(options, "@rimz_copy_keys");
    let global_mode_keys = option(options, "mode-keys").unwrap_or_default();
    let mut commands = Vec::new();
    for key in option(options, "@rimz_keys")
        .unwrap_or_default()
        .split_whitespace()
    {
        commands.push(words(&["unbind-key", "-T", "root", key]).into());
    }
    for key in prior_copy_keys.unwrap_or_default().split_whitespace() {
        for copy_table in COPY_TABLES {
            commands.push(words(&["unbind-key", "-T", copy_table, key]).into());
        }
    }
    for mode in [
        KeyMode::Prefix,
        KeyMode::Pane,
        KeyMode::Tab,
        KeyMode::Resize,
        KeyMode::Move,
    ] {
        commands.push(KeymapLine {
            command: words(&["unbind-key", "-a", "-T", table(mode)]),
            then: None,
            name: None,
        });
    }
    let prefix = keymap.style.map(|style| style.prefix);
    if keymap
        .style
        .is_some_and(|style| style.scrollback == KeyScrollback::Vi)
    {
        if prior_mode_keys.is_none() {
            commands.push(words(&["set-option", "-s", "@rimz_mode_keys", global_mode_keys]).into());
        }
        commands.push(words(&["set-option", "-gw", "mode-keys", "vi"]).into());
    } else if let Some(prior) = prior_mode_keys {
        commands.push(KeymapLine::chained(
            if prior.is_empty() {
                words(&["set-option", "-gwu", "mode-keys"])
            } else {
                words(&["set-option", "-gw", "mode-keys", prior])
            },
            words(&["set-option", "-su", "@rimz_mode_keys"]),
        ));
    }
    let rimz = keymap.style.is_some();
    let mut root_keys = Vec::new();
    for (&mode, bindings) in &keymap.modes {
        let entry = mode_entry_path(keymap, mode);
        for (&key, action) in bindings {
            let chord = match &entry {
                Some(entry) => display_chord_path(&[entry.as_slice(), &[key]].concat()),
                None => format!("{mode} {}", display_chord_path(&[key])),
            };
            let body = action_command(action, rimz_bin, prefix);
            for key in keys(key) {
                let mut bind = words(&["bind-key", "-T", table(mode), &key]);
                bind.extend(body.iter().cloned());
                if matches!(
                    mode,
                    KeyMode::Pane | KeyMode::Tab | KeyMode::Resize | KeyMode::Move
                ) && matches!(action, KeyAction::Named(name) if name.is_motion())
                {
                    bind.extend(words(&[";", "switch-client", "-T", table(mode)]));
                }
                commands.push(KeymapLine {
                    command: bind,
                    then: None,
                    name: Some(chord.clone()),
                });
                if mode == KeyMode::Normal {
                    if rimz {
                        for copy_table in COPY_TABLES {
                            let mut copy_bind = words(&["bind-key", "-T", copy_table, &key]);
                            copy_bind.extend(body.iter().cloned());
                            commands.push(KeymapLine {
                                command: copy_bind,
                                then: None,
                                name: Some(chord.clone()),
                            });
                        }
                    }
                    root_keys.push(key);
                }
            }
        }
    }
    commands.push(words(&["set-option", "-s", "@rimz_keys", &root_keys.join(" ")]).into());
    if rimz {
        commands.push(words(&["set-option", "-s", "@rimz_copy_keys", &root_keys.join(" ")]).into());
    } else if prior_copy_keys.is_some() {
        commands.push(words(&["set-option", "-su", "@rimz_copy_keys"]).into());
    }
    for (name, marker) in [("prefix", "@rimz_prefix"), ("prefix2", "@rimz_prefix2")] {
        commands.extend(prefix_option_commands(
            name,
            marker,
            option(options, name),
            option(options, marker),
            &root_keys,
        ));
    }
    commands
}

fn prefix_option_commands(
    name: &str,
    marker: &str,
    current: Option<&str>,
    recorded: Option<&str>,
    root_keys: &[String],
) -> Vec<KeymapLine> {
    let bound = |key: &str| root_keys.iter().any(|root| root == key);
    if let Some(current) = current.filter(|current| bound(current)) {
        let mut commands = Vec::new();
        if recorded.is_none() {
            commands.push(words(&["set-option", "-s", marker, current]).into());
        }
        commands.push(words(&["set-option", "-g", name, "None"]).into());
        return commands;
    }
    match recorded {
        Some(recorded) if !bound(recorded) => vec![KeymapLine::chained(
            words(&["set-option", "-g", name, recorded]),
            words(&["set-option", "-su", marker]),
        )],
        _ => Vec::new(),
    }
}

const ON_SIDEBAR: &str =
    "#{||:#{==:#{pane_title},rimz-sidebar},#{m:* sidebar serve*,#{pane_start_command}}}";

const FROM_PANE: &str = " '--from-pane' 'tmux:#{pane_id}'";

fn action_command(action: &KeyAction, rimz_bin: &Path, prefix: Option<KeyChord>) -> Vec<String> {
    let name = match action {
        KeyAction::Run { args } => {
            return run_command(rimz_bin, args, false, "");
        }
        KeyAction::Named(name) => *name,
    };
    match name {
        KeyActionName::Command { args, .. } => run_command(rimz_bin, &words(args), true, ""),
        KeyActionName::Palette(mode) => palette_command(rimz_bin, mode),
        KeyActionName::PaneFocus(direction) => words(&["select-pane", direction_flag(direction)]),
        KeyActionName::PaneFocusNext => words(&["select-pane", "-t", ":.+"]),
        KeyActionName::PaneSendPrefix => {
            let send: Vec<String> = std::iter::once("send-keys".to_owned())
                .chain(prefix.and_then(|prefix| keys(prefix).into_iter().next()))
                .collect();
            words(&[
                "if-shell",
                "-F",
                "#{pane_in_mode}",
                "",
                &join_commands(&[send]),
            ])
        }
        KeyActionName::PaneSwap(direction) => {
            let target = format!("{{{direction}-of}}");
            let neighbour_is_sidebar = format!("#{{&&:#{{pane_format}},{ON_SIDEBAR}}}");
            let swap = join_commands(&[words(&["swap-pane", "-s", &target])]);
            let inner = words(&[
                "if-shell",
                "-F",
                "-t",
                &target,
                &neighbour_is_sidebar,
                "",
                &swap,
            ]);
            words(&["if-shell", "-F", ON_SIDEBAR, "", &join_commands(&[inner])])
        }
        KeyActionName::PaneSplit(direction) => {
            let (side, flag) = match direction {
                KeySplitDirection::Right => ("right", "-h"),
                KeySplitDirection::Down => ("down", "-v"),
            };
            let child = run_command(
                rimz_bin,
                &words(&["sidebar", "split", side]),
                true,
                FROM_PANE,
            );
            let split = words(&["split-window", flag, "-c", "#{pane_current_path}"]);
            words(&[
                "if-shell",
                "-F",
                ON_SIDEBAR,
                &join_commands(&[child]),
                &join_commands(&[split]),
            ])
        }
        KeyActionName::PaneResize(direction) => words(&["resize-pane", direction_flag(direction)]),
        KeyActionName::PaneClose => words(&["if-shell", "-F", ON_SIDEBAR, "", "kill-pane"]),
        KeyActionName::CardClose => {
            run_command(rimz_bin, &words(&["sidebar", "close"]), true, FROM_PANE)
        }
        KeyActionName::TabClose => run_command(
            rimz_bin,
            &words(&["sidebar", "close", "--tab"]),
            true,
            FROM_PANE,
        ),
        KeyActionName::TabNew => words(&["new-window", "-c", "#{pane_current_path}"]),
        KeyActionName::TabNext => words(&["next-window"]),
        KeyActionName::TabPrev => words(&["previous-window"]),
        KeyActionName::Mode(mode) => words(&["switch-client", "-T", table(mode)]),
        KeyActionName::Scrollback => words(&["copy-mode"]),
        KeyActionName::SessionDetach => words(&["detach-client"]),
        KeyActionName::KeysHelp => palette_command(rimz_bin, KeyPaletteMode::Keys),
    }
}

fn palette_command(rimz_bin: &Path, mode: KeyPaletteMode) -> Vec<String> {
    run_command(
        rimz_bin,
        &words(&mode.command()),
        true,
        &format!(" '--client' '#{{client_name}}'{FROM_PANE}"),
    )
}

fn direction_flag(direction: KeyDirection) -> &'static str {
    match direction {
        KeyDirection::Left => "-L",
        KeyDirection::Right => "-R",
        KeyDirection::Up => "-U",
        KeyDirection::Down => "-D",
    }
}

fn run_command(rimz_bin: &Path, args: &[String], session: bool, context: &str) -> Vec<String> {
    let mut command = shell_argv(rimz_bin, args);
    if !session {
        command = format!("cd -- #{{q:session_path}} && {command}");
    }
    command.push_str(context);
    if session {
        command.push_str(" '--session-name' '#{session_name}'");
    }
    words(&["run-shell", "-b", &command])
}

fn shell_argv(rimz_bin: &Path, args: &[String]) -> String {
    std::iter::once(rimz_bin.to_string_lossy().as_ref())
        .chain(["--mux", "tmux"])
        .chain(args.iter().map(String::as_str))
        .map(|arg| quote_word(&arg.replace('#', "##")))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests;
