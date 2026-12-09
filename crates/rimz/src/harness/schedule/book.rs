//! Shared post-parse schedule booking kernel for `rimz loop add` and MCP `schedule`.
//!
//! Validates an explicit name, resolves `when` conditions, and compiles a named entry's
//! [`TaskShape`] before taking `TaskCatalog::lock_edits`; under one hold of the edit lock it
//! loads the catalog, mints and compiles an unnamed entry, runs any held-name ownership check,
//! and commits the machine or project row.

use std::path::Path;

use super::attention::when_scope;
use super::catalog::{TaskCatalog, TaskMutation};
use super::wait::{SidebarFresh, WhenPlace, WindowAccount, read_when};
use super::{ParsedTrigger, ScheduleErr, TaskAction, TaskActionErr, TaskShape};
use crate::agents::LaunchedBy;
use crate::config::TaskEntry;
use crate::disk::lock::LockErr;
use crate::harness::name::{NameErr, validate_name};
use crate::ids::LoginName;

/// Where a booked task is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BookTarget {
    /// Per-machine `loop.toml` or the room's instance store.
    Machine,
    /// The repository's `.rimz/config.toml`.
    Project,
}

/// Input to [`book`]: one post-parse task entry, where it writes, and the surface-specific
/// condition and ownership policy.
pub struct BookRequest<'a> {
    pub project_root: &'a Path,
    pub target: BookTarget,
    /// Explicit task name, or `None` to mint `loop-<petname>` under the edit lock.
    pub name: Option<String>,
    pub entry: TaskEntry,
    /// How `when` refusals name the condition field (`"--when"` on CLI, ``"`when`"`` on MCP).
    pub when_field: &'a str,
    pub sidebar_fresh: SidebarFresh,
    /// Optional account name copied onto `entry.account` when `when` resolves a window provider.
    pub window_account: Option<LoginName>,
    /// Optional booker chain for the held-name ownership check. When `Some`, replacing an existing
    /// visible row whose first booker launch id differs or a skipped machine row is refused with
    /// [`BookErr::NameHeld`].
    pub require_booker: Option<&'a [LaunchedBy]>,
}

/// The committed task returned by [`book`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Booked {
    pub name: String,
    pub entry: TaskEntry,
    pub action: TaskAction,
    pub trigger: ParsedTrigger,
    pub mutation: TaskMutation,
}

/// Why booking a task failed.
#[derive(Debug, thiserror::Error)]
pub enum BookErr {
    #[error(transparent)]
    Name(#[from] NameErr),
    #[error(transparent)]
    When(anyhow::Error),
    #[error(transparent)]
    Trigger(#[from] ScheduleErr),
    #[error(transparent)]
    Action(#[from] TaskActionErr),
    #[error(transparent)]
    Lock(#[from] LockErr),
    #[error("a schedule named `{name}` exists that you did not book; choose another name")]
    NameHeld { name: String },
    #[error(transparent)]
    Catalog(anyhow::Error),
}

/// Validate any explicit name, resolve any `when` clauses, and compile a named entry's trigger
/// and action before taking `TaskCatalog::lock_edits`; under one hold of the edit lock, load the
/// catalog, mint a name and compile when `request.name` is `None`, run any held-name check, and
/// commit the task.
pub fn book(
    mut request: BookRequest<'_>,
    resolve_window: impl FnOnce(&TaskEntry) -> anyhow::Result<WindowAccount>,
) -> Result<Booked, BookErr> {
    if let Some(name) = request.name.as_deref() {
        validate_name(name)?;
    }
    if let Some(clauses) = request
        .entry
        .when
        .as_deref()
        .filter(|clauses| !clauses.is_empty())
    {
        let scope = when_scope(&request.entry);
        let place = WhenPlace {
            root: request.project_root,
            scope: (!request.entry.each_worktree).then_some(scope.as_path()),
            sidebar_fresh: request.sidebar_fresh,
        };
        let armed = read_when(clauses, request.when_field, &place, || {
            resolve_window(&request.entry)
        })
        .map_err(BookErr::When)?;
        request.entry.provider = armed.provider;
    }
    if request.entry.provider.is_some() {
        request.entry.account = request.window_account;
    }

    let precompiled = match request.name {
        Some(name) => {
            let (trigger, action) = compile_entry(&name, &request.entry)?;
            Some((name, trigger, action))
        }
        None => None,
    };

    let _held = TaskCatalog::lock_edits()?;
    let catalog = TaskCatalog::load(Some(request.project_root)).map_err(BookErr::Catalog)?;
    let (name, trigger, action) = match precompiled {
        Some(compiled) => compiled,
        None => {
            let name = catalog.mint_name();
            let (trigger, action) = compile_entry(&name, &request.entry)?;
            (name, trigger, action)
        }
    };
    if let Some(booker) = request.require_booker {
        refuse_held_name(&catalog, &name, booker)?;
    }
    let mutation = match request.target {
        BookTarget::Project => catalog.replace_project(&name, request.project_root, &request.entry),
        BookTarget::Machine => catalog.replace_machine(&name, &request.entry),
    }
    .map_err(BookErr::Catalog)?;

    Ok(Booked {
        name,
        entry: request.entry,
        action,
        trigger,
        mutation,
    })
}

fn compile_entry(name: &str, entry: &TaskEntry) -> Result<(ParsedTrigger, TaskAction), BookErr> {
    let shape = TaskShape::compile(name, entry);
    let trigger = shape.trigger().clone()?;
    let action = shape.action().map_err(Clone::clone)?.clone();
    Ok((trigger, action))
}

/// A name is replaced only by the agent that booked it, matched by launch id, which a molt to
/// another provider keeps: a row with no booker, a project row, and a row loading skipped are
/// all someone else's.
fn refuse_held_name(
    catalog: &TaskCatalog,
    name: &str,
    booked_by: &[LaunchedBy],
) -> Result<(), BookErr> {
    let mine = catalog.visible().get(name).is_none_or(|task| {
        task.entry().booked_by.first().map(|link| &link.agent_id)
            == booked_by.first().map(|link| &link.agent_id)
    });
    if mine && !catalog.skipped_machine_row(name) {
        return Ok(());
    }
    Err(BookErr::NameHeld {
        name: name.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LaunchKind;
    use crate::ids::{AgentKind, AgentSessionId};

    fn never_fresh(_: &crate::disk::paths::RuntimePaths) -> bool {
        false
    }

    fn no_window(_: &TaskEntry) -> anyhow::Result<WindowAccount> {
        anyhow::bail!("no window account configured")
    }

    fn record_room(root: &Path) {
        let paths = crate::disk::paths::StatePaths::for_project_root(root).unwrap();
        let workspace = crate::workspace::WorkspaceResolver::resolve(root, None).unwrap();
        crate::workspace::record::write(
            &paths,
            &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
        )
        .unwrap();
    }

    fn shell_cron_entry(root: &Path, booked_by: Vec<LaunchedBy>) -> TaskEntry {
        TaskEntry {
            kind: Some(LaunchKind::Shell),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            root: root.to_path_buf(),
            cron: Some("0 * * * *".to_owned()),
            booked_by,
            ..TaskEntry::default()
        }
    }

    fn agent_link(kind: &str, id: &str) -> LaunchedBy {
        LaunchedBy {
            kind: AgentKind::new_unchecked(kind),
            agent_id: AgentSessionId::from(id),
        }
    }

    #[test]
    fn held_name_policy_enforces_optional_booker_and_skipped_rows() {
        if super::super::test_homes::reexec_with_private_homes(
            "harness::schedule::book::tests::held_name_policy_enforces_optional_booker_and_skipped_rows",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        record_room(&root);

        let alice = vec![agent_link("claude", "launch-alice")];
        let alice_molted = vec![agent_link("codex", "launch-alice")];
        let bob = [agent_link("claude", "launch-bob")];

        // Alice books "job" with held-name enforcement.
        let booked = book(
            BookRequest {
                project_root: &root,
                target: BookTarget::Machine,
                name: Some("job".to_owned()),
                entry: shell_cron_entry(&root, alice.clone()),
                when_field: "`when`",
                sidebar_fresh: never_fresh,
                window_account: None,
                require_booker: Some(&alice),
            },
            no_window,
        )
        .unwrap();
        assert_eq!(booked.name, "job");

        // Bob is refused; a hand-started workflow caller (Some(&[])) is also refused.
        for caller in [&bob[..], &[][..]] {
            let err = book(
                BookRequest {
                    project_root: &root,
                    target: BookTarget::Machine,
                    name: Some("job".to_owned()),
                    entry: shell_cron_entry(&root, caller.to_vec()),
                    when_field: "`when`",
                    sidebar_fresh: never_fresh,
                    window_account: None,
                    require_booker: Some(caller),
                },
                no_window,
            )
            .unwrap_err();
            assert!(
                matches!(&err, BookErr::NameHeld { name } if name == "job"),
                "expected NameHeld for caller {caller:?}, got {err:?}"
            );
        }

        // Alice after molting to another provider keeps the launch id and may replace.
        book(
            BookRequest {
                project_root: &root,
                target: BookTarget::Machine,
                name: Some("job".to_owned()),
                entry: shell_cron_entry(&root, alice_molted.clone()),
                when_field: "`when`",
                sidebar_fresh: never_fresh,
                window_account: None,
                require_booker: Some(&alice_molted),
            },
            no_window,
        )
        .unwrap();

        // CLI (require_booker: None) replaces an agent-booked row freely.
        book(
            BookRequest {
                project_root: &root,
                target: BookTarget::Machine,
                name: Some("job".to_owned()),
                entry: shell_cron_entry(&root, Vec::new()),
                when_field: "--when",
                sidebar_fresh: never_fresh,
                window_account: None,
                require_booker: None,
            },
            no_window,
        )
        .unwrap();

        // A skipped machine row (relative root) is refused when require_booker is Some,
        // even for a hand caller (Some(&[])).
        let loop_path = crate::config::MachineConfig::loop_path();
        let mut text = std::fs::read_to_string(&loop_path).unwrap();
        text.push_str(
            "\n[tasks.broken]\nroot = 'relative/dir'\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n",
        );
        std::fs::write(&loop_path, text).unwrap();
        crate::config::forget_loop_memos();

        let err = book(
            BookRequest {
                project_root: &root,
                target: BookTarget::Machine,
                name: Some("broken".to_owned()),
                entry: shell_cron_entry(&root, Vec::new()),
                when_field: "`when`",
                sidebar_fresh: never_fresh,
                window_account: None,
                require_booker: Some(&[]),
            },
            no_window,
        )
        .unwrap_err();
        assert!(
            matches!(&err, BookErr::NameHeld { name } if name == "broken"),
            "expected NameHeld for skipped machine row, got {err:?}"
        );
    }

    #[test]
    fn mints_name_under_lock_for_compile_and_commit() {
        if super::super::test_homes::reexec_with_private_homes(
            "harness::schedule::book::tests::mints_name_under_lock_for_compile_and_commit",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        record_room(&root);

        // An unnamed add compiles with its minted `loop-<petname>` name rather than `"unnamed"`.
        let mut bad = shell_cron_entry(&root, Vec::new());
        bad.cron = Some("not-a-cron".to_owned());
        let err = book(
            BookRequest {
                project_root: &root,
                target: BookTarget::Machine,
                name: None,
                entry: bad,
                when_field: "--when",
                sidebar_fresh: never_fresh,
                window_account: None,
                require_booker: None,
            },
            no_window,
        )
        .unwrap_err();
        assert!(
            matches!(&err, BookErr::Trigger(ScheduleErr::BadCron { name, .. }) if name.starts_with("loop-")),
            "expected BadCron naming minted loop-<petname>, got {err:?}"
        );
        assert!(
            TaskCatalog::load(Some(&root)).unwrap().visible().is_empty(),
            "failed compile must not commit a row"
        );

        // Minting picks an unused `loop-<petname>` name under the edit lock.
        let minted = book(
            BookRequest {
                project_root: &root,
                target: BookTarget::Machine,
                name: None,
                entry: shell_cron_entry(&root, Vec::new()),
                when_field: "--when",
                sidebar_fresh: never_fresh,
                window_account: None,
                require_booker: None,
            },
            no_window,
        )
        .unwrap();
        assert!(minted.name.starts_with("loop-"), "{}", minted.name);
        let catalog = TaskCatalog::load(Some(&root)).unwrap();
        assert!(
            catalog.visible().contains_key(&minted.name),
            "minted task {} missing from catalog",
            minted.name
        );
    }

    #[test]
    fn named_booking_compiles_before_taking_edit_lock_or_loading_catalog() {
        if super::super::test_homes::reexec_with_private_homes(
            "harness::schedule::book::tests::named_booking_compiles_before_taking_edit_lock_or_loading_catalog",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        record_room(&root);

        let mut bad = shell_cron_entry(&root, Vec::new());
        bad.cron = Some("not-a-cron".to_owned());
        let expected_msg =
            "schedule `bad-cron` has an invalid cron expression `not-a-cron`; expected 5 fields";

        // Case 1: edit lock path is a directory (`EISDIR` on lock open, works for root too).
        let lock_path = crate::disk::paths::loops_dir().join("task-edit.lock");
        std::fs::create_dir_all(&lock_path).unwrap();
        let lock_blocked = book(
            BookRequest {
                project_root: &root,
                target: BookTarget::Machine,
                name: Some("bad-cron".to_owned()),
                entry: bad.clone(),
                when_field: "`when`",
                sidebar_fresh: never_fresh,
                window_account: None,
                require_booker: Some(&[]),
            },
            no_window,
        )
        .unwrap_err();
        std::fs::remove_dir(&lock_path).unwrap();

        // Case 2: edit lock is free, but machine catalog `loop.toml` is unreadable/malformed.
        let loop_path = crate::config::MachineConfig::loop_path();
        std::fs::create_dir_all(loop_path.parent().unwrap()).unwrap();
        std::fs::write(&loop_path, "[tasks\n").unwrap();
        crate::config::forget_loop_memos();
        let catalog_unreadable = book(
            BookRequest {
                project_root: &root,
                target: BookTarget::Machine,
                name: Some("bad-cron".to_owned()),
                entry: bad,
                when_field: "`when`",
                sidebar_fresh: never_fresh,
                window_account: None,
                require_booker: Some(&[]),
            },
            no_window,
        )
        .unwrap_err();

        let results = [
            (
                "lock_blocked",
                matches!(
                    &lock_blocked,
                    BookErr::Trigger(ScheduleErr::BadCron { name, .. }) if name == "bad-cron"
                ),
                lock_blocked.to_string(),
            ),
            (
                "catalog_unreadable",
                matches!(
                    &catalog_unreadable,
                    BookErr::Trigger(ScheduleErr::BadCron { name, .. }) if name == "bad-cron"
                ),
                catalog_unreadable.to_string(),
            ),
        ];
        assert_eq!(
            results,
            [
                ("lock_blocked", true, expected_msg.to_owned()),
                ("catalog_unreadable", true, expected_msg.to_owned()),
            ]
        );
    }
}
