use std::path::Path;

use crate::config::keys::{
    KeyAction, KeyActionName, KeyChord, KeyDirection, KeyMode, KeyScrollback, KeySplitDirection,
    RoomKeymap,
};
use serde_json::{Value, json};

pub(super) fn encode(keymap: &RoomKeymap, session: &str, root: &Path) -> String {
    let rimz = keymap.style.is_some();
    let prefix = keymap.style.map(|style| style.prefix);
    let mut commands = Vec::new();
    let mut modes = Vec::new();
    for (&mode, bindings) in &keymap.modes {
        let binds: Vec<_> = bindings
            .iter()
            .map(|(&key, action)| {
                let mut steps = vec![step(action, prefix, session, root, &mut commands)];
                if returns_to_normal(mode, action) {
                    steps.push(json!({"mode":"locked"}));
                }
                json!({"key": key_label(key), "steps": steps})
            })
            .collect();
        modes.push(json!({"mode": mode_word(mode), "clear": rimz, "binds": binds}));
        if !rimz {
            modes.push(json!({"mode":"normal", "clear":false, "binds":binds}));
        }
    }
    match keymap.style.map(|style| style.scrollback) {
        Some(KeyScrollback::Vi) => modes.extend(scroll_modes()),
        Some(KeyScrollback::Native) => modes.extend(native_scroll_modes()),
        None => {}
    }
    json!({
        "report_modes": rimz,
        "commands": commands,
        "modes": modes,
        "sidebar": crate::pane::SIDEBAR_CHROME_TITLE,
    })
    .to_string()
    .replace('%', "%25")
    .replace(',', "%2C")
}

/// Prefix mode is one-shot; pane, tab, resize, and move stay entered only after
/// a motion. A mode action names its own next mode.
fn returns_to_normal(mode: KeyMode, action: &KeyAction) -> bool {
    let (changes_mode, motion) = match action {
        KeyAction::Named(name) => (name.changes_mode(), name.is_motion()),
        KeyAction::Run { .. } => (false, false),
    };
    match mode {
        KeyMode::Normal => false,
        KeyMode::Prefix => !changes_mode,
        KeyMode::Pane | KeyMode::Tab | KeyMode::Resize | KeyMode::Move => !changes_mode && !motion,
    }
}

fn mode_word(mode: KeyMode) -> &'static str {
    match mode {
        KeyMode::Normal => "locked",
        KeyMode::Prefix => "tmux",
        KeyMode::Pane => "pane",
        KeyMode::Tab => "tab",
        KeyMode::Resize => "resize",
        KeyMode::Move => "move",
    }
}

fn key_label(key: KeyChord) -> String {
    match key {
        KeyChord::Alt(key) => format!("Alt {key}"),
        KeyChord::Ctrl(key) => format!("Ctrl {key}"),
        KeyChord::Character(key) => key.to_string(),
        KeyChord::Esc => "Esc".into(),
        KeyChord::Enter => "Enter".into(),
        KeyChord::Arrow(direction) => direction_word(direction).into(),
        KeyChord::AltArrow(direction) => format!("Alt {}", direction_word(direction)),
        KeyChord::CtrlArrow(direction) => format!("Ctrl {}", direction_word(direction)),
    }
}

/// The bytes a terminal sends for the prefix chord, which `parse_prefix` limits
/// to `Alt` or `Ctrl` with one ASCII graphic character.
fn chord_bytes(chord: KeyChord) -> Vec<u8> {
    match chord {
        KeyChord::Ctrl(key) => vec![(key.to_ascii_lowercase() as u8) & 0x1f],
        KeyChord::Alt(key) => vec![0x1b, key as u8],
        _ => Vec::new(),
    }
}

fn step(
    action: &KeyAction,
    prefix: Option<KeyChord>,
    session: &str,
    root: &Path,
    commands: &mut Vec<Vec<String>>,
) -> Value {
    let name = match action {
        KeyAction::Run { args } => {
            return command_step(commands, args.clone(), "run", root);
        }
        KeyAction::Named(name) => *name,
    };
    let native: &[&str] = match name {
        KeyActionName::Command { args, .. } => {
            let mut args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
            args.extend(["--session-name", session].map(str::to_owned));
            return command_step(commands, args, "run", root);
        }
        KeyActionName::Palette(mode) => return json!({"palette":mode.as_str()}),
        KeyActionName::Mode(mode) => return json!({"mode":mode_word(mode)}),
        KeyActionName::Scrollback => return json!({"mode":"scroll"}),
        KeyActionName::KeysHelp => {
            let args = ["keys", "--wait"].map(str::to_owned).to_vec();
            return command_step(commands, args, "float", root);
        }
        KeyActionName::PaneSendPrefix => {
            let write = std::iter::once("Write".to_owned())
                .chain(
                    prefix
                        .into_iter()
                        .flat_map(chord_bytes)
                        .map(|byte| byte.to_string()),
                )
                .collect::<Vec<_>>();
            return json!({"action":write});
        }
        KeyActionName::PaneFocus(direction) => &["MoveFocus", direction_word(direction)],
        KeyActionName::PaneFocusNext => &["FocusNextPane"],
        KeyActionName::PaneSwap(direction) => {
            return json!({"guard":{"action":["MovePane", direction_word(direction)]}});
        }
        KeyActionName::PaneSplit(direction) => {
            let (side, word) = match direction {
                KeySplitDirection::Right => ("right", "Right"),
                KeySplitDirection::Down => ("down", "Down"),
            };
            let args = ["sidebar", "split", side, "--session-name", session].map(str::to_owned);
            let run = command_step(commands, args.to_vec(), "run", root)["run"].clone();
            return json!({"guard":{"action":["NewPane", word], "run": run}});
        }
        KeyActionName::PaneResize(direction) => &[
            "Resize",
            match direction {
                KeyDirection::Left => "Increase Left",
                KeyDirection::Right => "Increase Right",
                KeyDirection::Up => "Increase Up",
                KeyDirection::Down => "Increase Down",
            },
        ],
        KeyActionName::PaneClose => return json!({"guard":{"action":["CloseFocus"]}}),
        KeyActionName::CardClose => {
            let args = ["sidebar", "close", "--session-name", session].map(str::to_owned);
            return command_step(commands, args.to_vec(), "run_focused", root);
        }
        KeyActionName::TabClose => {
            let args = ["sidebar", "close", "--tab", "--session-name", session].map(str::to_owned);
            return command_step(commands, args.to_vec(), "run_focused", root);
        }
        KeyActionName::TabNew => &["NewTab"],
        KeyActionName::TabNext => &["GoToNextTab"],
        KeyActionName::TabPrev => &["GoToPreviousTab"],
        KeyActionName::SessionDetach => &["Detach"],
    };
    json!({"action":native})
}

fn direction_word(direction: KeyDirection) -> &'static str {
    match direction {
        KeyDirection::Left => "Left",
        KeyDirection::Right => "Right",
        KeyDirection::Up => "Up",
        KeyDirection::Down => "Down",
    }
}

fn command_step(
    commands: &mut Vec<Vec<String>>,
    args: Vec<String>,
    kind: &str,
    root: &Path,
) -> Value {
    let index = commands.len();
    commands.push(
        [
            "--mux".into(),
            "zellij".into(),
            "--root".into(),
            root.display().to_string(),
        ]
        .into_iter()
        .chain(args)
        .collect(),
    );
    json!({(kind):index})
}

fn scroll_modes() -> Vec<Value> {
    let exit = || json!([{"action":["ScrollToBottom"]},{"mode":"locked"}]);
    let bind = |key: &str, steps: Value| json!({"key":key,"steps":steps});
    vec![
        json!({"mode":"scroll","clear":true,"binds":[
            bind("j", json!([{"action":["ScrollDown"]}])),
            bind("k", json!([{"action":["ScrollUp"]}])),
            bind("Ctrl d", json!([{"action":["HalfPageScrollDown"]}])),
            bind("Ctrl u", json!([{"action":["HalfPageScrollUp"]}])),
            bind("g", json!([{"action":["ScrollToTop"]}])),
            bind("G", json!([{"action":["ScrollToBottom"]}])),
            bind("e", json!([{"action":["EditScrollback"]},{"mode":"locked"}])),
            bind("/", json!([{"action":["SearchInput","0"]},{"mode":"entersearch"}])),
            bind("Esc", exit()), bind("q", exit())
        ]}),
        json!({"mode":"entersearch","clear":true,"binds":[
            bind("Enter", json!([{"mode":"search"}])),
            bind("Esc", json!([{"mode":"scroll"}]))
        ]}),
        json!({"mode":"search","clear":true,"binds":[
            bind("n", json!([{"action":["Search","Down"]}])),
            bind("N", json!([{"action":["Search","Up"]}])),
            bind("Esc", exit()), bind("q", exit())
        ]}),
    ]
}

/// Zellij's stock scroll, enter-search, and search keys, with every exit landing
/// in locked, RimZ's home mode.
fn native_scroll_modes() -> Vec<Value> {
    let exit = || json!([{"action":["ScrollToBottom"]},{"mode":"locked"}]);
    let bind = |key: &str, steps: Value| json!({"key":key,"steps":steps});
    let motions = || {
        let mut binds = Vec::new();
        for (keys, action) in [
            (&["j", "Down"][..], "ScrollDown"),
            (&["k", "Up"][..], "ScrollUp"),
            (&["Ctrl f", "PageDown", "Right", "l"][..], "PageScrollDown"),
            (&["Ctrl b", "PageUp", "Left", "h"][..], "PageScrollUp"),
            (&["d"][..], "HalfPageScrollDown"),
            (&["u"][..], "HalfPageScrollUp"),
        ] {
            binds.extend(
                keys.iter()
                    .map(|key| bind(key, json!([{"action":[action]}]))),
            );
        }
        binds
    };
    let exits = || ["Ctrl c", "Esc", "Enter"].map(|key| bind(key, exit()));
    let mut scroll = motions();
    scroll.push(bind(
        "e",
        json!([{"action":["EditScrollback"]},{"mode":"locked"}]),
    ));
    scroll.push(bind(
        "s",
        json!([{"action":["SearchInput","0"]},{"mode":"entersearch"}]),
    ));
    scroll.extend(exits());
    let mut search = motions();
    search.push(bind("n", json!([{"action":["Search","Down"]}])));
    search.push(bind("p", json!([{"action":["Search","Up"]}])));
    for (key, option) in [("c", "CaseSensitivity"), ("w", "Wrap"), ("o", "WholeWord")] {
        search.push(bind(key, json!([{"action":["SearchToggleOption",option]}])));
    }
    search.extend(exits());
    vec![
        json!({"mode":"scroll","clear":true,"binds":scroll}),
        json!({"mode":"entersearch","clear":true,"binds":[
            bind("Enter", json!([{"mode":"search"}])),
            bind("Esc", json!([{"mode":"scroll"}])),
            bind("Ctrl c", json!([{"mode":"scroll"}]))
        ]}),
        json!({"mode":"search","clear":true,"binds":search}),
    ]
}

#[cfg(test)]
mod tests;
