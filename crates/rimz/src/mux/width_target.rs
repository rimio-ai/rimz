//! One room-runtime sidebar width target shared by every renderer.

use std::fs;
use std::num::NonZeroU16;

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::disk::{atomic, paths::RuntimePaths};
use crate::mux::{SidebarWidth, WidthPermille};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
struct WidthTargetFile {
    permille: WidthPermille,
    #[serde(default)]
    pinned: bool,
}

fn load_file(runtime: &RuntimePaths) -> Option<WidthTargetFile> {
    let path = runtime.sidebar_width_path();
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            debug!(path = %path.display(), error = %err, "sidebar width target unreadable");
            return None;
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(file) => Some(file),
        Err(err) => {
            debug!(path = %path.display(), error = %err, "sidebar width target invalid");
            None
        }
    }
}

#[cfg(test)]
pub(crate) fn pinned(runtime: &RuntimePaths) -> Option<WidthPermille> {
    load_file(runtime)
        .filter(|file| file.pinned)
        .map(|file| file.permille)
}

/// Resolve the room target against the current backend geometry without changing it.
pub(crate) fn resolve(
    runtime: &RuntimePaths,
    width: SidebarWidth,
    view_cols: Option<u16>,
) -> crate::mux::SidebarTarget {
    let stored = load_file(runtime);
    let view_cols = view_cols.and_then(NonZeroU16::new);
    resolve_loaded(stored, width, view_cols)
}

fn resolve_loaded(
    stored: Option<WidthTargetFile>,
    width: SidebarWidth,
    view_cols: Option<NonZeroU16>,
) -> crate::mux::SidebarTarget {
    let cap = WidthPermille::from_percent(width.max_percent.clamp(10, 90));
    if view_cols.is_none()
        && let Some(file) = stored
    {
        return crate::mux::SidebarTarget {
            share: file.permille.min(cap),
            max_cols: width.max_cols,
            pinned: file.pinned,
        };
    }
    let (permille, pinned) = match (stored, view_cols) {
        (Some(file), Some(_)) if file.pinned => (file.permille, true),
        (_, Some(view_cols)) => {
            let target_cols =
                u16::try_from(width.target_cols(u64::from(view_cols.get()))).unwrap_or(u16::MAX);
            (
                WidthPermille::from_cols(
                    NonZeroU16::new(target_cols).unwrap_or(NonZeroU16::MIN),
                    view_cols,
                ),
                false,
            )
        }
        _ => (
            WidthPermille::from_percent(width.percent.resolve(None)),
            false,
        ),
    };
    crate::mux::SidebarTarget {
        share: permille.min(cap),
        max_cols: width.max_cols,
        pinned,
    }
}

/// Adopt the target derived from a proven viewport as the room-wide target.
pub(crate) fn adopt(
    runtime: &RuntimePaths,
    width: SidebarWidth,
    view_cols: NonZeroU16,
) -> crate::mux::SidebarTarget {
    let stored = load_file(runtime);
    let target = resolve_loaded(stored, width, Some(view_cols));
    let resolved = WidthTargetFile {
        permille: target.share,
        pinned: target.pinned,
    };
    if stored != Some(resolved)
        && let Err(err) = write_and_broadcast(runtime, resolved)
    {
        warn!(error = %err, "sidebar width target adopt write failed");
    }
    target
}

/// Pin a user-selected room target as its measured share, bounded by policy.
pub(crate) fn pin(
    runtime: &RuntimePaths,
    width: SidebarWidth,
    cols: NonZeroU16,
    view_cols: NonZeroU16,
) -> atomic::Result<crate::mux::SidebarTarget> {
    let permille = WidthPermille::from_cols(cols, view_cols)
        .min(WidthPermille::from_percent(width.max_percent.clamp(10, 90)));
    write_and_broadcast(
        runtime,
        WidthTargetFile {
            permille,
            pinned: true,
        },
    )?;
    Ok(crate::mux::SidebarTarget {
        share: permille,
        max_cols: width.max_cols,
        pinned: true,
    })
}

/// Reset the room target to the unpinned width `width` resolves for a view
/// of `view_cols`, and broadcast it so every renderer re-reads it.
pub(crate) fn reset(
    runtime: &RuntimePaths,
    width: SidebarWidth,
    view_cols: Option<NonZeroU16>,
) -> atomic::Result<crate::mux::SidebarTarget> {
    let target = resolve_loaded(None, width, view_cols);
    write_and_broadcast(
        runtime,
        WidthTargetFile {
            permille: target.share,
            pinned: false,
        },
    )?;
    Ok(target)
}

fn write_and_broadcast(runtime: &RuntimePaths, file: WidthTargetFile) -> atomic::Result<()> {
    atomic::write_temp_then_rename_cache(&runtime.sidebar_width_path(), &file)?;
    if let Err(err) = crate::wakeup::broadcast(
        runtime,
        None,
        crate::wakeup::events::SidebarEvent::WidthTargetChanged,
    ) {
        debug!(error = %err, "sidebar width target broadcast failed");
    }
    Ok(())
}

/// Drop the room-runtime target so the next birth starts from config
/// defaults. Idempotent: a missing file is success.
pub(crate) fn clear(runtime: &RuntimePaths) -> std::io::Result<()> {
    match fs::remove_file(runtime.sidebar_width_path()) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::WorkspaceId;

    fn runtime(dir: &std::path::Path) -> RuntimePaths {
        RuntimePaths::under(
            WorkspaceId::parse("ws_0123456789abcdef01234567").expect("workspace id"),
            dir,
        )
        .expect("runtime paths")
    }

    #[test]
    fn share_cap_bounds_stored_pins_and_heals_only_on_adopt() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = runtime(dir.path());
        fs::create_dir_all(runtime.sidebar_width_path().parent().unwrap()).unwrap();
        for (configured, cap) in [(50, 50), (35, 35), (0, 10), (100, 90)] {
            let mut theme = crate::config::ThemeConfig::default();
            theme.display.max_percent = configured;
            let width = SidebarWidth::from_config(&theme);
            let original = br#"{"permille":983,"pinned":true}"#;
            fs::write(runtime.sidebar_width_path(), original).unwrap();
            for geometry in [Some(239), None] {
                let resolved = resolve(&runtime, width, geometry);
                assert_eq!(resolved.share, WidthPermille::from_percent(cap));
                assert!(resolved.pinned);
            }
            assert_eq!(fs::read(runtime.sidebar_width_path()).unwrap(), original);
            let adopted = adopt(&runtime, width, NonZeroU16::new(239).unwrap());
            assert_eq!(load_file(&runtime).unwrap().permille, adopted.share);
            assert!(load_file(&runtime).unwrap().pinned);
        }
    }

    #[test]
    fn pin_and_policy_respect_the_configured_share_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = runtime(dir.path());
        for cap in [35, 50] {
            let mut theme = crate::config::ThemeConfig::default();
            theme.display.max_percent = cap;
            theme.display.width_percent = Some(90);
            theme.display.max_cols = NonZeroU16::MAX;
            let width = SidebarWidth::from_config(&theme);
            clear(&runtime).unwrap();
            for geometry in [Some(200), None] {
                assert_eq!(
                    resolve(&runtime, width, geometry).share,
                    WidthPermille::from_percent(cap)
                );
            }
            let share = pin(
                &runtime,
                width,
                NonZeroU16::new(235).unwrap(),
                NonZeroU16::new(239).unwrap(),
            )
            .unwrap()
            .share;
            assert_eq!(share, WidthPermille::from_percent(cap));
            assert_eq!(pinned(&runtime), Some(share));
        }
    }

    #[test]
    fn adopt_tracks_unpinned_geometry_and_recovers_invalid_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = runtime(dir.path());
        assert_eq!(load_file(&runtime), None);

        let width = SidebarWidth::default();
        assert_eq!(
            adopt(&runtime, width, NonZeroU16::new(200).unwrap()).cols(Some(200)),
            NonZeroU16::new(50).expect("nonzero"),
        );
        assert_eq!(
            load_file(&runtime).map(|file| file.permille),
            Some(WidthPermille::from_percent(25))
        );
        assert_eq!(pinned(&runtime), None);
        assert_eq!(
            adopt(&runtime, width, NonZeroU16::new(300).unwrap()).cols(Some(300)),
            NonZeroU16::new(72).expect("nonzero"),
        );
        assert_ne!(
            load_file(&runtime).map(|file| file.permille),
            Some(WidthPermille::from_percent(25))
        );

        fs::write(runtime.sidebar_width_path(), b"not json").expect("garbage file");
        assert_eq!(
            adopt(&runtime, width, NonZeroU16::new(120).unwrap()).cols(Some(120)),
            NonZeroU16::new(30).expect("nonzero"),
        );

        fs::write(runtime.sidebar_width_path(), br#"{"cols":90}"#).expect("old record");
        assert_eq!(
            adopt(&runtime, width, NonZeroU16::new(120).unwrap()).cols(Some(120)),
            NonZeroU16::new(30).expect("nonzero"),
        );
    }

    #[test]
    fn fixed_percent_resolves_up_to_the_next_column() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = runtime(dir.path());
        let mut theme = crate::config::ThemeConfig::default();
        theme.display.width_percent = Some(30);
        let width = SidebarWidth::from_config(&theme);

        assert_eq!(
            resolve(&runtime, width, Some(213)).cols(Some(213)),
            NonZeroU16::new(64).expect("nonzero"),
        );
    }

    #[test]
    fn pin_below_the_share_cap_preserves_width_and_exceeds_max_cols() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = runtime(dir.path());
        let cols = NonZeroU16::new(81).expect("nonzero");
        let share = pin(
            &runtime,
            SidebarWidth::default(),
            cols,
            NonZeroU16::new(200).unwrap(),
        )
        .expect("pin width target")
        .share;
        assert_eq!(share, WidthPermille::try_from(405).expect("valid share"));
        assert_eq!(pinned(&runtime), Some(share));
        assert_eq!(
            resolve(&runtime, SidebarWidth::default(), Some(200)).cols(Some(200)),
            cols,
        );
        assert_eq!(
            resolve(&runtime, SidebarWidth::default(), Some(300)).cols(Some(300)),
            NonZeroU16::new(122).expect("nonzero"),
            "a pin scales and is not clamped by max_cols",
        );
    }

    #[test]
    fn pin_exceeds_max_cols_but_not_max_percent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = runtime(dir.path());
        let width = SidebarWidth::default();
        assert_eq!(
            resolve(&runtime, width, Some(400)).cols(Some(400)),
            width.max_cols,
        );

        pin(
            &runtime,
            SidebarWidth::default(),
            NonZeroU16::new(190).expect("nonzero"),
            NonZeroU16::new(200).unwrap(),
        )
        .expect("pin width target");
        assert_eq!(
            resolve(&runtime, width, Some(400)).cols(Some(400)),
            NonZeroU16::new(200).expect("nonzero"),
        );
    }

    #[test]
    fn zellij_default_keeps_the_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = runtime(dir.path());
        let width = SidebarWidth::default();

        assert_eq!(
            resolve(&runtime, width, Some(400)).cols(Some(400)),
            width.max_cols,
        );
    }

    #[test]
    fn geometry_free_resolve_keeps_the_last_established_auto_share() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = runtime(dir.path());
        let width = SidebarWidth::default();

        let established = adopt(&runtime, width, NonZeroU16::new(250).unwrap());
        assert_eq!(established.cols(Some(250)), NonZeroU16::new(72).unwrap());
        let without_geometry = resolve(&runtime, width, None);
        assert_eq!(without_geometry.share, established.share);
        assert_eq!(
            without_geometry.cols(Some(250)),
            NonZeroU16::new(72).unwrap(),
            "a blind narrow Auto fallback must not replace the established share",
        );
    }

    #[test]
    fn unknown_geometry_keeps_the_configured_percentage_spelling() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = runtime(dir.path());
        let mut theme = crate::config::ThemeConfig::default();
        theme.display.width_percent = Some(40);
        let target = resolve(&runtime, SidebarWidth::from_config(&theme), None);
        assert_eq!(target.cols(None), theme.display.max_cols);
        assert_eq!(target.share, WidthPermille::from_percent(40));
        assert_eq!(
            load_file(&runtime),
            None,
            "a blind fallback is not persisted"
        );

        clear(&runtime).expect("clear explicit target");
        theme.display.width_percent = None;
        theme.pets.enabled = true;
        let target = resolve(&runtime, SidebarWidth::from_config(&theme), None);
        assert_eq!(target.cols(None), theme.display.max_cols);
        assert_eq!(target.share, WidthPermille::from_percent(30));
    }

    #[test]
    fn clear_removes_a_target_and_accepts_a_missing_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = runtime(dir.path());
        pin(
            &runtime,
            SidebarWidth::default(),
            NonZeroU16::new(81).expect("nonzero"),
            NonZeroU16::new(200).unwrap(),
        )
        .expect("pin target");
        clear(&runtime).expect("clear target");
        assert_eq!(load_file(&runtime), None);
        clear(&runtime).expect("clear missing target");
    }

    #[test]
    fn reset_unpins_to_the_configured_target_for_the_view() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = runtime(dir.path());
        let width = SidebarWidth::default();
        pin(
            &runtime,
            width,
            NonZeroU16::new(81).expect("nonzero"),
            NonZeroU16::new(200).unwrap(),
        )
        .expect("pin target");
        let view_cols = NonZeroU16::new(200);
        let target = reset(&runtime, width, view_cols).expect("reset target");
        assert_eq!(target, resolve_loaded(None, width, view_cols));
        assert_eq!(
            load_file(&runtime),
            Some(WidthTargetFile {
                permille: target.share,
                pinned: false,
            })
        );
    }
}
