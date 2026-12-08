//! The Zellij plugin shell: projects host events into the pure engine, executes
//! returned effects, and renders nothing. Compiled only for wasm
//! (`register_plugin!` defines the wasip1 `main`); host targets build a stub so
//! `--workspace` builds, lints, and host unit tests run without the wasm
//! toolchain.

#[cfg(target_family = "wasm")]
mod shell {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use rimz_presence_zellij::engine::{
        Effect, Engine, EngineConfig, Host, PaletteSender, ProjectedClientFocus, ProjectedPaneId,
    };
    use rimz_presence_zellij::policy::{
        self, PaneFields, RawPaneFocusFields, RawStablePaneFields, RawTabFocusFields,
    };
    use rimz_presence_zellij::wire::{
        self, DUMP_TOPOLOGY_PIPE, FOCUS_PANE_PIPE, FOCUSED_KEY_PIPE, GUARD_PIPE, KEY_PIPE,
        PALETTE_PIPE, RETIRE_PIPE,
    };
    use zellij_tile::prelude::*;
    use zellij_utils::input::mouse::MouseEventType;

    #[derive(Default)]
    pub struct State {
        /// `None` until `load` runs (the `Default` the macro requires).
        engine: Option<Engine>,
        /// The shell owns command counters and feeds them into telemetry.
        commands: wire::CommandCounters,
        /// Evidence from the most recent failing wake, cleared once one
        /// succeeds. Kept beside the counters so they stay `Copy`.
        last_failure: Option<wire::CommandFailure>,
        /// Zellij answers this through plugin stdio, so cache it at load.
        zellij_version: String,
        tab_ids: BTreeMap<usize, u64>,
    }

    struct ShellHost<'a> {
        commands: wire::CommandCounters,
        last_failure: Option<&'a wire::CommandFailure>,
        zellij_version: &'a str,
    }

    impl Host for ShellHost<'_> {
        fn pane_pid(&self, pane_id: u32) -> Option<u32> {
            get_pane_pid(PaneId::Terminal(pane_id))
                .ok()
                .and_then(|pid| u32::try_from(pid).ok())
        }

        fn telemetry(&self) -> wire::PluginTelemetry {
            wire::PluginTelemetry {
                plugin_id: None,
                plugin_build: None,
                loaded_at_ms: 0,
                mem_pages: wasm_pages(),
                uptime_ms: 0,
                commands_completed: self.commands.completed,
                commands_succeeded: self.commands.succeeded,
                stale_writer_rejections: self.commands.stale_writer_rejections,
                topology_failures: self.commands.topology_failures,
                other_failures: self.commands.other_failures,
                zellij_version: self.zellij_version.to_owned(),
                last_failure: self.last_failure.cloned(),
            }
        }
    }

    impl ZellijPlugin for State {
        fn load(&mut self, configuration: BTreeMap<String, String>) {
            let permissions = vec![
                PermissionType::ReadApplicationState,
                PermissionType::RunCommands,
                PermissionType::Reconfigure,
                PermissionType::ChangeApplicationState,
                PermissionType::InterceptInput,
                PermissionType::RunActionsAsUser,
            ];
            request_permission(&permissions);
            let keymap = configuration
                .get("keymap")
                .and_then(|value| wire::Keymap::decode(value));
            subscribe(&subscribed_events(
                keymap.as_ref().is_some_and(|keymap| keymap.report_modes),
            ));
            let now = now_ms();
            self.zellij_version = get_zellij_version();
            let plugin_ids = get_plugin_ids();
            let config = EngineConfig {
                workspace_id: configuration.get("workspace_id").cloned(),
                session_name: configuration.get("session_name").cloned(),
                rimz_bin: configuration.get("rimz_bin").cloned(),
                plugin_id: Some(plugin_ids.plugin_id),
                client_id: Some(plugin_ids.client_id),
                plugin_build: configuration.get("plugin_build").cloned(),
                plugin_config: configuration.get("plugin_config").cloned(),
                keymap,
                session_options: configuration
                    .iter()
                    .filter_map(|(key, value)| {
                        key.strip_prefix("opt_")
                            .map(|key| (key.to_owned(), value.clone()))
                    })
                    .collect(),
            };
            let mut engine = Engine::new(now, config);
            let host = ShellHost {
                commands: self.commands,
                last_failure: self.last_failure.as_ref(),
                zellij_version: &self.zellij_version,
            };
            execute(engine.on_load(now, &host));
            self.engine = Some(engine);
        }

        fn update(&mut self, event: Event) -> bool {
            let now = now_ms();
            if let Event::RunCommandResult(exit_code, _, stderr, context) = event {
                let topology_issued_at = context
                    .get(wire::TOPOLOGY_PUBLISH_CONTEXT)
                    .and_then(|value| value.parse().ok());
                let key_command = context.contains_key(wire::KEY_COMMAND_CONTEXT);
                // Zellij hands back the host's stderr with the exit code; it is
                // the only account of why a wake failed that ever reaches here.
                self.last_failure = wire::fold_command_result(
                    &mut self.commands,
                    self.last_failure.take(),
                    key_command,
                    topology_issued_at.is_some(),
                    exit_code,
                    &stderr,
                    now,
                );
                let Some(engine) = self.engine.as_mut() else {
                    return false;
                };
                let host = ShellHost {
                    commands: self.commands,
                    last_failure: self.last_failure.as_ref(),
                    zellij_version: &self.zellij_version,
                };
                execute(engine.on_run_command_result(
                    exit_code,
                    topology_issued_at,
                    now,
                    &host,
                    key_command,
                ));
                return false;
            }
            let Some(engine) = self.engine.as_mut() else {
                return false;
            };
            let host = ShellHost {
                commands: self.commands,
                last_failure: self.last_failure.as_ref(),
                zellij_version: &self.zellij_version,
            };
            let effects = match event {
                Event::PermissionRequestResult(PermissionStatus::Granted) => {
                    engine.on_permission_granted(now, &host)
                }
                Event::PermissionRequestResult(PermissionStatus::Denied) => {
                    engine.on_permission_denied(now, &host)
                }
                Event::PaneUpdate(manifest) => {
                    let raw_hash =
                        raw_manifest_stable_hash(&manifest, engine.tab_names(), &self.tab_ids);
                    let focus_signature = raw_manifest_focus_signature(&manifest);
                    engine.on_pane_manifest(
                        raw_hash,
                        focus_signature,
                        |tab_names| project(&manifest, tab_names, &self.tab_ids),
                        now,
                        &host,
                    )
                }
                Event::TabUpdate(tabs) => {
                    self.tab_ids = tabs
                        .iter()
                        .map(|tab| (tab.position, tab.tab_id as u64))
                        .collect();
                    let active = tabs.iter().find(|tab| tab.active).map(|tab| tab.position);
                    let other_viewed_tabs = tabs
                        .iter()
                        .filter(|tab| !tab.other_focused_clients.is_empty())
                        .map(|tab| tab.tab_id as u64)
                        .collect();
                    let tab_focus_signature = raw_tab_focus_signature(&tabs);
                    engine.on_tab_update(
                        active,
                        tab_names(&tabs),
                        &self.tab_ids,
                        &other_viewed_tabs,
                        tab_focus_signature,
                        now,
                        &host,
                    )
                }
                Event::CommandChanged(pane_id, command, is_foreground, _) => engine
                    .on_command_changed(
                        project_pane_id(pane_id),
                        command,
                        is_foreground,
                        now,
                        &host,
                    ),
                Event::CwdChanged(pane_id, path, _) => engine.on_cwd_changed(
                    project_pane_id(pane_id),
                    path.into_os_string()
                        .into_string()
                        .ok()
                        .filter(|cwd| !cwd.is_empty()),
                    now,
                    &host,
                ),
                Event::PaneClosed(pane_id) => {
                    engine.on_pane_closed(project_pane_id(pane_id), now, &host)
                }
                Event::Timer(_) => engine.on_timer(now, &host),
                Event::ModeUpdate(info) => {
                    engine.on_mode_update(&format!("{:?}", info.mode).to_ascii_lowercase(), now)
                }
                Event::SessionUpdate(sessions, _) => {
                    let connected_clients =
                        own_session_connected_clients(engine.session_name(), &sessions);
                    engine.on_session_update(connected_clients, now, &host)
                }
                Event::ListClients(clients) => {
                    engine.on_list_clients(project_clients(&clients), now, &host)
                }
                Event::UserAction(action, client_id, _, cli_client_id) => {
                    let buttonless_motion = matches!(
                        &action,
                        actions::Action::MouseEvent { event: mouse }
                            if mouse.event_type == MouseEventType::Motion
                                && !mouse.left && !mouse.right && !mouse.middle
                                && !mouse.wheel_up && !mouse.wheel_down
                    );
                    let focus_action = action_may_change_focus(&action);
                    engine.on_user_action(
                        client_id,
                        cli_client_id,
                        buttonless_motion,
                        focus_action,
                        now,
                        &host,
                    )
                }
                _ => Vec::new(),
            };
            execute(effects);
            false // headless: never render
        }

        fn pipe(&mut self, pipe_message: PipeMessage) -> bool {
            let now = now_ms();
            let Some(engine) = self.engine.as_mut() else {
                return false;
            };
            if pipe_message.name == KEY_PIPE {
                execute(engine.on_key_pipe(pipe_message.payload.as_deref()));
                return false;
            }
            if pipe_message.name == FOCUSED_KEY_PIPE {
                let payload = pipe_message.payload.as_deref();
                execute(engine.on_focused_key_pipe(payload, focused_pane()));
                return false;
            }
            if pipe_message.name == GUARD_PIPE {
                execute(engine.on_guard_pipe(pipe_message.payload.as_deref(), focused_pane()));
                return false;
            }
            if pipe_message.name == PALETTE_PIPE {
                let focus = focused_pane();
                let sender = match pipe_message.source {
                    PipeSource::Keybind if pipe_message.is_private => PaletteSender::OwnClientKey,
                    _ => PaletteSender::Broadcast,
                };
                execute(engine.on_palette_pipe(pipe_message.payload.as_deref(), focus, sender));
                return false;
            }
            if pipe_message.name == DUMP_TOPOLOGY_PIPE {
                let host = ShellHost {
                    commands: self.commands,
                    last_failure: self.last_failure.as_ref(),
                    zellij_version: &self.zellij_version,
                };
                execute(engine.on_dump_topology_pipe(now, &host));
                return false;
            }
            if pipe_message.name == FOCUS_PANE_PIPE {
                let payload = pipe_message.payload.as_deref();
                let focus = payload.and_then(|_| focused_pane());
                let host = ShellHost {
                    commands: self.commands,
                    last_failure: self.last_failure.as_ref(),
                    zellij_version: &self.zellij_version,
                };
                execute(engine.on_focus_pane_pipe(payload, focus, now, &host));
                return false;
            }
            if pipe_message.name == RETIRE_PIPE {
                execute(engine.on_retire_pipe(pipe_message.payload.as_deref()));
                return false;
            }
            // Otherwise the launch channel: rimz loads this plugin via `zellij
            // pipe --plugin`, the one load verb that works on a clientless
            // session. The message carries nothing — loading was the point —
            // and delivery itself releases the CLI (an explicit
            // `unblock_cli_pipe_input` would need another permission,
            // `ReadCliPipes`, for nothing). The CLI blocks only while the
            // launch is permission-pending, which rimz bounds with its command
            // deadline.
            false // headless: never render
        }
    }

    fn execute(effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::RunCommand {
                    argv,
                    topology_issued_at,
                } => {
                    let mut context = BTreeMap::new();
                    if let Some(issued_at) = topology_issued_at {
                        context.insert(
                            wire::TOPOLOGY_PUBLISH_CONTEXT.to_owned(),
                            issued_at.to_string(),
                        );
                    }
                    run_host_command(&argv, context);
                }
                Effect::RunKeyCommand { argv } => run_host_command(
                    &argv,
                    BTreeMap::from([(wire::KEY_COMMAND_CONTEXT.to_owned(), String::new())]),
                ),
                Effect::HideSelf => hide_self(),
                Effect::Reconfigure(kdl) => reconfigure(kdl, false),
                Effect::CloseSelf => close_self(),
                Effect::SetTimeout(delay_ms) => set_timeout(delay_ms as f64 / 1_000.0),
                Effect::ListClients => list_clients(),
                Effect::ClosePane(pane) => close_pane_with_id(zellij_pane_id(pane)),
                Effect::FocusPane(pane) => focus_pane_with_id(zellij_pane_id(pane), false, false),
                Effect::MovePane(direction) => {
                    move_pane_with_direction(zellij_direction(direction))
                }
                Effect::SplitPane(direction) => run_action(
                    actions::Action::NewPane {
                        direction: Some(zellij_direction(direction)),
                        pane_name: None,
                        start_suppressed: false,
                    },
                    BTreeMap::new(),
                ),
            }
        }
    }

    /// The pane this replica's client focuses, or `None` when Zellij cannot say
    /// within its 100 ms query bound.
    fn focused_pane() -> Option<ProjectedPaneId> {
        get_focused_pane_info()
            .ok()
            .map(|(_, pane)| project_pane_id(pane))
    }

    fn zellij_pane_id(pane: ProjectedPaneId) -> PaneId {
        match pane {
            ProjectedPaneId::Terminal(id) => PaneId::Terminal(id),
            ProjectedPaneId::Plugin(id) => PaneId::Plugin(id),
        }
    }

    fn zellij_direction(direction: wire::Direction) -> Direction {
        match direction {
            wire::Direction::Left => Direction::Left,
            wire::Direction::Right => Direction::Right,
            wire::Direction::Up => Direction::Up,
            wire::Direction::Down => Direction::Down,
        }
    }

    fn run_host_command(argv: &[String], context: BTreeMap<String, String>) {
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        run_command_with_env_variables_and_cwd(&refs, BTreeMap::new(), PathBuf::from("/"), context);
    }

    fn subscribed_events(report_modes: bool) -> Vec<EventType> {
        let mut events = vec![
            EventType::PaneUpdate,
            EventType::TabUpdate,
            EventType::CommandChanged,
            EventType::CwdChanged,
            EventType::PaneClosed,
            EventType::Timer,
            EventType::PermissionRequestResult,
            EventType::RunCommandResult,
            EventType::SessionUpdate,
            EventType::ListClients,
            EventType::UserAction,
        ];
        if report_modes {
            events.push(EventType::ModeUpdate);
        }
        events
    }

    fn project_pane_id(pane_id: PaneId) -> ProjectedPaneId {
        match pane_id {
            PaneId::Terminal(id) => ProjectedPaneId::Terminal(id),
            PaneId::Plugin(id) => ProjectedPaneId::Plugin(id),
        }
    }

    fn own_session_connected_clients(
        session_name: Option<&str>,
        sessions: &[SessionInfo],
    ) -> Option<usize> {
        session_name
            .and_then(|name| {
                sessions
                    .iter()
                    .find(|session| session.name == name)
                    .map(|session| session.connected_clients)
            })
            .or_else(|| {
                sessions
                    .iter()
                    .find(|session| session.is_current_session)
                    .map(|session| session.connected_clients)
            })
    }

    fn project_clients(clients: &[ClientInfo]) -> Vec<ProjectedClientFocus> {
        clients
            .iter()
            .map(|client| ProjectedClientFocus {
                client_id: client.client_id,
                pane_id: project_pane_id(client.pane_id),
            })
            .collect()
    }

    fn project(
        manifest: &PaneManifest,
        tab_names: &BTreeMap<usize, String>,
        tab_ids: &BTreeMap<usize, u64>,
    ) -> BTreeMap<usize, Vec<PaneFields>> {
        manifest
            .panes
            .iter()
            .map(|(tab, panes)| {
                let mut fields: Vec<PaneFields> = panes
                    .iter()
                    .map(|pane| {
                        PaneFields::from_stable(
                            &stable_fields(*tab, pane, tab_names, tab_ids),
                            pane.title.clone(),
                        )
                    })
                    .collect();
                // Deterministic order regardless of the host map's iteration;
                // terminal and plugin panes have separate id spaces.
                fields.sort_unstable_by_key(|pane| (pane.is_plugin, pane.id));
                (*tab, fields)
            })
            .collect()
    }

    fn stable_fields<'a>(
        tab: usize,
        pane: &'a PaneInfo,
        tab_names: &'a BTreeMap<usize, String>,
        tab_ids: &BTreeMap<usize, u64>,
    ) -> RawStablePaneFields<'a> {
        RawStablePaneFields {
            id: pane.id,
            is_plugin: pane.is_plugin,
            is_fullscreen: pane.is_fullscreen,
            is_suppressed: pane.is_suppressed,
            is_floating: pane.is_floating,
            exited: pane.exited,
            is_held: pane.is_held,
            tab_position: tab as u64,
            stable_tab_id: tab_ids.get(&tab).copied(),
            tab_name: tab_names.get(&tab).map(String::as_str),
            pane_x: Some(pane.pane_x as u64),
            pane_columns: Some(pane.pane_columns as u64),
            terminal_command: pane.terminal_command.as_deref(),
        }
    }

    fn raw_manifest_stable_hash(
        manifest: &PaneManifest,
        tab_names: &BTreeMap<usize, String>,
        tab_ids: &BTreeMap<usize, u64>,
    ) -> u64 {
        policy::raw_stable_hash(manifest.panes.iter().flat_map(|(tab, panes)| {
            panes
                .iter()
                .map(move |pane| (*tab, stable_fields(*tab, pane, tab_names, tab_ids)))
        }))
    }

    fn raw_manifest_focus_signature(manifest: &PaneManifest) -> u64 {
        policy::pane_focus_signature(manifest.panes.iter().flat_map(|(tab, panes)| {
            panes.iter().map(move |pane| RawPaneFocusFields {
                tab_position: *tab as u64,
                is_plugin: pane.is_plugin,
                id: pane.id,
                is_focused: pane.is_focused,
                is_floating: pane.is_floating,
                is_suppressed: pane.is_suppressed,
            })
        }))
    }

    fn raw_tab_focus_signature(tabs: &[TabInfo]) -> u64 {
        policy::tab_focus_signature(tabs.iter().map(|tab| RawTabFocusFields {
            tab_id: tab.tab_id as u64,
            are_floating_panes_visible: tab.are_floating_panes_visible,
            other_focused_clients: tab.other_focused_clients.clone(),
        }))
    }

    /// Classify whether a Zellij `UserAction` can move client focus without
    /// retaining or forwarding any action payload.
    fn action_may_change_focus(mut action: &actions::Action) -> bool {
        while let actions::Action::SkipConfirm { action: inner } = action {
            action = inner;
        }
        match action {
            actions::Action::FocusNextPane
            | actions::Action::FocusPreviousPane
            | actions::Action::SwitchFocus
            | actions::Action::MoveFocus { .. }
            | actions::Action::MoveFocusOrTab { .. }
            | actions::Action::FocusTerminalPaneWithId { .. }
            | actions::Action::FocusPluginPaneWithId { .. }
            | actions::Action::FocusPaneByPaneId { .. }
            | actions::Action::GoToNextTab
            | actions::Action::GoToPreviousTab
            | actions::Action::GoToTab { .. }
            | actions::Action::GoToTabName { .. }
            | actions::Action::GoToTabById { .. }
            | actions::Action::ToggleTab
            | actions::Action::ToggleFocusFullscreen
            | actions::Action::ToggleFocusFullscreenByPaneId { .. }
            | actions::Action::ToggleFloatingPanes
            | actions::Action::ToggleFloatingPanesByTabId { .. }
            | actions::Action::ShowFloatingPanes { .. }
            | actions::Action::HideFloatingPanes { .. }
            | actions::Action::TogglePaneEmbedOrFloating
            | actions::Action::TogglePaneEmbedOrFloatingByPaneId { .. }
            | actions::Action::StackPanes { .. }
            | actions::Action::BreakPane
            | actions::Action::BreakPaneRight
            | actions::Action::BreakPaneLeft
            | actions::Action::PreviousSwapLayout
            | actions::Action::NextSwapLayout
            | actions::Action::PreviousSwapLayoutByTabId { .. }
            | actions::Action::NextSwapLayoutByTabId { .. }
            | actions::Action::MovePane { .. }
            | actions::Action::MovePaneBackwards
            | actions::Action::MovePaneByPaneId { .. }
            | actions::Action::MovePaneBackwardsByPaneId { .. }
            | actions::Action::EditScrollback { .. }
            | actions::Action::EditScrollbackByPaneId { .. }
            | actions::Action::LaunchOrFocusPlugin { .. } => true,
            actions::Action::MouseEvent { event: mouse } => {
                !mouse.wheel_up
                    && !mouse.wheel_down
                    && matches!(
                        mouse.event_type,
                        MouseEventType::Press | MouseEventType::Release
                    )
            }
            _ => false,
        }
    }

    fn tab_names(tabs: &[TabInfo]) -> BTreeMap<usize, String> {
        tabs.iter()
            .map(|tab| (tab.position, tab.name.clone()))
            .collect()
    }

    /// Unix milliseconds via the WASI clock. The policy only compares relative
    /// instants, so coarse wall-clock is plenty.
    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64
    }

    fn wasm_pages() -> u64 {
        core::arch::wasm32::memory_size(0) as u64
    }
}

// The macro expansion references prelude names (`ZellijPlugin`,
// `report_panic`) unqualified at its invocation site, so the prelude must be
// in scope at the crate root.
#[cfg(target_family = "wasm")]
use zellij_tile::prelude::*;

#[cfg(target_family = "wasm")]
zellij_tile::register_plugin!(shell::State);

/// Host-target stub: the plugin entrypoint exists only on wasm.
#[cfg(not(target_family = "wasm"))]
fn main() {}
