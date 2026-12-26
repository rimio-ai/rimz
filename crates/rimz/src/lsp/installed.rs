use crate::disk::parse_cache::StampedPath;
use std::sync::Mutex;

static INSTALLED: Mutex<Option<(StampedPath, String)>> = Mutex::new(None);

pub(super) fn build() -> Option<String> {
    let path = crate::utils::env::which("rimz").ok()?;
    build_with(&path, &INSTALLED, |path| {
        crate::build_id::of_file(path).ok()
    })
}

fn build_with(
    path: &std::path::Path,
    cache: &Mutex<Option<(StampedPath, String)>>,
    read: impl FnOnce(&std::path::Path) -> Option<String>,
) -> Option<String> {
    let stamped = StampedPath::of(path);
    let mut cached = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((previous, build)) = &*cached
        && *previous == stamped
    {
        return Some(build.clone());
    }
    let build = read(path)?;
    if StampedPath::of(path) != stamped {
        return None;
    }
    *cached = Some((stamped, build.clone()));
    Some(build)
}

pub(super) fn may_stop() -> bool {
    same_build(crate::build_id::current(), build().as_deref())
}

fn same_build(own: Option<&str>, installed: Option<&str>) -> bool {
    own.is_some() && own == installed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_installed_build_can_stop_servers() {
        let cases = [
            (Some("a"), Some("a")),
            (Some("a"), Some("b")),
            (Some("a"), None),
            (None, Some("a")),
            (None, None),
        ];
        assert_eq!(
            cases.map(|(own, installed)| same_build(own, installed)),
            [true, false, false, false, false]
        );
    }

    #[test]
    fn transient_read_error_is_not_cached_for_same_stamped_path() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("rimz");
        std::fs::write(&binary, b"fake-binary").unwrap();
        let cache = Mutex::new(None);
        let mut reads = 0_u32;
        assert_eq!(
            build_with(&binary, &cache, |_| {
                reads += 1;
                None
            }),
            None
        );
        assert_eq!(
            build_with(&binary, &cache, |_| {
                reads += 1;
                Some("build-1".into())
            }),
            Some("build-1".into())
        );
        assert_eq!(
            build_with(&binary, &cache, |_| {
                reads += 1;
                Some("build-2".into())
            }),
            Some("build-1".into())
        );
        assert_eq!(reads, 2);
    }
}
