use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
pub use std::env::{JoinPathsError, VarError, consts, join_paths, split_paths};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

const OFF_VALUES: &[&str] = &["", "0", "false"];

#[derive(Clone, Debug)]
pub(crate) struct FrameScope {
    env: BTreeMap<String, String>,
    cwd: PathBuf,
}

impl FrameScope {
    pub(crate) fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }

    pub(crate) fn cwd(&self) -> &Path {
        &self.cwd
    }
}

thread_local! {
    static FRAME: RefCell<Option<Arc<FrameScope>>> = const { RefCell::new(None) };
}

struct FrameGuard {
    previous: Option<Arc<FrameScope>>,
}

impl Drop for FrameGuard {
    fn drop(&mut self) {
        FRAME.with(|slot| *slot.borrow_mut() = self.previous.take());
    }
}

pub fn with_frame<T>(env: BTreeMap<String, String>, cwd: PathBuf, run: impl FnOnce() -> T) -> T {
    with_scope(Some(Arc::new(FrameScope { env, cwd })), run)
}

pub(crate) fn current_frame() -> Option<Arc<FrameScope>> {
    FRAME.with(|slot| slot.borrow().clone())
}

pub(crate) fn with_scope<T>(scope: Option<Arc<FrameScope>>, run: impl FnOnce() -> T) -> T {
    let previous = FRAME.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), scope));
    let _guard = FrameGuard { previous };
    run()
}

pub(crate) fn frame_env() -> Option<BTreeMap<String, String>> {
    FRAME.with(|slot| slot.borrow().as_ref().map(|frame| frame.env.clone()))
}

pub fn var(key: impl AsRef<OsStr>) -> Result<String, VarError> {
    let key = key.as_ref();
    FRAME.with(|slot| {
        if let Some(frame) = slot.borrow().as_ref() {
            let Some(name) = key.to_str() else {
                return Err(VarError::NotPresent);
            };
            return frame.env.get(name).cloned().ok_or(VarError::NotPresent);
        }
        std::env::var(key)
    })
}

pub fn var_os(key: impl AsRef<OsStr>) -> Option<OsString> {
    let key = key.as_ref();
    FRAME.with(|slot| {
        if let Some(frame) = slot.borrow().as_ref() {
            return key
                .to_str()
                .and_then(|name| frame.env.get(name))
                .map(OsString::from);
        }
        std::env::var_os(key)
    })
}

pub fn vars() -> std::vec::IntoIter<(String, String)> {
    FRAME.with(|slot| {
        if let Some(frame) = slot.borrow().as_ref() {
            return frame
                .env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<Vec<_>>()
                .into_iter();
        }
        std::env::vars().collect::<Vec<_>>().into_iter()
    })
}

pub fn vars_os() -> std::vec::IntoIter<(OsString, OsString)> {
    FRAME.with(|slot| {
        if let Some(frame) = slot.borrow().as_ref() {
            return frame
                .env
                .iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v)))
                .collect::<Vec<_>>()
                .into_iter();
        }
        std::env::vars_os().collect::<Vec<_>>().into_iter()
    })
}

pub fn snapshot() -> BTreeMap<String, String> {
    #[cfg(any(test, feature = "testkit"))]
    crate::testkit::host_pass::count(crate::testkit::host_pass::Counter::EnvSnapshot);
    FRAME.with(|slot| {
        if let Some(frame) = slot.borrow().as_ref() {
            return frame.env.clone();
        }
        std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect()
    })
}

pub fn current_dir() -> io::Result<PathBuf> {
    FRAME.with(|slot| {
        if let Some(frame) = slot.borrow().as_ref() {
            return Ok(frame.cwd.clone());
        }
        std::env::current_dir()
    })
}

pub fn temp_dir() -> PathBuf {
    FRAME.with(|slot| {
        if let Some(frame) = slot.borrow().as_ref() {
            return frame
                .env
                .get("TMPDIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"));
        }
        std::env::temp_dir()
    })
}

pub fn flag_enabled(name: impl AsRef<OsStr>) -> bool {
    flag_value_enabled(var_os(name))
}

pub fn absolute_path(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let path = path.as_ref();
    if path.as_os_str().is_empty() || path.is_absolute() {
        return std::path::absolute(path);
    }
    FRAME.with(|slot| {
        if let Some(frame) = slot.borrow().as_ref() {
            return std::path::absolute(frame.cwd.join(path));
        }
        std::path::absolute(path)
    })
}

struct FrameWhichSys {
    path_override: Option<Option<OsString>>,
}

impl which::sys::Sys for FrameWhichSys {
    type ReadDirEntry = <which::sys::RealSys as which::sys::Sys>::ReadDirEntry;
    type Metadata = <which::sys::RealSys as which::sys::Sys>::Metadata;

    fn is_windows(&self) -> bool {
        which::sys::RealSys.is_windows()
    }

    fn current_dir(&self) -> io::Result<PathBuf> {
        current_dir()
    }

    fn home_dir(&self) -> Option<PathBuf> {
        FRAME.with(|slot| {
            if let Some(frame) = slot.borrow().as_ref() {
                return frame
                    .env
                    .get("HOME")
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from);
            }
            which::sys::RealSys.home_dir()
        })
    }

    fn env_split_paths(&self, paths: &OsStr) -> Vec<PathBuf> {
        which::sys::RealSys.env_split_paths(paths)
    }

    fn env_path(&self) -> Option<OsString> {
        match &self.path_override {
            Some(override_paths) => override_paths.clone(),
            None => var_os("PATH"),
        }
    }

    fn env_path_ext(&self) -> Option<OsString> {
        var_os("PATHEXT")
    }

    fn metadata(&self, path: &Path) -> io::Result<Self::Metadata> {
        which::sys::RealSys.metadata(path)
    }

    fn symlink_metadata(&self, path: &Path) -> io::Result<Self::Metadata> {
        which::sys::RealSys.symlink_metadata(path)
    }

    fn read_dir(
        &self,
        path: &Path,
    ) -> io::Result<Box<dyn Iterator<Item = io::Result<Self::ReadDirEntry>>>> {
        which::sys::RealSys.read_dir(path)
    }

    fn is_valid_executable(&self, path: &Path) -> io::Result<bool> {
        which::sys::RealSys.is_valid_executable(path)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct WhichCacheKey {
    program: OsString,
    path: Option<OsString>,
    home: Option<OsString>,
    cwd: Option<PathBuf>,
}

static WHICH_CACHE: LazyLock<Mutex<HashMap<WhichCacheKey, PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

impl WhichCacheKey {
    fn current(program: &OsStr) -> Self {
        let path = var_os("PATH");
        let home = var_os("HOME");
        let program_path = Path::new(program);
        let needs_cwd = (program_path.is_relative() && program_path.components().count() > 1)
            || path.as_deref().is_some_and(|raw| {
                split_paths(raw).any(|entry| {
                    !entry.is_absolute()
                        && !entry
                            .to_str()
                            .is_some_and(|text| text == "~" || text.starts_with("~/"))
                })
            });
        let cwd = needs_cwd.then(|| current_dir().ok()).flatten();
        Self {
            program: program.to_os_string(),
            path,
            home,
            cwd,
        }
    }
}

pub(crate) fn which_cached(program: impl AsRef<OsStr>) -> PathBuf {
    let program = program.as_ref();
    let key = WhichCacheKey::current(program);
    if let Ok(cache) = WHICH_CACHE.lock()
        && let Some(resolved) = cache.get(&key)
    {
        return resolved.clone();
    }
    let Ok(resolved) = which(program) else {
        return PathBuf::from(program);
    };
    if let Ok(mut cache) = WHICH_CACHE.lock() {
        cache.insert(key, resolved.clone());
    }
    resolved
}

pub fn which(binary: impl AsRef<OsStr>) -> Result<PathBuf, which::Error> {
    which_all(binary).and_then(|mut iter| iter.next().ok_or(which::Error::CannotFindBinaryPath))
}

pub fn which_all(binary: impl AsRef<OsStr>) -> Result<impl Iterator<Item = PathBuf>, which::Error> {
    which::WhichConfig::new_with_sys(FrameWhichSys {
        path_override: None,
    })
    .binary_name(binary.as_ref().to_owned())
    .all_results()
}

pub fn which_in(
    binary: impl AsRef<OsStr>,
    paths: Option<impl AsRef<OsStr>>,
    cwd: Option<&Path>,
) -> Result<PathBuf, which::Error> {
    which_in_all(binary, paths, cwd)
        .and_then(|mut iter| iter.next().ok_or(which::Error::CannotFindBinaryPath))
}

pub fn which_in_all(
    binary: impl AsRef<OsStr>,
    paths: Option<impl AsRef<OsStr>>,
    cwd: Option<&Path>,
) -> Result<impl Iterator<Item = PathBuf>, which::Error> {
    let sys = FrameWhichSys {
        path_override: Some(paths.map(|value| value.as_ref().to_owned())),
    };
    let mut lookup = which::WhichConfig::new_with_sys(sys)
        .binary_name(binary.as_ref().to_owned())
        .system_cwd(false);
    if let Some(cwd) = cwd {
        let resolved = if cwd.is_relative() {
            FRAME.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .map(|frame| frame.cwd.join(cwd))
                    .unwrap_or_else(|| cwd.to_path_buf())
            })
        } else {
            cwd.to_path_buf()
        };
        lookup = lookup.custom_cwd(resolved);
    }
    lookup.all_results()
}

pub mod process {
    use std::env::VarError;
    use std::ffi::{OsStr, OsString};
    use std::io;
    use std::path::{Path, PathBuf};

    pub fn var(key: impl AsRef<OsStr>) -> Result<String, VarError> {
        std::env::var(key)
    }

    pub fn var_os(key: impl AsRef<OsStr>) -> Option<OsString> {
        std::env::var_os(key)
    }

    pub fn current_exe() -> io::Result<PathBuf> {
        std::env::current_exe()
    }

    pub fn args() -> std::env::Args {
        std::env::args()
    }

    pub fn args_os() -> std::env::ArgsOs {
        std::env::args_os()
    }

    pub fn current_dir() -> io::Result<PathBuf> {
        std::env::current_dir()
    }

    pub fn set_current_dir(path: impl AsRef<Path>) -> io::Result<()> {
        std::env::set_current_dir(path)
    }

    pub fn temp_dir() -> PathBuf {
        std::env::temp_dir()
    }
}

fn flag_value_enabled(value: Option<OsString>) -> bool {
    value.is_some_and(|value| {
        let value = value.to_string_lossy();
        !OFF_VALUES.contains(&value.trim().to_ascii_lowercase().as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn value_of(raw: Option<&str>) -> Option<OsString> {
        raw.map(OsString::from)
    }

    fn make_executable(path: &Path) {
        std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }

    #[test]
    fn off_values_and_an_unset_variable_read_as_off() {
        for raw in ["", "0", "false", "False", "FALSE", " 0 "] {
            assert!(
                !flag_value_enabled(value_of(Some(raw))),
                "`{raw}` should not enable a flag"
            );
        }
        assert!(!flag_value_enabled(None));
    }

    #[test]
    fn any_other_value_reads_as_on() {
        for raw in ["1", "true", "yes", "on", "cache-only"] {
            assert!(
                flag_value_enabled(value_of(Some(raw))),
                "`{raw}` should enable a flag"
            );
        }
    }

    #[test]
    fn outside_frame_mirrors_process_env_and_cwd() {
        assert_eq!(current_dir().unwrap(), std::env::current_dir().unwrap());
        assert_eq!(temp_dir(), std::env::temp_dir());
        assert_eq!(var_os("PATH"), std::env::var_os("PATH"));
        assert_eq!(var("PATH"), std::env::var("PATH"));
        assert_eq!(
            absolute_path("relative/child").unwrap(),
            std::path::absolute("relative/child").unwrap()
        );
        assert!(frame_env().is_none());
        assert!(current_frame().is_none());
    }

    #[test]
    fn inside_frame_reads_only_frame_env_and_cwd() {
        let (process_key, process_val) = std::env::vars()
            .find(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "RIMZ_TEST_FRAME_KEY" | "RIMZ_TEST_FLAG" | "TMPDIR"
                )
            })
            .expect("process has at least one env var");
        let frame_env_map = BTreeMap::from([
            ("RIMZ_TEST_FRAME_KEY".to_owned(), "from-frame".to_owned()),
            ("RIMZ_TEST_FLAG".to_owned(), "1".to_owned()),
            ("TMPDIR".to_owned(), "/frame/tmp".to_owned()),
        ]);
        let frame_cwd = PathBuf::from("/frame/work");

        with_frame(frame_env_map.clone(), frame_cwd.clone(), || {
            assert_eq!(var("RIMZ_TEST_FRAME_KEY").unwrap(), "from-frame");
            assert_eq!(
                var_os("RIMZ_TEST_FRAME_KEY"),
                Some(OsString::from("from-frame"))
            );
            assert_eq!(var(&process_key), Err(VarError::NotPresent));
            assert_eq!(var_os(&process_key), None);
            assert_eq!(vars().collect::<BTreeMap<_, _>>(), frame_env_map);
            assert_eq!(
                vars_os().collect::<Vec<_>>(),
                frame_env_map
                    .iter()
                    .map(|(k, v)| (OsString::from(k), OsString::from(v)))
                    .collect::<Vec<_>>()
            );
            assert_eq!(snapshot(), frame_env_map);
            assert_eq!(frame_env(), Some(frame_env_map.clone()));
            assert_eq!(current_dir().unwrap(), frame_cwd);
            assert_eq!(temp_dir(), PathBuf::from("/frame/tmp"));
            assert!(flag_enabled("RIMZ_TEST_FLAG"));
            assert!(!flag_enabled(&process_key));

            assert_eq!(
                process::var(&process_key).unwrap(),
                process_val,
                "process::var ignores active frame"
            );
            assert_eq!(
                process::current_dir().unwrap(),
                std::env::current_dir().unwrap()
            );
        });

        assert_eq!(var(&process_key).unwrap(), process_val);
        assert_eq!(var("RIMZ_TEST_FRAME_KEY"), Err(VarError::NotPresent));
    }

    #[test]
    fn inside_frame_temp_dir_defaults_to_slash_tmp_when_absent() {
        with_frame(BTreeMap::new(), PathBuf::from("/frame/work"), || {
            assert_eq!(temp_dir(), PathBuf::from("/tmp"));
        });
    }

    #[test]
    fn inside_frame_absolute_path_uses_frame_cwd() {
        with_frame(BTreeMap::new(), PathBuf::from("/frame/work"), || {
            assert_eq!(
                absolute_path("sub/./file.txt").unwrap(),
                PathBuf::from("/frame/work/sub/file.txt")
            );
            assert_eq!(
                absolute_path("/already/abs").unwrap(),
                PathBuf::from("/already/abs")
            );
            assert_eq!(
                absolute_path("").unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        });
    }

    #[test]
    fn inside_frame_which_uses_frame_path_home_and_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let home_dir = dir.path().join("home");
        let home_bin = home_dir.join("tools");
        let work_dir = dir.path().join("work");
        let rel_dir = work_dir.join("local");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&home_bin).unwrap();
        std::fs::create_dir_all(&rel_dir).unwrap();

        let framed_tool = bin_dir.join("framed-tool");
        let tilde_tool = home_bin.join("tilde-tool");
        let rel_tool = rel_dir.join("rel-tool");
        make_executable(&framed_tool);
        make_executable(&tilde_tool);
        make_executable(&rel_tool);

        let frame_map = BTreeMap::from([
            ("PATH".to_owned(), format!("{}:~/tools", bin_dir.display())),
            ("HOME".to_owned(), home_dir.display().to_string()),
        ]);

        with_frame(frame_map, work_dir.clone(), || {
            assert_eq!(which("framed-tool").unwrap(), framed_tool);
            assert_eq!(which("tilde-tool").unwrap(), tilde_tool);
            assert_eq!(which("local/rel-tool").unwrap(), rel_tool);
            assert_eq!(which_cached("framed-tool"), framed_tool);
            assert_eq!(which_cached("tilde-tool"), tilde_tool);
            assert_eq!(which_cached("local/rel-tool"), rel_tool);
            assert_eq!(
                which_all("framed-tool").unwrap().collect::<Vec<_>>(),
                vec![framed_tool.clone()]
            );
            assert!(which("sh").is_err());
            assert_eq!(
                which_in("rel-tool", Some("local"), Some(Path::new("."))).unwrap(),
                work_dir.join(".").join("local").join("rel-tool")
            );
            assert!(which_in("framed-tool", Option::<&OsStr>::None, None).is_err());
        });

        with_frame(BTreeMap::new(), work_dir, || {
            assert!(which("sh").is_err());
            assert!(which("framed-tool").is_err());
        });
    }

    #[test]
    fn nested_frames_restore_on_return_and_panic() {
        let outer_env = BTreeMap::from([("SCOPE".to_owned(), "outer".to_owned())]);
        let inner_env = BTreeMap::from([("SCOPE".to_owned(), "inner".to_owned())]);

        with_frame(outer_env, PathBuf::from("/outer"), || {
            assert_eq!(var("SCOPE").unwrap(), "outer");
            assert_eq!(current_dir().unwrap(), PathBuf::from("/outer"));

            with_frame(inner_env.clone(), PathBuf::from("/inner"), || {
                assert_eq!(var("SCOPE").unwrap(), "inner");
                assert_eq!(current_dir().unwrap(), PathBuf::from("/inner"));
            });

            assert_eq!(var("SCOPE").unwrap(), "outer");
            assert_eq!(current_dir().unwrap(), PathBuf::from("/outer"));

            let panicked = std::panic::catch_unwind(|| {
                with_frame(inner_env, PathBuf::from("/panic-inner"), || {
                    assert_eq!(var("SCOPE").unwrap(), "inner");
                    panic!("expected panic inside nested frame");
                });
            });
            assert!(panicked.is_err());
            assert_eq!(var("SCOPE").unwrap(), "outer");
            assert_eq!(current_dir().unwrap(), PathBuf::from("/outer"));
        });

        assert_eq!(var("SCOPE"), Err(VarError::NotPresent));
    }

    #[test]
    fn bounded_map_workers_inherit_active_frame() {
        let frame_map = BTreeMap::from([("WORKER_KEY".to_owned(), "from-parent".to_owned())]);
        let frame_cwd = PathBuf::from("/parallel/cwd");

        with_frame(frame_map, frame_cwd.clone(), || {
            let results = crate::utils::parallel::bounded_map(
                crate::lane::WorkLane::Other,
                3,
                &[1, 2, 3, 4],
                |item| {
                    (
                        *item,
                        var("WORKER_KEY").ok(),
                        var_os("PATH"),
                        current_dir().ok(),
                    )
                },
            );
            for (idx, (item, worker_key, path, cwd)) in results.into_iter().enumerate() {
                assert_eq!(item, idx + 1);
                assert_eq!(worker_key.as_deref(), Some("from-parent"));
                assert_eq!(path, None);
                assert_eq!(cwd.as_deref(), Some(frame_cwd.as_path()));
            }
        });
    }
}
