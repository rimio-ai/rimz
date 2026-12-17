use std::path::Path;

use crate::config::{SidebarConfig, keys::KeyChord};

pub(crate) fn register_room_keys(
    backend: &dyn super::MuxBackend,
    runtime: &crate::disk::paths::RuntimePaths,
    config: &crate::config::MachineConfig,
    rimz_bin: &Path,
) {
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
    let result = if backend.name() == crate::ids::MuxName::Tmux {
        super::room_settings::apply_tmux_keys(runtime, &keymap, || {
            backend.apply_room_keymap(&keymap, rimz_bin)
        })
    } else {
        backend.apply_room_keymap(&keymap, rimz_bin)
    };
    if let Err(err) = result {
        tracing::debug!(error = %err, "registering room keymap failed");
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::config::MachineConfig;
    use crate::disk::paths::RuntimePaths;
    use crate::ids::{MuxName, WorkspaceId};
    use crate::mux::{ZellijBackend, room_settings};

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

        register_room_keys(&backend, &runtime, &cfg, Path::new("/bin/rimz"));
        assert_eq!(room_settings::applied_keys(&runtime, MuxName::Tmux), None);
        assert_eq!(room_settings::applied_keys(&runtime, MuxName::Zellij), None);
        assert!(!runtime.tmux_keys_path().exists());
        assert!(!runtime.lane_path("applied-keys.json").exists());
    }
}
