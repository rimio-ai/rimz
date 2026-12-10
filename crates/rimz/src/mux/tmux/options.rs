//! tmux room options and sidebar-pane classification.

use std::collections::BTreeSet;
use std::num::NonZeroU16;
use std::path::Path;

use crate::config::{ThemeConfig, TmuxConfig, TmuxExtendedKeysFormat, TmuxPaneBorderStatus};
use crate::ids::MuxName;
use crate::mux::{SidebarPaneOptions, sidebar_serve_argv};
use crate::pane::SIDEBAR_CHROME_TITLE;
use crate::theme::{Palette, Tone, resolve_provider_brand};

const SIDEBAR_WIDTH_OPTION: &str = "@rimz_sidebar_cols";
pub(super) const RIMZ_TITLE_OPTION: &str = "@rimz_title";
pub(super) const RIMZ_ORIGIN_OPTION: &str = "@rimz_origin";
pub(super) const RIMZ_TITLE_LEAD_OPTION: &str = "@rimz_title_lead";
pub(super) const RIMZ_TITLE_REST_OPTION: &str = "@rimz_title_rest";
pub(super) const RIMZ_TAB_BASE_OPTION: &str = "@rimz_tab_base";
pub(super) const RIMZ_TAB_FOUNDERS_OPTION: &str = "@rimz_tab_founders";

pub(super) fn stack_hook_commands() -> Vec<Vec<String>> {
    // The inner pane loop reads the active pane's stack in the same window,
    // so moving focus in one stack never clears another stack's open flag.
    let same_stack = "#{==:#{@rimz_stack},#{P:#{?pane_active,#{@rimz_stack},}}}";
    let focus = format!(
        "if-shell -F '#{{&&:#{{@rimz_stack}},#{{!=:#{{pane_floating_flag}},1}}}}' {{ \
         run-shell -C '#{{P:#{{?#{{&&:#{{@rimz_stack}},{same_stack}}},set-option -pu -t #{{pane_id}} @rimz_stack_open ; ,}}}}\
         set-option -p -t #{{pane_id}} @rimz_stack_open 1 ; \
         #{{?#{{&&:#{{!=:#{{window_zoomed_flag}},1}},#{{!=:#{{P:#{{?#{{&&:{same_stack},#{{!=:#{{pane_active}},1}}}},1,}}}},}}}},resize-pane -t #{{pane_id}} -y #{{window_height}},}}' }}"
    );
    let restore = concat!(
        "if-shell -F '#{&&:#{!=:#{window_zoomed_flag},1},#{!=:#{P:#{?#{&&:#{@rimz_stack},#{!=:#{@rimz_stack_open},1}},1,}},}}' { ",
        "run-shell -C '#{P:#{?#{&&:#{@rimz_stack},#{&&:#{==:#{@rimz_stack_open},1},#{!=:#{pane_floating_flag},1}}},resize-pane -t #{pane_id} -y #{window_height} ; ,}}' }",
    );
    [
        ("window-pane-changed[240]", focus),
        ("window-layout-changed[240]", restore.to_owned()),
    ]
    .into_iter()
    .map(|(event, body)| vec!["set-hook".into(), "-g".into(), event.into(), body])
    .collect()
}

pub(super) fn spawn_command_is_sidebar_serve(spawn: &str) -> bool {
    // tmux quotes a single shell-command argument as a whole. Decode that
    // layer so a hook-born sidebar is chrome before it publishes its title.
    shlex::split(spawn)
        .and_then(|argv| match argv.as_slice() {
            [command] => shlex::split(command),
            _ => Some(argv),
        })
        .is_some_and(|argv| {
            argv.get(1).is_some_and(|arg| arg == "sidebar")
                && argv.get(2).is_some_and(|arg| arg == "serve")
        })
}

/// Fresh tmux birth path: repurpose the session's pristine first pane as the
/// sidebar, then create the work shell to its right at its final width.
pub(super) fn birth_split_commands(
    sidebar_pane: &str,
    sidebar_cols: NonZeroU16,
    window_width: u64,
    cwd: &Path,
    sidebar_argv: &[String],
) -> Vec<Vec<String>> {
    let shell_width = window_width
        .saturating_sub(u64::from(sidebar_cols.get()) + 1)
        .max(1);
    let mut respawn = vec![
        "respawn-pane".to_owned(),
        "-k".to_owned(),
        "-t".to_owned(),
        sidebar_pane.to_owned(),
    ];
    respawn.extend(sidebar_argv.iter().cloned());
    let split = vec![
        "split-window".to_owned(),
        "-h".to_owned(),
        "-l".to_owned(),
        shell_width.to_string(),
        "-t".to_owned(),
        sidebar_pane.to_owned(),
        "-c".to_owned(),
        cwd.to_string_lossy().into_owned(),
    ];
    vec![respawn, split]
}

/// The session-scoped hook that docks the sidebar into every tmux window opened
/// after birth. Shared by launch and reconcile so the template cannot drift.
pub(super) fn after_new_window_hook_set_cmd(opts: &SidebarPaneOptions) -> Vec<String> {
    let serve = sidebar_serve_argv(MuxName::Tmux, opts).join(" ");
    let split = format!(
        "split-window -h -b -d -c '#{{session_path}}' -l '#{{{SIDEBAR_WIDTH_OPTION}}}' '{serve}'"
    );
    // The hook body is one tmux command string rather than argv, so an argument
    // carrying a space or a `#{…}` reference is quoted on the way in.
    let mut hook_commands: Vec<String> = tmux_window_options(&opts.config.tmux, &opts.config.theme)
        .into_iter()
        .map(|(key, value)| {
            window_option_argv(key, value.as_deref(), None)
                .into_iter()
                .map(|arg| match arg.contains([' ', '#']) {
                    true => format!("'{arg}'"),
                    false => arg,
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    hook_commands.push(split);
    // A plain default-shell tab has an empty `pane_start_command`: tmux births
    // it full width, then the sidebar split above shrinks it after zsh can draw
    // a prompt and surface PROMPT_SP's `%` marker. Respawn only that plain work
    // pane as a fresh shell at the post-split width. Explicit-command windows
    // keep their process and layout.
    let shell = crate::proc::user_shell_program();
    hook_commands.push(format!(
        "if-shell -F '#{{pane_start_command}}' '' 'respawn-pane -k \"{shell}\"'"
    ));
    vec![
        "set-hook".to_owned(),
        "-t".to_owned(),
        opts.session_name.clone(),
        "after-new-window".to_owned(),
        hook_commands.join(" ; "),
    ]
}

/// Set the live absolute-column target consumed by the `after-new-window`
/// hook. Keeping the mutable width in a session option lets renderer target
/// recording refresh future births without reconstructing its command.
pub(super) fn sidebar_width_option_set_cmd(
    session: &str,
    cols: std::num::NonZeroU16,
) -> Vec<String> {
    vec![
        "set-option".to_owned(),
        "-t".to_owned(),
        session.to_owned(),
        SIDEBAR_WIDTH_OPTION.to_owned(),
        cols.to_string(),
    ]
}

/// The same write for a session that may already carry a recorded width: `-o`
/// refuses to replace a set option, and `-q` silences that refusal so the
/// commands batched after it still run.
pub(super) fn sidebar_width_option_seed_cmd(session: &str, cols: NonZeroU16) -> Vec<String> {
    let mut argv = sidebar_width_option_set_cmd(session, cols);
    argv.insert(1, "-oq".to_owned());
    argv
}

/// One-shot hook for pristine tmux birth. The first real client attach respawns
/// the birth work shell so its first prompt lands after the attach resize
/// settles, then removes the hook. Control-mode clients only carry presence
/// wakeups, so they leave the one-shot armed for the user's first pty attach.
pub(super) fn birth_shell_cleanup_hook_set_cmd(session: &str, work_pane: &str) -> Vec<String> {
    let body = format!(
        "if-shell -F '#{{client_control_mode}}' '' \
         'respawn-pane -k -t {work_pane} ; set-hook -u client-attached'"
    );
    vec![
        "set-hook".to_owned(),
        "-t".to_owned(),
        session.to_owned(),
        "client-attached".to_owned(),
        body,
    ]
}

fn tmux_bool(value: bool) -> String {
    if value { "on" } else { "off" }.to_owned()
}

pub(super) fn room_option_commands(
    session: &str,
    config: &TmuxConfig,
    terminal_features: &[(u32, String)],
) -> Vec<Vec<String>> {
    let mut commands: Vec<Vec<String>> = Vec::new();
    for (key, value) in tmux_server_options(config) {
        commands.push(vec![
            "set-option".to_owned(),
            "-s".to_owned(),
            key.to_owned(),
            value,
        ]);
    }
    commands.extend(tmux_terminal_features_commands(config, terminal_features));
    for (key, value) in tmux_session_options(config) {
        commands.push(vec![
            "set-option".to_owned(),
            "-t".to_owned(),
            session.to_owned(),
            key.to_owned(),
            value,
        ]);
    }
    commands.extend(tmux_extended_key_bindings(config));
    commands.extend(stack_hook_commands());
    commands
}

fn tmux_server_options(config: &TmuxConfig) -> Vec<(&'static str, String)> {
    let mut opts = vec![
        ("focus-events", tmux_bool(config.focus_events)),
        ("set-clipboard", config.set_clipboard.as_str().to_owned()),
        ("extended-keys", tmux_bool(config.extended_keys)),
        (
            "extended-keys-format",
            config.extended_keys_format.as_str().to_owned(),
        ),
    ];
    if config.escape_time_ms <= TmuxConfig::INT_MAX {
        opts.push(("escape-time", config.escape_time_ms.to_string()));
    }
    if config.extended_keys {
        // tmux accepts `ESC[27;1u` as Escape but leaks Ghostty's bare
        // `ESC[27u`; name that sequence so the root binding can normalize it.
        opts.push(("user-keys[240]", "\u{1b}[27u".to_owned()));
    }
    opts
}

/// Idempotent `terminal-features` writes plus repair commands for entries
/// leaked by RimZ's former append path.
fn tmux_terminal_features_commands(
    config: &TmuxConfig,
    current: &[(u32, String)],
) -> Vec<Vec<String>> {
    let mut commands: Vec<Vec<String>> = current
        .iter()
        .filter(|(index, value)| {
            !matches!(index, 240..=242)
                && matches!(value.as_str(), "*:sync" | "*:extkeys" | "*:hyperlinks")
        })
        .map(|(index, _)| {
            vec![
                "set-option".to_owned(),
                "-su".to_owned(),
                format!("terminal-features[{index}]"),
            ]
        })
        .collect();
    // Fixed high indices keep repeated writes idempotent and clear of the
    // user's entries, matching the `user-keys[240]` convention above.
    commands.push(vec![
        "set-option".to_owned(),
        "-s".to_owned(),
        "terminal-features[240]".to_owned(),
        "*:sync".to_owned(),
    ]);
    commands.push(if config.extended_keys {
        vec![
            "set-option".to_owned(),
            "-s".to_owned(),
            "terminal-features[241]".to_owned(),
            "*:extkeys".to_owned(),
        ]
    } else {
        vec![
            "set-option".to_owned(),
            "-su".to_owned(),
            "terminal-features[241]".to_owned(),
        ]
    });
    commands.push(vec![
        "set-option".to_owned(),
        "-s".to_owned(),
        "terminal-features[242]".to_owned(),
        "*:hyperlinks".to_owned(),
    ]);
    commands
}

fn tmux_extended_key_bindings(config: &TmuxConfig) -> Vec<Vec<String>> {
    if !config.extended_keys {
        return Vec::new();
    }

    let (shift_enter, alt_enter) = match config.extended_keys_format {
        TmuxExtendedKeysFormat::CsiU => ("[13;2u", "[13;3u"),
        TmuxExtendedKeysFormat::Xterm => ("[27;2;13~", "[27;3;13~"),
    };

    let mut bindings: Vec<Vec<String>> = [("S-Enter", shift_enter), ("M-Enter", alt_enter)]
        .into_iter()
        .map(|(key, sequence)| {
            vec![
                "bind-key".to_owned(),
                "-n".to_owned(),
                key.to_owned(),
                "send-keys".to_owned(),
                "Escape".to_owned(),
                sequence.to_owned(),
            ]
        })
        .collect();
    // Copy mode leaves User240 unbound, so tmux falls back to this root binding,
    // and a key-named `send-keys Escape` runs the mode table's own Escape binding.
    bindings.push(vec![
        "bind-key".to_owned(),
        "-n".to_owned(),
        "User240".to_owned(),
        "send-keys".to_owned(),
        "Escape".to_owned(),
    ]);
    bindings
}

fn tmux_session_options(config: &TmuxConfig) -> Vec<(&'static str, String)> {
    let mut opts = vec![("mouse", tmux_bool(config.mouse))];
    if config.history_limit <= TmuxConfig::INT_MAX {
        opts.push(("history-limit", config.history_limit.to_string()));
    }
    opts.extend([
        ("renumber-windows", tmux_bool(config.renumber_windows)),
        ("set-titles", "on".to_owned()),
        (
            "set-titles-string",
            "#S | #{?#{@rimz_title},#{@rimz_title},#{pane_current_command}}".to_owned(),
        ),
    ]);
    opts
}

fn border_tone(tone: Tone) -> String {
    match tone {
        Tone::Indexed(index) => format!("#[fg=colour{index}]"),
        Tone::Rgb(red, green, blue) => format!("#[fg=#{red:02x}{green:02x}{blue:02x}]"),
    }
}

fn pane_border_format(theme: &ThemeConfig) -> String {
    let palette = Palette::resolve(theme, theme.effective_theme_mode().depth(true));
    let muted = border_tone(palette.muted);
    let mut title_style = border_tone(palette.body);
    let kinds: BTreeSet<_> = crate::agents::registry::known_kinds()
        .map(str::to_owned)
        .chain(theme.providers.keys().cloned())
        .filter(|kind| crate::agents::plugins::valid_kind(kind))
        .collect();
    for kind in kinds {
        let brand = border_tone(resolve_provider_brand(&kind, &theme.providers).tone(&palette));
        title_style = format!("#{{?#{{==:#{{@rimz_kind}},{kind}}},{brand},{title_style}}}");
    }
    let origin_style = [
        "#{?#{==:#{@rimz_origin},team},",
        &border_tone(palette.meta),
        ",#{?#{==:#{@rimz_origin},automation},",
        &border_tone(palette.accent),
        ",",
        &border_tone(palette.body),
        "}}",
    ]
    .concat();
    let title = [
        "#{?#{@rimz_origin},",
        &origin_style,
        " #{@rimz_title_lead},}",
        &title_style,
        "#{?#{@rimz_origin},#{@rimz_title_rest}, #{@rimz_title}} ",
    ]
    .concat();
    [
        "#{?#{==:#{pane_title},",
        SIDEBAR_CHROME_TITLE,
        "},,#{?#{@rimz_title},",
        &title,
        ",",
        &muted,
        " #{pane_current_command} }}",
    ]
    .concat()
}

/// Every owned window key; `None` restores inheritance from the global option.
/// One `set-window-option` argv for an owned window key: the value, or `-u` to
/// hand the key back to the user's `~/.tmux.conf`. A `target` is spelled only by
/// a caller addressing a window by id; the `after-new-window` hook runs inside
/// the window it configures. Apply and hook render through this one function so
/// a key needing a different flag cannot be fixed in one and missed in the other.
pub(super) fn window_option_argv(
    key: &str,
    value: Option<&str>,
    target: Option<&str>,
) -> Vec<String> {
    let mut argv = vec!["set-window-option".to_owned()];
    if value.is_none() {
        argv.push("-u".to_owned());
    }
    if let Some(target) = target {
        argv.extend(["-t".to_owned(), target.to_owned()]);
    }
    argv.push(key.to_owned());
    argv.extend(value.map(str::to_owned));
    argv
}

pub(super) fn tmux_window_options(
    config: &TmuxConfig,
    theme: &ThemeConfig,
) -> Vec<(&'static str, Option<String>)> {
    let mut options = vec![
        (
            "allow-passthrough",
            Some(tmux_bool(config.allow_passthrough)),
        ),
        (
            "aggressive-resize",
            Some(tmux_bool(config.aggressive_resize)),
        ),
    ];
    if config.pane_border_status != TmuxPaneBorderStatus::Inherit {
        options.extend([
            (
                "pane-border-status",
                Some(config.pane_border_status.as_str().to_owned()),
            ),
            ("pane-border-format", Some(pane_border_format(theme))),
            ("@rimz_borders", Some("1".into())),
        ]);
    }
    options.push((
        "pane-border-lines",
        config
            .pane_border_lines
            .map(|lines| lines.as_str().to_owned()),
    ));
    options
}

#[cfg(test)]
mod tests;
