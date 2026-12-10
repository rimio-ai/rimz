use notify::Watcher as _;

pub(crate) fn recommended_watcher<F: notify::EventHandler>(
    event_handler: F,
) -> notify::Result<notify::RecommendedWatcher> {
    notify::RecommendedWatcher::new(
        event_handler,
        notify::Config::default()
            .with_event_kinds(notify::EventKindMask::CORE | notify::EventKindMask::ACCESS_CLOSE),
    )
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    use notify::{RecursiveMode, Watcher};

    use super::recommended_watcher;

    #[test]
    fn installed_watch_masks_never_include_open() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("file");
        fs::write(&file, b"contents").unwrap();
        let inodes = [temp.path(), file.as_path()].map(|path| fs::metadata(path).unwrap().ino());
        let mut watcher = recommended_watcher(|_| {}).unwrap();
        for path in [temp.path(), file.as_path()] {
            watcher.watch(path, RecursiveMode::NonRecursive).unwrap();
        }
        let masks: Vec<u32> = fs::read_dir("/proc/self/fdinfo")
            .unwrap()
            .filter_map(|entry| fs::read_to_string(entry.ok()?.path()).ok())
            .flat_map(|info| {
                info.lines()
                    .filter(|line| line.starts_with("inotify wd:"))
                    .filter_map(|line| {
                        let fields: BTreeMap<_, _> = line
                            .split_whitespace()
                            .filter_map(|field| field.split_once(':'))
                            .collect();
                        let inode = u64::from_str_radix(fields.get("ino")?, 16).ok()?;
                        inodes
                            .contains(&inode)
                            .then(|| u32::from_str_radix(fields.get("mask").unwrap(), 16).unwrap())
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(masks.len(), 2, "masks: {masks:x?}");
        assert!(
            masks.iter().all(|mask| mask & 0x20 == 0),
            "masks: {masks:x?}"
        );
    }
}
