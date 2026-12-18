use super::*;
use std::path::Path;

fn config(text: &str) -> MachineConfig {
    MachineConfig::parse_text(
        Path::new("config.toml"),
        text,
        Path::new("missing-definitions"),
    )
    .unwrap()
}

fn action(map: &RoomKeymap, mode: KeyMode, key: &str) -> Option<String> {
    let chord = KeyChord::parse(key);
    assert!(chord.is_some(), "key grammar must accept {key}");
    map.modes
        .get(&mode)
        .and_then(|bindings| bindings.get(&chord.unwrap()))
        .map(ToString::to_string)
}

#[test]
fn key_grammar_preserves_case_and_terminal_aliases() {
    for (raw, canonical) in [
        ("Alt+p", "Alt+p"),
        ("ctrl-s", "Ctrl+s"),
        ("M-0", "Alt+0"),
        ("Alt+`", "Alt+`"),
        ("meta+J", "Alt+J"),
        (" control - ? ", "Ctrl+?"),
        ("Ctrl+B", "Ctrl+b"),
        ("j", "j"),
        ("J", "J"),
        ("Esc", "Esc"),
        ("Enter", "Enter"),
        ("Alt+,", "Alt+,"),
        ("Alt+=", "Alt+="),
        ("Alt++", "Alt++"),
        ("-", "-"),
        ("Left", "Left"),
        ("alt+Left", "Alt+Left"),
        ("Ctrl+Up", "Ctrl+Up"),
        ("M-Down", "Alt+Down"),
        ("Right", "Right"),
    ] {
        let chord = KeyChord::parse(raw);
        assert!(chord.is_some(), "{raw} must parse");
        assert_eq!(chord.unwrap().to_string(), canonical, "{raw}");
    }
    assert_ne!(KeyChord::parse("Alt+J"), KeyChord::parse("Alt+j"));
    assert_eq!(KeyChord::parse("Ctrl+G"), KeyChord::parse("Ctrl+g"));
    for raw in [
        "",
        "Super+p",
        "Alt+Space",
        "Alt+",
        "Space",
        "Ctrl+Alt+p",
        "é",
        "Alt+Enter",
        "Ctrl+Alt+Left",
        "PageUp",
    ] {
        assert_eq!(KeyChord::parse(raw), None, "{raw}");
    }
    for raw in ["Alt+Left", "Ctrl+Up", "Left"] {
        assert_eq!(
            KeyChord::parse_prefix(raw),
            None,
            "{raw} cannot be a prefix"
        );
    }
    for code in b'!'..=b'~' {
        for raw in [
            char::from(code).to_string(),
            format!("Alt+{}", char::from(code)),
            format!("Ctrl+{}", char::from(code)),
        ] {
            assert!(KeyChord::parse(&raw).is_some(), "{raw}");
        }
    }
}

#[test]
fn embedded_keymap_matches_every_spec_binding() {
    let machine = config("[room]\nstyle = 'rimz'\n");
    assert!(
        machine.notices.key_bindings.is_empty(),
        "{:?}",
        machine.notices
    );
    let map = machine.room_keymap();
    let expected = [
        (
            KeyMode::Normal,
            concat!(
                "Alt+j card.next\nAlt+k card.prev\nAlt+J worktree.next\nAlt+K worktree.prev\n",
                "Alt+h pane.focus.left\nAlt+l pane.focus.right\nAlt+? filter.needs_you\n",
                "Alt+n palette.new_agent\nAlt+P palette.commands\nAlt+/ palette.cards\n",
                "Alt+z pane.zoom\nAlt+x card.close\nAlt+X tab.close\nAlt+t tab.new\n",
                "Alt+T card.reopen\nAlt+0 tab.dashboard\n",
                "Alt+1 tab.terminal.1\nAlt+2 tab.terminal.2\nAlt+3 tab.terminal.3\n",
                "Alt+4 tab.terminal.4\nAlt+5 tab.terminal.5\nAlt+6 tab.terminal.6\n",
                "Alt+7 tab.terminal.7\nAlt+8 tab.terminal.8\nAlt+9 tab.terminal.9\n",
                "Alt+; card.last\nAlt+p mode.prefix"
            ),
        ),
        (
            KeyMode::Prefix,
            concat!(
                "z pane.zoom\np palette.commands\nAlt+p palette.commands\n/ palette.cards\n",
                "s pane.split.down\nv pane.split.right\nh pane.focus.left\nj pane.focus.down\n",
                "k pane.focus.up\nl pane.focus.right\nH pane.swap.left\nJ pane.swap.down\n",
                "K pane.swap.up\nL pane.swap.right\nr mode.resize\n[ mode.scrollback\n",
                ", tab.prev\n. tab.next\nx card.close\nX pane.close\nu card.reopen\n",
                "d session.detach\n? keys.help\nEsc mode.exit"
            ),
        ),
        (
            KeyMode::Resize,
            "h pane.resize.left\nj pane.resize.down\nk pane.resize.up\nl pane.resize.right\nEsc mode.exit\nEnter mode.exit",
        ),
        (
            KeyMode::Move,
            "h pane.swap.left\nj pane.swap.down\nk pane.swap.up\nl pane.swap.right\nEsc mode.exit\nEnter mode.exit",
        ),
    ];
    assert_eq!(
        map.modes.len(),
        expected.len() + 2,
        "rimz must carry all six modes"
    );
    for mode in [KeyMode::Pane, KeyMode::Tab] {
        assert!(
            map.modes[&mode].is_empty(),
            "{mode:?} binds nothing in rimz"
        );
    }
    for (mode, rows) in expected {
        assert_eq!(map.modes[&mode].len(), rows.lines().count(), "{mode:?}");
        for row in rows.lines() {
            let (key, expected) = row.split_once(' ').unwrap();
            assert_eq!(
                action(&map, mode, key).as_deref(),
                Some(expected),
                "{mode:?} {key}"
            );
        }
    }
    assert!(
        !map.modes
            .values()
            .flat_map(BTreeMap::values)
            .any(|action| action.to_string() == "sidebar.focus")
    );
    assert_eq!(
        map.style,
        Some(RoomKeyStyle {
            prefix: KeyChord::Alt('p'),
            scrollback: KeyScrollback::Vi,
        })
    );
}

#[test]
fn overlays_remove_bindings_and_prefix_moves_both_symbolic_entries_last() {
    let machine = config(
        "[room]\nstyle='rimz'\n[keys]\nprefix='Ctrl+a'\n\
         [keys.bind.normal]\n'Alt+t'='none'\n'Ctrl+a'='pane.close'\n'Alt+x'='sidebar.focus'\n\
         [keys.bind.prefix]\n'z'={run='rimz message @coder \"two words\"'}\n'Ctrl+a'='pane.close'\n",
    );
    assert!(machine.notices.key_bindings.is_empty());
    let map = machine.room_keymap();
    assert!(
        !map.modes[&KeyMode::Prefix].is_empty(),
        "resolved overrides must retain prefix mode"
    );
    assert_eq!(action(&map, KeyMode::Normal, "Alt+p"), None);
    assert_eq!(action(&map, KeyMode::Prefix, "Alt+p"), None);
    assert_eq!(
        map.style.map(|style| style.prefix),
        Some(KeyChord::Ctrl('a'))
    );
    assert_eq!(
        action(&map, KeyMode::Normal, "Ctrl+a").as_deref(),
        Some("mode.prefix")
    );
    assert_eq!(
        action(&map, KeyMode::Prefix, "Ctrl+a").as_deref(),
        Some("palette.commands")
    );
    assert_eq!(action(&map, KeyMode::Normal, "Alt+t"), None);
    assert_eq!(
        action(&map, KeyMode::Normal, "Alt+x").as_deref(),
        Some("sidebar.focus")
    );
    assert_eq!(
        map.modes[&KeyMode::Prefix][&KeyChord::parse("z").unwrap()],
        KeyAction::Run {
            args: vec!["message".into(), "@coder".into(), "two words".into()]
        }
    );
    assert_eq!(
        action(&map, KeyMode::Prefix, "p").as_deref(),
        Some("palette.commands")
    );
}

#[test]
fn overlays_win_over_the_bundled_dashboard_and_terminal_chords() {
    for keymap in ["rimz", "tmux", "zellij", "vim"] {
        let machine = config(&format!(
            "[room]\nstyle='rimz'\n[keys]\nkeymap='{keymap}'\n\
             [keys.bind.normal]\n'Alt+3'='card.slot.3'\n'Alt+0'='none'\n"
        ));
        assert!(machine.notices.key_bindings.is_empty(), "{keymap}");
        let map = machine.room_keymap();
        assert_eq!(
            action(&map, KeyMode::Normal, "Alt+3").as_deref(),
            Some("card.slot.3"),
            "{keymap}"
        );
        assert_eq!(action(&map, KeyMode::Normal, "Alt+0"), None, "{keymap}");
        assert_eq!(
            action(&map, KeyMode::Normal, "Alt+4").as_deref(),
            Some("tab.terminal.4"),
            "{keymap}"
        );
    }
}

#[test]
fn invalid_bindings_drop_only_themselves_under_strict_and_lenient_loads() {
    use IgnoredReason::{BadRun, NeedsModifier, NotAChord, NotAnAction, UnknownAction};
    for (binding, reason, typed) in [
        ("'Alt+x'=42", "action name or { run", NotAnAction),
        ("'Alt+x'={run='rimz ping', typo=true}", "only `run`", BadRun),
        ("'Super+x'='card.close'", "Alt+x", NotAChord),
        ("'Alt+x'='not.an.action'", "unknown action", UnknownAction),
        ("'x'='card.close'", "modifier", NeedsModifier),
        ("'Esc'='mode.exit'", "modifier", NeedsModifier),
        ("'Enter'='mode.exit'", "modifier", NeedsModifier),
        ("'Alt+x'={run='echo no'}", "start with `rimz`", BadRun),
        ("'Alt+x'={run='rimz \"unclosed'}", "quot", BadRun),
        ("'Alt+x'={run=42}", "string", BadRun),
        ("'Alt+x'=[true]", "action name or { run", NotAnAction),
        ("'Left'='pane.focus.left'", "modifier", NeedsModifier),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let definitions = dir.path().join("definitions");
        std::fs::write(&path, format!(
            "timezone='UTC'\n[room]\nstyle='rimz'\n[keys.bind.normal]\n{binding}\n'Alt+y'='card.reopen'\n",
        )).unwrap();
        let strict = MachineConfig::load_from(&path, &definitions).unwrap();
        let lenient = MachineConfig::load_lenient_from(&path, &definitions, &BTreeMap::new());
        let settings_only =
            MachineConfig::load_settings_lenient_from(&path, &dir.path().join("theme.toml"));
        assert!(settings_only.notices.key_bindings.is_empty());
        let (_, _, typed_notices) = settings_only.keymaps_with_notices();
        assert_eq!(typed_notices.len(), 1, "{binding}: {typed_notices:?}");
        let (setting, typed_notice) = typed_notices.iter().next().unwrap();
        let ignored = typed_notice.ignored.as_ref();
        assert_eq!(
            ignored.map(|ignored| (ignored.table, ignored.reason)),
            Some((BindingTable::Room(KeyMode::Normal), typed)),
            "{binding}"
        );
        assert_eq!(
            ignored.map(|ignored| format!("keys.bind.normal.{:?}", ignored.key)),
            Some(setting.clone()),
            "{binding}"
        );
        for machine in [strict, lenient] {
            assert_eq!(machine.timezone.as_deref(), Some("UTC"));
            assert!(machine.notices.unreadable_files.is_empty());
            assert_eq!(
                machine.notices.key_bindings.len(),
                1,
                "{binding}: {:?}",
                machine.notices
            );
            let notice = machine.notices.key_bindings.values().next().unwrap();
            assert!(notice.contains(reason), "{notice}");
            assert!(notice.contains("keys.bind.normal."), "{notice}");
            assert!(notice.contains("binding ignored"), "{notice}");
            assert_eq!(notice, &typed_notice.message, "{binding}");
            let map = machine.room_keymap();
            assert_eq!(
                action(&map, KeyMode::Normal, "Alt+x").as_deref(),
                Some("card.close"),
                "{binding}: a dropped binding leaves the bundled one"
            );
            assert_eq!(
                action(&map, KeyMode::Normal, "Alt+y").as_deref(),
                Some("card.reopen")
            );
        }
    }
}

#[test]
fn bad_prefix_and_unknown_keymap_warn_and_use_defaults() {
    for prefix in [
        "'x'",
        "'Esc'",
        "'Alt+Space'",
        "'Ctrl+m'",
        "'Alt+Left'",
        "42",
    ] {
        let machine = config(&format!("[room]\nstyle='rimz'\n[keys]\nprefix={prefix}\n"));
        assert_eq!(
            machine.notices.key_bindings.len(),
            1,
            "bad prefix must warn"
        );
        assert!(machine.notices.key_bindings["keys.prefix"].ends_with("; using Alt+p"));
        assert_eq!(
            action(&machine.room_keymap(), KeyMode::Normal, "Alt+p").as_deref(),
            Some("mode.prefix")
        );
    }
    let machine = config("[room]\nstyle='rimz'\n[keys]\nkeymap='unknown'\n");
    assert_eq!(
        machine.notices.key_bindings["keys.keymap"],
        "keys.keymap: expected rimz, tmux, zellij, or vim; using the rimz keymap"
    );
    assert_eq!(
        action(&machine.room_keymap(), KeyMode::Normal, "Alt+j").as_deref(),
        Some("card.next")
    );
}

#[test]
fn terminal_control_aliases_warn_without_losing_other_bindings() {
    for key in ["h", "H", "i", "I", "j", "J", "m", "M", "[", "?", "3", "8"] {
        for mode in ["normal", "prefix"] {
            let machine = config(&format!(
                "[room]\nstyle='rimz'\n[keys.bind.{mode}]\n'Ctrl+{key}'='card.close'\n'Alt+y'='card.reopen'"
            ));
            assert_eq!(machine.notices.key_bindings.len(), 1, "{mode}: Ctrl+{key}");
            let notice = machine.notices.key_bindings.values().next().unwrap();
            assert!(notice.contains("terminal"), "{notice}");
            let mode = KeyMode::parse(mode).unwrap();
            let map = machine.room_keymap();
            assert_eq!(action(&map, mode, &format!("Ctrl+{key}")), None);
            assert_eq!(action(&map, mode, "Alt+y").as_deref(), Some("card.reopen"));
        }
    }
}

#[test]
fn native_ignores_keys_and_retains_only_valid_modified_sidebar_chords() {
    let machine = config("[keys]\nkeymap=42\nprefix='bad'\n[keys.bind.normal]\nx=42\n");
    assert!(machine.notices.key_bindings.is_empty());
    assert!(machine.notices.unknown_keys.is_empty());
    let map = machine.room_keymap();
    assert_eq!(
        map.style, None,
        "native style carries no prefix or scrollback"
    );
    assert_eq!(
        map.modes.len(),
        1,
        "native must resolve its normal-mode chords"
    );
    assert_eq!(map.modes[&KeyMode::Normal].len(), 2);
    assert_eq!(
        action(&map, KeyMode::Normal, "Alt+p").as_deref(),
        Some("sidebar.focus")
    );
    assert_eq!(
        action(&map, KeyMode::Normal, "Alt+g").as_deref(),
        Some("pane.zoom")
    );
    for raw in [
        "p",
        "Super+p",
        "Alt+Space",
        "Alt+",
        "Esc",
        "Enter",
        "off",
        "",
    ] {
        let machine = config(&format!("[sidebar]\nfocus_key={raw:?}\nzoom_key='off'\n"));
        assert!(
            machine.room_keymap().modes[&KeyMode::Normal].is_empty(),
            "{raw}"
        );
    }
    for raw in [
        "Ctrl+h", "Ctrl+i", "Ctrl+j", "Ctrl+m", "Ctrl+[", "Ctrl+{", "Ctrl+?", "Ctrl+3", "Ctrl+8",
    ] {
        let machine = config(&format!("[sidebar]\nfocus_key={raw:?}\nzoom_key='off'\n"));
        assert!(
            machine.room_keymap().modes[&KeyMode::Normal].is_empty(),
            "terminal control focus_key must be rejected: {raw}"
        );
        let notice = machine
            .notices
            .key_bindings
            .get("sidebar.focus_key")
            .unwrap_or_else(|| panic!("expected key_bindings notice for focus_key={raw}"));
        assert!(notice.contains("terminal"), "{raw}: {notice}");
    }
    let machine = config("[sidebar]\nfocus_key='off'\nzoom_key='Ctrl+i'\n");
    assert!(machine.room_keymap().modes[&KeyMode::Normal].is_empty());
    let notice = machine
        .notices
        .key_bindings
        .get("sidebar.zoom_key")
        .expect("expected key_bindings notice for zoom_key=Ctrl+i");
    assert!(notice.contains("terminal"), "{notice}");
}

#[test]
fn rimz_actions_carry_commands_and_typed_palette_modes() {
    for (name, args) in [
        ("card.next", vec!["sidebar", "walk", "next"]),
        ("card.prev", vec!["sidebar", "walk", "prev"]),
        (
            "worktree.next",
            vec!["sidebar", "walk", "next", "--worktree"],
        ),
        (
            "worktree.prev",
            vec!["sidebar", "walk", "prev", "--worktree"],
        ),
        ("card.last", vec!["sidebar", "last"]),
        (
            "filter.needs_you",
            vec!["sidebar", "filter", "needs-you", "--toggle"],
        ),
        ("card.reopen", vec!["sidebar", "reopen"]),
        ("sidebar.focus", vec!["sidebar", "focus", "--toggle"]),
        ("pane.zoom", vec!["pane", "zoom"]),
    ] {
        let Some(KeyActionName::Command {
            name: actual,
            args: actual_args,
        }) = KeyActionName::parse(name)
        else {
            panic!("{name} must carry command arguments");
        };
        assert_eq!(actual, name);
        assert_eq!(actual_args, args);
    }
    for slot in 1..=9 {
        let slot = slot.to_string();
        let action = KeyActionName::parse(&format!("card.slot.{slot}")).unwrap();
        assert!(matches!(action, KeyActionName::Command { args, .. }
            if args == ["sidebar", "slot", slot.as_str()]));
        let action = KeyActionName::parse(&format!("tab.terminal.{slot}")).unwrap();
        assert!(matches!(action, KeyActionName::Command { args, .. }
            if args == ["tab", "terminal", slot.as_str()]));
        assert!(!action.is_motion());
    }
    assert_eq!(
        KeyActionName::parse("card.close"),
        Some(KeyActionName::CardClose)
    );
    assert_eq!(
        KeyActionName::parse("tab.close"),
        Some(KeyActionName::TabClose)
    );
    let dashboard = KeyActionName::parse("tab.dashboard").unwrap();
    assert!(matches!(dashboard, KeyActionName::Command { args, .. }
        if args == ["tab", "dashboard"]));
    assert_eq!(KeyActionName::parse("tab.terminal.0"), None);
    assert_eq!(KeyActionName::parse("tab.terminal.10"), None);
    for (name, mode, word) in [
        ("palette.cards", KeyPaletteMode::Cards, "cards"),
        ("palette.commands", KeyPaletteMode::Commands, "commands"),
        ("palette.new_agent", KeyPaletteMode::NewAgent, "new"),
    ] {
        assert_eq!(
            KeyActionName::parse(name),
            Some(KeyActionName::Palette(mode))
        );
        assert_eq!(mode.command(), ["palette", "--popup", "--mode", word]);
    }
    assert_eq!(KeyPaletteMode::Keys.as_str(), "keys");
    assert_eq!(
        KeyPaletteMode::Keys.command(),
        ["palette", "--popup", "--mode", "keys"]
    );
    assert_eq!(KeyActionName::parse("palette.keys"), None);
    assert_eq!(
        KeyActionName::parse("pane.focus.left"),
        Some(KeyActionName::PaneFocus(KeyDirection::Left))
    );
    assert_eq!(KeyActionName::parse("card.slot.0"), None);
    assert_eq!(KeyActionName::parse("card.slot.10"), None);
}

#[test]
fn pane_and_tab_tables_accept_arrows_and_the_new_actions() {
    let machine = config(
        "[room]\nstyle='rimz'\n[keys.bind.pane]\nLeft='pane.focus.left'\no='pane.focus.next'\n\
         [keys.bind.tab]\n'Alt+Right'='tab.next'\n[keys.bind.prefix]\np='mode.pane'\nt='mode.tab'\n\
         b='pane.send_prefix'\n[keys.bind.typo]\nx='card.close'\n",
    );
    assert_eq!(
        machine.notices.key_bindings["keys.bind.typo"],
        "keys.bind.typo: expected normal, prefix, pane, tab, resize, or move; bindings ignored"
    );
    let map = machine.room_keymap();
    for (mode, key, expected) in [
        (KeyMode::Pane, "Left", "pane.focus.left"),
        (KeyMode::Pane, "o", "pane.focus.next"),
        (KeyMode::Tab, "Alt+Right", "tab.next"),
        (KeyMode::Prefix, "p", "mode.pane"),
        (KeyMode::Prefix, "t", "mode.tab"),
        (KeyMode::Prefix, "b", "pane.send_prefix"),
    ] {
        assert_eq!(
            action(&map, mode, key).as_deref(),
            Some(expected),
            "{mode:?} {key}"
        );
    }
}

#[test]
fn motion_actions_are_exactly_the_sticky_set() {
    let motion: Vec<_> = KeyActionName::vocabulary()
        .filter(|name| KeyActionName::parse(name).unwrap().is_motion())
        .collect();
    assert_eq!(
        motion,
        [
            "pane.focus.left",
            "pane.focus.right",
            "pane.focus.up",
            "pane.focus.down",
            "pane.focus.next",
            "pane.swap.left",
            "pane.swap.right",
            "pane.swap.up",
            "pane.swap.down",
            "pane.resize.left",
            "pane.resize.right",
            "pane.resize.up",
            "pane.resize.down",
            "tab.next",
            "tab.prev",
            "card.next",
            "card.prev",
            "worktree.next",
            "worktree.prev",
        ]
    );
}

const CARD_LAYER: &str = concat!(
    "Alt+j card.next\nAlt+k card.prev\nAlt+J worktree.next\nAlt+K worktree.prev\n",
    "Alt+? filter.needs_you\nAlt+n palette.new_agent\nAlt+0 tab.dashboard\n",
    "Alt+1 tab.terminal.1\nAlt+2 tab.terminal.2\nAlt+3 tab.terminal.3\n",
    "Alt+4 tab.terminal.4\nAlt+5 tab.terminal.5\nAlt+6 tab.terminal.6\n",
    "Alt+7 tab.terminal.7\nAlt+8 tab.terminal.8\nAlt+9 tab.terminal.9\nAlt+; card.last\n"
);

const SLOTS: &str = concat!(
    "1 card.slot.1\n2 card.slot.2\n3 card.slot.3\n4 card.slot.4\n5 card.slot.5\n",
    "6 card.slot.6\n7 card.slot.7\n8 card.slot.8\n9 card.slot.9\n"
);

const FOCUS: &str = concat!(
    "h pane.focus.left\nj pane.focus.down\nk pane.focus.up\nl pane.focus.right\n",
    "Left pane.focus.left\nDown pane.focus.down\nUp pane.focus.up\nRight pane.focus.right\n"
);

const RESIZE: &str = concat!(
    "h pane.resize.left\nj pane.resize.down\nk pane.resize.up\nl pane.resize.right\n",
    "Left pane.resize.left\nDown pane.resize.down\nUp pane.resize.up\nRight pane.resize.right\n",
    "Esc mode.exit\nEnter mode.exit\n"
);

const MOVE: &str = concat!(
    "h pane.swap.left\nj pane.swap.down\nk pane.swap.up\nl pane.swap.right\n",
    "Left pane.swap.left\nDown pane.swap.down\nUp pane.swap.up\nRight pane.swap.right\n",
    "Esc mode.exit\nEnter mode.exit\n"
);

fn assert_bundled(keymap: &str, prefix: KeyChord, scrollback: KeyScrollback, modes: [&str; 6]) {
    let machine = config(&format!(
        "[room]\nstyle='rimz'\n[keys]\nkeymap='{keymap}'\n"
    ));
    assert!(
        machine.notices.key_bindings.is_empty(),
        "{keymap}: {:?}",
        machine.notices
    );
    let map = machine.room_keymap();
    assert_eq!(
        map.style,
        Some(RoomKeyStyle { prefix, scrollback }),
        "{keymap}"
    );
    assert_eq!(map.modes.len(), 6, "{keymap} carries all six modes");
    for (mode, rows) in KeyMode::ALL.into_iter().zip(modes) {
        let rows = rows.replace("<prefix>", &prefix.to_string());
        let resolved: BTreeMap<_, _> = map.modes[&mode]
            .iter()
            .map(|(key, action)| (key.to_string(), action.to_string()))
            .collect();
        let expected: BTreeMap<_, _> = rows
            .lines()
            .map(|row| {
                let (key, action) = row.split_once(' ').unwrap();
                (key.to_owned(), action.to_owned())
            })
            .collect();
        assert_eq!(
            expected.len(),
            rows.lines().count(),
            "{keymap} {mode}: duplicate row"
        );
        assert_eq!(resolved, expected, "{keymap} {mode}");
    }
}

#[test]
fn tmux_keymap_matches_every_contract_binding() {
    let prefix = format!(
        "{SLOTS}{}",
        concat!(
            "<prefix> pane.send_prefix\n\" pane.split.down\n% pane.split.right\nc tab.new\n",
            "n tab.next\np tab.prev\nl card.last\n; card.last\no pane.focus.next\n",
            "Left pane.focus.left\nDown pane.focus.down\nUp pane.focus.up\n",
            "Right pane.focus.right\n{ pane.swap.left\n} pane.swap.right\nz pane.zoom\n",
            "[ mode.scrollback\nx card.close\nX pane.close\nu card.reopen\nd session.detach\n",
            "? keys.help\n: palette.commands\nw palette.cards\nf palette.cards\nj card.next\n",
            "k card.prev\nJ worktree.next\nK worktree.prev\nN palette.new_agent\n",
            "r mode.resize\nEsc mode.exit\n"
        )
    );
    assert_bundled(
        "tmux",
        KeyChord::Ctrl('b'),
        KeyScrollback::Native,
        [
            &format!("{CARD_LAYER}<prefix> mode.prefix"),
            &prefix,
            "",
            "",
            RESIZE,
            MOVE,
        ],
    );
}

#[test]
fn zellij_keymap_matches_every_contract_binding() {
    let prefix = concat!(
        "<prefix> mode.exit\nEsc mode.exit\nEnter mode.exit\np mode.pane\nt mode.tab\n",
        "r mode.resize\nm mode.move\ns mode.scrollback\nd session.detach\n/ palette.cards\n",
        ": palette.commands\nx card.close\nu card.reopen\n? keys.help\n"
    );
    let pane = format!(
        "{FOCUS}{}",
        concat!(
            "p pane.focus.next\nn pane.split.right\nr pane.split.right\nd pane.split.down\n",
            "x card.close\nX pane.close\nf pane.zoom\nEsc mode.exit\nEnter mode.exit\n"
        )
    );
    let tab = format!(
        "{SLOTS}{}",
        concat!(
            "h tab.prev\nk tab.prev\nLeft tab.prev\nUp tab.prev\nl tab.next\nj tab.next\n",
            "Right tab.next\nDown tab.next\nn tab.new\nEsc mode.exit\nEnter mode.exit\n"
        )
    );
    assert_bundled(
        "zellij",
        KeyChord::Ctrl('g'),
        KeyScrollback::Native,
        [
            &format!(
                "{CARD_LAYER}Alt+h pane.focus.left\nAlt+l pane.focus.right\n<prefix> mode.prefix"
            ),
            prefix,
            &pane,
            &tab,
            RESIZE,
            MOVE,
        ],
    );
}

#[test]
fn vim_keymap_matches_every_contract_binding() {
    let prefix = format!(
        "{FOCUS}{}",
        concat!(
            "<prefix> pane.focus.next\nw pane.focus.next\np card.last\nH pane.swap.left\n",
            "J pane.swap.down\nK pane.swap.up\nL pane.swap.right\ns pane.split.down\n",
            "n pane.split.down\nv pane.split.right\nc card.close\nq card.close\no pane.zoom\n",
            "t tab.next\nT tab.prev\ne tab.new\nN mode.scrollback\n: palette.commands\n",
            "/ palette.cards\nr mode.resize\nu card.reopen\nd session.detach\n? keys.help\n",
            "Esc mode.exit\n"
        )
    );
    let resize = format!(
        "{RESIZE}{}",
        "< pane.resize.left\n> pane.resize.right\n+ pane.resize.down\n- pane.resize.up\n"
    );
    assert_bundled(
        "vim",
        KeyChord::Alt('w'),
        KeyScrollback::Vi,
        [
            &format!("{CARD_LAYER}<prefix> mode.prefix"),
            &prefix,
            "",
            "",
            &resize,
            MOVE,
        ],
    );
}

#[test]
fn every_keymap_takes_a_configured_prefix_and_warns_with_its_own_default() {
    for (keymap, default) in [
        ("rimz", "Alt+p"),
        ("tmux", "Ctrl+b"),
        ("zellij", "Ctrl+g"),
        ("vim", "Alt+w"),
    ] {
        let machine = config(&format!(
            "[room]\nstyle='rimz'\n[keys]\nkeymap='{keymap}'\nprefix='Ctrl+a'\n"
        ));
        assert!(machine.notices.key_bindings.is_empty(), "{keymap}");
        let map = machine.room_keymap();
        assert_eq!(
            action(&map, KeyMode::Normal, "Ctrl+a").as_deref(),
            Some("mode.prefix")
        );
        assert_eq!(action(&map, KeyMode::Normal, default), None, "{keymap}");
        let machine = config(&format!(
            "[room]\nstyle='rimz'\n[keys]\nkeymap='{keymap}'\nprefix='Esc'\n"
        ));
        assert_eq!(
            machine.notices.key_bindings["keys.prefix"],
            format!(
                "keys.prefix: expected a modified chord such as Alt+p, not a terminal key alias; \
                 using {default}"
            )
        );
        assert_eq!(
            action(&machine.room_keymap(), KeyMode::Normal, default).as_deref(),
            Some("mode.prefix")
        );
    }
}

#[test]
fn fingerprint_tracks_resolved_bindings_and_ignores_unrelated_or_display_only_fields() {
    let native = config("");
    let native_map = native.room_keymap();
    assert_eq!(native_map.fingerprint().len(), 12);
    assert!(
        native_map
            .fingerprint()
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    );
    assert_eq!(native_map.room_style(), RoomStyle::Native);
    assert_eq!(native_map.keymap_name(), None);
    assert_eq!(native_map.label(), "native style");

    let native_with_unused_keys = config(
        "[theme]\nscheme = 'solarized-light'\n\
         [keys]\nkeymap = 'tmux'\nprefix = 'Ctrl+a'\n\
         [keys.bind.normal]\n'Alt+x' = 'card.close'\n\
         [keys.sidebar]\nj = 'next'\n",
    );
    assert_eq!(
        native_with_unused_keys.room_keymap().fingerprint(),
        native_map.fingerprint(),
        "theme, [keys.sidebar], and rimz-only keys under native style do not change resolved bindings"
    );

    let native_focus_changed = config("[sidebar]\nfocus_key = 'Alt+e'\n");
    assert_ne!(
        native_focus_changed.room_keymap().fingerprint(),
        native_map.fingerprint(),
    );
    let native_zoom_changed = config("[sidebar]\nzoom_key = 'Alt+z'\n");
    assert_ne!(
        native_zoom_changed.room_keymap().fingerprint(),
        native_map.fingerprint(),
    );
    let native_off = config("[sidebar]\nfocus_key = 'off'\nzoom_key = 'off'\n");
    assert_eq!(
        native_off.room_keymap().fingerprint(),
        RoomKeymap::default().fingerprint(),
        "empty mode tables hash identically to an empty RoomKeymap"
    );

    let rimz = config("[room]\nstyle = 'rimz'\n");
    let rimz_map = rimz.room_keymap();
    assert_ne!(rimz_map.fingerprint(), native_map.fingerprint());
    assert_eq!(rimz_map.room_style(), RoomStyle::Rimz);
    assert_eq!(rimz_map.keymap_name(), Some("rimz"));
    assert_eq!(rimz_map.label(), "rimz keymap");

    let rimz_unrelated = config(
        "[room]\nstyle = 'rimz'\n\
         [theme]\nscheme = 'catppuccin-latte'\n\
         [sidebar]\nfocus_key = 'Alt+e'\nzoom_key = 'Alt+v'\n\
         [keys.sidebar]\nj = 'next'\n",
    );
    assert_eq!(
        rimz_unrelated.room_keymap().fingerprint(),
        rimz_map.fingerprint(),
        "native sidebar keys, theme, and in-pane sidebar keys do not change rimz-style room bindings"
    );

    let mut same_table_different_display = rimz_map.clone();
    same_table_different_display.keymap_name = Some("tmux");
    same_table_different_display
        .user_bindings
        .insert((KeyMode::Normal, KeyChord::Alt('n')));
    assert_eq!(
        same_table_different_display.fingerprint(),
        rimz_map.fingerprint(),
        "display-only fields (keymap_name, user_bindings) are excluded from the fingerprint"
    );

    let tmux = config("[room]\nstyle = 'rimz'\n[keys]\nkeymap = 'tmux'\n");
    assert_ne!(tmux.room_keymap().fingerprint(), rimz_map.fingerprint());
    assert_eq!(tmux.room_keymap().keymap_name(), Some("tmux"));
    assert_eq!(tmux.room_keymap().label(), "tmux keymap");

    let custom_prefix = config("[room]\nstyle = 'rimz'\n[keys]\nprefix = 'Ctrl+a'\n");
    assert_ne!(
        custom_prefix.room_keymap().fingerprint(),
        rimz_map.fingerprint()
    );

    let added_bind = config("[room]\nstyle = 'rimz'\n[keys.bind.normal]\n'Alt+u' = 'card.close'\n");
    assert_ne!(
        added_bind.room_keymap().fingerprint(),
        rimz_map.fingerprint()
    );

    let unbound = config("[room]\nstyle = 'rimz'\n[keys.bind.normal]\n'Alt+n' = 'none'\n");
    assert_ne!(unbound.room_keymap().fingerprint(), rimz_map.fingerprint());

    let named_command =
        config("[room]\nstyle = 'rimz'\n[keys.bind.normal]\n'Alt+u' = 'card.reopen'\n");
    let run_same_args = config(
        "[room]\nstyle = 'rimz'\n[keys.bind.normal]\n'Alt+u' = { run = 'rimz sidebar reopen' }\n",
    );
    assert_ne!(
        named_command.room_keymap().fingerprint(),
        run_same_args.room_keymap().fingerprint(),
        "Named commands and custom Run bindings compile differently on both muxes"
    );

    let run_other_args = config(
        "[room]\nstyle = 'rimz'\n[keys.bind.normal]\n'Alt+u' = { run = 'rimz worktree list' }\n",
    );
    assert_ne!(
        run_other_args.room_keymap().fingerprint(),
        run_same_args.room_keymap().fingerprint(),
    );

    let mut scrollback_diff = rimz_map.clone();
    scrollback_diff.style.as_mut().unwrap().scrollback = KeyScrollback::Native;
    assert_ne!(scrollback_diff.fingerprint(), rimz_map.fingerprint());

    let mut rimz_unnamed = rimz_map;
    rimz_unnamed.keymap_name = None;
    assert_eq!(rimz_unnamed.label(), "rimz style");
}

#[test]
fn load_lenient_and_load_settings_lenient_produce_identical_fingerprints() {
    let dir = tempfile::tempdir().unwrap();
    let theme_path = dir.path().join("theme.toml");
    let agents_home = dir.path().join("agents");
    std::fs::create_dir_all(&agents_home).unwrap();
    std::fs::write(&theme_path, "scheme = 'solarized-dark'\n").unwrap();

    for (label, text) in [
        ("default-native", ""),
        (
            "native-custom",
            "[sidebar]\nfocus_key = 'Alt+e'\nzoom_key = 'off'\n",
        ),
        (
            "rimz-with-overlays-and-notices",
            "[room]\nstyle = 'rimz'\n\
             [keys]\nkeymap = 'tmux'\nprefix = 'Ctrl+a'\n\
             [keys.bind.normal]\n'Alt+x' = 'none'\n'Alt+u' = { run = 'rimz worktree list' }\n\
             'bad-chord' = 'card.close'\n",
        ),
        (
            "rimz-invalid-keymap-fallback",
            "[room]\nstyle = 'rimz'\n[keys]\nkeymap = 'unknown'\n",
        ),
    ] {
        let case_core = dir.path().join(format!("{label}.toml"));
        std::fs::write(&case_core, text).unwrap();
        let full = MachineConfig::load_lenient_from(&case_core, &agents_home, &BTreeMap::new());
        let settings = MachineConfig::load_settings_lenient_from(&case_core, &theme_path);
        assert_eq!(
            full.room_keymap().fingerprint(),
            settings.room_keymap().fingerprint(),
            "{label}: full lenient and settings lenient loaders must produce the same fingerprint"
        );
        assert_eq!(
            full.room_keymap().label(),
            settings.room_keymap().label(),
            "{label}: labels must agree"
        );
    }
}
