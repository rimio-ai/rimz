use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use rimz::agents::{AgentLifecycleObservation, AgentStatus, LifecycleSignal};
use rimz::ids::PaneId;
use rimz::mux::{
    ClientFocusOptions, MuxBackend, PaneListOptions, PaneReadConsistency, SplitDirection,
    SplitPaneOptions, SplitPlacement, SplitTarget,
};
use rimz::store::event::EventEnvelope;
use rimz::store::snapshot::SidebarSnapshot;

use crate::backend::shared_view::wait_frame;
use crate::common::{
    CommandTimeoutExt, Env, path_with_front, write_fake_login_shell, write_hook_firing_agent,
    write_path_shim,
};

/// The room style whose keymap binds Alt+x to `card.close` and Alt+X to `tab.close`;
/// written before the room starts, since the keymap installs at room entry.
pub(super) fn write_rimz_style(env: &Env) {
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[room]\nstyle = 'rimz'\n",
    )
    .unwrap();
}

/// Drives the card commands, then the bundled Alt+x and Alt+X through `press_alt`, which
/// presses `Alt+<key>` on the room's attached client; the room was started after
/// `write_rimz_style`.
pub(super) fn check_cards(
    env: &Env,
    backend: &dyn MuxBackend,
    session: &str,
    runtime_root: &Path,
    command: impl Fn() -> Command,
    press_alt: &mut dyn FnMut(char),
) {
    env.install_agent_hooks("claude");
    let bin = write_hook_firing_agent(env, "claude");
    let provider = bin.join("claude-hooks");
    std::fs::rename(bin.join("claude"), &provider).unwrap();
    write_path_shim(
        &bin,
        "claude",
        &format!(
            "case \"$RIMZ_AGENT_NAME\" in\n\
             card-a) export RIMZ_TEST_AGENT_SESSION=a1111111-1111-4111-8111-111111111111;;\n\
             *) export RIMZ_TEST_AGENT_SESSION=b1111111-1111-4111-8111-111111111111;;\n\
             esac\nexport RIMZ_TEST_AGENT_WAIT_STDIN=1\nexec {} \"$@\"",
            shlex::try_quote(provider.to_str().unwrap()).unwrap()
        ),
    );
    let shell = write_fake_login_shell(env, "card-shell", &[]);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(
            &serde_json::json!({"agents": {"shell": shell}, "room": {"style": "rimz"}}),
        )
        .unwrap(),
    )
    .unwrap();
    env.write_config(
        &env.project_root,
        &toml::to_string(&serde_json::json!({
            "agents": [{"name": "claude", "env": {"PATH": path_with_front(&bin).to_string_lossy()}}]
        }))
        .unwrap(),
    );
    let command = || {
        let mut cmd = command();
        cmd.env("PATH", path_with_front(&bin)).env("SHELL", &shell);
        cmd
    };
    command()
        .args(["trust", "grant", "--harness", "claude"])
        .assert_success_within_timeout("trust the stub provider");
    let runtime =
        rimz::RuntimePaths::for_state_under(&env.state_path_for(&env.project_root), runtime_root);
    wait_frame(
        &runtime,
        |frame| !frame.client_views.is_empty(),
        "attached client",
    );
    let first_born = client_focus(backend, session);
    let store = rimz::Store::open(env.state_path_for(&env.project_root), runtime.clone()).unwrap();
    let mut agents = Vec::new();
    for (name, id) in [
        ("card-a", "a1111111-1111-4111-8111-111111111111"),
        ("card-b", "b1111111-1111-4111-8111-111111111111"),
    ] {
        command()
            .args([
                "agents",
                "claude",
                "work",
                "--name",
                name,
                "--new-tab",
                "--isolation",
                "host",
            ])
            .assert_success_within_timeout("launch a card in its own tab");
        let deadline = Instant::now() + Duration::from_secs(30);
        let agent = loop {
            let snapshot = store.snapshot().unwrap();
            if let Some(agent) = snapshot.agents.iter().find(|agent| {
                agent.agent_id.as_str() == id
                    && agent.pane.is_some()
                    && agent.status == AgentStatus::Success
            }) {
                break agent.clone();
            }
            if Instant::now() >= deadline {
                let capture = command()
                    .args(["pane", "capture", &format!("@{name}")])
                    .bounded_output()
                    .unwrap();
                let agents: Vec<_> = snapshot
                    .agents
                    .iter()
                    .map(|agent| (&agent.agent_id, &agent.name, agent.status))
                    .collect();
                panic!("provider hooks never settled: {agents:?}; capture: {capture:?}");
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        agents.push(agent);
    }
    for agent in &agents {
        let observation = AgentLifecycleObservation::new(
            Some(agent.agent_id.clone()),
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            },
        );
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                session,
                "claude",
                "test",
                &observation,
            ))
            .unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let output = command()
            .args(["sidebar", "snapshot", "--json", "--no-produce"])
            .bounded_output()
            .unwrap();
        assert!(output.status.success(), "consumer snapshot: {output:?}");
        let snapshot: SidebarSnapshot = serde_json::from_slice(&output.stdout).unwrap();
        if agents.iter().all(|agent| {
            snapshot.rows().any(|row| {
                row.id == agent.agent_id.as_str()
                    && row
                        .attention_status()
                        .is_some_and(AgentStatus::is_actionable)
            })
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "both cards must reach the consumer before narrowing the roster"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let card = |args: &[&str]| {
        let output = command()
            .current_dir(&env.home_root)
            .args(["sidebar"])
            .args(args)
            .args(["--session-name", session])
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success() && output.stdout.is_empty(),
            "{args:?}: {output:?}"
        );
        output
    };
    // Reopen refuses with one message for two causes: an empty closed-card list (a close that
    // recorded no card) and an entry the sidebar's published frame still lists as alive. The
    // second clears once the host republishes, so the retry waits it out; a failure prints
    // both the list and the alive view to say which cause held.
    let reopen = || {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let output = card(&["reopen"]);
            if output.stderr != b"sidebar reopen: no closed card to reopen\n" {
                break output;
            }
            if Instant::now() >= deadline {
                let closed = std::fs::read_to_string(runtime.sidebar_closed_cards_path());
                let alive = rimz::sidebar::consumer::cached_alive_snapshot(
                    store.snapshot_cached().unwrap(),
                    &runtime,
                    session,
                );
                let alive: Vec<_> = alive
                    .agents
                    .iter()
                    .map(|agent| {
                        let pane = agent.pane.as_ref().map(|pane| &pane.pane_id);
                        (&agent.kind, &agent.agent_id, agent.status, pane)
                    })
                    .collect();
                panic!(
                    "reopen found no card: the closed list is empty or every entry is still \
                     alive; closed={closed:?}; alive={alive:?}"
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let a = &agents[0].pane.as_ref().unwrap().pane_id;
    let b = &agents[1].pane.as_ref().unwrap().pane_id;
    let focus = |pane: &PaneId| {
        // Zellij refuses to focus the pane its client already focuses, and a card launched
        // into a new tab may leave the client there.
        if client_focus(backend, session) == *pane {
            return;
        }
        command()
            .args(["pane", "focus", &pane.to_string()])
            .assert_success_within_timeout("external pane focus");
        wait_focus(backend, session, &runtime, pane);
    };
    focus(a);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let output = card(&["filter", "needs-you"]);
        if output.stderr.is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "needs-you never reached host: {output:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    quiet(card(&["walk", "next"]));
    wait_focus(backend, session, &runtime, b);
    quiet(card(&["walk", "next"]));
    wait_focus(backend, session, &runtime, a);
    quiet(card(&["walk", "prev"]));
    wait_focus(backend, session, &runtime, b);
    quiet(card(&["slot", "1"]));
    wait_focus(backend, session, &runtime, &first_born);
    quiet(card(&["last"]));
    wait_focus(backend, session, &runtime, b);
    quiet(card(&["last"]));
    wait_focus(backend, session, &runtime, &first_born);

    focus(a);
    quiet(card(&["walk", "next"]));
    wait_focus(backend, session, &runtime, b);
    let views = pane_views(backend, session, &runtime);
    let b_tab = views
        .iter()
        .filter(|(_, view)| Some(*view) == views.get(b))
        .map(|(pane, _)| pane.clone())
        .collect::<Vec<_>>();
    assert!(
        b_tab.len() == 2,
        "original agent tab must exist with its sidebar: {views:?}"
    );
    // b is its tab's last working pane, so its close takes the tab, sidebar included.
    quiet(card(&["close"]));
    let surviving_views = pane_views(backend, session, &runtime);
    assert!(
        !surviving_views.contains_key(b),
        "closed pane still exists: {b}"
    );
    assert!(
        b_tab.iter().all(|pane| !surviving_views.contains_key(pane)),
        "the closed card's tab still holds panes: {surviving_views:?}"
    );
    quiet(reopen());
    let deadline = Instant::now() + Duration::from_secs(30);
    let reopened = loop {
        let snapshot = store.snapshot().unwrap();
        if let Some(agent) = snapshot.agents.iter().find(|agent| {
            agent.agent_id == agents[1].agent_id
                && agent.pane.as_ref().is_some_and(|pane| pane.pane_id != *b)
        }) {
            break agent.clone();
        }
        assert!(
            Instant::now() < deadline,
            "reopened card never bound: {snapshot:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let new_pane = reopened.pane.unwrap().pane_id;
    let reopened_views = pane_views(backend, session, &runtime);
    let new_view = reopened_views
        .get(&new_pane)
        .expect("reopened agent tab must exist");
    assert!(
        surviving_views
            .keys()
            .all(|pane| reopened_views.get(pane) != Some(new_view)),
        "reopen needs a new tab: {new_view}, surviving tabs: {surviving_views:?}"
    );
    wait_focus(backend, session, &runtime, &new_pane);

    // The tab close stops the agent as a card close does, so its own reopen brings it back,
    // and it takes the tab, sidebar included, in one command. It names each pane's owner from
    // its own read of the store, so it needs no wait for the host to draw the reopened card.
    let new_view = new_view.clone();
    quiet(card(&["close", "--tab"]));
    let views = pane_views(backend, session, &runtime);
    assert!(
        !views.values().any(|view| *view == new_view),
        "closed tab {new_view} still holds panes: {views:?}"
    );
    quiet(reopen());
    let deadline = Instant::now() + Duration::from_secs(30);
    let reopened_b = loop {
        if let Some(pane) = store.snapshot().unwrap().agents.iter().find_map(|agent| {
            (agent.agent_id == agents[1].agent_id)
                .then(|| agent.pane.as_ref().map(|pane| pane.pane_id.clone()))
                .flatten()
                .filter(|pane| pane != &new_pane)
        }) {
            break pane;
        }
        assert!(
            Instant::now() < deadline,
            "the tab-closed card never reopened"
        );
        std::thread::sleep(Duration::from_millis(50));
    };

    // Alt+x on a card's sidebar closes nothing; in the card's own pane it closes that card, and
    // its tab with it as the tab's last working pane.
    let views = pane_views(backend, session, &runtime);
    let a_view = views[a].clone();
    let a_tab: Vec<_> = views
        .iter()
        .filter(|(_, view)| **view == a_view)
        .map(|(pane, _)| pane.clone())
        .collect();
    let [sidebar] = &a_tab.iter().filter(|pane| *pane != a).collect::<Vec<_>>()[..] else {
        panic!("the first card's tab holds it and its sidebar: {views:?}");
    };
    backend.focus_pane(sidebar, Some(session)).unwrap();
    wait_client_focus(backend, session, sidebar);
    press_alt('x');
    // A close the sidebar press wrongly ran would take this long at most on a loaded host;
    // nothing reports a press that did nothing.
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(
        pane_views(backend, session, &runtime),
        views,
        "Alt+x on the sidebar closed nothing"
    );
    focus(a);
    press_alt('x');
    let deadline = Instant::now() + Duration::from_secs(30);
    let closed = loop {
        let now = pane_views(backend, session, &runtime);
        if a_tab.iter().all(|pane| !now.contains_key(pane)) {
            break now;
        }
        assert!(
            Instant::now() < deadline,
            "Alt+x in the first card's pane never closed its tab: {now:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    // Zellij names a view by its tab's position, which the closed tab shifts.
    let left: HashSet<_> = closed.into_keys().collect();
    let others: HashSet<_> = views
        .into_keys()
        .filter(|pane| !a_tab.contains(pane))
        .collect();
    assert_eq!(left, others, "Alt+x closed the pressed card alone");

    // Alt+X pressed in a raw split beside a live agent closes the whole tab (agent, raw pane,
    // and sidebar) without disturbing any other tab.
    focus(&reopened_b);
    backend
        .split_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: session.to_owned(),
                pane_id: reopened_b.clone(),
            },
            placement: SplitPlacement::Directional(SplitDirection::Down),
            command: Some(vec!["sleep".to_owned(), "300".to_owned()]),
            ..Default::default()
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let (before_tab_close, b_tab, raw_pane) = loop {
        let now = pane_views(backend, session, &runtime);
        if let Some(b_view) = now.get(&reopened_b) {
            let tab_panes: Vec<_> = now
                .iter()
                .filter(|(_, view)| *view == b_view)
                .map(|(pane, _)| pane.clone())
                .collect();
            if tab_panes.len() == 3 {
                let raw = backend
                    .list_panes(PaneListOptions {
                        session_name: Some(session.to_owned()),
                        consistency: PaneReadConsistency::RequireAuthoritative,
                        ..Default::default()
                    })
                    .unwrap()
                    .panes
                    .into_iter()
                    .find(|pane| {
                        tab_panes.contains(&pane.pane_id)
                            && pane.pane_id != reopened_b
                            && !pane.is_rimz_sidebar()
                    })
                    .map(|pane| pane.pane_id);
                if let Some(raw) = raw {
                    break (now, tab_panes, raw);
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "raw split beside reopened card never appeared"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    backend.focus_pane(&raw_pane, Some(session)).unwrap();
    wait_client_focus(backend, session, &raw_pane);
    press_alt('X');
    let deadline = Instant::now() + Duration::from_secs(30);
    let after_tab_close = loop {
        let now = pane_views(backend, session, &runtime);
        if b_tab.iter().all(|pane| !now.contains_key(pane)) {
            break now;
        }
        assert!(
            Instant::now() < deadline,
            "Alt+X in the split pane never closed its tab: {now:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let remaining: HashSet<_> = after_tab_close.into_keys().collect();
    let expected: HashSet<_> = before_tab_close
        .into_keys()
        .filter(|pane| !b_tab.contains(pane))
        .collect();
    assert_eq!(remaining, expected, "Alt+X closed only the pressed tab");
    assert!(
        remaining.contains(&first_born),
        "first_born tab must survive Alt+X"
    );
}

fn quiet(output: Output) {
    assert!(output.stderr.is_empty(), "unexpected refusal: {output:?}");
}

fn client_focus(backend: &dyn MuxBackend, session: &str) -> PaneId {
    backend
        .client_view(ClientFocusOptions {
            session_name: Some(session.into()),
            ..Default::default()
        })
        .unwrap()
        .clients[0]
        .pane_id
        .clone()
}

#[track_caller]
fn wait_client_focus(backend: &dyn MuxBackend, session: &str, pane: &PaneId) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let view = backend
            .client_view(ClientFocusOptions {
                session_name: Some(session.into()),
                ..Default::default()
            })
            .unwrap();
        if view.clients.len() == 1 && view.clients[0].pane_id == *pane {
            return;
        }
        assert!(Instant::now() < deadline, "focus {pane}: {view:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[track_caller]
fn wait_focus(
    backend: &dyn MuxBackend,
    session: &str,
    runtime: &rimz::RuntimePaths,
    pane: &PaneId,
) {
    wait_client_focus(backend, session, pane);
    wait_frame(
        runtime,
        |frame| frame.focused_pane.as_ref() == Some(pane),
        "host sees focus",
    );
}

fn pane_views(
    backend: &dyn MuxBackend,
    session: &str,
    runtime: &rimz::RuntimePaths,
) -> HashMap<PaneId, String> {
    backend
        .list_panes(PaneListOptions {
            session_name: Some(session.into()),
            runtime_paths: Some(runtime.clone()),
            consistency: PaneReadConsistency::RequireAuthoritative,
            ..Default::default()
        })
        .unwrap()
        .panes
        .into_iter()
        .filter_map(|pane| pane.view_id.map(|view| (pane.pane_id, view)))
        .collect()
}
