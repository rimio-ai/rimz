use super::*;

#[test]
fn plugin_identity_carries_an_encoded_native_keymap() {
    let opts = presence_opts("room", "/bin/rimz");
    let identity = presence_plugin_identity(&opts);
    let encoded = identity
        .pairs
        .iter()
        .find(|(key, _)| key == "keymap")
        .expect("the plugin identity must carry its typed keymap")
        .1
        .as_str();
    assert!(!encoded.contains(','));
    let wire: serde_json::Value =
        serde_json::from_str(&encoded.replace("%2C", ",").replace("%25", "%")).unwrap();
    assert_eq!(wire["report_modes"], false);
    assert_eq!(wire["modes"][0]["mode"], "locked");
    assert_eq!(wire["modes"][1]["mode"], "normal");
    assert!(
        wire["modes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|mode| mode["clear"] == false)
    );
    assert!(
        identity
            .pairs
            .iter()
            .all(|(key, _)| !matches!(key.as_str(), "focus_key" | "zoom_key"))
    );
}

#[test]
fn layout_entry_and_pipe_configuration_have_identical_maps() {
    for (session, bin, focus, zoom) in [
        ("room", "/tmp/a\"\\ b/rimz", "Alt+\"", "Ctrl+,"),
        ("room,bad", "/tmp/a=b/rimz", "Alt+=", "Alt+,"),
        ("room=bad", "/tmp/a,b/rimz", "Alt+p", "Alt+g"),
    ] {
        let mut opts = presence_opts(session, bin);
        let previous_hash = presence_plugin_identity(&opts).config_hash;
        opts.wasm = "/tmp/a\"\\ b.wasm".into();
        let mut config = crate::config::MachineConfig::default();
        config.sidebar.focus_key = focus.to_owned();
        config.sidebar.zoom_key = zoom.to_owned();
        opts.keymap = config.room_keymap();
        opts.project_root = "/project,=%2C".into();
        let rendered = presence_plugin_entry(&opts).to_string();
        let document: KdlDocument = rendered.parse().expect("entry round-trips through KDL");
        let entry = &document.nodes()[0];
        assert_eq!(
            entry.name().value(),
            format!("file:{}", opts.wasm.display())
        );
        assert!(rendered.starts_with('"'), "location is quoted: {rendered}");
        let children = entry.children().unwrap().nodes();
        let layout_map = children
            .iter()
            .map(|node| {
                (
                    node.name().value().to_owned(),
                    node.get(0).unwrap().value().as_string().unwrap().to_owned(),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        let identity = presence_plugin_identity(&opts);
        if focus != "Alt+p" || zoom != "Alt+g" {
            assert_ne!(identity.config_hash, previous_hash);
        }
        let pipe_map = identity
            .configuration
            .split(',')
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap();
                (key.to_owned(), value.to_owned())
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(layout_map, pipe_map);
        let encoded = &layout_map["keymap"];
        assert!(!encoded.contains(','));
        let wire: serde_json::Value =
            serde_json::from_str(&encoded.replace("%2C", ",").replace("%25", "%")).unwrap();
        let binds = wire["modes"][0]["binds"].as_array().unwrap();
        for chord in [focus, zoom] {
            let (modifier, key) = chord.split_once('+').unwrap();
            assert!(
                binds
                    .iter()
                    .any(|bind| bind["key"] == format!("{modifier} {key}"))
            );
        }
        assert_eq!(children.last().unwrap().name().value(), "plugin_config");
    }
}

use super::super::pane_topology::TopologyWriter;
use super::super::tests::support::presence_opts;
#[cfg(unix)]
use super::super::tests::support::{failing_roster_shim, logging_shim, pane_roster_shim, shim_log};

fn current_writer(plugin_id: u32, loaded_at_ms: u64) -> TopologyWriter {
    let opts = presence_opts("rimz-test", "/home/user/.cargo/bin/rimz");
    TopologyWriter {
        plugin_id,
        client_id: None,
        loaded_at_ms,
        build: Some(presence_plugin_build().to_owned()),
        config: Some(presence_plugin_identity(&opts).config_hash),
    }
}

#[cfg(unix)]
const MIXED_PLUGIN_ROSTER: &str = r#"[{"id":2,"is_plugin":true,"title":"file:/tmp/rimz-presence-zellij.wasm"},{"id":3,"is_plugin":true,"title":"rimz-presence-zellij stale"},{"id":4,"is_plugin":true,"title":"status-bar"},{"id":5,"is_plugin":false,"title":"rimz-presence-zellij"}]"#;

fn permission_children(document: &KdlDocument, key: &str) -> Vec<String> {
    document
        .get(key)
        .expect("permission node exists")
        .children()
        .expect("permission node has children")
        .nodes()
        .iter()
        .map(|node| node.name().value().to_owned())
        .collect()
}

#[test]
fn seeded_permissions_match_the_shell_and_include_input_interception() {
    let shell = include_str!("../../../../../rimz-presence-zellij/src/main.rs");
    let requested = shell
        .lines()
        .filter_map(|line| line.trim().strip_prefix("PermissionType::"))
        .map(|line| line.trim_end_matches(','))
        .collect::<Vec<_>>();
    assert_eq!(requested, PRESENCE_PLUGIN_BASE_PERMISSIONS);
    assert!(requested.contains(&"InterceptInput"), "{requested:?}");
}

#[test]
fn seed_presence_permissions_adds_node_to_empty_document() {
    let key = "/tmp/rimz-presence-zellij.wasm";
    let mut document = KdlDocument::new();

    assert!(ensure_presence_permissions_document(&mut document, key));
    document.fmt();
    let rendered = document.to_string();
    rendered
        .parse::<KdlDocument>()
        .expect("seeded KDL round-trips");
    assert_eq!(
        permission_children(&document, key),
        PRESENCE_PLUGIN_BASE_PERMISSIONS
    );
    assert!(
        rendered.starts_with("\"/tmp/rimz-presence-zellij.wasm\""),
        "path cache key is quoted as a KDL node name: {rendered}"
    );
}

#[test]
fn seed_presence_permissions_merges_partial_node_and_preserves_foreign_nodes() {
    let key = "/tmp/rimz-presence-zellij.wasm";
    let mut document: KdlDocument = r#""/other-plugin.wasm" {
    RunCommands
}
"/tmp/rimz-presence-zellij.wasm" {
    ReadApplicationState
    RunCommands
    Reconfigure
    ChangeApplicationState
    InterceptInput
}
"#
    .parse()
    .expect("parse starting permissions");

    assert!(ensure_presence_permissions_document(&mut document, key));
    document.fmt();
    document
        .to_string()
        .parse::<KdlDocument>()
        .expect("merged KDL round-trips");
    assert_eq!(
        permission_children(&document, "/other-plugin.wasm"),
        ["RunCommands"]
    );
    assert_eq!(
        permission_children(&document, key),
        [
            "ReadApplicationState",
            "RunCommands",
            "Reconfigure",
            "ChangeApplicationState",
            "InterceptInput",
            "RunActionsAsUser",
        ]
    );
}

#[test]
fn seed_presence_permissions_is_noop_when_complete() {
    let key = "/tmp/rimz-presence-zellij.wasm";
    let mut document = KdlDocument::new();
    assert!(ensure_presence_permissions_document(&mut document, key));
    document.fmt();
    let once = document.to_string();

    assert!(!ensure_presence_permissions_document(&mut document, key));
    document.fmt();
    assert_eq!(document.to_string(), once);
}

#[test]
fn seed_presence_permissions_leaves_unparseable_cache_untouched() {
    let temp = tempfile::tempdir().expect("temp cache root");
    let zellij_dir = temp.path().join("zellij");
    std::fs::create_dir_all(&zellij_dir).expect("create zellij cache dir");
    let path = zellij_dir.join("permissions.kdl");
    let original = "\"/other-plugin.wasm\" {\n    RunCommands\n}\nunclosed-block {\n";
    std::fs::write(&path, original).expect("write unparseable permissions.kdl");

    let opts = presence_opts("rimz-test", "/usr/bin/rimz");
    seed_presence_permissions_in(temp.path(), &opts);

    let after = std::fs::read_to_string(&path).expect("read permissions.kdl after seed");
    assert_eq!(
        after, original,
        "unparseable permissions.kdl must remain untouched instead of wiping foreign grants"
    );
}

#[cfg(unix)]
fn presence_convergence_log(writer: Option<TopologyWriter>) -> String {
    use crate::disk::paths::RuntimePaths;
    use crate::mux::zellij::pane_topology::PaneTopologyCache;
    use crate::mux::zellij::pane_topology::write_pane_topology_cache;

    let (temp, shim) = pane_roster_shim(MIXED_PLUGIN_ROSTER);
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let opts = presence_opts("rimz-test", "/home/user/.cargo/bin/rimz");
    if let Some(writer) = writer {
        let runtime =
            RuntimePaths::under(opts.workspace_id.clone(), temp.path()).expect("runtime paths");
        runtime.ensure_dirs().expect("runtime dirs");
        write_pane_topology_cache(
            &runtime,
            &PaneTopologyCache {
                session_name: opts.session_name.clone(),
                produced_at_ms: u64::MAX,
                writer: Some(writer),
                focused_pane: None,
                clients_withheld: false,
                clients: None,
                panes: Vec::new(),
            },
        )
        .expect("write topology cache");
    }

    backend
        .converge_presence_plugin_for_with(&opts, Duration::ZERO, Duration::ZERO)
        .expect("converge presence plugin");

    shim_log(&temp)
}

#[test]
fn embedded_presence_plugin_is_present() {
    assert!(!EMBEDDED_PRESENCE_PLUGIN.is_empty());
    assert!(EMBEDDED_PRESENCE_PLUGIN.starts_with(b"\0asm"));
}

#[cfg(unix)]
#[test]
fn live_presence_plugin_ids_list_only_matching_plugin_panes() {
    let (_temp, shim) = pane_roster_shim(
        r#"[{"id":9,"is_plugin":true,"title":"foreign-plugin"},{"id":3,"is_plugin":true,"title":"file:/tmp/rimz-presence-zellij.wasm"},{"id":2,"is_plugin":true,"title":"rimz-presence-zellij stale"},{"id":4,"is_plugin":false,"title":"rimz-presence-zellij"},{"id":3,"is_plugin":true,"title":"rimz-presence-zellij"}]"#,
    );
    let backend = ZellijBackend::with_program_for_test(&shim);

    assert_eq!(
        backend
            .live_presence_plugin_ids("rimz-test")
            .expect("list live presence plugins"),
        vec![2, 3]
    );
}

#[cfg(unix)]
#[test]
fn current_presence_cleanup_preserves_a_single_accepted_writer() {
    use crate::disk::paths::RuntimePaths;
    use crate::mux::zellij::pane_topology::write_pane_topology_cache;

    let (temp, shim) = pane_roster_shim(
        r#"[{"id":2,"is_plugin":true,"title":"file:/tmp/rimz-presence-zellij.wasm"}]"#,
    );
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let opts = presence_opts("rimz-test", "/home/user/.cargo/bin/rimz");
    let runtime = RuntimePaths::under(opts.workspace_id.clone(), temp.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_pane_topology_cache(
        &runtime,
        &PaneTopologyCache {
            session_name: opts.session_name.clone(),
            produced_at_ms: unix_now_ms(),
            writer: Some(current_writer(2, u64::MAX)),
            focused_pane: None,
            clients_withheld: false,
            clients: None,
            panes: Vec::new(),
        },
    )
    .unwrap();

    assert_eq!(
        backend
            .upgrade_presence_plugin(&opts)
            .expect("inspect current presence plugin"),
        PresenceUpgrade::Current,
    );

    let log = shim_log(&temp);
    assert_eq!(log.matches("action list-panes --all --json").count(), 1);
    for mutation in [
        "--name rimz:retire",
        "action close-pane",
        "--name rimz_presence_boot",
    ] {
        assert!(
            !log.contains(mutation),
            "a singleton accepted writer must stay untouched:\n{log}",
        );
    }
}

#[cfg(unix)]
#[test]
fn current_presence_cleanup_retires_a_stale_loaded_id() {
    use crate::disk::paths::RuntimePaths;
    use crate::mux::zellij::pane_topology::write_pane_topology_cache;

    let (temp, shim) = pane_roster_shim(
        r#"[{"id":2,"is_plugin":true,"title":"file:/tmp/rimz-presence-zellij.wasm"},{"id":3,"is_plugin":true,"title":"rimz-presence-zellij stale"},{"id":4,"is_plugin":true,"title":"status-bar"}]"#,
    );
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let opts = presence_opts("rimz-test", "/home/user/.cargo/bin/rimz");
    let runtime = RuntimePaths::under(opts.workspace_id.clone(), temp.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_pane_topology_cache(
        &runtime,
        &PaneTopologyCache {
            session_name: opts.session_name.clone(),
            produced_at_ms: unix_now_ms(),
            writer: Some(current_writer(2, u64::MAX)),
            focused_pane: None,
            clients_withheld: false,
            clients: None,
            panes: Vec::new(),
        },
    )
    .unwrap();

    assert_eq!(
        backend
            .upgrade_presence_plugin(&opts)
            .expect("clean up stale presence plugin"),
        PresenceUpgrade::Reconciled,
    );

    let log = shim_log(&temp);
    assert!(
        log.contains("--name rimz:retire -- {\"plugin_id\":2"),
        "cleanup should broadcast the accepted writer identity:\n{log}",
    );
    assert!(
        log.contains("action close-pane --pane-id plugin_3"),
        "cleanup should force-close the stale loaded id:\n{log}",
    );
    for untouched in ["plugin_2", "plugin_4"] {
        assert!(
            !log.contains(&format!("close-pane --pane-id {untouched}")),
            "cleanup must preserve the accepted writer and unrelated plugins:\n{log}",
        );
    }
    assert!(
        log.contains("--name rimz_presence_boot -- load"),
        "cleanup should heal any accepted writer closed with a same-id clone:\n{log}",
    );
}

#[cfg(unix)]
#[test]
fn retire_boot_seeds_input_permission_before_loading() {
    let (temp, shim) = super::super::tests::support::zellij_shim(
        r#"#!/bin/sh
case " $* " in
  *" action list-panes --all --json "*) printf '[]\n' ;;
  *" --name rimz_presence_boot -- load "*)
    if [ -s "$HOME/zellij/permissions.kdl" ]; then
      cp "$HOME/zellij/permissions.kdl" "$HOME/boot-grant"
    fi ;;
esac
exit 0
"#,
    );
    let runtime = temp.path().join("runtime");
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, &runtime);
    let opts = presence_opts("rimz-test", "/bin/rimz");
    backend.retire_accepted_presence_plugin_for(&opts, &current_writer(2, 100));
    let observed = std::fs::read_to_string(runtime.join("boot-grant")).unwrap_or_default();
    let grant: KdlDocument = observed.parse().unwrap();
    assert!(
        grant
            .get(opts.wasm.to_str().unwrap())
            .and_then(|node| node.children())
            .is_some_and(|permissions| permissions.get("InterceptInput").is_some()),
        "boot loader observed an incomplete grant: {observed}",
    );
}

#[cfg(unix)]
#[test]
fn presence_upgrade_without_current_writer_boots_and_dumps() {
    let (temp, shim) = logging_shim();
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let opts = presence_opts("rimz-test", "/home/user/.cargo/bin/rimz");

    assert_eq!(
        backend
            .upgrade_presence_plugin_with(&opts, Duration::ZERO, Duration::ZERO)
            .expect("upgrade presence plugin"),
        PresenceUpgrade::Upgraded,
    );

    let log = shim_log(&temp);
    assert!(log.contains("--name rimz_presence_boot -- load"), "{log}");
    assert!(log.contains("--name rimz:dump_topology -- dump"), "{log}");
}

#[cfg(unix)]
#[test]
fn clientless_046_convergence_and_upgrade_do_not_pipe_duplicate_presence_plugin() {
    use crate::disk::paths::RuntimePaths;
    use crate::mux::zellij::pane_topology::write_pane_topology_cache;

    let make_shim = |version: &str, clients_line: &str, panes_json: &str| {
        super::super::tests::support::zellij_shim(&format!(
            r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij {version}\n'; exit 0; fi
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" action list-clients "*)
    printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n'
    {clients_line}
    ;;
  *" action list-panes --all --json "*)
    printf '%s\n' '{panes_json}'
    ;;
esac
exit 0
"#
        ))
    };

    let (temp, shim) = make_shim("0.46.1", "", "[]");
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let opts = presence_opts("rimz-test", "/home/user/.cargo/bin/rimz");
    let runtime = RuntimePaths::under(opts.workspace_id.clone(), temp.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    backend.record_presence_desired(&opts);
    assert_eq!(
        backend
            .upgrade_presence_plugin_with(&opts, Duration::ZERO, Duration::ZERO)
            .expect("detached 0.46 upgrade with matching desired identity"),
        PresenceUpgrade::Current,
    );
    backend
        .converge_presence_plugin_for_with(&opts, Duration::ZERO, Duration::ZERO)
        .expect("detached 0.46 convergence with matching desired identity");
    let log = shim_log(&temp);
    assert!(
        !log.contains("--plugin"),
        "clientless 0.46 matching reload/convergence must not pipe a duplicate plugin:\n{log}",
    );

    let (temp, shim) = make_shim("0.46.1", "", "[]");
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let runtime = RuntimePaths::under(opts.workspace_id.clone(), temp.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_pane_topology_cache(
        &runtime,
        &PaneTopologyCache {
            session_name: opts.session_name.clone(),
            produced_at_ms: unix_now_ms(),
            writer: Some(current_writer(2, u64::MAX)),
            focused_pane: None,
            clients_withheld: false,
            clients: None,
            panes: Vec::new(),
        },
    )
    .unwrap();
    assert_eq!(
        backend
            .upgrade_presence_plugin_with(&opts, Duration::ZERO, Duration::ZERO)
            .expect("detached 0.46 upgrade after recent detach"),
        PresenceUpgrade::Current,
    );
    let log = shim_log(&temp);
    for forbidden in ["--plugin", "--name rimz:retire", "close-pane"] {
        assert!(
            !log.contains(forbidden),
            "detached 0.46 fresh-writer cleanup must leave parked metadata alone ({forbidden}):\n{log}",
        );
    }

    let (temp, shim) = make_shim("0.46.1", "", "[]");
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let runtime = RuntimePaths::under(opts.workspace_id.clone(), temp.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    assert_eq!(
        backend
            .upgrade_presence_plugin_with(&opts, Duration::ZERO, Duration::ZERO)
            .expect("detached 0.46 upgrade without matching desired identity"),
        PresenceUpgrade::Upgraded,
    );
    let log = shim_log(&temp);
    assert_eq!(
        log.matches("--name rimz_presence_boot -- load").count(),
        1,
        "detached 0.46 upgrade should pipe boot once:\n{log}",
    );
    assert!(
        !log.contains("--name rimz:dump_topology"),
        "detached 0.46 upgrade must not send a second --plugin dump pipe:\n{log}",
    );

    for (version, clients) in [("0.46.1", "printf '2 terminal_1 sh\\n'"), ("0.45.1", "")] {
        let (temp, shim) = make_shim(version, clients, "[]");
        let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
        let runtime = RuntimePaths::under(opts.workspace_id.clone(), temp.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        backend.record_presence_desired(&opts);
        assert_eq!(
            backend
                .upgrade_presence_plugin_with(&opts, Duration::ZERO, Duration::ZERO)
                .unwrap_or_else(|err| panic!("zellij {version} upgrade failed: {err}")),
            PresenceUpgrade::Upgraded,
        );
        let log = shim_log(&temp);
        assert!(
            log.contains("--name rimz_presence_boot -- load"),
            "zellij {version} must pipe boot:\n{log}",
        );
        assert!(
            log.contains("--name rimz:dump_topology -- dump"),
            "zellij {version} must pipe dump:\n{log}",
        );
    }
}

#[test]
fn presence_plugin_gate_requires_fresh_matching_build_and_config() {
    use crate::mux::zellij::pane_topology::{PaneTopologyCache, TopologyWriter};

    let cache = |produced_at_ms, build: Option<&str>, config: Option<&str>| PaneTopologyCache {
        session_name: "rimz-test".to_owned(),
        produced_at_ms,
        writer: Some(TopologyWriter {
            plugin_id: 7,
            client_id: None,
            loaded_at_ms: 10,
            build: build.map(str::to_owned),
            config: config.map(str::to_owned),
        }),
        focused_pane: None,
        clients_withheld: false,
        clients: None,
        panes: Vec::new(),
    };
    let current = cache(1_000, Some("wasm"), Some("config"));
    assert!(current_presence_writer(Some(&current), 1_000, "wasm", "config").is_some());
    assert!(
        current_presence_writer(Some(&cache(1_000, None, None)), 1_000, "wasm", "config").is_none()
    );
    assert!(
        current_presence_writer(
            Some(&cache(1_000, Some("old"), Some("config"))),
            1_000,
            "wasm",
            "config"
        )
        .is_none()
    );
    assert!(
        current_presence_writer(
            Some(&cache(1_000, Some("wasm"), Some("old"))),
            1_000,
            "wasm",
            "config"
        )
        .is_none()
    );
    assert!(
        current_presence_writer(
            Some(&current),
            1_000 + crate::mux::PRESENCE_STAMP_FRESH.as_millis() as u64 + 1,
            "wasm",
            "config"
        )
        .is_none()
    );
}

#[cfg(unix)]
#[test]
fn topology_dumps_broadcast_without_launching_plugins() {
    let (temp, shim) = logging_shim();
    let backend = ZellijBackend::with_program_for_test(&shim);
    backend.dump_topology_for("rimz-test").expect("first dump");
    backend.dump_topology_for("rimz-test").expect("second dump");

    let log = shim_log(&temp);
    assert_eq!(log.matches("--name rimz:dump_topology -- dump").count(), 2);
    assert!(
        !log.contains("--plugin"),
        "generic topology reads must not launch a build-specific plugin:\n{log}",
    );
}

#[cfg(unix)]
#[test]
fn owner_launch_records_the_desired_writer_identity() {
    use crate::disk::paths::RuntimePaths;
    use crate::mux::zellij::pane_topology::read_presence_desired;

    let (temp, shim) = logging_shim();
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let opts = presence_opts("rimz-test", "/home/user/.cargo/bin/rimz");
    let runtime = RuntimePaths::under(opts.workspace_id.clone(), temp.path()).unwrap();
    runtime.ensure_dirs().unwrap();

    backend
        .ensure_presence_plugin_for(&opts)
        .expect("ensure presence plugin");

    let desired = read_presence_desired(&runtime).expect("desired writer record");
    let identity = presence_plugin_identity(&opts);
    assert_eq!(desired.build, presence_plugin_build());
    assert_eq!(desired.config, identity.config_hash);
    assert!(desired.recorded_at_ms > 0);
}

#[cfg(unix)]
#[test]
fn presence_convergence_retires_after_replacement_writer_is_proven() {
    let log = presence_convergence_log(Some(current_writer(2, u64::MAX)));

    assert!(
        log.contains(
            "--session rimz-test action pipe --plugin file:/tmp/rimz-presence-zellij.wasm"
        ) && log.contains("--skip-plugin-cache"),
        "convergence should launch only through the cache-bypassing action pipe:\n{log}",
    );
    assert!(!log.contains("start-or-reload-plugin"));
    assert!(
        log.contains("--name rimz:dump_topology -- dump"),
        "convergence should request replacement topology:\n{log}",
    );
    assert!(log.contains("--name rimz:retire -- {\"plugin_id\":2,\"loaded_at_ms\":18446744073709551615,\"build\":"), "a proven replacement should retire stale plugins:\n{log}");
    assert!(
        log.contains("action close-pane --pane-id plugin_3"),
        "the host sweep should close a stale presence-plugin id:\n{log}",
    );
    for untouched in ["plugin_2", "plugin_4", "plugin_5"] {
        assert!(
            !log.contains(&format!("close-pane --pane-id {untouched}")),
            "the host sweep must preserve the accepted writer, unrelated plugins, and terminals:\n{log}",
        );
    }
    assert_eq!(
        log.matches("--name rimz_presence_boot -- load").count(),
        2,
        "retire convergence should heal with a post-retire boot pipe:\n{log}",
    );
}

#[cfg(unix)]
#[test]
fn presence_convergence_retires_only_on_a_proven_replacement_writer() {
    let mut wrong_build = current_writer(2, u64::MAX);
    wrong_build.build = Some("old-build".to_owned());

    for (unproven, writer) in [
        ("no replacement topology", None),
        (
            "a writer loaded before the convergence floor",
            Some(current_writer(1, 0)),
        ),
        ("a writer from another build", Some(wrong_build)),
    ] {
        let log = presence_convergence_log(writer);

        assert!(
            log.contains("--name rimz_presence_boot -- load"),
            "{unproven}: convergence should still boot the replacement:\n{log}",
        );
        assert!(
            !log.contains("--name rimz:retire"),
            "{unproven} must not retire the old plugin:\n{log}",
        );
    }
}

#[cfg(unix)]
#[test]
fn presence_force_sweep_listing_failure_keeps_retire_best_effort() {
    use crate::disk::paths::RuntimePaths;
    use crate::mux::zellij::pane_topology::PaneTopologyCache;
    use crate::mux::zellij::pane_topology::write_pane_topology_cache;

    let (temp, shim) = failing_roster_shim();
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let opts = presence_opts("rimz-test", "/home/user/.cargo/bin/rimz");
    let runtime = RuntimePaths::under(opts.workspace_id.clone(), temp.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_pane_topology_cache(
        &runtime,
        &PaneTopologyCache {
            session_name: opts.session_name.clone(),
            produced_at_ms: u64::MAX,
            writer: Some(current_writer(2, u64::MAX)),
            focused_pane: None,
            clients_withheld: false,
            clients: None,
            panes: Vec::new(),
        },
    )
    .unwrap();

    backend.retire_proven_presence_plugin_for(&opts, 0, Duration::ZERO, Duration::ZERO);
    let log = shim_log(&temp);
    assert!(log.contains("--name rimz:retire"), "{log}");
    assert!(log.contains("action list-panes --all --json"), "{log}");
    assert!(!log.contains("close-pane"), "{log}");
    assert!(log.contains("--name rimz_presence_boot -- load"), "{log}");
}

#[test]
fn presence_plugin_identity_renders_expressible_fields() {
    const DEFAULT_OPTIONS: &str = ",opt_auto_layout=false,opt_stacked_resize=true,opt_stacked_pane_list=false,opt_serialize_pane_viewport=false,opt_mouse_click_through=true,opt_focus_follows_mouse=false,opt_session_serialization=false,opt_disable_session_metadata=true";
    type PresenceOpts = crate::mux::PresencePluginOptions;
    type MutatePresence = fn(&mut PresenceOpts);
    struct Case {
        session: &'static str,
        rimz_bin: &'static str,
        mutate: MutatePresence,
        expected: &'static str,
        extra_options: &'static str,
    }

    let cases = [
        Case {
            extra_options: "",
            session: "rimz-test",
            rimz_bin: "/home/user/.rimz/ws/repo-0123/rimz",
            mutate: |_| {},
            expected: "workspace_id=ws_0123456789abcdef01234567,session_name=rimz-test,rimz_bin=/home/user/.rimz/ws/repo-0123/rimz",
        },
        Case {
            extra_options: ",opt_copy_clipboard=primary",
            session: "rimz-test",
            rimz_bin: "/home/user/.cargo/bin/rimz",
            mutate: |opts| {
                opts.session_options
                    .push(crate::mux::zellij::ZellijSessionOption {
                        key: "copy_clipboard",
                        value: crate::mux::zellij::ZellijOptionValue::Word("primary"),
                    });
            },
            expected: "workspace_id=ws_0123456789abcdef01234567,session_name=rimz-test,rimz_bin=/home/user/.cargo/bin/rimz",
        },
        Case {
            extra_options: "",
            session: "rimz-test",
            rimz_bin: "/tmp/a,b/rimz",
            mutate: |_| {},
            expected: "workspace_id=ws_0123456789abcdef01234567,session_name=rimz-test",
        },
        Case {
            extra_options: "",
            session: "rimz-test",
            rimz_bin: "/tmp/a=b/rimz",
            mutate: |_| {},
            expected: "workspace_id=ws_0123456789abcdef01234567,session_name=rimz-test",
        },
        Case {
            extra_options: "",
            session: "rimz,test",
            rimz_bin: "/home/user/.cargo/bin/rimz",
            mutate: |_| {},
            expected: "workspace_id=ws_0123456789abcdef01234567,rimz_bin=/home/user/.cargo/bin/rimz",
        },
        Case {
            extra_options: "",
            session: "rimz=test",
            rimz_bin: "/home/user/.cargo/bin/rimz",
            mutate: |_| {},
            expected: "workspace_id=ws_0123456789abcdef01234567,rimz_bin=/home/user/.cargo/bin/rimz",
        },
        Case {
            extra_options: "",
            session: "rimz-test",
            rimz_bin: "/home/user/.cargo/bin/rimz",
            mutate: |opts| {
                let mut config = crate::config::MachineConfig::default();
                config.sidebar.focus_key = "Alt+=".to_owned();
                config.sidebar.zoom_key = "Alt+,".to_owned();
                opts.keymap = config.room_keymap();
            },
            expected: "workspace_id=ws_0123456789abcdef01234567,session_name=rimz-test,rimz_bin=/home/user/.cargo/bin/rimz",
        },
    ];

    for case in cases {
        let mut opts = presence_opts(case.session, case.rimz_bin);
        (case.mutate)(&mut opts);
        let without_config = format!(
            "{},keymap={}{DEFAULT_OPTIONS}{},launch_scope=background,plugin_build={}",
            case.expected,
            super::super::keymap::encode(&opts.keymap, &opts.session_name, &opts.project_root),
            case.extra_options,
            presence_plugin_build()
        );
        let expected = format!(
            "{without_config},plugin_config={}",
            crate::build_id::of_bytes(without_config.as_bytes())
        );
        let identity = presence_plugin_identity(&opts);
        assert_eq!(identity.configuration, expected);
        assert_eq!(
            identity.config_hash,
            crate::build_id::of_bytes(without_config.as_bytes())
        );
        let launch_scope = identity
            .configuration
            .find("launch_scope=background")
            .expect("background launch scope");
        let plugin_build = identity
            .configuration
            .find("plugin_build=")
            .expect("plugin build");
        assert!(
            launch_scope < plugin_build,
            "the lifecycle marker participates in the hashed identity before the build"
        );
    }
}

#[test]
fn materialize_presence_plugin_bytes_writes_stable_artifact_or_nothing() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        materialize_presence_plugin_bytes(b"", dir.path())
            .unwrap()
            .is_none()
    );

    let path = materialize_presence_plugin_bytes(b"wasm-bytes", dir.path())
        .unwrap()
        .unwrap();
    assert_eq!(path, dir.path().join("plugins/rimz-presence-zellij.wasm"));
    assert_eq!(std::fs::read(&path).unwrap(), b"wasm-bytes");

    let same_path = materialize_presence_plugin_bytes(b"wasm-bytes", dir.path())
        .unwrap()
        .unwrap();
    assert_eq!(same_path, path);

    materialize_presence_plugin_bytes(b"new-bytes", dir.path()).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"new-bytes");
}

#[cfg(unix)]
#[test]
fn failed_boot_pipe_restores_prior_presence_desired_so_next_call_retries() {
    use crate::disk::paths::RuntimePaths;
    use crate::mux::zellij::pane_topology::{
        PresenceDesired, read_presence_desired, write_presence_desired,
    };

    let make_fail_once_shim = || {
        super::super::tests::support::zellij_shim(
            r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij 0.46.1\n'; exit 0; fi
printf '%s\n' "$*" >> "$dir/zellij.log"
case " $* " in
  *" action list-clients "*)
    printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n'
    exit 0
    ;;
  *" --name rimz_presence_boot -- load "*)
    if [ ! -f "$dir/failed-once" ]; then
      touch "$dir/failed-once"
      printf 'pipe failed\n' >&2
      exit 1
    fi
    exit 0
    ;;
esac
exit 0
"#,
        )
    };

    let (temp, shim) = make_fail_once_shim();
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let opts = presence_opts("rimz-test", "/home/user/.cargo/bin/rimz");
    let runtime = RuntimePaths::under(opts.workspace_id.clone(), temp.path()).unwrap();
    runtime.ensure_dirs().unwrap();

    assert!(
        backend.ensure_presence_plugin_for(&opts).is_err(),
        "first boot pipe must surface non-timeout failure"
    );
    assert!(
        read_presence_desired(&runtime).is_none(),
        "non-timeout pipe error must remove premature presence-desired.json"
    );
    backend
        .ensure_presence_plugin_for(&opts)
        .expect("retry after rollback succeeds");
    assert_eq!(
        shim_log(&temp)
            .matches("--name rimz_presence_boot -- load")
            .count(),
        2,
        "next call must retry the boot pipe instead of deferring:\n{}",
        shim_log(&temp)
    );
    let desired = read_presence_desired(&runtime).expect("retry records desired identity");
    assert_eq!(desired.build, presence_plugin_build());

    let (temp, shim) = make_fail_once_shim();
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let runtime = RuntimePaths::under(opts.workspace_id.clone(), temp.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let prior = PresenceDesired {
        build: "older-build".to_owned(),
        config: "older-config".to_owned(),
        recorded_at_ms: 42,
    };
    write_presence_desired(&runtime, &prior).unwrap();

    assert!(
        backend.ensure_presence_plugin_for(&opts).is_err(),
        "first boot pipe must surface non-timeout failure"
    );
    assert_eq!(
        read_presence_desired(&runtime).as_ref(),
        Some(&prior),
        "non-timeout pipe error must restore the prior presence-desired.json"
    );
    backend
        .ensure_presence_plugin_for(&opts)
        .expect("retry after restoring prior record succeeds");
    assert_eq!(
        shim_log(&temp)
            .matches("--name rimz_presence_boot -- load")
            .count(),
        2,
        "next call must retry the boot pipe instead of deferring:\n{}",
        shim_log(&temp)
    );
    let updated = read_presence_desired(&runtime).expect("retry writes new desired identity");
    assert_eq!(updated.build, presence_plugin_build());
    assert_ne!(updated.config, prior.config);
}

#[cfg(unix)]
#[test]
fn focus_pane_from_broadcasts_focus_pipe_with_raw_ids_and_rejects_build_skew() {
    use super::super::pane_topology::write_pane_topology_cache;
    use crate::RuntimePaths;
    use crate::mux::MuxBackend;

    let (temp, shim) = logging_shim();
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let opts = presence_opts("rimz-test", "/home/user/.cargo/bin/rimz");
    let runtime = RuntimePaths::under(opts.workspace_id.clone(), temp.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let target = PaneId::from_parts(crate::MuxName::Zellij, "terminal_7");
    let source = PaneId::from_parts(crate::MuxName::Zellij, "terminal_2");
    let expected_line = r#"--session rimz-test pipe --name rimz:focus_pane -- {"target":"terminal_7","source":"terminal_2"}"#;

    backend
        .focus_pane_from(&target, &source, "rimz-test", &runtime)
        .expect("missing topology sends focus pipe");
    assert_eq!(shim_log(&temp).trim(), expected_line);

    let _ = std::fs::remove_file(temp.path().join("zellij.log"));
    let now = unix_now_ms();
    let mut cache = PaneTopologyCache {
        session_name: "rimz-test".to_owned(),
        produced_at_ms: now,
        writer: Some(current_writer(1, 100)),
        focused_pane: None,
        clients: None,
        clients_withheld: false,
        panes: Vec::new(),
    };
    write_pane_topology_cache(&runtime, &cache).unwrap();
    backend
        .focus_pane_from(&target, &source, "rimz-test", &runtime)
        .expect("matching writer build sends focus pipe");
    assert_eq!(shim_log(&temp).trim(), expected_line);

    for clients_withheld in [false, true] {
        let _ = std::fs::remove_file(temp.path().join("zellij.log"));
        cache.produced_at_ms = unix_now_ms();
        cache.clients_withheld = clients_withheld;
        cache.writer = Some(TopologyWriter {
            plugin_id: 1,
            client_id: None,
            loaded_at_ms: 100,
            build: Some("stale-plugin-build".to_owned()),
            config: None,
        });
        write_pane_topology_cache(&runtime, &cache).unwrap();
        let err = backend
            .focus_pane_from(&target, &source, "rimz-test", &runtime)
            .expect_err("mismatched writer build must refuse");
        assert!(
            matches!(
                &err,
                MuxErr::PresenceBuildSkew { running, expected }
                    if running == "stale-plugin-build" && expected == presence_plugin_build()
            ),
            "unexpected error: {err:?}",
        );
        assert!(
            err.to_string().contains("rimz reload"),
            "error must advise `rimz reload`: {err}",
        );
        assert!(
            shim_log(&temp).is_empty(),
            "build-skew refusal must add no fork:\n{}",
            shim_log(&temp),
        );
    }

    let stale_ms =
        unix_now_ms().saturating_sub(crate::mux::PRESENCE_STAMP_FRESH.as_millis() as u64 + 10_000);
    for (label, session_name, produced_at_ms, build) in [
        ("stale", "rimz-test", stale_ms, Some("stale-plugin-build")),
        (
            "other-session",
            "other-room",
            unix_now_ms(),
            Some("stale-plugin-build"),
        ),
        ("no-build", "rimz-test", unix_now_ms(), None),
    ] {
        let _ = std::fs::remove_file(temp.path().join("zellij.log"));
        cache.session_name = session_name.to_owned();
        cache.produced_at_ms = produced_at_ms;
        cache.clients_withheld = false;
        cache.writer = Some(TopologyWriter {
            plugin_id: 1,
            client_id: None,
            loaded_at_ms: 100,
            build: build.map(str::to_owned),
            config: None,
        });
        write_pane_topology_cache(&runtime, &cache).unwrap();
        backend
            .focus_pane_from(&target, &source, "rimz-test", &runtime)
            .unwrap_or_else(|err| panic!("{label}: expected send, got {err}"));
        assert_eq!(shim_log(&temp).trim(), expected_line, "{label}");
    }

    let _ = std::fs::remove_file(temp.path().join("zellij.log"));
    let tmux_pane = PaneId::from_parts(crate::MuxName::Tmux, "%1");
    assert!(matches!(
        backend.focus_pane_from(&tmux_pane, &source, "rimz-test", &runtime),
        Err(MuxErr::PaneBackendMismatch { .. })
    ));
    assert!(matches!(
        backend.focus_pane_from(&target, &tmux_pane, "rimz-test", &runtime),
        Err(MuxErr::PaneBackendMismatch { .. })
    ));
    assert!(shim_log(&temp).is_empty());
}

#[test]
fn presence_stamp_freshness_allows_two_missed_keepalives() {
    let policy = include_str!("../../../../../rimz-presence-zellij/src/policy.rs");
    let keepalive_ms: u64 = policy
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("pub const KEEPALIVE_MS: u64 = ")
                .and_then(|rest| rest.strip_suffix(';'))
        })
        .expect("KEEPALIVE_MS constant in plugin policy")
        .replace('_', "")
        .parse()
        .expect("numeric KEEPALIVE_MS");
    assert!(keepalive_ms > 0);
    assert!(
        crate::mux::PRESENCE_STAMP_FRESH.as_millis() as u64 >= 2 * keepalive_ms,
        "PRESENCE_STAMP_FRESH ({:?}) must allow at least two missed {keepalive_ms}ms keepalives",
        crate::mux::PRESENCE_STAMP_FRESH
    );
}

#[cfg(unix)]
#[test]
fn zellij_presence_records_sent_keys_across_paths_and_keeps_sent_on_boot_pipe_failure() {
    use crate::disk::paths::RuntimePaths;
    use crate::mux::room_settings;
    use crate::mux::zellij::pane_topology::{
        PresenceDesired, clear_birth_presence_state, read_presence_desired,
        write_pane_topology_cache, write_presence_desired,
    };

    let (temp, shim) = super::super::tests::support::zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "--version" ]; then printf 'zellij 0.46.1\n'; exit 0; fi
case " $* " in
  *" action list-clients "*)
    printf 'CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n'
    exit 0
    ;;
  *" action list-panes "*)
    printf '[]\n'
    exit 0
    ;;
  *" --name rimz_presence_boot -- load "*)
    if [ -f "$dir/fail-boot" ]; then
      printf 'pipe failed\n' >&2
      exit 1
    fi
    exit 0
    ;;
esac
exit 0
"#,
    );
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let rimz_cfg = crate::config::MachineConfig::parse_text(
        std::path::Path::new("config.toml"),
        "[room]\nstyle = 'rimz'\n",
        std::path::Path::new("missing"),
    )
    .unwrap();
    let tmux_cfg = crate::config::MachineConfig::parse_text(
        std::path::Path::new("config.toml"),
        "[room]\nstyle = 'rimz'\n[keys]\nkeymap = 'tmux'\n",
        std::path::Path::new("missing"),
    )
    .unwrap();
    let mut opts = presence_opts("rimz-test", "/home/user/.cargo/bin/rimz");
    opts.keymap = rimz_cfg.room_keymap();
    let runtime = RuntimePaths::under(opts.workspace_id.clone(), temp.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let rimz_identity = presence_plugin_identity(&opts);

    let keys_path = runtime.lane_path("applied-keys.json");

    backend.record_presence_desired(&opts);
    assert_eq!(
        room_settings::applied_keys(&runtime, crate::MuxName::Zellij),
        None
    );
    let after_desired = room_settings::read_keys_file(&keys_path)
        .expect("record_presence_desired records sent keys");
    let sent = after_desired.sent.as_ref().expect("sent stamp present");
    assert_eq!(sent.fingerprint, opts.keymap.fingerprint());
    assert_eq!(sent.keymap_name.as_deref(), Some("rimz"));
    assert_eq!(sent.room_style, crate::config::RoomStyle::Rimz);
    assert_eq!(
        sent.plugin_config.as_deref(),
        Some(rimz_identity.config_hash.as_str())
    );
    assert!(after_desired.applied.is_none());

    room_settings::promote_zellij_keys(&runtime, &rimz_identity.config_hash, 1_000).unwrap();
    clear_birth_presence_state(&runtime).unwrap();
    assert!(
        !keys_path.exists(),
        "clear_birth_presence_state removes prior incarnation keys file"
    );
    assert_eq!(
        room_settings::applied_keys(&runtime, crate::MuxName::Zellij),
        None,
        "clear_birth_presence_state clears prior incarnation keys"
    );

    let prior = PresenceDesired {
        build: presence_plugin_build().to_owned(),
        config: rimz_identity.config_hash.clone(),
        recorded_at_ms: 1_000,
    };
    write_presence_desired(&runtime, &prior).unwrap();
    backend
        .ensure_presence_plugin_for(&opts)
        .expect("0.46 detached already-desired path succeeds");
    let after_detached =
        room_settings::read_keys_file(&keys_path).expect("0.46 clientless path records sent keys");
    assert_eq!(
        after_detached
            .sent
            .as_ref()
            .and_then(|sent| sent.plugin_config.as_deref()),
        Some(rimz_identity.config_hash.as_str())
    );
    room_settings::promote_zellij_keys(&runtime, &rimz_identity.config_hash, 2_000).unwrap();
    assert_keys_file_untouched(&keys_path, || {
        backend
            .ensure_presence_plugin_for(&opts)
            .expect("clean re-ensure succeeds");
    });
    let before_fail = read_presence_desired(&runtime).expect("desired present before failed pipe");

    std::fs::write(temp.path().join("fail-boot"), b"1").unwrap();
    let mut new_opts = opts.clone();
    new_opts.keymap = tmux_cfg.room_keymap();
    let tmux_identity = presence_plugin_identity(&new_opts);
    assert!(backend.ensure_presence_plugin_for(&new_opts).is_err());
    assert_eq!(
        read_presence_desired(&runtime).as_ref(),
        Some(&before_fail),
        "failed boot pipe still restores presence-desired.json"
    );
    let after_fail = room_settings::applied_keys(&runtime, crate::MuxName::Zellij)
        .expect("failed boot pipe preserves prior applied and keeps attempted sent");
    assert_eq!(after_fail.applied.fingerprint, opts.keymap.fingerprint());
    assert_eq!(
        after_fail.sent_fingerprint,
        Some(new_opts.keymap.fingerprint())
    );
    let file_after_fail = room_settings::read_keys_file(&keys_path).unwrap();
    assert_eq!(
        file_after_fail
            .sent
            .as_ref()
            .and_then(|sent| sent.plugin_config.as_deref()),
        Some(tmux_identity.config_hash.as_str())
    );

    clear_birth_presence_state(&runtime).unwrap();
    let now = unix_now_ms();
    write_pane_topology_cache(
        &runtime,
        &PaneTopologyCache {
            session_name: "rimz-test".to_owned(),
            produced_at_ms: now,
            writer: Some(TopologyWriter {
                plugin_id: 7,
                client_id: None,
                loaded_at_ms: now.saturating_sub(100),
                build: Some(presence_plugin_build().to_owned()),
                config: Some(rimz_identity.config_hash.clone()),
            }),
            focused_pane: None,
            clients: None,
            clients_withheld: false,
            panes: Vec::new(),
        },
    )
    .unwrap();
    let _clock = crate::utils::time::pin_clock(
        jiff::Timestamp::from_millisecond(i64::try_from(now).unwrap()).unwrap(),
    );
    let outcome = backend
        .upgrade_presence_plugin(&opts)
        .expect("current writer shortcut succeeds");
    assert_eq!(outcome, PresenceUpgrade::Current);
    let current_record = room_settings::applied_keys(&runtime, crate::MuxName::Zellij)
        .expect("current writer upgrade shortcut records applied keys for older rooms");
    assert_eq!(
        current_record.applied.fingerprint,
        opts.keymap.fingerprint()
    );
    assert_eq!(
        current_record.sent_fingerprint,
        Some(opts.keymap.fingerprint())
    );
    assert_keys_file_untouched(&keys_path, || {
        backend
            .upgrade_presence_plugin(&opts)
            .expect("clean re-upgrade succeeds");
    });
}

#[track_caller]
fn assert_keys_file_untouched(path: &std::path::Path, run: impl FnOnce()) {
    use std::os::unix::fs::MetadataExt;

    let held_open = std::fs::File::open(path).unwrap();
    let before = held_open.metadata().unwrap();
    run();
    let after = std::fs::metadata(path).unwrap();
    assert_eq!(
        (before.dev(), before.ino(), before.len()),
        (after.dev(), after.ino(), after.len()),
        "a room whose applied keys match what it sends must not rewrite {}",
        path.display()
    );
}

#[cfg(unix)]
#[test]
fn presence_proof_promotes_sent_keys_without_a_wake() {
    use crate::disk::paths::RuntimePaths;
    use crate::mux::room_settings;
    use crate::mux::zellij::pane_topology::{PaneTopologyCache, write_pane_topology_cache};

    let (temp, shim) = failing_roster_shim();
    let backend = ZellijBackend::with_program_and_runtime_for_test(&shim, temp.path());
    let opts = presence_opts("rimz-test", "/home/user/.cargo/bin/rimz");
    let runtime = RuntimePaths::under(opts.workspace_id.clone(), temp.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    room_settings::record_zellij_keys_sent(
        &runtime,
        &opts.keymap,
        &presence_plugin_identity(&opts).config_hash,
    )
    .unwrap();
    write_pane_topology_cache(
        &runtime,
        &PaneTopologyCache {
            session_name: opts.session_name.clone(),
            produced_at_ms: u64::MAX,
            writer: Some(current_writer(2, u64::MAX)),
            focused_pane: None,
            clients_withheld: false,
            clients: None,
            panes: Vec::new(),
        },
    )
    .unwrap();
    assert_eq!(
        room_settings::applied_keys(&runtime, crate::MuxName::Zellij),
        None
    );

    {
        let _clock =
            crate::utils::time::pin_clock(jiff::Timestamp::from_millisecond(4_000).unwrap());
        backend.retire_proven_presence_plugin_for(&opts, 0, Duration::ZERO, Duration::ZERO);
    }

    let record = room_settings::applied_keys(&runtime, crate::MuxName::Zellij)
        .expect("the proven writer promotes sent without waiting for its wake");
    assert_eq!(
        (record.applied.fingerprint, record.applied.applied_at_ms),
        (opts.keymap.fingerprint(), 4_000)
    );
}
