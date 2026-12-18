use std::path::Path;

use crate::config::{SidebarConfig, keys::KeyChord};

pub(crate) fn register_room_keys(
    backend: &dyn super::MuxBackend,
    runtime: &crate::disk::paths::RuntimePaths,
    config: &crate::config::MachineConfig,
    rimz_bin: &Path,
) -> super::Result<super::KeymapBind> {
    let keymap = config.room_keymap();
    if keymap.style.is_none() {
        for (name, key) in [
            ("focus_key", &config.sidebar.focus_key),
            ("zoom_key", &config.sidebar.zoom_key),
        ] {
            if let Some(label) = SidebarConfig::key_label(key)
                && KeyChord::parse(label).is_none_or(|key| !key.is_bindable_normal())
            {
                tracing::warn!(
                    key = name,
                    value = label,
                    "ignoring invalid [sidebar] key; expected e.g. Alt+p"
                );
            }
        }
    }
    if backend.name() == crate::ids::MuxName::Tmux {
        super::room_settings::apply_tmux_keys(runtime, &keymap, || {
            backend.apply_room_keymap(&keymap, rimz_bin)
        })
    } else {
        backend.apply_room_keymap(&keymap, rimz_bin)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::config::MachineConfig;
    use crate::disk::paths::RuntimePaths;
    use crate::ids::{MuxName, WorkspaceId};
    use crate::mux::{TmuxBackend, ZellijBackend, room_settings};

    fn tmux_failing(dir: &Path, failing: &[&str]) -> TmuxBackend {
        use std::os::unix::fs::PermissionsExt;

        let patterns = failing
            .iter()
            .map(|pattern| format!("*\"{pattern}\"*"))
            .collect::<Vec<_>>()
            .join("|");
        let shim = dir.join("tmux");
        std::fs::write(
            &shim,
            format!(
                r#"#!/bin/sh
case " $* " in *" source-file "*) ;; *) exit 0 ;; esac
n=0
while IFS= read -r line; do
  printf '__rimz_script_begin_%s__\n' "$n"
  case "$line" in {patterns}) ;; *) printf '__rimz_script_end_%s__\n' "$n" ;; esac
  n=$((n + 1))
done
"#
            ),
        )
        .unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut backend = TmuxBackend::with_socket(dir.join("socket"));
        backend.program = Some(shim);
        backend
    }

    #[test]
    fn register_room_keys_on_tmux_promotes_only_a_complete_bind() {
        let temp = tempfile::tempdir().unwrap();
        let runtime =
            RuntimePaths::under(WorkspaceId::from_project_root(temp.path()), temp.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        let cfg = MachineConfig::parse_text(
            Path::new("config.toml"),
            "[room]\nstyle = 'rimz'\n",
            Path::new("missing"),
        )
        .unwrap();
        let saved = cfg.room_keymap().fingerprint();
        let absent_tables = "'unbind-key' '-a' '-T'";
        let pin =
            |ms: i64| crate::utils::time::pin_clock(jiff::Timestamp::from_millisecond(ms).unwrap());

        let incomplete = {
            let _clock = pin(5_000);
            let backend = tmux_failing(
                temp.path(),
                &[
                    absent_tables,
                    "'bind-key' '-T' 'root' 'M-j'",
                    "'bind-key' '-T' 'rimz-prefix' 'X'",
                ],
            );
            register_room_keys(&backend, &runtime, &cfg, Path::new("/bin/rimz")).unwrap()
        };
        assert_eq!(incomplete.failed, ["Alt+j", "Alt+p X"]);
        let record = room_settings::read_keys_file(&runtime.tmux_keys_path())
            .expect("an incomplete bind still records what it sent");
        assert_eq!(record.applied, None);
        let sent = record.sent.expect("sent stamped before the bind");
        assert_eq!(
            (sent.fingerprint, sent.sent_at_ms),
            (saved.clone(), Some(5_000))
        );

        let complete = {
            let _clock = pin(6_000);
            let backend = tmux_failing(temp.path(), &[absent_tables]);
            register_room_keys(&backend, &runtime, &cfg, Path::new("/bin/rimz")).unwrap()
        };
        assert!(complete.is_complete(), "{complete:?}");
        let record = room_settings::applied_keys(&runtime, MuxName::Tmux)
            .expect("a bind whose only failures clear absent RimZ tables promotes");
        assert_eq!(
            (
                record.applied.fingerprint.as_str(),
                record.applied.applied_at_ms
            ),
            (saved.as_str(), 6_000)
        );
        assert_eq!(
            record.state(&saved, 6_000),
            room_settings::RoomKeysState::Bound
        );
    }

    #[test]
    fn register_room_keys_on_zellij_noop_writes_no_tmux_or_zellij_record() {
        let temp = tempfile::tempdir().unwrap();
        let runtime =
            RuntimePaths::under(WorkspaceId::from_project_root(temp.path()), temp.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        let backend = ZellijBackend::with_runtime_dir(temp.path());
        let cfg = MachineConfig::parse_text(
            Path::new("config.toml"),
            "[room]\nstyle = 'rimz'\n",
            Path::new("missing"),
        )
        .unwrap();

        register_room_keys(&backend, &runtime, &cfg, Path::new("/bin/rimz")).unwrap();
        assert_eq!(room_settings::applied_keys(&runtime, MuxName::Tmux), None);
        assert_eq!(room_settings::applied_keys(&runtime, MuxName::Zellij), None);
        assert!(!runtime.tmux_keys_path().exists());
        assert!(!runtime.lane_path("applied-keys.json").exists());
    }
}
