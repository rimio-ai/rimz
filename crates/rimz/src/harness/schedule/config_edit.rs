//! Comment-preserving TOML task stores for machine `loop.toml` and project `.rimz/config.toml`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use toml_edit::{DocumentMut, Item, Table};

use crate::config::{MachineConfig, TaskEntry, remove_keeping_comments, set_item_keeping_comments};
use crate::disk::atomic::write_bytes_atomically;
use crate::disk::paths::{agents_home, holds_rimz_home, rimz_home};

const PROJECT_CONFIG_REL: &str = ".rimz/config.toml";
const EDIT_LOCK: &str = "task-edit.lock";

thread_local! {
    static EDITS_HELD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The lock every task-store edit holds across its read and its write, so two edits of one
/// store never interleave and a check made under it still holds at the write. A thread that
/// holds it takes it again for free, so a caller can check a row and then write through the
/// edits here. It is taken before `tasks.lock` (`task_record_store`) and the room's
/// `loop-instances.lock`, never while either is held.
pub(crate) struct EditLock {
    _file: Option<crate::disk::lock::WorkspaceLock>,
}

impl EditLock {
    pub(crate) fn acquire() -> crate::disk::lock::Result<Self> {
        let file = if EDITS_HELD.get() == 0 {
            Some(crate::disk::lock::WorkspaceLock::acquire(
                &crate::disk::paths::loops_dir().join(EDIT_LOCK),
            )?)
        } else {
            None
        };
        EDITS_HELD.set(EDITS_HELD.get() + 1);
        Ok(Self { _file: file })
    }
}

impl Drop for EditLock {
    fn drop(&mut self) {
        EDITS_HELD.set(EDITS_HELD.get() - 1);
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum TaskStore<'a> {
    Machine,
    Project(&'a Path),
}

impl TaskStore<'_> {
    pub(super) fn path(self) -> PathBuf {
        match self {
            Self::Machine => MachineConfig::loop_path(),
            Self::Project(project_root) => project_root.join(PROJECT_CONFIG_REL),
        }
    }

    fn read_text(self) -> Result<String> {
        let path = self.path();
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(match self {
                Self::Machine => MachineConfig::template_loop().to_owned(),
                Self::Project(_) => String::new(),
            }),
            Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn validate(self, rendered: &str, name: &str) -> Result<()> {
        let path = self.path();
        match self {
            Self::Machine => {
                MachineConfig::parse_text(&path, rendered, &agents_home())
                    .with_context(|| format!("validating `loop.tasks.{name}`"))?;
            }
            Self::Project(project_root) => {
                if holds_rimz_home(project_root, &rimz_home()) {
                    bail!(
                        "{} holds the RimZ home, so its config.toml is the machine config; \
                         run from a project directory, or drop --project to edit machine tasks",
                        project_root.display()
                    );
                }
                let value = toml::from_str::<toml::Value>(rendered)
                    .with_context(|| format!("parsing {}", path.display()))?;
                let loaded =
                    crate::config::effective::project_tasks_from_value(project_root, &path, &value)
                        .with_context(|| format!("validating project `tasks.{name}`"))?;
                if let Some(refused) = loaded
                    .as_ref()
                    .and_then(|loaded| loaded.tasks.0.get(name))
                    .and_then(|entry| entry.refused.as_ref())
                {
                    bail!("validating project `tasks.{name}`: {}", refused.detail);
                }
            }
        }
        Ok(())
    }
}

pub(super) fn has_project_row(project_root: &Path, name: &str) -> Result<bool> {
    let store = TaskStore::Project(project_root);
    let text = store.read_text()?;
    if text.trim().is_empty() {
        return Ok(false);
    }
    let path = store.path();
    let value = toml::from_str::<toml::Value>(&text)
        .with_context(|| format!("parsing {}", path.display()))?;
    Ok(value
        .get("tasks")
        .and_then(toml::Value::as_table)
        .is_some_and(|tasks| tasks.contains_key(name)))
}

pub(super) fn set_entry(store: TaskStore<'_>, name: &str, entry: &TaskEntry) -> Result<()> {
    let _held = EditLock::acquire()?;
    let path = store.path();
    let text = store.read_text()?;
    if matches!(store, TaskStore::Machine) {
        let config: crate::config::LoopConfig =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        if let Some(existing) = config.tasks.0.get(name)
            && existing.resolved_root() != entry.resolved_root()
        {
            if let Some(problem) = existing.root_problem() {
                bail!(
                    "loop task `{name}` has {problem} in {}; choose another name, or run \
                     `rimz loop remove {name}` from a fresh directory outside any repository \
                     or RimZ project to remove it first",
                    path.display()
                );
            }
            bail!(
                "loop task `{name}` belongs to another project at {}; choose another name, \
                 or run `rimz loop remove {name}` from that project first",
                existing.root.display()
            );
        }
    }
    let mut doc = text
        .parse::<DocumentMut>()
        .with_context(|| format!("parsing {}", path.display()))?;
    let item = Item::Table(task_entry_table(
        entry,
        matches!(store, TaskStore::Machine),
    )?);
    root_tasks_table(&mut doc)?;
    set_item_keeping_comments(&mut doc, &["tasks".to_owned(), name.to_owned()], item)?;

    let rendered = doc.to_string();
    store.validate(&rendered, name)?;
    write(&path, &rendered).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

pub(super) fn remove(store: TaskStore<'_>, name: &str) -> Result<bool> {
    remove_at_root(store, name, None)
}

pub(super) fn remove_machine_at_root(name: &str, root: &Path) -> Result<bool> {
    remove_at_root(TaskStore::Machine, name, Some(root))
}

/// A store with no matching row is left without opening the lock: `rimz shell` and
/// `rimz watch` arm through here for a name that normally has no row, inside a provider's
/// command sandbox that leaves the home's `loops/` read-only. A matching row is read again and
/// decided under the lock.
fn remove_at_root(store: TaskStore<'_>, name: &str, root: Option<&Path>) -> Result<bool> {
    if matching_row(store, name, root)?.is_none() {
        return Ok(false);
    }
    let _held = EditLock::acquire()?;
    let Some(mut doc) = matching_row(store, name, root)? else {
        return Ok(false);
    };
    let path = store.path();
    let removed = remove_keeping_comments(&mut doc, &["tasks".to_owned(), name.to_owned()])?;
    if removed {
        let rendered = doc.to_string();
        if matches!(store, TaskStore::Project(_)) {
            store.validate(&rendered, name)?;
        }
        write(&path, &rendered).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(removed)
}

/// The store's document when it holds `name`, at `root` when one is given.
fn matching_row(
    store: TaskStore<'_>,
    name: &str,
    root: Option<&Path>,
) -> Result<Option<DocumentMut>> {
    let path = store.path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(None);
    };
    if let Some(root) = root {
        let config: crate::config::LoopConfig =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        if !config
            .tasks
            .0
            .get(name)
            .is_some_and(|entry| entry.resolved_root() == root)
        {
            return Ok(None);
        }
    }
    let doc = text
        .parse::<DocumentMut>()
        .with_context(|| format!("parsing {}", path.display()))?;
    let held = doc
        .get("tasks")
        .and_then(Item::as_table_like)
        .is_some_and(|tasks| tasks.contains_key(name));
    Ok(held.then_some(doc))
}

pub(super) fn rename(store: TaskStore<'_>, name: &str, new_name: &str) -> Result<bool> {
    let _held = EditLock::acquire()?;
    let path = store.path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(false);
    };
    let mut doc = text
        .parse::<DocumentMut>()
        .with_context(|| format!("parsing {}", path.display()))?;
    let Some(tasks) = doc.get_mut("tasks").and_then(Item::as_table_mut) else {
        return Ok(false);
    };
    if tasks.contains_key(new_name) {
        bail!("loop task `{new_name}` already exists");
    }
    let Some(entry) = tasks.remove(name) else {
        return Ok(false);
    };
    tasks.insert(new_name, entry);

    let rendered = doc.to_string();
    store.validate(&rendered, new_name)?;
    write(&path, &rendered).with_context(|| format!("writing {}", path.display()))?;
    Ok(true)
}

/// Write a task store, and drop this process's memos of `loop.toml` so a read after it is
/// fresh: the MCP server outlives the call that wrote it.
fn write(path: &Path, rendered: &str) -> std::result::Result<(), crate::disk::atomic::AtomicErr> {
    write_bytes_atomically(path, rendered.as_bytes())?;
    crate::config::forget_loop_memos();
    Ok(())
}

fn task_entry_table(entry: &TaskEntry, include_root: bool) -> Result<Table> {
    // Serde rejects non-UTF-8 paths; config text historically persisted their
    // lossy display form, so normalize only path values before serialization.
    let mut serializable = entry.clone();
    serializable.root = PathBuf::from(entry.root.to_string_lossy().into_owned());
    serializable.dir = entry
        .dir
        .as_deref()
        .map(|path| PathBuf::from(path.to_string_lossy().into_owned()));
    let mut table = toml_edit::ser::to_document(&serializable)
        .context("serializing loop task")?
        .into_table();
    if !include_root {
        table.remove("root");
        table.remove("dir");
    }
    if let Some(wait) = table.remove("wait") {
        table.insert(
            "wait",
            Item::Table(
                wait.into_table()
                    .map_err(|_| anyhow::anyhow!("serialized loop wait is not a table"))?,
            ),
        );
    }
    if let Some(matches) = table.remove("match") {
        table.insert(
            "match",
            Item::Table(
                matches
                    .into_table()
                    .map_err(|_| anyhow::anyhow!("serialized loop match is not a table"))?,
            ),
        );
    }
    Ok(table)
}

fn root_tasks_table(doc: &mut DocumentMut) -> Result<&mut Table> {
    let tasks = doc
        .as_table_mut()
        .entry("tasks")
        .or_insert_with(|| {
            let mut tasks = Table::new();
            tasks.set_implicit(true);
            Item::Table(tasks)
        })
        .as_table_mut()
        .context("`tasks` is not a table")?;
    Ok(tasks)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reruns `test` in a child test process with a home of its own and asserts it passed;
    /// `false` in that child, which then runs the body. A gate run gives every unit test one
    /// shared home, so a test that holds or replaces the home's edit lock would meet the others.
    fn reran_in_own_home(test: &str) -> bool {
        const CHILD: &str = "RIMZ_TEST_CONFIG_EDIT_OWN_HOME";
        if std::env::var_os(CHILD).is_some() {
            return false;
        }
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("harness::schedule::config_edit::tests::{test}"),
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path())
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        true
    }

    /// A writer waits for the lock another thread holds, and the holder takes it again freely.
    #[test]
    fn a_task_store_edit_waits_for_the_edit_lock() {
        if reran_in_own_home("a_task_store_edit_waits_for_the_edit_lock") {
            return;
        }
        let entry = TaskEntry {
            cron: Some("0 9 * * *".to_owned()),
            root: PathBuf::from("/repo"),
            ..TaskEntry::default()
        };
        let held = EditLock::acquire().unwrap();
        let again = EditLock::acquire().unwrap();
        let writer = std::thread::spawn({
            let entry = entry.clone();
            move || set_entry(TaskStore::Machine, "waiter", &entry)
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        let written = || {
            std::fs::read_to_string(MachineConfig::loop_path())
                .is_ok_and(|text| text.contains("[tasks.waiter]"))
        };
        assert!(
            !writer.is_finished() && !written(),
            "the writer ran under the held lock"
        );
        drop(again);
        drop(held);
        writer.join().unwrap().unwrap();
        assert!(written());
    }

    /// A forced `config init` / `setup --reset` write of `loop.toml` waits for a held edit lock.
    #[test]
    fn forced_config_init_waits_for_the_edit_lock() {
        if reran_in_own_home("forced_config_init_waits_for_the_edit_lock") {
            return;
        }
        let entry = TaskEntry {
            cron: Some("0 9 * * *".to_owned()),
            root: PathBuf::from("/repo"),
            ..TaskEntry::default()
        };
        set_entry(TaskStore::Machine, "before-reset", &entry).unwrap();
        let held = EditLock::acquire().unwrap();
        let writer =
            std::thread::spawn(|| crate::config::ConfigEditor::machine().write_defaults(true));
        std::thread::sleep(std::time::Duration::from_millis(300));
        let kept_before_release = std::fs::read_to_string(MachineConfig::loop_path())
            .is_ok_and(|text| text.contains("[tasks.before-reset]"));
        assert!(
            !writer.is_finished() && kept_before_release,
            "forced write_defaults overwrote loop.toml under the held edit lock"
        );
        drop(held);
        assert!(writer.join().unwrap().unwrap());
        let after = std::fs::read_to_string(MachineConfig::loop_path()).unwrap();
        assert!(
            !after.contains("[tasks.before-reset]"),
            "forced write_defaults did not replace loop.toml after release: {after}"
        );
    }

    /// Removing a row the store does not hold opens no lock, so `rimz shell` arms where a
    /// command sandbox leaves the home's `loops/` read-only; a row it holds is removed under it.
    #[test]
    fn removing_an_absent_row_needs_no_edit_lock() {
        if reran_in_own_home("removing_an_absent_row_needs_no_edit_lock") {
            return;
        }
        let entry = TaskEntry {
            cron: Some("0 9 * * *".to_owned()),
            root: PathBuf::from("/repo"),
            ..TaskEntry::default()
        };
        set_entry(TaskStore::Machine, "kept", &entry).unwrap();
        let lock = crate::disk::paths::loops_dir().join(EDIT_LOCK);
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        let absent = remove_machine_at_root("absent", Path::new("/repo"));
        let elsewhere = remove_machine_at_root("kept", Path::new("/other"));
        let unnamed = remove(TaskStore::Machine, "absent");
        let held = remove(TaskStore::Machine, "kept");
        std::fs::remove_dir(&lock).unwrap();
        assert!(!absent.unwrap());
        assert!(!elsewhere.unwrap());
        assert!(!unnamed.unwrap());
        assert!(held.is_err(), "{held:?}");
        assert!(remove(TaskStore::Machine, "kept").unwrap());
    }

    #[test]
    fn resident_fields_round_trip_machine_and_instance_rows() {
        let source = r#"
agent = "claude,codex"
root = "/repo"
stay = true
each-worktree = true
takeover = true
subscribe = [{ signal = "ci.failed", match = { branch = "feature" }, prompt = "repair" }]
"#;
        let entry: TaskEntry = toml::from_str(source).unwrap();
        let table = task_entry_table(&entry, true).unwrap();
        for field in ["stay", "each-worktree", "takeover", "subscribe"] {
            assert!(table.contains_key(field), "machine row lost {field}");
        }
        let decoded: TaskEntry = toml_edit::de::from_document(DocumentMut::from(table)).unwrap();
        assert_eq!(decoded, entry);
        let instances = crate::config::Tasks(std::collections::BTreeMap::from([(
            "resident".to_owned(),
            entry,
        )]));
        let json = serde_json::to_value(&instances).unwrap();
        assert_eq!(json["resident"]["stay"], true);
        assert_eq!(
            json["resident"]["subscribe"][0]["match"]["branch"],
            "feature"
        );
        assert_eq!(
            serde_json::from_value::<crate::config::Tasks>(json).unwrap(),
            instances
        );
    }
    use crate::config::CheckOn;

    /// The machine row's text and the room's instance file, each written, read back, and
    /// written again.
    fn rewritten(entry: &TaskEntry) -> [(String, String); 2] {
        let machine = |entry: &TaskEntry| {
            DocumentMut::from(task_entry_table(entry, true).unwrap()).to_string()
        };
        let first = machine(entry);
        let read: TaskEntry = toml::from_str(&first).unwrap();
        let machine = (first, machine(&read));
        let dir = tempfile::tempdir().unwrap();
        let state = crate::disk::paths::StatePaths::for_project_root_under(
            &entry.root,
            &dir.path().join("home"),
        )
        .unwrap();
        let workspace = crate::workspace::WorkspaceResolver::resolve(&entry.root, None).unwrap();
        crate::workspace::record::write(
            &state,
            &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
        )
        .unwrap();
        let instance = || {
            let bytes = std::fs::read(super::super::instances::path(&state.root)).unwrap();
            String::from_utf8(bytes).unwrap()
        };
        super::super::instances::insert(&state, "booking", entry).unwrap();
        let first = instance();
        let read = super::super::instances::load_strict_from(&state.root).unwrap();
        super::super::instances::insert(&state, "booking", &read.0["booking"]).unwrap();
        [machine, (first, instance())]
    }

    #[test]
    fn booking_chains_round_trip_and_old_rows_rewrite_byte_identical() {
        let dir = tempfile::tempdir().unwrap();
        let old = TaskEntry {
            args: vec!["rimz".to_owned(), "teams".to_owned(), "forge".to_owned()],
            timeout: Some("2h".to_owned()),
            when: Some(vec!["pr[x]=merged".to_owned()]),
            root: dir.path().to_path_buf(),
            ..TaskEntry::default()
        };
        for (first, again) in rewritten(&old) {
            assert_eq!(first, again);
            assert!(!first.contains("booked"), "{first}");
        }
        let booked = TaskEntry {
            booked_by: ["launch_lead", "launch_user_shell"]
                .map(|id| crate::agents::LaunchedBy {
                    kind: crate::ids::AgentKind::new_unchecked("claude"),
                    agent_id: crate::ids::AgentSessionId::from(id),
                })
                .to_vec(),
            ..old
        };
        for (first, again) in rewritten(&booked) {
            assert_eq!(first, again);
            assert!(
                first.contains("booked-by") && first.contains("launch_user_shell"),
                "{first}"
            );
            assert!(!first.contains("booked-tier"), "{first}");
        }
    }

    #[test]
    fn booked_tier_round_trips_machine_only_and_omits_default_tiers() {
        use crate::agents::WorkflowTier;

        let dir = tempfile::tempdir().unwrap();
        let base = TaskEntry {
            kind: Some(crate::config::LaunchKind::Agent),
            target: Some("worker".to_owned()),
            args: vec!["--prompt=go".to_owned()],
            cron: Some("0 * * * *".to_owned()),
            root: dir.path().to_path_buf(),
            ..TaskEntry::default()
        };
        for tier in [None, Some(WorkflowTier::Doorway), Some(WorkflowTier::Repo)] {
            let row = TaskEntry {
                booked_tier: tier,
                ..base.clone()
            };
            assert!(row.allows_repo(), "{tier:?}");
            for (first, again) in rewritten(&row) {
                assert_eq!(first, again);
                assert!(!first.contains("booked-tier"), "{tier:?}: {first}");
            }
        }
        let machine = TaskEntry {
            booked_tier: Some(WorkflowTier::Machine),
            ..base
        };
        assert!(!machine.allows_repo());
        for (first, again) in rewritten(&machine) {
            assert_eq!(first, again);
            assert!(first.contains("booked-tier") && first.contains("machine"));
        }
        let table = task_entry_table(&machine, true).unwrap();
        let toml_rt: TaskEntry = toml_edit::de::from_document(DocumentMut::from(table)).unwrap();
        let json_rt: TaskEntry =
            serde_json::from_str(&serde_json::to_string(&machine).unwrap()).unwrap();
        assert_eq!(toml_rt.booked_tier, Some(WorkflowTier::Machine));
        assert_eq!(json_rt.booked_tier, Some(WorkflowTier::Machine));
    }

    #[test]
    fn task_entry_serialization_uses_canonical_schema_and_store_policy() {
        let entry = TaskEntry {
            label: Some("nightly".to_owned()),
            kind: None,
            target: None,
            args: Vec::new(),
            each_worktree: false,
            worktree: None,
            team: Some(crate::ids::TeamInstanceId::new("forge", None).expect("team instance")),
            loop_task: None,
            wait: None,
            wait_meta: None,
            prompt: None,
            max_strikes: Some(4),
            once_per_checkout: Some(false),
            on: Some(CheckOn::Success),
            root: PathBuf::from("/repo"),
            dir: Some(PathBuf::from("/linked")),
            timeout: Some("20m".to_owned()),
            cron: Some("0 * * * *".to_owned()),
            signal: Some("ci.failed".to_owned()),
            when: Some(vec!["team.stage=Done".to_owned(), "ci=passed".to_owned()]),
            hold: Some("30m".to_owned()),
            matches: Some(std::collections::BTreeMap::from([(
                "branch".to_owned(),
                "feature".to_owned(),
            )])),
            watch: None,
            repeat: true,
            deadline: Some(jiff::Timestamp::UNIX_EPOCH),
            expires: None,
            fire_at: Some(jiff::Timestamp::UNIX_EPOCH),
            provider: Some(crate::ids::AgentKind::new_unchecked("claude")),
            account: Some("work".parse().expect("login name")),
            overlap: None,
            overlap_limit: None,
            booked_by: Vec::new(),
            booked_tier: None,
            refused: None,
        };

        let machine = task_entry_table(&entry, true).expect("serialize machine");
        let mut doc = DocumentMut::new();
        root_tasks_table(&mut doc)
            .expect("tasks table")
            .insert("full", Item::Table(machine.clone()));
        let machine_text = doc.to_string();
        assert!(machine.contains_key("root"));
        assert!(machine.contains_key("dir"));
        assert!(machine.contains_key("max-strikes"));
        assert!(machine_text.contains("repeat = true"));
        assert!(machine.contains_key("fire-at"));
        assert!(machine_text.contains("[tasks.full.match]"));
        assert!(machine_text.contains("branch = \"feature\""));
        assert!(machine_text.contains("when = [\"team.stage=Done\", \"ci=passed\"]"));
        assert!(machine_text.contains("for = \"30m\""));
        assert!(machine_text.contains("provider = \"claude\""));
        assert!(machine_text.contains("account = \"work\""));
        assert_eq!(
            toml_edit::de::from_document::<TaskEntry>(DocumentMut::from(machine))
                .expect("machine round trip"),
            entry
        );

        let project = task_entry_table(&entry, false).expect("serialize project");
        assert!(!project.contains_key("root"));
        assert!(!project.contains_key("dir"));
        let mut project_round =
            toml_edit::de::from_document::<TaskEntry>(DocumentMut::from(project))
                .expect("project round trip");
        project_round.root = entry.root.clone();
        project_round.dir = entry.dir.clone();
        assert_eq!(project_round, entry);
    }

    #[cfg(unix)]
    #[test]
    fn task_entry_serialization_lossy_encodes_non_utf8_paths() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let path = PathBuf::from(OsString::from_vec(b"/repo/\xff".to_vec()));
        let entry = TaskEntry {
            root: path.clone(),
            dir: Some(path.clone()),
            ..TaskEntry::default()
        };

        let table = task_entry_table(&entry, true).expect("serialize lossy paths");
        let expected = path.to_string_lossy();
        assert_eq!(table["root"].as_str(), Some(expected.as_ref()));
        assert_eq!(table["dir"].as_str(), Some(expected.as_ref()));
    }

    /// The machine, project, instance, and edit readers of one stored row read it alike, a
    /// refused row included.
    #[test]
    fn stored_rows_compile_alike_through_all_four_readers() {
        let shared = [
            "args = ['cargo', 'test']\ntimeout = '1h'\ncron = '0 * * * *'\noverlap = 'queue'",
            "args = ['true']\ntimeout = '5m'\neach-worktree = true\ncron = '0 * * * *'",
            "args = ['true']\ntimeout = '5m'\nwhen = ['ci=passed']\nfor = '5m'\nrepeat = true",
            "args = ['true']\ntimeout = '5m'\nsignal = 'ci.failed'\nrepeat = true",
            "args = ['true']\ntimeout = '5m'\nevery = '1h'",
            "agent = 'claude'\nprompt = 'fix'\ncron = '0 * * * *'",
        ];
        let machine_only = [
            "args = ['true']\ntimeout = '5m'\ncron = '*/10 * * * *'\ndeadline = '2030-01-01T00:00:00Z'",
            "args = ['true']\ntimeout = '5m'\nwhen = ['ci=passed']\nfor = '5m'",
            "once = true\nwait = { kind = 'claude', session = 's', handle = '@c' }\ncron = '0 * * * *'",
        ];
        let dir = tempfile::tempdir().unwrap();
        let compiled = |entry: &TaskEntry| {
            let shape = super::super::TaskShape::compile("task", entry);
            let trigger = shape
                .trigger()
                .as_ref()
                .map(super::super::ParsedTrigger::describe);
            (
                shape.action().cloned().map_err(ToString::to_string),
                trigger.map_err(ToString::to_string),
            )
        };
        for (row, project) in shared
            .iter()
            .map(|row| (row, true))
            .chain(machine_only.iter().map(|row| (row, false)))
        {
            let machine_text = format!("[tasks.task]\nroot = '/repo'\n{row}\n");
            let machine =
                MachineConfig::parse_text(Path::new("loop.toml"), &machine_text, dir.path())
                    .unwrap()
                    .r#loop
                    .tasks
                    .0
                    .remove("task")
                    .unwrap();
            let expected = compiled(&machine);
            let refused = ["agent", "once", "signal", "every"]
                .iter()
                .any(|key| row.contains(key));
            assert_eq!(expected.0.is_err(), refused, "{row}: {expected:?}");

            if project {
                let value = toml::from_str(&format!("[tasks.task]\n{row}\n")).unwrap();
                let project = crate::config::effective::project_tasks_from_value(
                    Path::new("/repo"),
                    Path::new("/repo/.rimz/config.toml"),
                    &value,
                )
                .unwrap()
                .unwrap()
                .tasks
                .0
                .remove("task")
                .unwrap();
                assert_eq!(compiled(&project), expected, "project reader: {row}");
            }

            let instances = crate::config::Tasks([("task".to_owned(), machine.clone())].into());
            let instances_path = super::super::instances::path(dir.path());
            std::fs::create_dir_all(instances_path.parent().unwrap()).unwrap();
            std::fs::write(instances_path, serde_json::to_vec(&instances).unwrap()).unwrap();
            let mut loaded = super::super::instances::load_strict_from(dir.path()).unwrap();
            let instance = loaded.0.remove("task").unwrap();
            assert_eq!(compiled(&instance), expected, "instance reader: {row}");

            let mut doc = DocumentMut::new();
            root_tasks_table(&mut doc).unwrap().insert(
                "task",
                Item::Table(task_entry_table(&machine, true).unwrap()),
            );
            let edited =
                MachineConfig::parse_text(Path::new("loop.toml"), &doc.to_string(), dir.path())
                    .unwrap()
                    .r#loop
                    .tasks
                    .0
                    .remove("task")
                    .unwrap();
            assert_eq!(edited, machine, "edit round trip: {row}");
            assert_eq!(compiled(&edited), expected, "edit reader: {row}");
        }
    }

    #[test]
    fn project_validate_refuses_bad_row_by_reason_and_ignores_bad_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let store = TaskStore::Project(dir.path());
        for (name, row, needle) in [
            (
                "one_shot",
                "[tasks.one_shot]\nargs = ['true']\ntimeout = '1m'\nfire-at = '2030-01-01T00:00:00Z'\n",
                "a repository cannot delete its own one-shot row",
            ),
            (
                "no_repeat",
                "[tasks.no_repeat]\nargs = ['true']\ntimeout = '1m'\nwhen = ['pr=open']\n",
                "a repository cannot delete its own one-shot row",
            ),
            (
                "bad_cron",
                "[tasks.bad_cron]\nargs = ['true']\ntimeout = '1m'\ncron = 'soon'\n",
                "soon",
            ),
            (
                "bad name",
                "[tasks.\"bad name\"]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n",
                "name",
            ),
        ] {
            let err = store
                .validate(row, name)
                .expect_err("refused row must fail validate");
            assert!(
                err.to_string().to_lowercase().contains(needle),
                "{name}: {err:#}"
            );
        }

        let with_bad_sibling = "[tasks.broken]\nargs = ['true']\ntimeout = '1m'\ncron = 'soon'\n\
                                [tasks.good]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n";
        store
            .validate(with_bad_sibling, "good")
            .expect("valid row validates beside refused sibling");
    }
}
