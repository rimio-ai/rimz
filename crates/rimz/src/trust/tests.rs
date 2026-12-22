use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use tempfile::tempdir;

use super::diff::{config_value_diff, diff_item_content, parse_unbounded_json};
use super::item::{item_record_filename, toml_to_canonical_json};
use super::scan::read_repo_config_value;
use super::store::{
    GrantedContent, ItemGrantRecord, MAX_STORED_TEXT_BYTES, RecordRead, birth_prompt_path,
    granted_roots_with_config, item_record_path, legacy_trust_path, project_record_path,
    read_folder_trust_dismissal, read_item_record, remove_folder_trust_dismissal,
    write_folder_trust_dismissal,
};
use super::*;
use crate::disk::atomic::write_bytes_atomically;
use crate::ids::{AgentKind, WorkspaceId};

fn project_with(text: &str) -> tempfile::TempDir {
    let dir = tempdir().expect("tempdir");
    let config_dir = dir.path().join(".rimz");
    std::fs::create_dir_all(&config_dir).expect("mkdir .rimz");
    std::fs::write(config_dir.join("config.toml"), text).expect("write config");
    dir
}

fn write_workflow_file(project_root: &Path, name: &str, rel: &str, body: &str) -> PathBuf {
    let path = project_root.join(".rimz/workflows").join(name).join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir workflow");
    std::fs::write(&path, body).expect("write workflow file");
    path
}

fn write_definition_file(project_root: &Path, rel: &str, body: &str) -> PathBuf {
    let path = project_root.join(".rimz").join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir definition");
    std::fs::write(&path, body).expect("write definition file");
    path
}

fn find_item<'a>(report: &'a TrustReport, id: &ItemId) -> &'a ItemReport {
    report
        .items
        .iter()
        .find(|item| &item.id == id)
        .unwrap_or_else(|| panic!("missing item {id} in {:?}", report.items))
}

fn birth_prompt_due(project_root: &Path, config_root: &Path) -> bool {
    birth_prompt_with_roots(project_root, config_root)
        .expect("birth prompt")
        .is_some()
}

#[test]
fn selector_parses_all_nine_kinds_escapes_hostile_names_and_rejects_unknown_kinds() {
    for kind in ItemKind::ALL {
        let raw = format!("{}:sample-name", kind.as_str());
        let parsed: ItemId = raw.parse().expect("valid selector");
        assert_eq!(parsed.kind, kind);
        assert_eq!(parsed.name, "sample-name");
        assert_eq!(parsed.selector(), raw);
        assert_eq!(parsed.to_string(), raw);

        let json = serde_json::to_string(&parsed).expect("serialize item id");
        assert_eq!(json, format!("\"{raw}\""));
        let round_trip: ItemId = serde_json::from_str(&json).expect("deserialize item id");
        assert_eq!(round_trip, parsed);
    }

    let colon_name: ItemId = "task:ns:name".parse().expect("colon in name allowed");
    assert_eq!(colon_name.kind, ItemKind::Task);
    assert_eq!(colon_name.name, "ns:name");

    let hostile = ItemId::new(ItemKind::Agent, "evil\x1b[31m\nname");
    let escaped = hostile.display_escaped();
    assert!(
        !escaped.contains('\x1b') && !escaped.contains('\n'),
        "{escaped:?}"
    );
    assert!(
        escaped.contains("\\u{1b}") && escaped.contains("\\n"),
        "{escaped:?}"
    );

    for bad in ["no-colon", ":name", "task:", "bogus:foo", "pack:foo"] {
        let err = bad
            .parse::<ItemId>()
            .expect_err("must reject invalid selector");
        let msg = err.to_string();
        for kind in ItemKind::ALL {
            assert!(
                msg.contains(kind.as_str()),
                "error for `{bad}` must name valid kind `{}`: {msg}",
                kind.as_str()
            );
        }
    }
}

#[test]
fn item_record_filenames_are_safe_and_collision_free() {
    let ids = [
        ItemId::new(ItemKind::Task, "nightly"),
        ItemId::new(ItemKind::Task, "NIGHTLY"),
        ItemId::new(ItemKind::Task, "../escape/../../etc/passwd"),
        ItemId::new(ItemKind::Task, "a/b"),
        ItemId::new(ItemKind::Task, "a_b"),
        ItemId::new(ItemKind::Task, "x".repeat(200)),
        ItemId::new(ItemKind::Task, format!("{}y", "x".repeat(200))),
        ItemId::new(ItemKind::Agent, "\x1b[31m\n"),
    ];
    let mut seen = HashSet::new();
    for id in &ids {
        let name = item_record_filename(id);
        assert!(!name.contains('/'), "{name}");
        assert!(!name.contains('\\'), "{name}");
        assert!(!name.contains(".."), "{name}");
        assert!(!name.contains('\x1b'), "{name}");
        assert!(!name.contains('\n'), "{name}");
        assert!(name.ends_with(".toml"), "{name}");
        assert!(seen.insert(name.clone()), "collision for {id}: {name}");
    }
}

#[test]
fn trust_offer_lists_pending_lsp_and_account_items() {
    let dir = project_with(
        "[lsp.servers.rust]\ncommand = ['rust-analyzer', '--log-file', 'two words']\n[accounts]\nclaude = 'work'\n",
    );
    let home = tempdir().expect("home");
    let offer = birth_prompt_with_roots(dir.path(), home.path())
        .expect("birth offer")
        .expect("pending items");
    assert_eq!(
        offer.item_ids(),
        vec![
            ItemId::new(ItemKind::Lsp, "rust"),
            ItemId::new(ItemKind::Account, "claude"),
        ]
    );
}

#[test]
fn empty_project_reports_no_config() {
    let dir = tempdir().expect("tempdir");
    let config = tempdir().expect("config root");
    let report = status_with_roots(dir.path(), config.path()).expect("status");
    assert!(report.items.is_empty());
    assert!(report.granted_at.is_none());
    assert!(!birth_prompt_due(dir.path(), config.path()));
}

#[test]
fn non_item_config_sections_create_no_items() {
    for text in [
        "",
        "[packs]\nexpect = ['crew/crew']\n",
        "[keys]\nprefix='Ctrl+a'\n[keys.bind.normal]\n'Alt+x'={run='rimz message @coder hi'}\n",
        "[notifications]\ntitle = '{{task}}'\n[[notifications.handler]]\ncommand = 'ntfy publish rimz {{body}}'\n",
        "[profiles.planner]\nharness = 'claude'\nargs = '--safe'\n",
        "[subagents.profiles.reviewer]\nagent = 7\nappend-system-prompt-file = 'x.md'\n",
        "[[agents.teams.review.roles]]\nrole = 'lead'\nprofile = 'claude'\n",
        "[agents]\nruntime-env = false\nenv-reminder = false\ngit-reminder = false\nmax-launch-depth = 2\n",
        "[agents.worktree.hooks]\ncreated = 'exit 1'\nremoved = 'exit 2'\n",
        "[[hooks]]\nevent = 'PreToolUse'\ncommand = 'rimz hooks claude'\n",
        "hooks = 5\n[env]\nFOO = 'bar'\n",
        "[tiers]\nsenior = ['claude']\n[models.codex]\nsol = { id = 'gpt-6.1-sol' }\n",
        "[[layout.initial_panes]]\nname = 'shell'\ncommand = '$SHELL'\n",
        "[lsp]\nreserve-percent = 'bad'\n",
        "[[agents]]\nname = 'claude'\n",
        "[accounts.capacity.codex]\nlimit = 10\n",
    ] {
        let project = project_with(text);
        let home = tempdir().expect("home");
        let report = status_with_roots(project.path(), home.path())
            .unwrap_or_else(|err| panic!("must load without error: {text}: {err}"));
        assert!(report.items.is_empty(), "{text}: {:?}", report.items);
    }
}

#[test]
fn config_item_comments_whitespace_and_key_order_preserve_digest_while_ignored_row_keys_rehold() {
    let dir = project_with(
        "# leading comment\n[tasks.nightly]\nargs = [\"cargo\", \"test\"]\ntimeout = \"5m\"\ncron = \"0 7 * * 1-5\"\n",
    );
    let home = tempdir().expect("home");
    grant_with_roots(dir.path(), home.path()).expect("grant");
    let task_id = ItemId::new(ItemKind::Task, "nightly");
    assert!(is_item_granted_with_roots(dir.path(), home.path(), &task_id).expect("granted"));

    std::fs::write(
        dir.path().join(CONFIG_REL),
        "[tasks.nightly]\n\n# reordered keys and extra whitespace\ncron   = '0 7 * * 1-5'\ntimeout = '5m'\nargs = [ 'cargo', 'test' ]\n",
    )
    .expect("rewrite formatting");
    let same = status_with_roots(dir.path(), home.path()).expect("status");
    assert_eq!(find_item(&same, &task_id).state, ItemState::Granted);

    for extra_key in [
        "label = 'gate docs'",
        "account = 'work'",
        "overlap = 'queue'",
        "once-per-checkout = true",
        "expires = '2099-01-01T00:00:00Z'",
    ] {
        std::fs::write(
            dir.path().join(CONFIG_REL),
            format!(
                "[tasks.nightly]\nargs = ['cargo', 'test']\ntimeout = '5m'\ncron = '0 7 * * 1-5'\n{extra_key}\n"
            ),
        )
        .expect("rewrite with extra key");
        let changed = status_with_roots(dir.path(), home.path()).expect("status");
        assert_eq!(
            find_item(&changed, &task_id).state,
            ItemState::Changed,
            "D2: adding `{extra_key}` inside a task row must re-hold it"
        );
        assert!(
            !is_item_granted_with_roots(dir.path(), home.path(), &task_id).expect("not granted"),
            "{extra_key}"
        );
    }
}

#[test]
fn packs_content_reads_before_trust_without_affecting_grants() {
    for text in [
        "[packs]\nexpect = ['crew/crew']\n",
        "[packs]\nexpect = 5\n",
        "[packs]\nexpect = ['crew/crew', false]\n",
        "packs = 'not a table'\n",
        "[[packs]]\nexpect = true\n",
    ] {
        let project = project_with(text);
        let home = tempdir().expect("home");
        let parsed: toml::Value = toml::from_str(text).expect("parse");
        assert_eq!(
            project_packs(project.path()).expect("project packs"),
            Some(parsed["packs"].clone()),
            "{text}"
        );
        let no_items = status_with_roots(project.path(), home.path()).expect("status");
        assert!(no_items.items.is_empty(), "{text}");

        std::fs::write(
            project.path().join(CONFIG_REL),
            format!("{text}\n[accounts]\nclaude = 'work'\n"),
        )
        .expect("write with account");
        let account = ItemId::new(ItemKind::Account, "claude");
        let granted = grant_with_roots(project.path(), home.path()).expect("grant");
        assert_eq!(find_item(&granted, &account).state, ItemState::Granted);

        std::fs::write(
            project.path().join(CONFIG_REL),
            "[packs]\nexpect = []\n\n[accounts]\nclaude = 'work'\n",
        )
        .expect("edit packs");
        let unchanged = status_with_roots(project.path(), home.path()).expect("status");
        assert_eq!(find_item(&unchanged, &account).state, ItemState::Granted);
    }
}

#[test]
fn single_item_grant_revoke_and_cheap_is_item_granted_agree_with_status() {
    let dir = project_with(
        "[tasks.a]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n\n\
         [tasks.b]\nargs = ['false']\ntimeout = '1m'\ncron = '0 * * * *'\n\n\
         [lsp.servers.rust]\ncommand = ['rust-analyzer']\n\n\
         [[agents]]\nname = 'claude'\nenv = { FOO = '1' }\n\n\
         [accounts]\nclaude = 'work'\n",
    );
    write_definition_file(
        dir.path(),
        "agents/coder.md",
        "---\ndescription: Coder\nharness: claude\n---\nBody.\n",
    );
    write_definition_file(
        dir.path(),
        "subagents/helper.md",
        "---\ndescription: Helper\nharness: claude\n---\nHelp.\n",
    );
    write_definition_file(
        dir.path(),
        "teams/crew.md",
        "---\nleader: lead\nstages: [Build]\nroles:\n  - { role: lead, profile: claude, owns: [Build] }\n---\nCrew.\n",
    );
    write_definition_file(dir.path(), "traits/concise.md", "Be concise.\n");
    write_workflow_file(
        dir.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );

    let home = tempdir().expect("home");
    let all_ids = [
        ItemId::new(ItemKind::Agent, "coder"),
        ItemId::new(ItemKind::Subagent, "helper"),
        ItemId::new(ItemKind::Team, "crew"),
        ItemId::new(ItemKind::Trait, "concise"),
        ItemId::new(ItemKind::Workflow, "ship"),
        ItemId::new(ItemKind::Task, "a"),
        ItemId::new(ItemKind::Task, "b"),
        ItemId::new(ItemKind::Lsp, "rust"),
        ItemId::new(ItemKind::Env, "claude"),
        ItemId::new(ItemKind::Account, "claude"),
    ];

    let initial = status_with_roots(dir.path(), home.path()).expect("initial");
    assert_eq!(initial.items.len(), all_ids.len());
    for id in &all_ids {
        assert_eq!(find_item(&initial, id).state, ItemState::New);
        assert!(!is_item_granted_with_roots(dir.path(), home.path(), id).expect("query"));
    }

    let task_a = ItemId::new(ItemKind::Task, "a");
    let task_b = ItemId::new(ItemKind::Task, "b");
    let after_one = grant_item_with_roots(dir.path(), home.path(), &task_a).expect("grant a");
    assert_eq!(find_item(&after_one, &task_a).state, ItemState::Granted);
    assert_eq!(find_item(&after_one, &task_b).state, ItemState::New);
    assert!(is_item_granted_with_roots(dir.path(), home.path(), &task_a).expect("a granted"));
    assert!(!is_item_granted_with_roots(dir.path(), home.path(), &task_b).expect("b not granted"));

    let all_granted = grant_with_roots(dir.path(), home.path()).expect("grant all");
    for id in &all_ids {
        assert_eq!(find_item(&all_granted, id).state, ItemState::Granted);
        assert!(is_item_granted_with_roots(dir.path(), home.path(), id).expect("granted"));
    }

    let after_revoke_one =
        revoke_item_with_roots(dir.path(), home.path(), &task_a).expect("revoke a");
    assert_eq!(find_item(&after_revoke_one, &task_a).state, ItemState::New);
    assert_eq!(
        find_item(&after_revoke_one, &task_b).state,
        ItemState::Granted
    );
    assert!(!is_item_granted_with_roots(dir.path(), home.path(), &task_a).expect("a revoked"));
    assert!(is_item_granted_with_roots(dir.path(), home.path(), &task_b).expect("b kept"));

    let unknown = ItemId::new(ItemKind::Task, "missing");
    assert!(matches!(
        grant_item_with_roots(dir.path(), home.path(), &unknown),
        Err(TrustErr::UnknownItem { .. })
    ));
    assert!(matches!(
        revoke_item_with_roots(dir.path(), home.path(), &unknown),
        Err(TrustErr::UnknownItem { .. })
    ));

    let revoked_all = revoke_with_roots(dir.path(), home.path()).expect("revoke all");
    for id in &all_ids {
        assert_eq!(find_item(&revoked_all, id).state, ItemState::New);
        assert!(!is_item_granted_with_roots(dir.path(), home.path(), id).expect("none granted"));
    }
}

#[test]
fn removed_item_shows_as_removed_and_grant_all_deletes_record() {
    let dir = project_with(
        "[tasks.keep]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n\n\
         [tasks.drop]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n",
    );
    let home = tempdir().expect("home");
    grant_with_roots(dir.path(), home.path()).expect("grant");

    std::fs::write(
        dir.path().join(CONFIG_REL),
        "[tasks.keep]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n",
    )
    .expect("remove task.drop");

    let keep_id = ItemId::new(ItemKind::Task, "keep");
    let drop_id = ItemId::new(ItemKind::Task, "drop");
    let ws = WorkspaceId::from_project_root(dir.path());
    let drop_record = item_record_path(home.path(), &ws, &drop_id);
    assert!(drop_record.exists());

    let report = status_with_roots(dir.path(), home.path()).expect("status");
    assert_eq!(find_item(&report, &keep_id).state, ItemState::Granted);
    assert_eq!(find_item(&report, &drop_id).state, ItemState::Removed);
    assert!(!is_item_granted_with_roots(dir.path(), home.path(), &drop_id).expect("not granted"));

    assert!(matches!(
        grant_item_with_roots(dir.path(), home.path(), &drop_id),
        Err(TrustErr::RemovedItem { .. })
    ));

    let cleaned = grant_with_roots(dir.path(), home.path()).expect("grant all cleans removed");
    assert_eq!(cleaned.items.len(), 1);
    assert_eq!(cleaned.items[0].id, keep_id);
    assert_eq!(cleaned.items[0].state, ItemState::Granted);
    assert!(!drop_record.exists());
}

#[test]
fn legacy_trust_toml_grants_nothing_and_notice_fires_once_then_disappears() {
    let dir = project_with("[accounts]\nclaude = 'work'\n");
    let home = tempdir().expect("home");
    let ws = WorkspaceId::from_project_root(dir.path());
    let legacy = legacy_trust_path(home.path(), &ws);
    write_bytes_atomically(
        &legacy,
        format!(
            "project_root = {:?}\nsurface_hash = 'sha256:deadbeef'\nsurface_json = '{{}}'\ngranted_at = '2026-01-01T00:00:00Z'\n",
            dir.path().display().to_string()
        )
        .as_bytes(),
    )
    .expect("write legacy trust.toml");

    let account_id = ItemId::new(ItemKind::Account, "claude");
    let report = status_with_roots(dir.path(), home.path()).expect("status");
    assert_eq!(find_item(&report, &account_id).state, ItemState::New);
    assert!(report.legacy_notice_due);
    assert!(
        !is_item_granted_with_roots(dir.path(), home.path(), &account_id).expect("not granted")
    );
    assert!(
        granted_roots_with_config(home.path())
            .expect("roots")
            .is_empty()
    );
    let snap = project_snapshot_with_roots(dir.path(), home.path()).expect("snapshot");
    assert!(matches!(
        snap.items.get(&account_id),
        Some(RepoItemStatus::Held(refusal)) if refusal.state() == ItemState::New
    ));
    assert!(
        legacy.exists(),
        "read-only surfaces must never delete legacy trust.toml"
    );

    assert!(consume_legacy_notice_with_roots(dir.path(), home.path()).expect("consume once"));
    assert!(!legacy.exists());
    assert!(!consume_legacy_notice_with_roots(dir.path(), home.path()).expect("not twice"));
    let second = status_with_roots(dir.path(), home.path()).expect("second status");
    assert!(!second.legacy_notice_due);

    write_bytes_atomically(&legacy, b"legacy").expect("rewrite legacy");
    grant_with_roots(dir.path(), home.path()).expect("grant clears legacy");
    assert!(!legacy.exists());
    assert!(
        granted_roots_with_config(home.path())
            .expect("roots after non-task grant")
            .is_empty()
    );

    write_bytes_atomically(&legacy, b"legacy").expect("rewrite legacy");
    revoke_with_roots(dir.path(), home.path()).expect("revoke clears legacy");
    assert!(!legacy.exists());
}

#[test]
fn folder_trust_project_grant_preserves_dismissal_without_project_config() {
    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    let path = project_record_path(
        home.path(),
        &WorkspaceId::from_project_root(project.path()),
        "folder-trust-prompt.toml",
    );
    write_bytes_atomically(
        &path,
        b"dismissed_kinds = ['codex']\ndismissed_at = '2026-01-01T00:00:00Z'\n",
    )
    .expect("write dismissal");
    grant_with_roots(project.path(), home.path()).expect("grant");
    assert!(path.exists());
}

#[test]
fn folder_trust_dismissals_accumulate_kinds_and_survive_project_regrant() {
    let project = project_with("[accounts]\nclaude = 'work'\n");
    let home = tempdir().expect("home");
    assert!(read_folder_trust_dismissal(project.path(), home.path()).is_empty());
    write_folder_trust_dismissal(project.path(), home.path(), &["codex".to_owned()])
        .expect("write");
    assert_eq!(
        read_folder_trust_dismissal(project.path(), home.path()),
        ["codex"]
    );
    write_folder_trust_dismissal(
        project.path(),
        home.path(),
        &["claude".to_owned(), "codex".to_owned()],
    )
    .expect("write");
    assert_eq!(
        read_folder_trust_dismissal(project.path(), home.path()),
        ["claude", "codex"]
    );
    grant_with_roots(project.path(), home.path()).expect("grant");
    assert_eq!(
        read_folder_trust_dismissal(project.path(), home.path()),
        ["claude", "codex"]
    );
    remove_folder_trust_dismissal(project.path(), home.path()).expect("remove");
    assert!(read_folder_trust_dismissal(project.path(), home.path()).is_empty());
}

#[test]
fn serialize_errors_distinguish_trust_record_and_dismissals() {
    let ser_err = || toml::to_string_pretty(&()).expect_err("unit cannot serialize as TOML root");
    let source_msg = ser_err().to_string();

    let folder = TrustErr::FolderTrustSerialize(ser_err());
    assert_eq!(
        folder.to_string(),
        format!("serializing folder trust dismissal: {source_msg}")
    );
    assert!(!folder.to_string().contains("trust record"));
    assert!(std::error::Error::source(&folder).is_some());

    let birth = TrustErr::BirthPromptSerialize(ser_err());
    assert_eq!(
        birth.to_string(),
        format!("serializing birth prompt dismissal: {source_msg}")
    );
    assert!(!birth.to_string().contains("trust record"));
    assert!(std::error::Error::source(&birth).is_some());

    let record = TrustErr::RecordSerialize(ser_err());
    assert_eq!(
        record.to_string(),
        format!("serializing trust record: {source_msg}")
    );
    assert!(std::error::Error::source(&record).is_some());
}

#[test]
fn birth_prompt_offers_summary_dismisses_and_grant_cleans_dismissal() {
    let dir = project_with(
        "[tasks.sync]\nargs = [\"git\", \"pull\"]\ntimeout = \"5m\"\nevery = \"1h\"\n",
    );
    write_definition_file(
        dir.path(),
        "agents/planner.md",
        "---\nharness: claude\n---\n",
    );
    write_definition_file(
        dir.path(),
        "teams/review.md",
        "---\nroles:\n  - role: planner\n    profile: planner\n---\nReview.\n",
    );
    let home = tempdir().expect("home");
    let dismissal_path =
        birth_prompt_path(home.path(), &WorkspaceId::from_project_root(dir.path()));

    let offer = birth_prompt_with_roots(dir.path(), home.path())
        .expect("birth prompt")
        .expect("offer");
    assert!(offer.offer_hash.starts_with("sha256:"));
    assert_eq!(
        offer.item_ids(),
        vec![
            ItemId::new(ItemKind::Agent, "planner"),
            ItemId::new(ItemKind::Team, "review"),
            ItemId::new(ItemKind::Task, "sync"),
        ]
    );

    dismiss_birth_prompt_offer_with_roots(dir.path(), home.path(), &offer).expect("dismiss");
    assert!(dismissal_path.exists());
    assert!(!birth_prompt_due(dir.path(), home.path()));

    std::fs::write(
        dir.path().join(CONFIG_REL),
        "[tasks.sync]\nargs = [\"git\", \"fetch\"]\ntimeout = \"5m\"\nevery = \"1h\"\n",
    )
    .expect("rewrite");
    assert!(birth_prompt_due(dir.path(), home.path()));

    grant_with_roots(dir.path(), home.path()).expect("grant");
    assert!(!birth_prompt_due(dir.path(), home.path()));
}

#[test]
fn editing_command_field_produces_config_item_diff_and_reholds_item() {
    let dir = project_with("[lsp.servers.rust]\ncommand = [\"rust-analyzer\"]\n");
    let home = tempdir().expect("home");
    grant_with_roots(dir.path(), home.path()).expect("grant");

    std::fs::write(
        dir.path().join(CONFIG_REL),
        "[lsp.servers.rust]\ncommand = [\"other-lsp\"]\n",
    )
    .expect("rewrite");

    let report = status_with_roots(dir.path(), home.path()).expect("status");
    assert!(birth_prompt_due(dir.path(), home.path()));
    let lsp_item = find_item(&report, &ItemId::new(ItemKind::Lsp, "rust"));
    assert_eq!(lsp_item.state, ItemState::Changed);
    let Some(ItemDiff::Config { entries }) = &lsp_item.diff else {
        panic!("expected config diff, got {:?}", lsp_item.diff);
    };
    assert!(entries.iter().any(|entry| {
        entry.kind == SurfaceDiffKind::Changed
            && entry.path == vec!["command".to_owned(), "[0]".to_owned()]
            && entry.granted == Some(serde_json::json!("rust-analyzer"))
            && entry.current == Some(serde_json::json!("other-lsp"))
    }));
}

#[test]
fn mistyped_and_varied_task_rows_hash_raw_canonical_values() {
    let valid = "[tasks.good]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n";
    let bad_id = ItemId::new(ItemKind::Task, "bad");
    let mut collisions = Vec::new();
    for (bad, changed) in [
        ("command = 'cargo test'", "command = 'cargo check'"),
        ("command = 42", "command = 43"),
        (
            "args = ['true']\ntimeout = 5",
            "args = ['true']\ntimeout = 6",
        ),
        (
            "args = ['true']\nkind = true",
            "args = ['true']\nkind = false",
        ),
        (
            "command = ['true']\nrepeat = 'yes'",
            "command = ['true']\nrepeat = 'no'",
        ),
        ("args = ['true']\nwhen = 1", "args = ['true']\nwhen = 2"),
        ("args = ['true']\nfor = 5", "args = ['true']\nfor = 6"),
        (
            "args = ['true']\neach-worktree = 'yes'",
            "args = ['true']\neach-worktree = 'no'",
        ),
        (
            "args = ['true']\nextra = 'inf'",
            "args = ['true']\nextra = inf",
        ),
        (
            "args = ['true']\nextra = '-inf'",
            "args = ['true']\nextra = -inf",
        ),
        (
            "args = ['true']\nextra = 'nan'",
            "args = ['true']\nextra = nan",
        ),
        (
            "args = ['true']\nextra = 'NaN'",
            "args = ['true']\nextra = nan",
        ),
        (
            "args = ['true']\nextra = '2026-01-01T00:00:00Z'",
            "args = ['true']\nextra = 2026-01-01T00:00:00Z",
        ),
        (
            "args = ['true']\nextra = '2026-01-01T00:00:00'",
            "args = ['true']\nextra = 2026-01-01T00:00:00",
        ),
        (
            "args = ['true']\nextra = '2026-01-01'",
            "args = ['true']\nextra = 2026-01-01",
        ),
        (
            "args = ['true']\nextra = '07:32:00'",
            "args = ['true']\nextra = 07:32:00",
        ),
        (
            "args = ['true']\nextra = { '$rimz_toml' = 'float', value = 'inf' }",
            "args = ['true']\nextra = inf",
        ),
        (
            "args = ['true']\nextra = { '$rimz_toml' = 'float', value = 'NaN' }",
            "args = ['true']\nextra = nan",
        ),
        (
            "args = ['true']\nextra = { '$rimz_toml' = 'datetime', value = '2026-01-01T00:00:00Z' }",
            "args = ['true']\nextra = 2026-01-01T00:00:00Z",
        ),
        (
            "args = ['true']\nextra = { '$rimz_toml' = 'table', value = { '$rimz_toml' = 'float', value = 'inf' } }",
            "args = ['true']\nextra = { '$rimz_toml' = 'float', value = 'inf' }",
        ),
        (
            "args = ['true']\nextra = { '$rimz_toml' = 'null', type = 'float', value = 'inf' }",
            "args = ['true']\nextra = inf",
        ),
        (
            "args = ['true']\nextra = { '$rimz_toml' = 'null', type = 'datetime', value = '2026-01-01T00:00:00Z' }",
            "args = ['true']\nextra = 2026-01-01T00:00:00Z",
        ),
    ] {
        let text = |row: &str| format!("{valid}[tasks.bad]\n{row}\ncron = '0 * * * *'\n");
        let project = project_with(&text(bad));
        let home = tempdir().expect("home");
        grant_with_roots(project.path(), home.path()).expect("grant before");
        let before = status_with_roots(project.path(), home.path()).expect("before");
        let before_digest = find_item(&before, &bad_id).current_digest.clone();
        std::fs::write(project.path().join(CONFIG_REL), text(changed)).expect("rewrite");
        let after = status_with_roots(project.path(), home.path()).expect("after");
        let after_item = find_item(&after, &bad_id);
        let after_digest = after_item.current_digest.clone();
        if before_digest == after_digest || after_item.state != ItemState::Changed {
            collisions.push(format!(
                "{bad} -> {changed} (state={}, digest={before_digest:?} vs {after_digest:?})",
                after_item.state
            ));
        }
    }
    assert_eq!(collisions, Vec::<String>::new());
}

#[test]
fn canonical_json_preserves_plain_digests_and_diffs_pre_upgrade_typed_records() {
    let config = concat!(
        "[tasks.check]\n",
        "args = [\"cargo\", \"test\"]\n",
        "cron = \"0 * * * *\"\n",
        "timeout = \"5m\"\n",
        "\n",
        "[lsp.servers.rust]\n",
        "command = [\"rust-analyzer\"]\n",
        "extensions = [\"rs\"]\n",
        "\n",
        "[accounts]\n",
        "claude = \"work\"\n",
    );
    let project = project_with(config);
    let home = tempdir().expect("home");
    let report = status_with_roots(project.path(), home.path()).expect("status");

    assert_eq!(
        find_item(&report, &ItemId::new(ItemKind::Task, "check"))
            .current_digest
            .as_deref(),
        Some("sha256:fc01db29e16f7b56bf1573e85a1a088e31ab0b64c1bcb49c2ced2c23c5260e28")
    );
    assert_eq!(
        find_item(&report, &ItemId::new(ItemKind::Lsp, "rust"))
            .current_digest
            .as_deref(),
        Some("sha256:c7b5c9fa9e3ece0760a4320c77a65f55b1066540a8e1730525bde8d1ff769b09")
    );
    assert_eq!(
        find_item(&report, &ItemId::new(ItemKind::Account, "claude"))
            .current_digest
            .as_deref(),
        Some("sha256:dd3e8955d3a5ffeb7a7d3db22f06e294f71f57f1b717e9ae0ac76566e1a317da")
    );

    let typed_config = "[tasks.typed]\nargs = ['true']\nlimit = inf\nwhen = 2026-01-01T00:00:00Z\n";
    let typed_project = project_with(typed_config);
    let typed_home = tempdir().expect("typed home");
    let typed_id = ItemId::new(ItemKind::Task, "typed");
    let ws = WorkspaceId::from_project_root(typed_project.path());
    let old_json = r#"{"args":["true"],"limit":"inf","when":"2026-01-01T00:00:00Z"}"#.to_owned();
    let old_digest = super::item::sha256_prefixed(old_json.as_bytes());
    let old_record = ItemGrantRecord {
        project_root: typed_project.path().to_path_buf(),
        item: typed_id.clone(),
        digest: old_digest,
        granted_at: Timestamp::now(),
        content: GrantedContent::Config { json: old_json },
    };
    super::store::write_item_record(typed_home.path(), &ws, &old_record)
        .expect("write pre-upgrade record");

    let upgraded = status_with_roots(typed_project.path(), typed_home.path()).expect("upgraded");
    let upgraded_item = find_item(&upgraded, &typed_id);
    assert_eq!(
        upgraded_item.state,
        ItemState::Changed,
        "pre-upgrade record holding non-finite float/datetime must re-hold once"
    );
    let Some(ItemDiff::Config { entries }) = &upgraded_item.diff else {
        panic!(
            "expected config diff on pre-upgrade record, got {:?}",
            upgraded_item.diff
        );
    };
    assert_eq!(
        entries,
        &vec![
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Changed,
                path: vec!["limit".to_owned()],
                granted: Some(serde_json::json!("\"inf\"")),
                current: Some(serde_json::json!("inf")),
            },
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Changed,
                path: vec!["when".to_owned()],
                granted: Some(serde_json::json!("\"2026-01-01T00:00:00Z\"")),
                current: Some(serde_json::json!("2026-01-01T00:00:00Z")),
            },
        ],
        "pre-upgrade diff must render re-typed fields at their TOML paths"
    );

    grant_with_roots(typed_project.path(), typed_home.path()).expect("re-grant typed");
    std::fs::write(
        typed_project.path().join(CONFIG_REL),
        "[tasks.typed]\nargs = ['true']\nlimit = -inf\nwhen = 2026-01-02T00:00:00Z\n",
    )
    .expect("edit typed");
    let edited = status_with_roots(typed_project.path(), typed_home.path()).expect("edited");
    let edited_item = find_item(&edited, &typed_id);
    assert_eq!(edited_item.state, ItemState::Changed);
    let Some(ItemDiff::Config {
        entries: new_entries,
    }) = &edited_item.diff
    else {
        panic!(
            "expected config diff on new typed record, got {:?}",
            edited_item.diff
        );
    };
    assert_eq!(
        new_entries,
        &vec![
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Changed,
                path: vec!["limit".to_owned()],
                granted: Some(serde_json::json!("inf")),
                current: Some(serde_json::json!("-inf")),
            },
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Changed,
                path: vec!["when".to_owned()],
                granted: Some(serde_json::json!("2026-01-01T00:00:00Z")),
                current: Some(serde_json::json!("2026-01-02T00:00:00Z")),
            },
        ],
        "edited typed values must diff as leaves at their TOML paths"
    );
}

#[test]
fn tagged_toml_values_diff_as_leaf_toml_values() {
    let diff_for = |before: &str, after: &str| -> Vec<SurfaceDiffEntry> {
        let project = project_with(before);
        let home = tempdir().expect("home");
        let task_id = ItemId::new(ItemKind::Task, "typed");
        grant_with_roots(project.path(), home.path()).expect("grant before");
        std::fs::write(project.path().join(CONFIG_REL), after).expect("rewrite after");
        let report = status_with_roots(project.path(), home.path()).expect("status after");
        let item = find_item(&report, &task_id);
        assert_eq!(item.state, ItemState::Changed);
        match &item.diff {
            Some(ItemDiff::Config { entries }) => entries.clone(),
            other => panic!("expected config diff, got {other:?}"),
        }
    };

    assert_eq!(
        diff_for(
            "[tasks.typed]\nargs = ['true']\n",
            "[tasks.typed]\nargs = ['true']\nat = 2026-03-04T05:06:07Z\nratio = nan\n",
        ),
        vec![
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Added,
                path: vec!["at".to_owned()],
                granted: None,
                current: Some(serde_json::json!("2026-03-04T05:06:07Z")),
            },
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Added,
                path: vec!["ratio".to_owned()],
                granted: None,
                current: Some(serde_json::json!("nan")),
            },
        ]
    );

    assert_eq!(
        diff_for(
            "[tasks.typed]\nargs = ['true']\nat = 2026-03-04T05:06:07Z\nratio = -inf\n",
            "[tasks.typed]\nargs = ['true']\n",
        ),
        vec![
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Removed,
                path: vec!["at".to_owned()],
                granted: Some(serde_json::json!("2026-03-04T05:06:07Z")),
                current: None,
            },
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Removed,
                path: vec!["ratio".to_owned()],
                granted: Some(serde_json::json!("-inf")),
                current: None,
            },
        ]
    );

    assert_eq!(
        diff_for(
            "[tasks.typed]\nargs = ['true']\nlimit = 'inf'\n",
            "[tasks.typed]\nargs = ['true']\nlimit = inf\n",
        ),
        vec![SurfaceDiffEntry {
            kind: SurfaceDiffKind::Changed,
            path: vec!["limit".to_owned()],
            granted: Some(serde_json::json!("\"inf\"")),
            current: Some(serde_json::json!("inf")),
        }]
    );

    assert_eq!(
        diff_for(
            "[tasks.typed]\nargs = ['true']\nextra = { '$rimz_toml' = 'float', value = 'inf' }\n",
            "[tasks.typed]\nargs = ['true']\nextra = inf\n",
        ),
        vec![SurfaceDiffEntry {
            kind: SurfaceDiffKind::Changed,
            path: vec!["extra".to_owned()],
            granted: Some(serde_json::json!({"$rimz_toml": "float", "value": "inf"})),
            current: Some(serde_json::json!("inf")),
        }]
    );

    assert_eq!(
        diff_for(
            "[tasks.typed]\nargs = ['true']\nnested = { a = inf }\n",
            "[tasks.typed]\nargs = ['true']\nnested = 1\n",
        ),
        vec![SurfaceDiffEntry {
            kind: SurfaceDiffKind::Changed,
            path: vec!["nested".to_owned()],
            granted: Some(serde_json::json!({"a": "inf"})),
            current: Some(serde_json::json!(1)),
        }]
    );
}

#[test]
fn base_era_mimic_table_keeps_plain_digest_and_reholds_on_typed_value() {
    for (label, mimic_toml, mimic_json, typed_toml) in [
        (
            "float",
            "[tasks.mimic]\nargs = ['true']\nextra = { '$rimz_toml' = 'float', value = 'inf' }\n",
            r#"{"args":["true"],"extra":{"$rimz_toml":"float","value":"inf"}}"#,
            "[tasks.mimic]\nargs = ['true']\nextra = inf\n",
        ),
        (
            "datetime",
            "[tasks.mimic]\nargs = ['true']\nextra = { '$rimz_toml' = 'datetime', value = '2026-01-01T00:00:00Z' }\n",
            r#"{"args":["true"],"extra":{"$rimz_toml":"datetime","value":"2026-01-01T00:00:00Z"}}"#,
            "[tasks.mimic]\nargs = ['true']\nextra = 2026-01-01T00:00:00Z\n",
        ),
    ] {
        let project = project_with(mimic_toml);
        let home = tempdir().expect("home");
        let task_id = ItemId::new(ItemKind::Task, "mimic");
        let ws = WorkspaceId::from_project_root(project.path());
        let base_digest = super::item::sha256_prefixed(mimic_json.as_bytes());
        let base_record = ItemGrantRecord {
            project_root: project.path().to_path_buf(),
            item: task_id.clone(),
            digest: base_digest.clone(),
            granted_at: Timestamp::now(),
            content: GrantedContent::Config {
                json: mimic_json.to_owned(),
            },
        };
        super::store::write_item_record(home.path(), &ws, &base_record)
            .expect("write base-era mimic record");

        let unedited = status_with_roots(project.path(), home.path()).expect("unedited status");
        let unedited_item = find_item(&unedited, &task_id);
        assert_eq!(
            unedited_item.state,
            ItemState::Granted,
            "{label}: table holding $rimz_toml key must keep its base digest without re-holding"
        );
        assert_eq!(
            unedited_item.current_digest.as_deref(),
            Some(base_digest.as_str()),
            "{label}: table holding $rimz_toml key must hash identically to base plain JSON"
        );

        std::fs::write(project.path().join(CONFIG_REL), typed_toml).expect("rewrite typed");
        let retyped = status_with_roots(project.path(), home.path()).expect("retyped status");
        let retyped_item = find_item(&retyped, &task_id);
        assert_eq!(
            retyped_item.state,
            ItemState::Changed,
            "{label}: replacing base-era mimic table with typed TOML value must re-hold"
        );
        assert_ne!(
            retyped_item.current_digest.as_deref(),
            Some(base_digest.as_str()),
            "{label}: typed TOML value digest must not collide with base-era mimic table"
        );
    }
}

#[test]
fn condition_and_fanout_task_fields_change_granted_task_item() {
    let base = "[tasks.nightly]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n";
    let task_id = ItemId::new(ItemKind::Task, "nightly");
    for (field, added, changed) in [
        ("when", "when = [\"pr=open\"]", "when = [\"ci=failed\"]"),
        ("for", "for = \"5m\"", "for = \"10m\""),
        (
            "each-worktree",
            "each-worktree = true",
            "each-worktree = false",
        ),
    ] {
        let project = project_with(base);
        let home = tempdir().expect("home");
        grant_with_roots(project.path(), home.path()).expect("grant");

        std::fs::write(project.path().join(CONFIG_REL), format!("{base}{added}\n")).expect("add");
        let changed_added = status_with_roots(project.path(), home.path()).expect("changed added");
        assert_eq!(
            find_item(&changed_added, &task_id).state,
            ItemState::Changed,
            "{field}: adding must change item"
        );

        grant_with_roots(project.path(), home.path()).expect("regrant");
        std::fs::write(
            project.path().join(CONFIG_REL),
            format!("{base}{changed}\n"),
        )
        .expect("edit");
        let changed_edited =
            status_with_roots(project.path(), home.path()).expect("changed edited");
        assert_eq!(
            find_item(&changed_edited, &task_id).state,
            ItemState::Changed,
            "{field}: editing must change item"
        );
    }
}

#[test]
fn per_item_corrupt_records_isolate_item_with_warning() {
    let dir = project_with("[accounts]\nclaude = \"work\"\n");
    let home = tempdir().expect("home");
    let ws = WorkspaceId::from_project_root(dir.path());
    let id = ItemId::new(ItemKind::Account, "claude");
    let path = item_record_path(home.path(), &ws, &id);

    write_bytes_atomically(&path, b"not valid = [toml\n").expect("write broken toml");
    let report = status_with_roots(dir.path(), home.path()).expect("broken record warns");
    assert_eq!(find_item(&report, &id).state, ItemState::New);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains(&path.display().to_string())),
        "expected warning naming {}: {:?}",
        path.display(),
        report.warnings
    );

    let corrupt = ItemGrantRecord {
        project_root: dir.path().to_path_buf(),
        item: id.clone(),
        digest: "sha256:stale".to_owned(),
        granted_at: Timestamp::now(),
        content: GrantedContent::Config {
            json: "not-json".to_owned(),
        },
    };
    write_bytes_atomically(
        &path,
        toml::to_string_pretty(&corrupt).expect("ser").as_bytes(),
    )
    .expect("write corrupt json");
    let report = status_with_roots(dir.path(), home.path()).expect("corrupt json warns");
    assert_eq!(find_item(&report, &id).state, ItemState::New);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains(&path.display().to_string())),
        "expected warning naming {}: {:?}",
        path.display(),
        report.warnings
    );
}

#[test]
fn agent_env_grants_and_holds_per_kind_independently() {
    let home = tempdir().expect("home");
    let dir = project_with(
        "[[agents]]\nname = \"claude\"\nenv = { A = \"1\" }\n\n[[agents]]\nname = \"codex\"\nenv = { B = \"2\" }\n",
    );
    grant_item_with_roots(
        dir.path(),
        home.path(),
        &ItemId::new(ItemKind::Env, "claude"),
    )
    .expect("grant claude env only");

    assert_eq!(
        agent_env_with_roots(dir.path(), home.path(), "claude").expect("granted kind applies"),
        AgentEnv::Apply(BTreeMap::from([("A".to_owned(), "1".to_owned())]))
    );
    assert!(
        !matches!(
            agent_env_with_roots(dir.path(), home.path(), "codex").expect("ungranted kind held"),
            AgentEnv::Apply(_) | AgentEnv::Unconfigured
        ),
        "ungranted codex env must remain held"
    );
    assert_eq!(
        agent_env_with_roots(dir.path(), home.path(), "pi").expect("unconfigured kind"),
        AgentEnv::Unconfigured
    );
}

#[test]
fn agent_env_merges_and_gates_per_kind() {
    let home = tempdir().expect("home");
    let empty = tempdir().expect("empty");
    assert_eq!(
        agent_env_with_roots(empty.path(), home.path(), "claude").expect("env"),
        AgentEnv::Unconfigured
    );

    let dir = project_with(
        "[[agents]]\nname = \"claude\"\nenv = { A = \"1\", B = \"1\" }\n\n[[agents]]\nname = \"claude\"\nenv = { B = \"2\" }\n",
    );
    assert_eq!(
        agent_env_with_roots(dir.path(), home.path(), "claude").expect("blocked"),
        AgentEnv::Held(HeldItemRefusal::direct(
            ItemId::new(ItemKind::Env, "claude"),
            ItemState::New,
            None,
            Some(dir.path().to_path_buf()),
        ))
    );
    assert_eq!(
        agent_env_with_roots(dir.path(), home.path(), "codex").expect("other kind"),
        AgentEnv::Unconfigured
    );

    grant_with_roots(dir.path(), home.path()).expect("grant");
    assert_eq!(
        agent_env_with_roots(dir.path(), home.path(), "claude").expect("applied"),
        AgentEnv::Apply(BTreeMap::from([
            ("A".to_owned(), "1".to_owned()),
            ("B".to_owned(), "2".to_owned()),
        ]))
    );

    std::fs::write(
        dir.path().join(CONFIG_REL),
        "[[agents]]\nname = \"claude\"\nenv = { A = \"1\", B = \"3\" }\n",
    )
    .expect("edit");
    assert_eq!(
        agent_env_with_roots(dir.path(), home.path(), "claude").expect("changed"),
        AgentEnv::Held(HeldItemRefusal::direct(
            ItemId::new(ItemKind::Env, "claude"),
            ItemState::Changed,
            None,
            Some(dir.path().to_path_buf()),
        ))
    );

    std::fs::write(dir.path().join(CONFIG_REL), "[unparseable").expect("corrupt config");
    assert!(
        matches!(
            agent_env_with_roots(dir.path(), home.path(), "claude")
                .expect("granted kind unreadable"),
            AgentEnv::Held(refusal) if refusal.state() == ItemState::Unreadable
        ),
        "previously granted env kind must stay held when config.toml is unreadable"
    );
    assert_eq!(
        agent_env_with_roots(dir.path(), home.path(), "codex").expect("ungranted kind unaffected"),
        AgentEnv::Unconfigured
    );
}

#[test]
fn malformed_agents_marks_env_scope_unreadable_and_preserves_grant() {
    #[derive(Debug, PartialEq, Eq)]
    struct Observed {
        input: &'static str,
        status_state: ItemState,
        status_reason: Option<String>,
        warnings: Vec<String>,
        snapshot_unreadable_scope: Option<String>,
        snapshot_item: Option<RepoItemStatus>,
        claude_env: AgentEnv,
        codex_env: AgentEnv,
        selector_grant_err: String,
        record_preserved_after_grant: bool,
        post_grant_state: Option<ItemState>,
        restored_state: Option<ItemState>,
    }

    let valid_config = "[[agents]]\nname = \"claude\"\nenv = { A = \"1\" }\n";
    let env_id = ItemId::new(ItemKind::Env, "claude");
    let mut actual = Vec::new();
    let mut expected = Vec::new();

    for input in ["agents = \"bad\"\n", "agents = 123\n"] {
        let dir = project_with(valid_config);
        let home = tempdir().expect("home");
        let ws = WorkspaceId::from_project_root(dir.path());
        let config_path = dir.path().join(CONFIG_REL);
        let record_path = item_record_path(home.path(), &ws, &env_id);

        grant_with_roots(dir.path(), home.path()).expect("initial grant");
        assert!(record_path.exists(), "initial env grant must exist");

        write_bytes_atomically(&config_path, input.as_bytes()).expect("write malformed agents");
        let expected_reason = format!(
            "{}: invalid type for `agents`: expected an array or table",
            display_path(&config_path)
        );
        let expected_refusal = HeldItemRefusal::direct(
            env_id.clone(),
            ItemState::Unreadable,
            Some(expected_reason.clone()),
            Some(dir.path().to_path_buf()),
        );

        let report = status_with_roots(dir.path(), home.path()).expect("status");
        let item = find_item(&report, &env_id);
        let snap = project_snapshot_with_roots(dir.path(), home.path()).expect("snapshot");
        let claude_env =
            agent_env_with_roots(dir.path(), home.path(), "claude").expect("claude env");
        let codex_env = agent_env_with_roots(dir.path(), home.path(), "codex").expect("codex env");
        let selector_grant_err = grant_item_with_roots(dir.path(), home.path(), &env_id)
            .expect_err("granting unreadable env item must fail")
            .to_string();

        let after_grant = grant_with_roots(dir.path(), home.path()).expect("grant all");
        let record_preserved_after_grant = record_path.exists();
        let post_grant_state = after_grant
            .items
            .iter()
            .find(|entry| entry.id == env_id)
            .map(|entry| entry.state);

        write_bytes_atomically(&config_path, valid_config.as_bytes()).expect("restore config");
        let restored = status_with_roots(dir.path(), home.path()).expect("status after restore");
        let restored_state = restored
            .items
            .iter()
            .find(|entry| entry.id == env_id)
            .map(|entry| entry.state);

        actual.push(Observed {
            input,
            status_state: item.state,
            status_reason: item.reason.clone(),
            warnings: report.warnings,
            snapshot_unreadable_scope: snap.unreadable_scopes.get(&ItemKind::Env).cloned(),
            snapshot_item: snap.items.get(&env_id).cloned(),
            claude_env,
            codex_env,
            selector_grant_err,
            record_preserved_after_grant,
            post_grant_state,
            restored_state,
        });
        expected.push(Observed {
            input,
            status_state: ItemState::Unreadable,
            status_reason: Some(expected_reason.clone()),
            warnings: vec![expected_reason.clone()],
            snapshot_unreadable_scope: Some(expected_reason.clone()),
            snapshot_item: Some(RepoItemStatus::Held(expected_refusal.clone())),
            claude_env: AgentEnv::Held(expected_refusal),
            codex_env: AgentEnv::Unconfigured,
            selector_grant_err: format!(
                "item `env:claude` is unreadable and cannot be granted until readable: {expected_reason}"
            ),
            record_preserved_after_grant: true,
            post_grant_state: Some(ItemState::Unreadable),
            restored_state: Some(ItemState::Granted),
        });
    }

    assert_eq!(actual, expected);
}

#[test]
fn table_shaped_agents_removes_env_item_without_unreadable_scope() {
    let dir = project_with("[[agents]]\nname = \"claude\"\nenv = { A = \"1\" }\n");
    let home = tempdir().expect("home");
    let ws = WorkspaceId::from_project_root(dir.path());
    let env_id = ItemId::new(ItemKind::Env, "claude");
    let config_path = dir.path().join(CONFIG_REL);
    let record_path = item_record_path(home.path(), &ws, &env_id);

    grant_with_roots(dir.path(), home.path()).expect("initial grant");
    assert!(record_path.exists(), "initial env grant must exist");

    write_bytes_atomically(&config_path, b"[agents]\nplacement = 'pane'\n")
        .expect("write table-shaped agents");

    let report = status_with_roots(dir.path(), home.path()).expect("status");
    let item = find_item(&report, &env_id);
    assert_eq!(item.state, ItemState::Removed, "{item:?}");
    assert_eq!(item.reason, None, "{item:?}");
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    let snap = project_snapshot_with_roots(dir.path(), home.path()).expect("snapshot");
    assert!(
        !snap.unreadable_scopes.contains_key(&ItemKind::Env),
        "{:?}",
        snap.unreadable_scopes
    );
    assert!(!snap.items.contains_key(&env_id), "{:?}", snap.items);
    assert_eq!(
        agent_env_with_roots(dir.path(), home.path(), "claude").expect("claude env"),
        AgentEnv::Unconfigured
    );

    let after_grant = grant_with_roots(dir.path(), home.path()).expect("grant clears removed");
    assert!(
        !record_path.exists(),
        "removed env record must be deleted by next grant"
    );
    assert!(after_grant.items.is_empty(), "{:?}", after_grant.items);
    assert_eq!(
        after_grant.granted_items.len(),
        1,
        "{:?}",
        after_grant.granted_items
    );
    assert_eq!(after_grant.granted_items[0].id, env_id);
    assert_eq!(after_grant.granted_items[0].state, ItemState::Removed);
}

#[test]
fn project_accounts_gate_per_provider_and_ignore_machine_only_tables() {
    let home = tempdir().expect("home");
    let dir = project_with(
        "[accounts]\nclaude = \"work\"\ncodex = \"team\"\n\n[accounts.capacity.codex]\nlimit = 10\n",
    );
    let report = status_with_roots(dir.path(), home.path()).expect("status");
    assert_eq!(report.items.len(), 2);

    let initial = project_logins_with_roots(dir.path(), home.path()).expect("initial");
    assert!(matches!(
        initial.entries.get(&AgentKind::new_unchecked("claude")),
        Some(ProjectLoginEntry::Held(refusal)) if refusal.state() == ItemState::New
    ));
    assert!(matches!(
        initial.entries.get(&AgentKind::new_unchecked("codex")),
        Some(ProjectLoginEntry::Held(refusal)) if refusal.state() == ItemState::New
    ));

    grant_item_with_roots(
        dir.path(),
        home.path(),
        &ItemId::new(ItemKind::Account, "claude"),
    )
    .expect("grant claude account only");
    let partial = project_logins_with_roots(dir.path(), home.path()).expect("partial");
    assert_eq!(
        partial.applied(&AgentKind::new_unchecked("claude")),
        Some(&"work".parse().expect("login name"))
    );
    assert!(matches!(
        partial.entries.get(&AgentKind::new_unchecked("codex")),
        Some(ProjectLoginEntry::Held(refusal)) if refusal.state() == ItemState::New
    ));

    let invalid = project_with("[accounts]\nclaude = \"Work Laptop\"\n");
    let invalid_logins =
        project_logins_with_roots(invalid.path(), home.path()).expect("invalid entry isolated");
    assert!(matches!(
        invalid_logins
            .entries
            .get(&AgentKind::new_unchecked("claude")),
        Some(ProjectLoginEntry::Invalid { .. })
    ));

    std::fs::write(dir.path().join(CONFIG_REL), "[unparseable").expect("corrupt config");
    let unreadable = project_logins_with_roots(dir.path(), home.path()).expect("unreadable config");
    assert!(unreadable.warning.is_some());
    assert!(matches!(
        unreadable.entries.get(&AgentKind::new_unchecked("claude")),
        Some(ProjectLoginEntry::Held(refusal)) if refusal.state() == ItemState::Unreadable
    ));
    assert!(
        !unreadable
            .entries
            .contains_key(&AgentKind::new_unchecked("codex"))
    );
}

#[test]
fn surface_diff_reports_added_removed_changed_and_equal() {
    assert_eq!(
        config_value_diff(
            &serde_json::json!({"env": {}}),
            &serde_json::json!({"env": {"FOO": "1"}}),
        ),
        vec![SurfaceDiffEntry {
            kind: SurfaceDiffKind::Added,
            path: vec!["env".to_owned(), "FOO".to_owned()],
            granted: None,
            current: Some(serde_json::json!("1")),
        }]
    );
    assert_eq!(
        config_value_diff(
            &serde_json::json!({"env": {"FOO": "1"}}),
            &serde_json::json!({"env": {}}),
        ),
        vec![SurfaceDiffEntry {
            kind: SurfaceDiffKind::Removed,
            path: vec!["env".to_owned(), "FOO".to_owned()],
            granted: Some(serde_json::json!("1")),
            current: None,
        }]
    );
    assert_eq!(
        config_value_diff(
            &serde_json::json!({"args": ["a"]}),
            &serde_json::json!({"args": ["b"]}),
        ),
        vec![SurfaceDiffEntry {
            kind: SurfaceDiffKind::Changed,
            path: vec!["args".to_owned(), "[0]".to_owned()],
            granted: Some(serde_json::json!("a")),
            current: Some(serde_json::json!("b")),
        }]
    );
    let same = serde_json::json!({"args": ["a"]});
    assert!(config_value_diff(&same, &same).is_empty());
}

#[test]
fn workflow_only_project_lifecycle_text_diff_and_d3_binary_or_large_cap() {
    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 'v1';\n",
    );
    let helper = write_workflow_file(
        project.path(),
        "ship",
        "lib/helper.js",
        "export const v = 1;\n",
    );
    let bin_path = project.path().join(".rimz/workflows/ship/assets/blob.bin");
    std::fs::create_dir_all(bin_path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&bin_path, [0xffu8, 0x00, 0xfe, 0x01]).expect("write binary");

    let large_path = project.path().join(".rimz/workflows/ship/assets/large.txt");
    let large_v1 = "a".repeat(MAX_STORED_TEXT_BYTES + 128);
    std::fs::write(&large_path, &large_v1).expect("write large");

    let wf_id = ItemId::new(ItemKind::Workflow, "ship");
    let initial = status_with_roots(project.path(), home.path()).expect("status");
    assert_eq!(find_item(&initial, &wf_id).state, ItemState::New);
    assert_eq!(initial.workflows, vec!["ship".to_owned()]);

    let offer = birth_prompt_with_roots(project.path(), home.path())
        .expect("birth")
        .expect("offer");
    assert_eq!(offer.item_ids(), vec![wf_id.clone()]);
    dismiss_birth_prompt_offer_with_roots(project.path(), home.path(), &offer).expect("dismiss");
    assert!(!birth_prompt_due(project.path(), home.path()));

    let granted = grant_with_roots(project.path(), home.path()).expect("grant");
    assert_eq!(find_item(&granted, &wf_id).state, ItemState::Granted);
    let ws = WorkspaceId::from_project_root(project.path());
    let super::store::RecordRead::Valid(record) =
        read_item_record(&item_record_path(home.path(), &ws, &wf_id)).expect("read record")
    else {
        panic!("record exists");
    };
    let GrantedContent::Workflow { files } = &record.content else {
        panic!("expected workflow content");
    };
    assert_eq!(
        files["lib/helper.js"].text.as_deref(),
        Some("export const v = 1;\n")
    );
    assert!(files["assets/blob.bin"].text.is_none());
    assert!(files["assets/large.txt"].text.is_none());

    std::fs::write(&helper, "export const v = 2;\n").expect("edit helper");
    std::fs::write(&bin_path, [0xffu8, 0x00, 0xfe, 0x02]).expect("edit binary");
    let large_v2 = "b".repeat(MAX_STORED_TEXT_BYTES + 128);
    std::fs::write(&large_path, &large_v2).expect("edit large");

    let changed = status_with_roots(project.path(), home.path()).expect("changed");
    let wf_report = find_item(&changed, &wf_id);
    assert_eq!(wf_report.state, ItemState::Changed);
    let Some(ItemDiff::Workflow { files: diff_files }) = &wf_report.diff else {
        panic!("expected workflow diff, got {:?}", wf_report.diff);
    };
    assert!(diff_files.iter().any(|f| {
        f.path == "lib/helper.js"
            && f.change == SurfaceDiffKind::Changed
            && f.granted.as_deref() == Some("export const v = 1;\n")
            && f.current.as_deref() == Some("export const v = 2;\n")
    }));
    for path in ["assets/blob.bin", "assets/large.txt"] {
        assert!(
            diff_files.iter().any(|f| {
                f.path == path
                    && f.change == SurfaceDiffKind::Changed
                    && f.note.as_deref() == Some(BINARY_OR_LARGE_CHANGED)
            }),
            "missing D3 note for {path}: {diff_files:?}"
        );
    }

    grant_with_roots(project.path(), home.path()).expect("regrant");
    std::fs::remove_dir_all(project.path().join(".rimz/workflows/ship")).expect("remove");
    let removed = status_with_roots(project.path(), home.path()).expect("removed");
    assert_eq!(find_item(&removed, &wf_id).state, ItemState::Removed);
    let cleaned = grant_with_roots(project.path(), home.path()).expect("cleanup");
    assert!(cleaned.items.is_empty());
}

#[test]
fn repo_workflow_claim_rule_skips_non_claiming_dot_and_non_utf8_folders() {
    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    write_workflow_file(project.path(), "script", "workflow.js", "");
    write_workflow_file(
        project.path(),
        "legacy",
        "workflow.toml",
        "name = 'legacy'\n",
    );
    write_workflow_file(project.path(), "notes", "README.md", "not a workflow");
    write_workflow_file(project.path(), ".draft", "workflow.js", "");
    std::fs::write(project.path().join(".rimz/workflows/plain.js"), "").expect("write file");
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let bad_dir = project
            .path()
            .join(".rimz/workflows")
            .join(OsString::from_vec(vec![b'b', b'a', b'd', 0xff]));
        std::fs::create_dir_all(&bad_dir).expect("mkdir non-utf8");
        std::fs::write(bad_dir.join("workflow.js"), "").expect("write");
    }

    let listed =
        repo_workflow_scan_with_roots(project.path(), home.path()).expect("repo workflows");
    assert_eq!(
        listed.entries.keys().cloned().collect::<Vec<_>>(),
        vec!["legacy", "script"]
    );
    assert!(listed.entries.values().all(|entry| matches!(
        entry,
        RepoWorkflowEntry::Held(refusal) if refusal.state() == ItemState::New
    )));
}

#[cfg(unix)]
#[test]
fn repo_workflow_walk_follows_in_folder_symlinks_and_hashes_mode_and_fifo() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::mpsc;
    use std::time::Duration;

    let outer = tempdir().expect("outer");
    let project = outer.path().join("repo");
    let home = tempdir().expect("home");
    let outside_file = outer.path().join("secret.txt");
    let outside_alt = outer.path().join("other.txt");
    std::fs::write(&outside_file, "outside-a").expect("outside");
    std::fs::write(&outside_alt, "outside-b").expect("outside alt");

    write_workflow_file(&project, "ship", "workflow.js", "export default () => 1;\n");
    let real = write_workflow_file(&project, "ship", "lib/real.js", "v1");
    write_workflow_file(&project, "ship", "lib/real_copy.js", "v1");
    let helper = write_workflow_file(&project, "ship", "bin/run.sh", "#!/bin/sh\necho hi\n");
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o644)).expect("chmod");

    let wf = project.join(".rimz/workflows/ship");
    symlink("lib/real.js", wf.join("alias.js")).expect("alias");
    symlink(".", wf.join("self_dir")).expect("cycle");
    symlink(&outside_file, wf.join("escape.js")).expect("outside link");
    nix::unistd::mkfifo(
        &wf.join("pipe"),
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .expect("mkfifo");
    symlink("pipe", wf.join("pipe_link")).expect("fifo link");

    let name_ff = OsString::from_vec(vec![b'f', 0xff, b'.', b'j', b's']);
    let name_fe = OsString::from_vec(vec![b'f', 0xfe, b'.', b'j', b's']);
    std::fs::write(wf.join(&name_ff), "one").expect("ff");
    std::fs::write(wf.join(&name_fe), "two").expect("fe");

    let p_clone = project.clone();
    let h_clone = home.path().to_path_buf();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(grant_with_roots(&p_clone, &h_clone));
    });
    let granted = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("must not hang on FIFO")
        .expect("grant");
    let wf_id = ItemId::new(ItemKind::Workflow, "ship");
    assert_eq!(find_item(&granted, &wf_id).state, ItemState::Granted);
    let ws = WorkspaceId::from_project_root(&project);
    let super::store::RecordRead::Valid(record) =
        read_item_record(&item_record_path(home.path(), &ws, &wf_id)).expect("read")
    else {
        panic!("record");
    };
    let GrantedContent::Workflow { files } = &record.content else {
        panic!("expected workflow content");
    };
    assert_eq!(files["pipe"].digest, "special:fifo");
    assert_eq!(files["pipe_link"].digest, "symlink-special:fifo:pipe");
    assert_eq!(files["self_dir"].digest, "symlink-dir:.");

    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).expect("chmod +x");
    let exec_changed = status_with_roots(&project, home.path()).expect("status");
    assert_eq!(find_item(&exec_changed, &wf_id).state, ItemState::Changed);
    grant_with_roots(&project, home.path()).expect("regrant");

    std::fs::write(&real, "v2").expect("edit real");
    assert_eq!(
        find_item(
            &status_with_roots(&project, home.path()).expect("s"),
            &wf_id
        )
        .state,
        ItemState::Changed
    );
    grant_with_roots(&project, home.path()).expect("regrant");

    std::fs::remove_file(wf.join("escape.js")).expect("unlink");
    symlink(&outside_alt, wf.join("escape.js")).expect("repoint");
    assert_eq!(
        find_item(
            &status_with_roots(&project, home.path()).expect("s"),
            &wf_id
        )
        .state,
        ItemState::Changed
    );
}

#[test]
fn definitions_only_project_lifecycle_and_text_diff() {
    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    let coder = write_definition_file(
        project.path(),
        "agents/coder.md",
        "---\ndescription: Coder\nharness: claude\n---\nLine one.\n",
    );
    write_definition_file(project.path(), "traits/concise.md", "Be concise.\n");

    let coder_id = ItemId::new(ItemKind::Agent, "coder");
    let trait_id = ItemId::new(ItemKind::Trait, "concise");

    let initial = status_with_roots(project.path(), home.path()).expect("status");
    assert_eq!(
        initial.definitions,
        vec!["agents/coder.md".to_owned(), "traits/concise.md".to_owned()]
    );
    assert_eq!(find_item(&initial, &coder_id).state, ItemState::New);
    assert_eq!(find_item(&initial, &trait_id).state, ItemState::New);

    grant_with_roots(project.path(), home.path()).expect("grant");
    assert!(is_item_granted_with_roots(project.path(), home.path(), &coder_id).expect("coder"));
    assert!(is_item_granted_with_roots(project.path(), home.path(), &trait_id).expect("trait"));

    std::fs::write(
        &coder,
        "---\ndescription: Coder\nharness: claude\n---\nLine two.\n",
    )
    .expect("edit coder");
    let changed = status_with_roots(project.path(), home.path()).expect("changed");
    assert_eq!(find_item(&changed, &trait_id).state, ItemState::Granted);
    let coder_report = find_item(&changed, &coder_id);
    assert_eq!(coder_report.state, ItemState::Changed);
    let Some(ItemDiff::Text {
        granted,
        current,
        note,
    }) = &coder_report.diff
    else {
        panic!("expected text diff, got {:?}", coder_report.diff);
    };
    assert!(granted.contains("Line one.") && current.contains("Line two."));
    assert_eq!(note, &None);
    let plain_json = serde_json::to_value(&coder_report.diff).expect("plain text diff json");
    assert!(
        plain_json.get("note").is_none(),
        "plain text edit must omit note field: {plain_json}"
    );

    let home_status =
        status_with_roots(project.path(), &project.path().join(".rimz")).expect("home status");
    assert!(home_status.items.is_empty());
}

#[cfg(unix)]
#[test]
fn definition_diff_reports_simultaneous_text_mode_and_symlink_changes() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    let coder = write_definition_file(
        project.path(),
        "agents/coder.md",
        "---\ndescription: Coder\nharness: claude\n---\nLine one.\n",
    );
    let alt_exec = write_definition_file(
        project.path(),
        "traits/alt_exec.md",
        "---\ndescription: Coder\nharness: claude\n---\nLine symlink.\n",
    );
    std::fs::set_permissions(&alt_exec, std::fs::Permissions::from_mode(0o755))
        .expect("chmod alt_exec");
    write_definition_file(
        project.path(),
        "traits/alt_plain.md",
        "---\ndescription: Coder\nharness: claude\n---\nLine symlink.\n",
    );
    let large_path = write_definition_file(
        project.path(),
        "agents/large.md",
        &format!(
            "---\ndescription: Large\nharness: claude\n---\n{}\n",
            "a".repeat(MAX_STORED_TEXT_BYTES + 256)
        ),
    );

    let coder_id = ItemId::new(ItemKind::Agent, "coder");
    let large_id = ItemId::new(ItemKind::Agent, "large");
    grant_with_roots(project.path(), home.path()).expect("initial grant");

    let mut failures = Vec::new();

    std::fs::write(
        &coder,
        "---\ndescription: Coder\nharness: claude\n---\nLine two.\n",
    )
    .expect("edit text");
    std::fs::set_permissions(&coder, std::fs::Permissions::from_mode(0o755)).expect("chmod +x");
    let text_and_mode = status_with_roots(project.path(), home.path()).expect("text+mode");
    let text_and_mode_json =
        serde_json::to_value(find_item(&text_and_mode, &coder_id).diff.as_ref()).expect("json");
    if text_and_mode_json["kind"] != "text"
        || !text_and_mode_json["note"]
            .as_str()
            .is_some_and(|n| n.contains("file mode changed: file -> file+x"))
    {
        failures.push(format!("text+mode: {text_and_mode_json}"));
    }

    std::fs::set_permissions(&coder, std::fs::Permissions::from_mode(0o644)).expect("chmod -x");
    grant_with_roots(project.path(), home.path()).expect("regrant plain");

    std::fs::remove_file(&coder).expect("unlink coder");
    symlink("../traits/alt_exec.md", &coder).expect("symlink to exec target");
    let text_link_mode = status_with_roots(project.path(), home.path()).expect("text+link+mode");
    let text_link_mode_json =
        serde_json::to_value(find_item(&text_link_mode, &coder_id).diff.as_ref()).expect("json");
    let tlm_note = text_link_mode_json["note"].as_str().unwrap_or("");
    if text_link_mode_json["kind"] != "text"
        || !tlm_note.contains("symlink target changed: (regular file) -> ../traits/alt_exec.md")
        || !tlm_note.contains("file mode changed: file -> symlink-file+x")
    {
        failures.push(format!("text+link+mode: {text_link_mode_json}"));
    }

    grant_with_roots(project.path(), home.path()).expect("regrant symlink+x");

    std::fs::remove_file(&coder).expect("unlink symlink");
    symlink("../traits/alt_plain.md", &coder).expect("repoint symlink to non-exec same text");
    let link_and_mode = status_with_roots(project.path(), home.path()).expect("link+mode");
    let link_and_mode_json =
        serde_json::to_value(find_item(&link_and_mode, &coder_id).diff.as_ref()).expect("json");
    let lm_detail = link_and_mode_json["detail"].as_str().unwrap_or("");
    if link_and_mode_json["kind"] != "message"
        || !lm_detail
            .contains("symlink target changed: ../traits/alt_exec.md -> ../traits/alt_plain.md")
        || !lm_detail.contains("file mode changed: symlink-file+x -> symlink-file")
    {
        failures.push(format!("link+mode: {link_and_mode_json}"));
    }

    std::fs::set_permissions(&large_path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod large +x");
    let large_mode_only = status_with_roots(project.path(), home.path()).expect("large mode only");
    let large_mode_json =
        serde_json::to_value(find_item(&large_mode_only, &large_id).diff.as_ref()).expect("json");
    if large_mode_json["kind"] != "message"
        || large_mode_json["detail"].as_str() != Some("file mode changed: file -> file+x")
    {
        failures.push(format!("large mode only: {large_mode_json}"));
    }

    grant_with_roots(project.path(), home.path()).expect("regrant large +x");
    std::fs::write(
        &large_path,
        format!(
            "---\ndescription: Large\nharness: claude\n---\n{}\n",
            "b".repeat(MAX_STORED_TEXT_BYTES + 256)
        ),
    )
    .expect("edit large bytes");
    std::fs::set_permissions(&large_path, std::fs::Permissions::from_mode(0o644))
        .expect("chmod large -x");
    let large_bytes_and_mode =
        status_with_roots(project.path(), home.path()).expect("large bytes+mode");
    let large_bm_json =
        serde_json::to_value(find_item(&large_bytes_and_mode, &large_id).diff.as_ref())
            .expect("json");
    let lbm_detail = large_bm_json["detail"].as_str().unwrap_or("");
    if large_bm_json["kind"] != "message"
        || !lbm_detail.contains(BINARY_OR_LARGE_CHANGED)
        || !lbm_detail.contains("file mode changed: file+x -> file")
    {
        failures.push(format!("large bytes+mode: {large_bm_json}"));
    }

    assert_eq!(failures, Vec::<String>::new());
}

#[cfg(unix)]
#[test]
fn definition_diff_reports_repoint_between_non_utf8_symlink_targets() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::symlink;

    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    let body = "---\ndescription: Coder\nharness: claude\n---\nSame text.\n";
    let coder = write_definition_file(project.path(), "agents/coder.md", body);
    let shared = project.path().join(".rimz/shared");
    std::fs::create_dir_all(&shared).expect("mkdir shared");
    for byte in [0xff, 0xfe] {
        let name = OsString::from_vec(vec![b'a', byte, b'.', b'm', b'd']);
        std::fs::write(shared.join(name), body).expect("write non-UTF-8 target");
    }
    let target = |byte: u8| {
        PathBuf::from(OsString::from_vec(
            [b"../shared/a".as_slice(), &[byte], b".md"].concat(),
        ))
    };
    std::fs::remove_file(&coder).expect("unlink coder");
    symlink(target(0xff), &coder).expect("symlink to a\\xff");
    grant_with_roots(project.path(), home.path()).expect("grant first target");

    std::fs::remove_file(&coder).expect("unlink symlink");
    symlink(target(0xfe), &coder).expect("repoint to a\\xfe");
    let report = status_with_roots(project.path(), home.path()).expect("status");
    let coder_item = find_item(&report, &ItemId::new(ItemKind::Agent, "coder"));
    let diff_json = serde_json::to_value(coder_item.diff.as_ref()).expect("json");
    let old_hex = hex::encode(target(0xff).as_os_str().as_encoded_bytes());
    let new_hex = hex::encode(target(0xfe).as_os_str().as_encoded_bytes());
    let detail = diff_json["detail"].as_str().unwrap_or("");
    assert!(
        diff_json["kind"] == "message"
            && detail.contains("symlink target changed:")
            && detail.contains(&format!("(bytes {old_hex})"))
            && detail.contains(&format!("(bytes {new_hex})")),
        "unexpected diff: {diff_json}"
    );
}

#[cfg(unix)]
#[test]
fn repo_definitions_and_workflows_contain_symlinks_without_reading_outside() {
    use std::os::unix::fs::symlink;

    let outer = tempdir().expect("outer");
    let project = outer.path().join("repo");
    let home = tempdir().expect("home");
    let outside = outer.path().join("outside.md");
    std::fs::write(&outside, "outside-v1").expect("outside");

    let real = write_definition_file(&project, "traits/real.md", "v1\n");
    write_definition_file(&project, "traits/real_copy.md", "v1\n");
    std::fs::create_dir_all(project.join(".rimz/agents")).expect("mkdir");
    symlink("../traits/real.md", project.join(".rimz/agents/alias.md")).expect("in-rimz link");
    symlink(&outside, project.join(".rimz/agents/escape.md")).expect("outside link");

    let granted = grant_with_roots(&project, home.path()).expect("grant");
    let alias_id = ItemId::new(ItemKind::Agent, "alias");
    assert_eq!(find_item(&granted, &alias_id).state, ItemState::Granted);
    assert!(is_item_granted_with_roots(&project, home.path(), &alias_id).expect("alias granted"));
    assert!(
        granted
            .warnings
            .iter()
            .any(|w| w.contains("escape.md") && w.contains("links to")),
        "{:?}",
        granted.warnings
    );

    std::fs::write(&outside, "outside-v2").expect("edit outside");
    let after_outside = status_with_roots(&project, home.path()).expect("status");
    assert!(
        after_outside
            .items
            .iter()
            .all(|item| item.state == ItemState::Granted)
    );

    std::fs::write(&real, "v2\n").expect("edit real");
    let stale = status_with_roots(&project, home.path()).expect("stale");
    assert_eq!(find_item(&stale, &alias_id).state, ItemState::Changed);
    grant_with_roots(&project, home.path()).expect("regrant");

    std::fs::remove_file(project.join(".rimz/agents/alias.md")).expect("unlink");
    symlink(
        "../traits/real_copy.md",
        project.join(".rimz/agents/alias.md"),
    )
    .expect("repoint");
    let repointed = status_with_roots(&project, home.path()).expect("repointed");
    assert_eq!(find_item(&repointed, &alias_id).state, ItemState::Changed);
}

#[cfg(unix)]
#[test]
fn t10_unreadable_config_workflows_and_definitions_isolate_scope_with_root_safe_fixtures() {
    use std::os::unix::fs::symlink;

    let home = tempdir().expect("home");

    let config_dir_project = tempdir().expect("config eisdir");
    std::fs::create_dir_all(config_dir_project.path().join(".rimz/config.toml")).expect("mkdir");
    write_definition_file(
        config_dir_project.path(),
        "agents/good.md",
        "---\ndescription: Good\nharness: claude\n---\nGood.\n",
    );
    let good_agent = ItemId::new(ItemKind::Agent, "good");
    let report = status_with_roots(config_dir_project.path(), home.path())
        .expect("EISDIR config.toml must not return TrustErr");
    assert_eq!(find_item(&report, &good_agent).state, ItemState::New);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains(".rimz/config.toml")),
        "{:?}",
        report.warnings
    );
    grant_item_with_roots(config_dir_project.path(), home.path(), &good_agent)
        .expect("sibling definition grants while config.toml is EISDIR");
    assert!(
        is_item_granted_with_roots(config_dir_project.path(), home.path(), &good_agent)
            .expect("granted")
    );

    let bad_toml_project = project_with("[tasks.broken\nnot valid toml\n");
    write_workflow_file(
        bad_toml_project.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );
    let wf_ship = ItemId::new(ItemKind::Workflow, "ship");
    let bad_report = status_with_roots(bad_toml_project.path(), home.path())
        .expect("invalid TOML config.toml must not return TrustErr");
    assert_eq!(find_item(&bad_report, &wf_ship).state, ItemState::New);
    assert!(
        bad_report
            .warnings
            .iter()
            .any(|w| w.contains(".rimz/config.toml")),
        "{:?}",
        bad_report.warnings
    );
    grant_item_with_roots(bad_toml_project.path(), home.path(), &wf_ship)
        .expect("sibling workflow grants while config.toml has invalid TOML");

    let wf_enotdir =
        project_with("[tasks.ok]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n");
    std::fs::write(wf_enotdir.path().join(".rimz/workflows"), "not a directory").expect("write");
    let task_ok = ItemId::new(ItemKind::Task, "ok");
    let wf_report = status_with_roots(wf_enotdir.path(), home.path())
        .expect("ENOTDIR .rimz/workflows must not return TrustErr");
    assert_eq!(find_item(&wf_report, &task_ok).state, ItemState::New);
    assert!(
        wf_report
            .warnings
            .iter()
            .any(|w| w.contains(".rimz/workflows")),
        "{:?}",
        wf_report.warnings
    );
    grant_item_with_roots(wf_enotdir.path(), home.path(), &task_ok)
        .expect("sibling config item grants while .rimz/workflows is ENOTDIR");

    let eloop_project = tempdir().expect("eloop");
    write_definition_file(
        eloop_project.path(),
        "agents/good.md",
        "---\ndescription: Good\nharness: claude\n---\nGood.\n",
    );
    let broken_wf = eloop_project.path().join(".rimz/workflows/broken");
    std::fs::create_dir_all(&broken_wf).expect("mkdir broken wf");
    symlink("workflow.js", broken_wf.join("workflow.js")).expect("eloop workflow.js");
    write_workflow_file(
        eloop_project.path(),
        "sibling",
        "workflow.js",
        "export default () => 1;\n",
    );
    let broken_id = ItemId::new(ItemKind::Workflow, "broken");
    let sibling_id = ItemId::new(ItemKind::Workflow, "sibling");

    let eloop_report = status_with_roots(eloop_project.path(), home.path()).expect("status");
    assert_eq!(
        find_item(&eloop_report, &broken_id).state,
        ItemState::Unreadable
    );
    assert_eq!(find_item(&eloop_report, &sibling_id).state, ItemState::New);
    assert!(matches!(
        grant_item_with_roots(eloop_project.path(), home.path(), &broken_id),
        Err(TrustErr::UnreadableItem { .. })
    ));

    let after_grant_all = grant_with_roots(eloop_project.path(), home.path()).expect("grant all");
    assert_eq!(
        find_item(&after_grant_all, &good_agent).state,
        ItemState::Granted
    );
    assert_eq!(
        find_item(&after_grant_all, &sibling_id).state,
        ItemState::Granted
    );
    assert_eq!(
        find_item(&after_grant_all, &broken_id).state,
        ItemState::Unreadable
    );
    assert!(
        !is_item_granted_with_roots(eloop_project.path(), home.path(), &broken_id)
            .expect("broken never granted")
    );
}

#[test]
fn trust_io_error_escapes_control_characters_in_path() {
    let err = TrustErr::Io {
        path: PathBuf::from("/tmp/repo\x1b[31m\nfake"),
        source: std::io::Error::other("boom"),
    };
    let rendered = err.to_string();
    assert!(
        !rendered.contains('\x1b') && !rendered.contains('\n'),
        "{rendered:?}"
    );
    assert!(
        rendered.contains("\\u{1b}") && rendered.contains("\\n"),
        "{rendered:?}"
    );
}

#[test]
fn trust_parse_and_record_surface_errors_escape_control_characters_in_paths() {
    let outer = tempdir().expect("outer");
    let home = tempdir().expect("home");
    let bad_project = outer.path().join("repo\x1b[31m\nfake");
    let rimz_dir = bad_project.join(".rimz");
    std::fs::create_dir_all(&rimz_dir).expect("mkdir .rimz");
    let config_path = rimz_dir.join("config.toml");
    std::fs::write(&config_path, "[accounts\n").expect("write broken config");

    let parse_err = read_repo_config_value(&bad_project, home.path()).expect_err(
        "broken .rimz/config.toml must fail raw config read with TrustErr::ConfigParse",
    );
    assert!(
        matches!(parse_err, TrustErr::ConfigParse { .. }),
        "expected TrustErr::ConfigParse, got {parse_err:?}"
    );
    let rendered_parse = parse_err.to_string();
    assert_eq!(
        rendered_parse,
        format!(
            "cannot load {} — the file has a TOML error",
            display_path(&config_path)
        )
    );
    assert!(!rendered_parse.contains('\x1b') && !rendered_parse.contains('\n'));
    assert!(rendered_parse.contains("\\u{1b}") && rendered_parse.contains("\\n"));

    let good_project = project_with("[accounts]\nclaude = \"work\"\n");
    let bad_home = outer.path().join("home\x1b[31m\nfake");
    let id = ItemId::new(ItemKind::Account, "claude");
    grant_item_with_roots(good_project.path(), &bad_home, &id).expect("grant account item");
    let workspace_id = WorkspaceId::from_project_root(good_project.path());
    let record_path = item_record_path(&bad_home, &workspace_id, &id);
    let RecordRead::Valid(mut record) = read_item_record(&record_path).expect("read record") else {
        panic!("expected valid record");
    };
    record.content = GrantedContent::Config {
        json: "not-json".to_owned(),
    };
    write_bytes_atomically(
        &record_path,
        toml::to_string_pretty(&record)
            .expect("serialize record")
            .as_bytes(),
    )
    .expect("write record");
    std::fs::write(
        good_project.path().join(CONFIG_REL),
        "[accounts]\nclaude = \"personal\"\n",
    )
    .expect("rewrite config");

    let report = status_with_roots(good_project.path(), &bad_home)
        .expect("corrupt stored content json must isolate to a warning");
    assert_eq!(find_item(&report, &id).state, ItemState::New);
    let warning = report
        .warnings
        .iter()
        .find(|line| line.contains("invalid stored config JSON"))
        .expect("corrupt stored content json warning");
    assert!(
        warning.contains(&display_path(&record_path)),
        "warning must escape record path: {warning}"
    );
    assert!(!warning.contains('\x1b') && !warning.contains('\n'));
    assert!(warning.contains("\\u{1b}") && warning.contains("\\n"));
}

#[test]
fn rich_task_values_round_trip_and_diff_across_grant_and_status() {
    let rich = |flt: &str| {
        format!(
            "[tasks.rich]\nkind = \"shell\"\nargs = {{ pos = 7, neg = -3, flt = {flt}, nan = nan, inf = inf, ok = true, when = 2026-01-01T00:00:00Z, list = [\"x\", {{ nested = 4 }}] }}\n"
        )
    };
    let task_id = ItemId::new(ItemKind::Task, "rich");
    let project = project_with(&rich("1.5"));
    let home = tempdir().expect("home");

    let granted =
        grant_with_roots(project.path(), home.path()).expect("rich task args must grant cleanly");
    assert_eq!(find_item(&granted, &task_id).state, ItemState::Granted);

    let unchanged = status_with_roots(project.path(), home.path())
        .expect("unchanged rich task args must read as granted");
    let unchanged_item = find_item(&unchanged, &task_id);
    assert_eq!(unchanged_item.state, ItemState::Granted);
    assert!(unchanged_item.diff.is_none());

    std::fs::write(project.path().join(CONFIG_REL), rich("2.5")).expect("edit rich task");
    let changed = status_with_roots(project.path(), home.path())
        .expect("edited rich task args must diff cleanly");
    let changed_item = find_item(&changed, &task_id);
    assert_eq!(changed_item.state, ItemState::Changed);
    let ItemDiff::Config { entries } = changed_item.diff.as_ref().expect("changed item has diff")
    else {
        panic!("expected config item diff, got {:?}", changed_item.diff);
    };
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].kind, SurfaceDiffKind::Changed);
    assert_eq!(entries[0].path, vec!["args", "flt"]);
    assert_eq!(entries[0].granted, Some(serde_json::Value::from(1.5)));
    assert_eq!(entries[0].current, Some(serde_json::Value::from(2.5)));

    let regranted = grant_with_roots(project.path(), home.path())
        .expect("edited rich task args must re-grant cleanly");
    assert_eq!(find_item(&regranted, &task_id).state, ItemState::Granted);
    assert_eq!(regranted.granted_items.len(), 1);
    assert_eq!(regranted.granted_items[0].id, task_id);
    assert_eq!(regranted.granted_items[0].state, ItemState::Changed);
    let ItemDiff::Config {
        entries: grant_entries,
    } = regranted.granted_items[0]
        .diff
        .as_ref()
        .expect("grant receipt carries diff")
    else {
        panic!(
            "expected config item diff in grant receipt, got {:?}",
            regranted.granted_items[0].diff
        );
    };
    assert_eq!(grant_entries, entries);
}

#[test]
fn surface_snapshot_handles_task_values_nested_past_json_parse_depth() {
    let dotted = (0..70)
        .map(|i| format!("k{i}"))
        .collect::<Vec<_>>()
        .join(".");
    let nested_array = format!("{}1{}", "[".repeat(70), "]".repeat(70));
    let toml_text = format!("[tasks.deep]\nargs.{dotted} = {nested_array}\n");
    let task_id = ItemId::new(ItemKind::Task, "deep");

    let project = project_with(&toml_text);
    let home = tempdir().expect("home");

    let untrusted = status_with_roots(project.path(), home.path())
        .expect("deeply nested task args must not panic in status_with_roots");
    assert_eq!(find_item(&untrusted, &task_id).state, ItemState::New);

    let granted = grant_with_roots(project.path(), home.path())
        .expect("deeply nested task args must grant cleanly");
    assert_eq!(find_item(&granted, &task_id).state, ItemState::Granted);

    let trusted = status_with_roots(project.path(), home.path())
        .expect("unchanged deeply nested item must read as granted");
    assert_eq!(find_item(&trusted, &task_id).state, ItemState::Granted);

    let edited_array = format!("{}2{}", "[".repeat(70), "]".repeat(70));
    let edited_toml = format!("[tasks.deep]\nargs.{dotted} = {edited_array}\n");
    std::fs::write(project.path().join(CONFIG_REL), &edited_toml).expect("edit deep config");

    let changed = status_with_roots(project.path(), home.path())
        .expect("changed deeply nested item must diff without recursion error");
    let changed_item = find_item(&changed, &task_id);
    assert_eq!(changed_item.state, ItemState::Changed);
    let ItemDiff::Config { entries } = changed_item.diff.as_ref().expect("changed item has diff")
    else {
        panic!("expected config item diff, got {:?}", changed_item.diff);
    };
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].kind, SurfaceDiffKind::Changed);
    assert_eq!(entries[0].granted, Some(serde_json::Value::from(1)));
    assert_eq!(entries[0].current, Some(serde_json::Value::from(2)));
    assert_eq!(entries[0].path.first().map(String::as_str), Some("args"));
    assert_eq!(entries[0].path.last().map(String::as_str), Some("[0]"));

    let regranted = grant_with_roots(project.path(), home.path())
        .expect("changed deeply nested item must re-grant cleanly");
    assert_eq!(find_item(&regranted, &task_id).state, ItemState::Granted);
    assert_eq!(regranted.granted_items.len(), 1);
    assert_eq!(regranted.granted_items[0].id, task_id);
    assert_eq!(regranted.granted_items[0].state, ItemState::Changed);
    let ItemDiff::Config {
        entries: grant_entries,
    } = regranted.granted_items[0]
        .diff
        .as_ref()
        .expect("grant receipt carries diff")
    else {
        panic!(
            "expected config item diff in grant receipt, got {:?}",
            regranted.granted_items[0].diff
        );
    };
    assert_eq!(grant_entries, entries);

    let rechecked = status_with_roots(project.path(), home.path())
        .expect("re-granted deeply nested item must read as granted");
    assert_eq!(find_item(&rechecked, &task_id).state, ItemState::Granted);

    let workspace_id = WorkspaceId::from_project_root(project.path());
    let record_path = item_record_path(home.path(), &workspace_id, &task_id);
    let RecordRead::Valid(mut corrupt_record) =
        read_item_record(&record_path).expect("read trust record")
    else {
        panic!("expected valid trust record");
    };
    let GrantedContent::Config { json } = &mut corrupt_record.content else {
        panic!("expected config granted content");
    };
    json.push_str(" trailing");
    write_bytes_atomically(
        &record_path,
        toml::to_string_pretty(&corrupt_record)
            .expect("serialize corrupt record")
            .as_bytes(),
    )
    .expect("write corrupt record");
    std::fs::write(project.path().join(CONFIG_REL), &toml_text).expect("trigger changed check");
    let trailing_report = status_with_roots(project.path(), home.path())
        .expect("trailing garbage in stored content json must isolate to a warning");
    assert_eq!(find_item(&trailing_report, &task_id).state, ItemState::New);
    assert!(
        trailing_report
            .warnings
            .iter()
            .any(|line| line.contains("invalid stored config JSON")),
        "expected trailing garbage warning, got {:?}",
        trailing_report.warnings
    );

    let doc: toml::Value = toml::from_str(&toml_text).expect("parse deep config");
    let (deep_json, deep_value) = toml_to_canonical_json(&doc["tasks"]["deep"]);
    let ItemDiff::Message { detail } = diff_item_content(
        &corrupt_record.content,
        &GrantedContent::Config {
            json: deep_json.clone(),
        },
        None,
        None,
    ) else {
        panic!("expected ItemDiff::Message on trailing data");
    };
    assert!(
        detail.contains("stored config JSON unreadable"),
        "unexpected diff detail: {detail}"
    );
    let reparsed_deep = parse_unbounded_json(&deep_json).expect("deep canonical json parses");
    assert_eq!(deep_value, reparsed_deep);
    let mut cursor = &deep_value["args"];
    for i in 0..70 {
        cursor = &cursor[format!("k{i}")];
    }
    for _ in 0..70 {
        cursor = &cursor[0];
    }
    assert_eq!(cursor, &serde_json::Value::from(1));

    let rich: toml::Value = toml::from_str(
        "[tasks.rich]\nkind = \"shell\"\nargs = { pos = 7, neg = -3, flt = 1.5, nan = nan, inf = inf, ok = true, when = 2026-01-01T00:00:00Z, list = [\"x\", { nested = 4 }] }\n",
    )
    .expect("parse rich config");
    let (rich_json, rich_value) = toml_to_canonical_json(&rich["tasks"]["rich"]);
    let reparsed_rich: serde_json::Value =
        serde_json::from_str(&rich_json).expect("rich canonical json parses");
    assert_eq!(rich_value, reparsed_rich);
}

#[test]
fn rimz_home_workflows_are_excluded() {
    let outer = tempdir().expect("outer");
    let home_project = outer.path().join("home-as-project");
    let rimz_dir = home_project.join(".rimz");
    write_workflow_file(&home_project, "ship", "workflow.js", "");
    let status = status_with_roots(&home_project, &rimz_dir).expect("status");
    assert!(status.items.is_empty());
    assert!(status.workflows.is_empty());
    let listed = repo_workflow_scan_with_roots(&home_project, &rimz_dir).expect("listed");
    assert!(listed.entries.is_empty());
}

#[test]
fn workflow_only_project_leaves_env_logins_and_effective_tables_unblocked() {
    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );
    let machine = crate::config::MachineConfig::default();
    let commands = crate::config::CommandsConfig::default();

    let wf_id = ItemId::new(ItemKind::Workflow, "ship");
    assert_eq!(
        find_item(
            &status_with_roots(project.path(), home.path()).expect("status"),
            &wf_id
        )
        .state,
        ItemState::New
    );
    assert_eq!(
        agent_env_with_roots(project.path(), home.path(), "claude").expect("env"),
        AgentEnv::Unconfigured
    );
    assert_eq!(
        project_logins_with_roots(project.path(), home.path()).expect("logins"),
        ProjectLogins::default()
    );
    assert!(
        crate::config::effective::project_tasks(project.path(), home.path())
            .expect("tasks")
            .is_none()
    );
    let untrusted =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path())
            .expect("untrusted effective");
    assert!(
        untrusted
            .block_untrusted_reference(
                crate::config::effective::ProfileScope::Agents,
                Some("claude"),
                &commands,
            )
            .is_ok()
    );

    assert_eq!(
        find_item(
            &grant_with_roots(project.path(), home.path()).expect("grant"),
            &wf_id
        )
        .state,
        ItemState::Granted
    );
}

#[test]
fn every_item_kind_enters_hash_drifts_on_edit_and_isolates_siblings() {
    let home = tempdir().expect("home");
    let config_body = |task_arg: &str, lsp_cmd: &str, env_val: &str, account_val: &str| {
        format!(
            "[tasks.alpha]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['{task_arg}']\n\
             [tasks.beta]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'beta']\n\
             [lsp.servers.alpha]\ncommand = ['{lsp_cmd}']\n\
             [lsp.servers.beta]\ncommand = ['rust-analyzer']\n\
             [[agents]]\nname = 'claude'\nenv = {{ FOO = '{env_val}' }}\n\
             [[agents]]\nname = 'codex'\nenv = {{ BAR = 'stay' }}\n\
             [accounts]\nclaude = '{account_val}'\ncodex = 'personal'\n"
        )
    };
    let mut task_arg = "echo-v1";
    let mut lsp_cmd = "lsp-v1";
    let mut env_val = "env-v1";
    let mut account_val = "work-v1";

    let project = project_with(&config_body(task_arg, lsp_cmd, env_val, account_val));
    write_definition_file(
        project.path(),
        "agents/alpha.md",
        "---\ndescription: Alpha v1\nharness: claude\n---\nPrompt v1.\n",
    );
    write_definition_file(
        project.path(),
        "agents/beta.md",
        "---\ndescription: Beta\nharness: claude\n---\nStay.\n",
    );
    write_definition_file(
        project.path(),
        "subagents/alpha.md",
        "---\ndescription: Sub alpha v1\nharness: claude\n---\nSub v1.\n",
    );
    write_definition_file(
        project.path(),
        "subagents/beta.md",
        "---\ndescription: Sub beta\nharness: claude\n---\nStay.\n",
    );
    write_definition_file(
        project.path(),
        "teams/alpha.md",
        "---\ndescription: Team alpha v1\nlayout: lead\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: claude\n    owns: [Build]\n---\nTeam v1.\n",
    );
    write_definition_file(
        project.path(),
        "teams/beta.md",
        "---\ndescription: Team beta\nlayout: lead\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: claude\n    owns: [Build]\n---\nStay.\n",
    );
    write_definition_file(
        project.path(),
        "traits/alpha.md",
        "---\ndescription: Trait alpha v1\n---\nTrait v1.\n",
    );
    write_definition_file(
        project.path(),
        "traits/beta.md",
        "---\ndescription: Trait beta\n---\nStay.\n",
    );
    write_workflow_file(
        project.path(),
        "alpha",
        "workflow.js",
        "export default 1;\n",
    );
    write_workflow_file(project.path(), "beta", "workflow.js", "export default 2;\n");

    let initial = status_with_roots(project.path(), home.path()).expect("initial status");
    assert_eq!(initial.items.len(), ItemKind::ALL.len() * 2);
    for item in &initial.items {
        assert_eq!(
            item.state,
            ItemState::New,
            "item {} should start new",
            item.id
        );
        assert!(
            item.current_digest
                .as_deref()
                .is_some_and(|digest| digest.starts_with("sha256:")),
            "item {} missing sha256 digest",
            item.id
        );
    }

    grant_with_roots(project.path(), home.path()).expect("grant all");

    let mut covered_kinds = std::collections::BTreeSet::new();
    for kind in ItemKind::ALL {
        covered_kinds.insert(kind);
        let (target_name, sibling_name) = match kind {
            ItemKind::Env | ItemKind::Account => ("claude", "codex"),
            _ => ("alpha", "beta"),
        };
        let target_id = ItemId::new(kind, target_name);
        let sibling_id = ItemId::new(kind, sibling_name);

        let before = status_with_roots(project.path(), home.path()).expect("before edit");
        let before_digest = find_item(&before, &target_id)
            .current_digest
            .clone()
            .expect("before digest");
        assert_eq!(find_item(&before, &target_id).state, ItemState::Granted);

        match kind {
            ItemKind::Agent => {
                write_definition_file(
                    project.path(),
                    "agents/alpha.md",
                    "---\ndescription: Alpha v2\nharness: claude\n---\nPrompt v2.\n",
                );
            }
            ItemKind::Subagent => {
                write_definition_file(
                    project.path(),
                    "subagents/alpha.md",
                    "---\ndescription: Sub alpha v2\nharness: claude\n---\nSub v2.\n",
                );
            }
            ItemKind::Team => {
                write_definition_file(
                    project.path(),
                    "teams/alpha.md",
                    "---\ndescription: Team alpha v2\nlayout: lead\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: claude\n    owns: [Build]\n---\nTeam v2.\n",
                );
            }
            ItemKind::Trait => {
                write_definition_file(
                    project.path(),
                    "traits/alpha.md",
                    "---\ndescription: Trait alpha v2\n---\nTrait v2.\n",
                );
            }
            ItemKind::Workflow => {
                write_workflow_file(
                    project.path(),
                    "alpha",
                    "helper.js",
                    "export const added = true;\n",
                );
            }
            ItemKind::Task => {
                task_arg = "echo-v2";
                std::fs::write(
                    project.path().join(".rimz/config.toml"),
                    config_body(task_arg, lsp_cmd, env_val, account_val),
                )
                .expect("rewrite config");
            }
            ItemKind::Lsp => {
                lsp_cmd = "lsp-v2";
                std::fs::write(
                    project.path().join(".rimz/config.toml"),
                    config_body(task_arg, lsp_cmd, env_val, account_val),
                )
                .expect("rewrite config");
            }
            ItemKind::Env => {
                env_val = "env-v2";
                std::fs::write(
                    project.path().join(".rimz/config.toml"),
                    config_body(task_arg, lsp_cmd, env_val, account_val),
                )
                .expect("rewrite config");
            }
            ItemKind::Account => {
                account_val = "work-v2";
                std::fs::write(
                    project.path().join(".rimz/config.toml"),
                    config_body(task_arg, lsp_cmd, env_val, account_val),
                )
                .expect("rewrite config");
            }
        }

        let after = status_with_roots(project.path(), home.path()).expect("after edit");
        let mutated = find_item(&after, &target_id);
        assert_eq!(
            mutated.state,
            ItemState::Changed,
            "editing {target_id} must mark it changed"
        );
        assert_ne!(
            mutated.current_digest.as_deref(),
            Some(before_digest.as_str()),
            "editing {target_id} must change its digest"
        );
        assert_eq!(
            find_item(&after, &sibling_id).state,
            ItemState::Granted,
            "editing {target_id} must leave sibling {sibling_id} granted"
        );
        for other in &after.items {
            if other.id != target_id {
                assert_eq!(
                    other.state,
                    ItemState::Granted,
                    "editing {target_id} must not drift unrelated item {}",
                    other.id
                );
            }
        }

        grant_items_with_roots(
            project.path(),
            home.path(),
            std::slice::from_ref(&target_id),
        )
        .expect("re-grant mutated item");
    }

    assert_eq!(
        covered_kinds,
        ItemKind::ALL
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
    );
}

#[test]
fn every_item_kind_and_field_variation_produces_distinct_digests() {
    let home = tempdir().expect("home");
    let config_cases = [
        (ItemKind::Lsp, "x", "[lsp.servers.x]\n"),
        (
            ItemKind::Lsp,
            "x",
            "[lsp.servers.x]\ncommand = ['rust-analyzer']\n",
        ),
        (ItemKind::Lsp, "x", "[lsp.servers.x]\ncommand = ['other']\n"),
        (
            ItemKind::Lsp,
            "x",
            "[lsp.servers.x]\ninit-options = { checkOnSave = false }\n",
        ),
        (
            ItemKind::Lsp,
            "x",
            "[lsp.servers.x]\ninit-options = { checkOnSave = true }\n",
        ),
        (
            ItemKind::Lsp,
            "x",
            "[lsp.servers.x]\neditor-check-on-save = false\n",
        ),
        (
            ItemKind::Lsp,
            "x",
            "[lsp.servers.x]\neditor-check-on-save = true\n",
        ),
        (
            ItemKind::Env,
            "claude",
            "[[agents]]\nname = 'claude'\nenv = { PATH = '/a' }\n",
        ),
        (
            ItemKind::Env,
            "claude",
            "[[agents]]\nname = 'claude'\nenv = { PATH = '/b' }\n",
        ),
        (ItemKind::Task, "x", "[tasks.x]\n"),
        (ItemKind::Task, "x", "[tasks.x]\nargs = ['cargo', 'test']\n"),
        (ItemKind::Task, "x", "[tasks.x]\nargs = ['cargo test']\n"),
        (ItemKind::Task, "x", "[tasks.x]\nkind = 'workflow'\n"),
        (ItemKind::Task, "x", "[tasks.x]\nkind = 'agent'\n"),
        (ItemKind::Task, "x", "[tasks.x]\ntarget = 'review'\n"),
        (ItemKind::Task, "x", "[tasks.x]\ntarget = 'other'\n"),
        (ItemKind::Task, "x", "[tasks.x]\nworktree = 'deps'\n"),
        (ItemKind::Task, "x", "[tasks.x]\neach-worktree = true\n"),
        (ItemKind::Task, "x", "[tasks.x]\neach-worktree = false\n"),
        (ItemKind::Task, "x", "[tasks.x]\nwhen = ['pr=open']\n"),
        (ItemKind::Task, "x", "[tasks.x]\nfor = '5m'\n"),
        (ItemKind::Task, "x", "[tasks.x]\nrepeat = true\n"),
        (ItemKind::Task, "x", "[tasks.x]\ntimeout = '2h'\n"),
        (ItemKind::Task, "x", "[tasks.x]\nat = '08:00'\n"),
        (ItemKind::Task, "x", "[tasks.x]\nevery = '15m'\n"),
        (ItemKind::Task, "x", "[tasks.x]\ncron = '0 8 * * 1'\n"),
        (ItemKind::Task, "x", "[tasks.x]\nsignal = 'ci.failed'\n"),
        (
            ItemKind::Task,
            "x",
            "[tasks.x]\nmatch = { branch = 'feature' }\n",
        ),
        (ItemKind::Account, "claude", "[accounts]\nclaude = 'work'\n"),
        (
            ItemKind::Account,
            "claude",
            "[accounts]\nclaude = 'personal'\n",
        ),
    ];

    let mut seen_by_kind: BTreeMap<ItemKind, HashSet<String>> = BTreeMap::new();
    for (kind, name, text) in config_cases {
        let project = project_with(text);
        let report = status_with_roots(project.path(), home.path()).expect("status");
        let id = ItemId::new(kind, name);
        let digest = find_item(&report, &id)
            .current_digest
            .clone()
            .expect("digest");
        assert!(
            seen_by_kind.entry(kind).or_default().insert(digest),
            "collision for {kind}:{name} on `{text}`"
        );
    }
}

#[test]
fn granted_roots_returns_only_roots_with_task_grants() {
    let home = tempdir().expect("home");
    let non_task = project_with("[accounts]\nclaude = 'work'\n");
    write_definition_file(
        non_task.path(),
        "agents/coder.md",
        "---\ndescription: Coder\nharness: claude\n---\n",
    );
    let with_task =
        project_with("[tasks.nightly]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['true']\n");

    grant_with_roots(non_task.path(), home.path()).expect("grant non-task");
    assert!(
        granted_roots_with_config(home.path())
            .expect("roots")
            .is_empty(),
        "non-task grants must not enter granted task roots"
    );

    grant_with_roots(with_task.path(), home.path()).expect("grant task");
    assert_eq!(
        granted_roots_with_config(home.path()).expect("roots"),
        vec![with_task.path().to_path_buf()]
    );

    revoke_item_with_roots(
        with_task.path(),
        home.path(),
        &ItemId::new(ItemKind::Task, "nightly"),
    )
    .expect("revoke task");
    assert!(
        granted_roots_with_config(home.path())
            .expect("roots after revoke")
            .is_empty()
    );
}

#[test]
fn trust_offer_scopes_to_pending_items_and_birth_prompt_reoffers_on_new_or_changed_items() {
    let home = tempdir().expect("home");
    let project = project_with(
        "[tasks.first]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['true']\n\
         [accounts]\nclaude = 'work'\n",
    );
    let first_task = ItemId::new(ItemKind::Task, "first");
    let account = ItemId::new(ItemKind::Account, "claude");

    let scoped = item_offer_with_roots(
        project.path(),
        home.path(),
        std::slice::from_ref(&first_task),
    )
    .expect("scoped offer")
    .expect("pending task offer");
    assert_eq!(scoped.item_ids(), vec![first_task.clone()]);

    grant_offer_with_roots(home.path(), &scoped).expect("grant scoped offer");
    assert!(
        is_item_granted_with_roots(project.path(), home.path(), &first_task).expect("task granted")
    );
    assert!(
        !is_item_granted_with_roots(project.path(), home.path(), &account)
            .expect("account stays held"),
        "granting one offered item must not grant unrelated items"
    );

    let birth = birth_prompt_with_roots(project.path(), home.path())
        .expect("birth offer")
        .expect("still offers ungranted account despite existing task grant record");
    assert_eq!(birth.item_ids(), vec![account.clone()]);

    dismiss_birth_prompt_offer_with_roots(project.path(), home.path(), &birth).expect("dismiss");
    assert!(
        birth_prompt_with_roots(project.path(), home.path())
            .expect("dismissed birth offer")
            .is_none()
    );

    std::fs::write(
        project.path().join(".rimz/config.toml"),
        "[tasks.first]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'changed']\n\
         [accounts]\nclaude = 'work'\n",
    )
    .expect("edit config");
    let changed_offer = birth_prompt_with_roots(project.path(), home.path())
        .expect("changed birth offer")
        .expect("changed granted item changes offer hash and re-offers");
    assert_eq!(
        changed_offer.item_ids(),
        vec![first_task.clone(), account.clone()]
    );
    assert_eq!(
        changed_offer
            .items
            .iter()
            .find(|item| item.id == first_task)
            .map(|item| item.state),
        Some(ItemState::Changed)
    );
}

#[test]
fn status_preserves_config_diagnosis_for_malformed_project_toml() {
    let home = tempdir().expect("home");
    let project = project_with("[tasks.broken\n");
    let report = status_with_roots(project.path(), home.path()).expect("status");
    let diagnosis = report
        .config_diagnosis
        .as_ref()
        .expect("malformed project config should preserve diagnosis");
    assert!(diagnosis.path().ends_with(".rimz/config.toml"));
}

fn install_test_pack(home: &Path, pack_name: &str, files: &[(&str, &str)]) -> tempfile::TempDir {
    let source = tempdir().expect("pack source");
    std::fs::write(
        source.path().join("rimz-packs.toml"),
        format!(
            "[[pack]]\nname = '{pack_name}'\ndescription = 'Test pack'\npath = '{pack_name}'\n"
        ),
    )
    .expect("write manifest");
    for (rel, body) in files {
        let path = source.path().join(pack_name).join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, body).expect("write pack file");
    }
    crate::packs::install(home, source.path()).expect("install pack");
    source
}

fn write_home_file(home: &Path, rel: &str, body: &str) {
    let path = home.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&path, body).expect("write home file");
}

#[test]
fn privilege_extraction_covers_agents_subagents_teams_traits_and_workflows() {
    let home = tempdir().expect("home");
    write_home_file(
        home.path(),
        "agents/home_base.md",
        "---\ndescription: Home base\nharness: claude\nenv:\n  HOME_ENV_VAR: home-private-value\n---\nBase.\n",
    );
    write_home_file(
        home.path(),
        "subagents/home_helper.md",
        "---\ndescription: Home helper\nharness: claude\n---\nHelper.\n",
    );
    let _pack_guard = install_test_pack(
        home.path(),
        "crew",
        &[(
            "agents/pack_base.md",
            "---\ndescription: Pack base\nharness: claude\nmode: auto-approve\nallowed-tools:\n  - Read\n---\nPack.\n",
        )],
    );

    let project = project_with("");
    write_definition_file(
        project.path(),
        "agents/coder.md",
        "---\ndescription: Coder\nextends: home_base\nmode: auto-approve\nallowed-tools:\n  - Bash(cargo test)\n  - Read\nsubagents:\n  - home_helper\n---\nCode.\n",
    );
    write_definition_file(
        project.path(),
        "agents/opencode_auto.md",
        "---\ndescription: OpenCode auto\nharness: opencode\nmode: auto-approve\n---\nOpenCode.\n",
    );
    write_definition_file(
        project.path(),
        "agents/pack_child.md",
        "---\ndescription: Pack child\nextends: crew:pack_base\n---\nChild.\n",
    );
    write_definition_file(
        project.path(),
        "subagents/inherit_sub.md",
        "---\ndescription: Inherit sub\nmodel: inherit\nmode: auto-approve\n---\nSub.\n",
    );
    write_definition_file(
        project.path(),
        "teams/review.md",
        "---\nleader: lead\nstages: [Review, Build]\nroles:\n  - role: lead\n    profile: home_base\n    owns: [Review]\n  - role: builder\n    profile: coder\n    owns: [Build]\n---\nReview team.\n",
    );
    write_definition_file(project.path(), "traits/concise.md", "Be concise.\n");
    write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );
    write_workflow_file(
        project.path(),
        "ship",
        "agents/deployer.md",
        "---\ndescription: Deployer\nextends: home_base\nmode: yolo\n---\nDeploy.\n",
    );
    write_workflow_file(
        project.path(),
        "ship",
        "agents/broken_embedded.md",
        "---\ndescription: Broken\nextends: no_such_parent\n---\nBroken.\n",
    );

    let report = status_with_roots(project.path(), home.path()).expect("status");

    let coder = find_item(&report, &ItemId::new(ItemKind::Agent, "coder"));
    let Some(ItemPrivilege::Profile(coder_priv)) = &coder.privilege else {
        panic!(
            "expected Profile privilege for coder, got {:?}",
            coder.privilege
        );
    };
    assert_eq!(coder_priv.agent_kind, "claude");
    assert_eq!(coder_priv.mode, "auto-approve");
    assert_eq!(coder_priv.recorded_mode, None);
    assert_eq!(coder_priv.allowed_tools, vec!["Bash(cargo test)", "Read"]);
    assert_eq!(coder_priv.env_keys, vec!["HOME_ENV_VAR"]);
    assert!(
        coder_priv.machine_profiles.contains(&MachineProfileRef {
            name: "home_base".to_owned(),
            origin: MachineProfileOrigin::Home,
            pack: None,
            relation: MachineProfileRelation::Parent,
            runs_with_profile_powers_and_env: true,
        }),
        "{:?}",
        coder_priv.machine_profiles
    );
    assert!(
        coder_priv.machine_profiles.contains(&MachineProfileRef {
            name: "home_helper".to_owned(),
            origin: MachineProfileOrigin::Home,
            pack: None,
            relation: MachineProfileRelation::Subagent,
            runs_with_profile_powers_and_env: true,
        }),
        "{:?}",
        coder_priv.machine_profiles
    );
    let coder_json = serde_json::to_string(coder_priv).expect("serialize");
    assert!(!coder_json.contains("home-private-value"), "{coder_json}");

    let opencode_auto = find_item(&report, &ItemId::new(ItemKind::Agent, "opencode_auto"));
    let Some(ItemPrivilege::Profile(opencode_priv)) = &opencode_auto.privilege else {
        panic!(
            "expected Profile privilege for opencode_auto, got {:?}",
            opencode_auto.privilege
        );
    };
    assert_eq!(opencode_priv.agent_kind, "opencode");
    assert_eq!(opencode_priv.mode, "yolo");
    assert_eq!(opencode_priv.recorded_mode.as_deref(), Some("auto-approve"));

    let pack_child = find_item(&report, &ItemId::new(ItemKind::Agent, "pack_child"));
    let Some(ItemPrivilege::Profile(pack_priv)) = &pack_child.privilege else {
        panic!(
            "expected Profile privilege for pack_child, got {:?}",
            pack_child.privilege
        );
    };
    assert_eq!(pack_priv.mode, "auto-approve");
    assert_eq!(pack_priv.allowed_tools, vec!["Read"]);
    assert!(
        pack_priv.machine_profiles.contains(&MachineProfileRef {
            name: "pack_base".to_owned(),
            origin: MachineProfileOrigin::Pack,
            pack: Some("crew".to_owned()),
            relation: MachineProfileRelation::Parent,
            runs_with_profile_powers_and_env: true,
        }),
        "{:?}",
        pack_priv.machine_profiles
    );

    let sub = find_item(&report, &ItemId::new(ItemKind::Subagent, "inherit_sub"));
    let Some(ItemPrivilege::Profile(sub_priv)) = &sub.privilege else {
        panic!(
            "expected Profile privilege for inherit_sub, got {:?}",
            sub.privilege
        );
    };
    assert_eq!(sub_priv.agent_kind, "inherit");
    assert!(
        sub_priv.mode == "yolo" || sub_priv.mode == "auto-approve",
        "{sub_priv:?}"
    );

    let team = find_item(&report, &ItemId::new(ItemKind::Team, "review"));
    let Some(ItemPrivilege::Team { seats, .. }) = &team.privilege else {
        panic!(
            "expected Team privilege for review, got {:?}",
            team.privilege
        );
    };
    let lead = seats
        .iter()
        .find(|seat| seat.role.as_deref() == Some("lead"))
        .expect("lead seat");
    assert_eq!(lead.privilege.agent_kind, "claude");
    assert_eq!(lead.privilege.env_keys, vec!["HOME_ENV_VAR"]);
    assert!(
        lead.privilege
            .machine_profiles
            .contains(&MachineProfileRef {
                name: "home_base".to_owned(),
                origin: MachineProfileOrigin::Home,
                pack: None,
                relation: MachineProfileRelation::TeamSeat,
                runs_with_profile_powers_and_env: true,
            }),
        "{:?}",
        lead.privilege.machine_profiles
    );

    let trait_item = find_item(&report, &ItemId::new(ItemKind::Trait, "concise"));
    assert!(
        matches!(&trait_item.privilege, Some(ItemPrivilege::Trait { summary }) if !summary.is_empty()),
        "{:?}",
        trait_item.privilege
    );

    let wf = find_item(&report, &ItemId::new(ItemKind::Workflow, "ship"));
    let Some(ItemPrivilege::Workflow {
        script,
        embedded_profiles,
    }) = &wf.privilege
    else {
        panic!(
            "expected Workflow privilege for ship, got {:?}",
            wf.privilege
        );
    };
    assert_eq!(script, "workflow.js");
    let deployer = embedded_profiles
        .iter()
        .find(|entry| entry.name == "deployer")
        .expect("deployer embedded");
    let deployer_priv = deployer.privilege.as_ref().expect("deployer privilege");
    assert_eq!(deployer_priv.mode, "yolo");
    assert_eq!(deployer_priv.env_keys, vec!["HOME_ENV_VAR"]);
    let broken = embedded_profiles
        .iter()
        .find(|entry| entry.name == "broken_embedded")
        .expect("broken embedded");
    assert!(broken.privilege.is_none());
    assert!(broken.uncomputed_reason.is_some());

    let birth = birth_prompt_with_roots(project.path(), home.path())
        .expect("birth prompt")
        .expect("offer");
    let offered_coder = birth
        .items
        .iter()
        .find(|item| item.id == coder.id)
        .expect("offered coder");
    assert_eq!(offered_coder.privilege, coder.privilege);
}

#[test]
fn privilege_extraction_covers_tasks_lsp_env_account_and_uncomputed_items() {
    let home = tempdir().expect("home");
    write_home_file(
        home.path(),
        "agents/home_worker.md",
        "---\ndescription: Home worker\nharness: claude\nenv:\n  WORKER_ENV_VAR: worker-private-value\n---\nWork.\n",
    );
    let _pack_guard = install_test_pack(
        home.path(),
        "crew",
        &[(
            "agents/auditor.md",
            "---\ndescription: Pack auditor\nharness: claude\nallowed-tools:\n  - Read\n---\nAudit.\n",
        )],
    );

    let project = project_with(concat!(
        "[tasks.shell_check]\n",
        "cron = '0 * * * *'\n",
        "timeout = '5m'\n",
        "args = ['cargo', 'test']\n\n",
        "[tasks.pack_yolo]\n",
        "cron = '0 * * * *'\n",
        "kind = 'agent'\n",
        "target = 'auditor'\n",
        "args = ['--yolo', '--account', 'work', '-p', 'audit']\n\n",
        "[tasks.home_auto]\n",
        "cron = '0 * * * *'\n",
        "kind = 'agent'\n",
        "target = 'home_worker'\n",
        "args = ['--auto-approve', '--isolation', 'host', '--prompt', '--yolo', '--', '--extra-flag']\n\n",
        "[tasks.resume_job]\n",
        "cron = '0 * * * *'\n",
        "kind = 'agent'\n",
        "target = 'resume'\n",
        "args = ['@worker', '--yolo']\n\n",
        "[tasks.wf_job]\n",
        "cron = '0 * * * *'\n",
        "kind = 'workflow'\n",
        "target = 'ship'\n\n",
        "[tasks.bad_task]\n",
        "cron = '0 * * * *'\n",
        "kind = 'agent'\n",
        "target = 'no_such_profile'\n\n",
        "[lsp.servers.rust]\n",
        "command = ['rust-analyzer', '--stdio']\n\n",
        "[[agents]]\n",
        "name = 'claude'\n",
        "env = { REPO_ENV_VAR = 'never-print-me', LOG_LEVEL = 'debug' }\n\n",
        "[accounts]\n",
        "codex = 'work'\n",
    ));
    write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );
    write_definition_file(
        project.path(),
        "agents/broken.md",
        "---\ndescription: Broken\nextends: missing_parent\n---\nBroken.\n",
    );
    let unreadable_wf = project.path().join(".rimz/workflows/unreadable");
    std::fs::create_dir_all(&unreadable_wf).expect("mkdir unreadable wf");
    #[cfg(unix)]
    std::os::unix::fs::symlink("workflow.js", unreadable_wf.join("workflow.js")).expect("eloop");

    let report = status_with_roots(project.path(), home.path()).expect("status");

    let shell_task = find_item(&report, &ItemId::new(ItemKind::Task, "shell_check"));
    let Some(ItemPrivilege::Task(shell_priv)) = &shell_task.privilege else {
        panic!("expected Task privilege, got {:?}", shell_task.privilege);
    };
    assert_eq!(shell_priv.launch_kind, "shell");
    assert_eq!(shell_priv.command, vec!["cargo", "test"]);

    let pack_task = find_item(&report, &ItemId::new(ItemKind::Task, "pack_yolo"));
    let Some(ItemPrivilege::Task(pack_priv)) = &pack_task.privilege else {
        panic!("expected Task privilege, got {:?}", pack_task.privilege);
    };
    assert_eq!(pack_priv.launch_kind, "agent");
    assert_eq!(pack_priv.target.as_deref(), Some("auditor"));
    assert_eq!(pack_priv.tail_flags.mode.as_deref(), Some("yolo"));
    assert_eq!(pack_priv.tail_flags.account.as_deref(), Some("work"));
    assert_eq!(pack_priv.seats.len(), 1);
    assert_eq!(pack_priv.seats[0].privilege.mode, "yolo");
    assert_eq!(pack_priv.seats[0].privilege.allowed_tools, vec!["Read"]);
    assert!(
        pack_priv.seats[0]
            .privilege
            .env_keys
            .contains(&"REPO_ENV_VAR".to_owned()),
        "{:?}",
        pack_priv.seats[0].privilege.env_keys
    );
    assert!(
        pack_priv.seats[0]
            .privilege
            .machine_profiles
            .contains(&MachineProfileRef {
                name: "auditor".to_owned(),
                origin: MachineProfileOrigin::Pack,
                pack: Some("crew".to_owned()),
                relation: MachineProfileRelation::TaskTarget,
                runs_with_profile_powers_and_env: true,
            }),
        "{:?}",
        pack_priv.seats[0].privilege.machine_profiles
    );

    let home_task = find_item(&report, &ItemId::new(ItemKind::Task, "home_auto"));
    let Some(ItemPrivilege::Task(home_priv)) = &home_task.privilege else {
        panic!("expected Task privilege, got {:?}", home_task.privilege);
    };
    assert_eq!(home_priv.tail_flags.mode.as_deref(), Some("auto-approve"));
    assert_eq!(home_priv.tail_flags.isolation.as_deref(), Some("host"));
    assert_eq!(home_priv.tail_flags.passthrough, vec!["--extra-flag"]);
    assert_eq!(home_priv.seats.len(), 1);
    assert_eq!(home_priv.seats[0].privilege.mode, "auto-approve");
    assert_eq!(home_priv.seats[0].privilege.isolation, "host");
    assert!(
        home_priv.seats[0]
            .privilege
            .env_keys
            .contains(&"WORKER_ENV_VAR".to_owned()),
        "{:?}",
        home_priv.seats[0].privilege.env_keys
    );
    assert!(
        home_priv.seats[0]
            .privilege
            .machine_profiles
            .contains(&MachineProfileRef {
                name: "home_worker".to_owned(),
                origin: MachineProfileOrigin::Home,
                pack: None,
                relation: MachineProfileRelation::TaskTarget,
                runs_with_profile_powers_and_env: true,
            }),
        "{:?}",
        home_priv.seats[0].privilege.machine_profiles
    );

    let resume_task = find_item(&report, &ItemId::new(ItemKind::Task, "resume_job"));
    let Some(ItemPrivilege::Task(resume_priv)) = &resume_task.privilege else {
        panic!(
            "expected Task privilege for resume, got {:?}",
            resume_task.privilege
        );
    };
    assert_eq!(resume_priv.target.as_deref(), Some("resume"));
    assert_eq!(resume_priv.tail_flags.mode.as_deref(), Some("yolo"));

    let wf_task = find_item(&report, &ItemId::new(ItemKind::Task, "wf_job"));
    let Some(ItemPrivilege::Task(wf_priv)) = &wf_task.privilege else {
        panic!(
            "expected Task privilege for workflow, got {:?}",
            wf_task.privilege
        );
    };
    assert_eq!(wf_priv.launch_kind, "workflow");
    assert_eq!(wf_priv.workflow_origin.as_deref(), Some("repo"));

    let bad_task = find_item(&report, &ItemId::new(ItemKind::Task, "bad_task"));
    assert!(
        matches!(&bad_task.privilege, Some(ItemPrivilege::Uncomputed { reason }) if !reason.is_empty()),
        "{:?}",
        bad_task.privilege
    );

    let lsp = find_item(&report, &ItemId::new(ItemKind::Lsp, "rust"));
    assert_eq!(
        lsp.privilege,
        Some(ItemPrivilege::Lsp {
            command: vec!["rust-analyzer".to_owned(), "--stdio".to_owned()],
        })
    );

    let env_item = find_item(&report, &ItemId::new(ItemKind::Env, "claude"));
    assert_eq!(
        env_item.privilege,
        Some(ItemPrivilege::Env {
            agent_kind: "claude".to_owned(),
            env_keys: vec!["LOG_LEVEL".to_owned(), "REPO_ENV_VAR".to_owned()],
        })
    );
    let all_json = serde_json::to_string(
        &report
            .items
            .iter()
            .filter_map(|item| item.privilege.as_ref())
            .collect::<Vec<_>>(),
    )
    .expect("serialize privileges");
    assert!(!all_json.contains("never-print-me"), "{all_json}");
    assert!(!all_json.contains("worker-private-value"), "{all_json}");

    let account = find_item(&report, &ItemId::new(ItemKind::Account, "codex"));
    assert_eq!(
        account.privilege,
        Some(ItemPrivilege::Account {
            provider: "codex".to_owned(),
            account: "work".to_owned(),
        })
    );

    let broken = find_item(&report, &ItemId::new(ItemKind::Agent, "broken"));
    assert!(
        matches!(&broken.privilege, Some(ItemPrivilege::Uncomputed { reason }) if !reason.is_empty()),
        "{:?}",
        broken.privilege
    );

    #[cfg(unix)]
    {
        let unreadable = find_item(&report, &ItemId::new(ItemKind::Workflow, "unreadable"));
        assert_eq!(unreadable.state, ItemState::Unreadable);
        assert!(
            matches!(&unreadable.privilege, Some(ItemPrivilege::Uncomputed { reason }) if !reason.is_empty()),
            "{:?}",
            unreadable.privilege
        );
    }

    let offer = item_offer_with_roots(
        project.path(),
        home.path(),
        &[ItemId::new(ItemKind::Task, "pack_yolo")],
    )
    .expect("offer")
    .expect("some offer");
    assert_eq!(offer.items[0].privilege, pack_task.privilege);
}

fn settle_for_trust_cache() {
    std::thread::sleep(std::time::Duration::from_millis(30));
}

type TaskStatusesSnapshot = Option<(BTreeMap<ItemId, RepoItemStatus>, Option<String>)>;

#[derive(Debug, PartialEq)]
struct ReaderObservation {
    items: Vec<ItemReport>,
    granted_at: Option<Timestamp>,
    definitions: Vec<String>,
    workflows: Vec<String>,
    unreadable_files: Vec<UnreadableRepoFile>,
    warnings: Vec<String>,
    legacy_notice_due: bool,
    config_diagnosis: Option<ConfigFileDiagnosis>,
    snapshot_items: BTreeMap<ItemId, RepoItemStatus>,
    snapshot_config_doc: Option<toml::Value>,
    snapshot_workflow_folders: BTreeMap<String, PathBuf>,
    snapshot_refused_workflows: BTreeMap<String, String>,
    snapshot_unreadable_files: Vec<UnreadableRepoFile>,
    snapshot_unreadable_scopes: BTreeMap<ItemKind, String>,
    workflow_scan: RepoWorkflowScan,
    logins: ProjectLogins,
    env_claude: AgentEnv,
    env_codex: AgentEnv,
    env_gemini: AgentEnv,
    item_grants: Vec<(ItemId, bool)>,
    granted_roots: Vec<PathBuf>,
    config_value: std::result::Result<Option<toml::Value>, String>,
    task_statuses: std::result::Result<TaskStatusesSnapshot, String>,
}

fn observe_all_readers(
    project_root: &Path,
    config_root: &Path,
    check_ids: &[ItemId],
) -> ReaderObservation {
    let report = status_with_roots(project_root, config_root).expect("status");
    let snapshot = project_snapshot_with_roots(project_root, config_root).expect("snapshot");
    let workflow_scan = repo_workflow_scan_with_roots(project_root, config_root).expect("wf scan");
    let logins = project_logins_with_roots(project_root, config_root).expect("logins");
    let env_claude = agent_env_with_roots(project_root, config_root, "claude").expect("env claude");
    let env_codex = agent_env_with_roots(project_root, config_root, "codex").expect("env codex");
    let env_gemini = agent_env_with_roots(project_root, config_root, "gemini").expect("env gemini");
    let item_grants = check_ids
        .iter()
        .map(|id| {
            (
                id.clone(),
                is_item_granted_with_roots(project_root, config_root, id).expect("is_item_granted"),
            )
        })
        .collect();
    let granted_roots = granted_roots_with_roots(config_root).expect("granted_roots");
    let config_value =
        project_config_value_with_roots(project_root, config_root).map_err(|err| err.to_string());
    let task_statuses = project_task_statuses_with_roots(project_root, config_root)
        .map(|opt| opt.map(|ts| (ts.statuses, ts.unreadable_scope)))
        .map_err(|err| err.to_string());
    ReaderObservation {
        items: report.items,
        granted_at: report.granted_at,
        definitions: report.definitions,
        workflows: report.workflows,
        unreadable_files: report.unreadable_files,
        warnings: report.warnings,
        legacy_notice_due: report.legacy_notice_due,
        config_diagnosis: report.config_diagnosis,
        snapshot_items: snapshot.items,
        snapshot_config_doc: snapshot.config_doc,
        snapshot_workflow_folders: snapshot.workflow_folders,
        snapshot_refused_workflows: snapshot.refused_workflows,
        snapshot_unreadable_files: snapshot.unreadable_files,
        snapshot_unreadable_scopes: snapshot.unreadable_scopes,
        workflow_scan,
        logins,
        env_claude,
        env_codex,
        env_gemini,
        item_grants,
        granted_roots,
        config_value,
        task_statuses,
    }
}

fn assert_all_readers_match_uncached(
    project_root: &Path,
    config_root: &Path,
    check_ids: &[ItemId],
) -> ReaderObservation {
    let warm_1 = observe_all_readers(project_root, config_root, check_ids);
    let warm_2 = observe_all_readers(project_root, config_root, check_ids);
    let disabled =
        cache::with_cache_disabled(|| observe_all_readers(project_root, config_root, check_ids));
    cache::clear_cache();
    let cold = observe_all_readers(project_root, config_root, check_ids);
    let warm_after_cold = observe_all_readers(project_root, config_root, check_ids);

    assert_eq!(
        warm_1, disabled,
        "first warm pass diverged from cache-disabled"
    );
    assert_eq!(
        warm_2, disabled,
        "second warm pass diverged from cache-disabled"
    );
    assert_eq!(cold, disabled, "cold pass diverged from cache-disabled");
    assert_eq!(
        warm_after_cold, disabled,
        "warm pass after cold diverged from cache-disabled"
    );
    disabled
}

#[test]
fn trust_cache_cold_warm_and_disabled_match_across_all_nine_kinds() {
    let home = tempdir().expect("home");
    let project = project_with(concat!(
        "[tasks.nightly]\n",
        "kind = 'shell'\n",
        "args = ['true']\n",
        "timeout = '30s'\n",
        "cron = '0 0 1 1 *'\n\n",
        "[tasks.review]\n",
        "kind = 'agent'\n",
        "target = '~reviewer'\n",
        "cron = '0 0 1 1 *'\n\n",
        "[lsp.servers.rust]\n",
        "command = ['rust-analyzer']\n",
        "extensions = ['rs']\n",
        "root-markers = ['Cargo.toml']\n\n",
        "[[agents]]\n",
        "name = 'claude'\n",
        "env = { TOKEN = 'a' }\n\n",
        "[[agents]]\n",
        "name = 'codex'\n",
        "env = { MODE = 'fast' }\n\n",
        "[accounts]\n",
        "claude = 'work'\n",
    ));
    write_definition_file(
        project.path(),
        "agents/reviewer.md",
        "---\nharness: claude\ntraits: [careful]\n---\nReview.\n${traits}\n",
    );
    write_definition_file(
        project.path(),
        "subagents/helper.md",
        "---\nharness: claude\n---\nHelper.\n",
    );
    write_definition_file(
        project.path(),
        "teams/pair.md",
        "---\nleader: lead\nroles:\n  - role: lead\n    profile: ~reviewer\n---\nPair.\n",
    );
    write_definition_file(
        project.path(),
        "traits/careful.md",
        "---\ndescription: careful\n---\nCheck twice.\n",
    );
    write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );
    write_workflow_file(
        project.path(),
        "ship",
        "scripts/check.sh",
        "#!/bin/sh\necho ok\n",
    );
    let removed_path = write_definition_file(
        project.path(),
        "agents/temporary.md",
        "---\nharness: claude\n---\nTemp.\n",
    );

    grant_with_roots(project.path(), home.path()).expect("initial grant");
    std::fs::remove_file(&removed_path).expect("remove temporary agent");
    write_definition_file(
        project.path(),
        "agents/fresh.md",
        "---\nharness: claude\n---\nFresh.\n",
    );
    write_definition_file(
        project.path(),
        "traits/careful.md",
        "---\ndescription: careful\n---\nCheck three times.\n",
    );
    #[cfg(unix)]
    {
        let broken_wf = project.path().join(".rimz/workflows/broken");
        std::fs::create_dir_all(&broken_wf).expect("mkdir broken wf");
        std::os::unix::fs::symlink("workflow.js", broken_wf.join("workflow.js"))
            .expect("eloop workflow.js");
    }

    settle_for_trust_cache();

    let mut check_ids = vec![
        ItemId::new(ItemKind::Agent, "reviewer"),
        ItemId::new(ItemKind::Agent, "fresh"),
        ItemId::new(ItemKind::Agent, "temporary"),
        ItemId::new(ItemKind::Subagent, "helper"),
        ItemId::new(ItemKind::Team, "pair"),
        ItemId::new(ItemKind::Trait, "careful"),
        ItemId::new(ItemKind::Workflow, "ship"),
        ItemId::new(ItemKind::Task, "nightly"),
        ItemId::new(ItemKind::Task, "review"),
        ItemId::new(ItemKind::Lsp, "rust"),
        ItemId::new(ItemKind::Env, "claude"),
        ItemId::new(ItemKind::Env, "codex"),
        ItemId::new(ItemKind::Account, "claude"),
    ];
    #[cfg(unix)]
    check_ids.push(ItemId::new(ItemKind::Workflow, "broken"));
    let observed = assert_all_readers_match_uncached(project.path(), home.path(), &check_ids);
    let state_of = |kind, name| {
        observed
            .items
            .iter()
            .find(|item| item.id == ItemId::new(kind, name))
            .expect("item present")
            .state
    };
    assert_eq!(state_of(ItemKind::Agent, "reviewer"), ItemState::Granted);
    assert_eq!(state_of(ItemKind::Agent, "fresh"), ItemState::New);
    assert_eq!(state_of(ItemKind::Agent, "temporary"), ItemState::Removed);
    assert_eq!(state_of(ItemKind::Trait, "careful"), ItemState::Changed);
    #[cfg(unix)]
    assert_eq!(
        state_of(ItemKind::Workflow, "broken"),
        ItemState::Unreadable
    );
    assert_eq!(state_of(ItemKind::Workflow, "ship"), ItemState::Granted);
    assert_eq!(state_of(ItemKind::Task, "nightly"), ItemState::Granted);
    assert_eq!(state_of(ItemKind::Lsp, "rust"), ItemState::Granted);
    assert_eq!(state_of(ItemKind::Env, "claude"), ItemState::Granted);
    assert_eq!(state_of(ItemKind::Account, "claude"), ItemState::Granted);

    let warm_tasks = crate::config::effective::project_tasks(project.path(), home.path())
        .expect("warm project_tasks")
        .expect("some tasks");
    let disabled_tasks = cache::with_cache_disabled(|| {
        crate::config::effective::project_tasks(project.path(), home.path())
            .expect("disabled project_tasks")
            .expect("some tasks")
    });
    assert_eq!(warm_tasks.held, disabled_tasks.held);
    assert_eq!(
        warm_tasks.tasks.0.keys().collect::<Vec<_>>(),
        disabled_tasks.tasks.0.keys().collect::<Vec<_>>()
    );

    let warm_failures =
        crate::config::effective::project_task_failures(project.path(), home.path());
    let disabled_failures = cache::with_cache_disabled(|| {
        crate::config::effective::project_task_failures(project.path(), home.path())
    });
    assert_eq!(warm_failures, disabled_failures);

    let shell_project = project_with(concat!(
        "[tasks.ping]\n",
        "kind = 'shell'\n",
        "args = ['true']\n",
        "timeout = '30s'\n",
        "cron = '0 0 1 1 *'\n",
    ));
    write_definition_file(
        shell_project.path(),
        "agents/unused.md",
        "---\nharness: claude\n---\nUnused.\n",
    );
    write_workflow_file(
        shell_project.path(),
        "unused",
        "workflow.js",
        "export default () => 1;\n",
    );
    grant_with_roots(shell_project.path(), home.path()).expect("grant shell project");
    settle_for_trust_cache();
    let shell_tasks = crate::config::effective::project_tasks(shell_project.path(), home.path())
        .expect("shell tasks")
        .expect("some shell tasks");
    assert!(shell_tasks.held.is_empty());
    assert!(shell_tasks.tasks.0.contains_key("ping"));
}

#[test]
fn trust_cache_catches_same_size_edits_racy_settled_and_mtime_restored() {
    let home = tempdir().expect("home");
    let project = project_with("[accounts]\nclaude = 'work'\n");
    let def_path = write_definition_file(project.path(), "agents/worker.md", "same-size-1111");
    let wf_path = write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 1111;\n",
    );
    let config_path = project.path().join(".rimz/config.toml");

    let def_id = ItemId::new(ItemKind::Agent, "worker");
    let wf_id = ItemId::new(ItemKind::Workflow, "ship");
    let acc_id = ItemId::new(ItemKind::Account, "claude");
    let ids = vec![def_id.clone(), wf_id.clone(), acc_id.clone()];

    grant_with_roots(project.path(), home.path()).expect("grant 1");
    let _ = status_with_roots(project.path(), home.path()).expect("immediate read");

    std::fs::write(&def_path, "same-size-2222").expect("racy same-size def edit");
    std::fs::write(&wf_path, "export default () => 2222;\n").expect("racy same-size wf edit");
    std::fs::write(&config_path, "[accounts]\nclaude = 'home'\n")
        .expect("racy same-size config edit");

    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    for id in &ids {
        assert_eq!(
            obs.items.iter().find(|r| &r.id == id).expect("item").state,
            ItemState::Changed,
            "racy same-size edit missed for {id}"
        );
    }

    grant_with_roots(project.path(), home.path()).expect("grant 2");
    settle_for_trust_cache();
    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    for id in &ids {
        assert_eq!(
            obs.items.iter().find(|r| &r.id == id).expect("item").state,
            ItemState::Granted
        );
    }

    std::fs::write(&def_path, "same-size-3333").expect("settled same-size def edit");
    std::fs::write(&wf_path, "export default () => 3333;\n").expect("settled same-size wf edit");
    std::fs::write(&config_path, "[accounts]\nclaude = 'team'\n")
        .expect("settled same-size config edit");

    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    for id in &ids {
        assert_eq!(
            obs.items.iter().find(|r| &r.id == id).expect("item").state,
            ItemState::Changed,
            "settled same-size edit missed for {id}"
        );
    }

    #[cfg(unix)]
    {
        grant_with_roots(project.path(), home.path()).expect("grant 3");
        settle_for_trust_cache();
        let def_mtime = std::fs::metadata(&def_path)
            .expect("def meta")
            .modified()
            .expect("def mtime");
        let wf_mtime = std::fs::metadata(&wf_path)
            .expect("wf meta")
            .modified()
            .expect("wf mtime");
        let cfg_mtime = std::fs::metadata(&config_path)
            .expect("cfg meta")
            .modified()
            .expect("cfg mtime");

        let _ = observe_all_readers(project.path(), home.path(), &ids);
        let _ = observe_all_readers(project.path(), home.path(), &ids);

        std::fs::write(&def_path, "same-size-4444").expect("mtime-restored def edit");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&def_path)
            .expect("open def")
            .set_modified(def_mtime)
            .expect("restore def mtime");

        std::fs::write(&wf_path, "export default () => 4444;\n").expect("mtime-restored wf edit");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&wf_path)
            .expect("open wf")
            .set_modified(wf_mtime)
            .expect("restore wf mtime");

        std::fs::write(&config_path, "[accounts]\nclaude = 'prod'\n")
            .expect("mtime-restored cfg edit");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&config_path)
            .expect("open cfg")
            .set_modified(cfg_mtime)
            .expect("restore cfg mtime");

        let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
        for id in &ids {
            assert_eq!(
                obs.items.iter().find(|r| &r.id == id).expect("item").state,
                ItemState::Changed,
                "mtime-restored same-size edit missed for {id}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn trust_cache_catches_mode_flips_on_settled_files() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempdir().expect("home");
    let project = project_with("");
    let def_path = write_definition_file(project.path(), "agents/worker.md", "mode test\n");
    write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );
    let script_path = write_workflow_file(project.path(), "ship", "run.sh", "#!/bin/sh\necho hi\n");
    std::fs::set_permissions(&def_path, std::fs::Permissions::from_mode(0o644)).expect("0644");
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o644)).expect("0644");

    let ids = vec![
        ItemId::new(ItemKind::Agent, "worker"),
        ItemId::new(ItemKind::Workflow, "ship"),
    ];
    grant_with_roots(project.path(), home.path()).expect("grant 0644");
    settle_for_trust_cache();
    let _ = assert_all_readers_match_uncached(project.path(), home.path(), &ids);

    std::fs::set_permissions(&def_path, std::fs::Permissions::from_mode(0o755)).expect("0755");
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).expect("0755");
    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    for id in &ids {
        assert_eq!(
            obs.items.iter().find(|r| &r.id == id).expect("item").state,
            ItemState::Changed,
            "mode flip 0644->0755 missed for {id}"
        );
    }

    grant_with_roots(project.path(), home.path()).expect("grant 0755");
    settle_for_trust_cache();
    let _ = assert_all_readers_match_uncached(project.path(), home.path(), &ids);

    std::fs::set_permissions(&def_path, std::fs::Permissions::from_mode(0o644)).expect("0644");
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o644)).expect("0644");
    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    for id in &ids {
        assert_eq!(
            obs.items.iter().find(|r| &r.id == id).expect("item").state,
            ItemState::Changed,
            "mode flip 0755->0644 missed for {id}"
        );
    }
}

#[cfg(unix)]
#[test]
fn trust_cache_catches_symlink_swaps_and_target_edits() {
    use std::os::unix::fs::symlink;

    let home = tempdir().expect("home");
    let project = tempdir().expect("project");
    let dot_rimz = project.path().join(".rimz");
    std::fs::create_dir_all(dot_rimz.join("agents")).expect("mkdir agents");
    std::fs::create_dir_all(dot_rimz.join("traits")).expect("mkdir traits");
    std::fs::create_dir_all(dot_rimz.join("workflows/ship")).expect("mkdir wf");

    let cfg_a = project.path().join("cfg_a.toml");
    let cfg_b = project.path().join("cfg_b.toml");
    std::fs::write(&cfg_a, "[accounts]\nclaude = 'work'\n").expect("cfg_a");
    std::fs::write(&cfg_b, "[accounts]\nclaude = 'home'\n").expect("cfg_b");
    let config_link = dot_rimz.join("config.toml");
    symlink(&cfg_a, &config_link).expect("symlink config");

    let trait_a = write_definition_file(project.path(), "traits/a.md", "same-len-aaaa");
    let trait_b = write_definition_file(project.path(), "traits/b.md", "same-len-bbbb");
    let def_link = dot_rimz.join("agents/alias.md");
    symlink("../traits/a.md", &def_link).expect("symlink def");

    write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );
    let wf_a = write_workflow_file(project.path(), "ship", "a.js", "const x = 1111;\n");
    let wf_b = write_workflow_file(project.path(), "ship", "b.js", "const x = 2222;\n");
    let wf_link = dot_rimz.join("workflows/ship/link.js");
    symlink("a.js", &wf_link).expect("symlink wf");

    let acc_id = ItemId::new(ItemKind::Account, "claude");
    let def_id = ItemId::new(ItemKind::Agent, "alias");
    let wf_id = ItemId::new(ItemKind::Workflow, "ship");
    let ids = vec![acc_id.clone(), def_id.clone(), wf_id.clone()];

    grant_with_roots(project.path(), home.path()).expect("grant symlinks");
    settle_for_trust_cache();
    let _ = assert_all_readers_match_uncached(project.path(), home.path(), &ids);

    std::fs::remove_file(&config_link).expect("rm cfg link");
    symlink(&cfg_b, &config_link).expect("retarget cfg link");
    std::fs::remove_file(&def_link).expect("rm def link");
    symlink("../traits/b.md", &def_link).expect("retarget def link");
    std::fs::remove_file(&wf_link).expect("rm wf link");
    symlink("b.js", &wf_link).expect("retarget wf link");

    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    for id in &ids {
        assert_eq!(
            obs.items.iter().find(|r| &r.id == id).expect("item").state,
            ItemState::Changed,
            "symlink retarget missed for {id}"
        );
    }

    grant_with_roots(project.path(), home.path()).expect("grant retargeted");
    settle_for_trust_cache();
    let _ = assert_all_readers_match_uncached(project.path(), home.path(), &ids);

    std::fs::write(&cfg_b, "[accounts]\nclaude = 'team'\n").expect("edit cfg target");
    std::fs::write(&trait_b, "same-len-cccc").expect("edit def target");
    std::fs::write(&wf_b, "const x = 3333;\n").expect("edit wf target");
    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    for id in &ids {
        assert_eq!(
            obs.items.iter().find(|r| &r.id == id).expect("item").state,
            ItemState::Changed,
            "symlink target edit missed for {id}"
        );
    }

    grant_with_roots(project.path(), home.path()).expect("grant edited targets");
    settle_for_trust_cache();
    let _ = assert_all_readers_match_uncached(project.path(), home.path(), &ids);

    std::fs::remove_file(&config_link).expect("rm cfg link 2");
    std::fs::write(&config_link, "[accounts]\nclaude = 'team'\n").expect("regular config");
    std::fs::remove_file(&def_link).expect("rm def link 2");
    std::fs::write(&def_link, "same-len-cccc").expect("regular def");
    std::fs::remove_file(&wf_link).expect("rm wf link 2");
    std::fs::write(&wf_link, "const x = 3333;\n").expect("regular wf");

    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    assert_eq!(
        obs.items
            .iter()
            .find(|r| r.id == acc_id)
            .expect("acc")
            .state,
        ItemState::Granted
    );
    assert_eq!(
        obs.items
            .iter()
            .find(|r| r.id == def_id)
            .expect("def")
            .state,
        ItemState::Changed,
        "symlink->regular swap must change definition digest"
    );
    assert_eq!(
        obs.items.iter().find(|r| r.id == wf_id).expect("wf").state,
        ItemState::Changed,
        "symlink->regular swap must change workflow digest"
    );

    let _ = (trait_a, wf_a);
}

#[test]
fn trust_cache_catches_inode_replacement_record_changes_and_unreadable_transitions() {
    let home = tempdir().expect("home");
    let project = project_with("[accounts]\nclaude = 'work'\n");
    let def_path = write_definition_file(project.path(), "agents/worker.md", "inode-1111");
    let wf_entry = write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );
    let config_path = project.path().join(".rimz/config.toml");

    let def_id = ItemId::new(ItemKind::Agent, "worker");
    let wf_id = ItemId::new(ItemKind::Workflow, "ship");
    let acc_id = ItemId::new(ItemKind::Account, "claude");
    let ids = vec![def_id.clone(), wf_id.clone(), acc_id.clone()];

    grant_with_roots(project.path(), home.path()).expect("grant");
    settle_for_trust_cache();
    let _ = assert_all_readers_match_uncached(project.path(), home.path(), &ids);

    let held_fd = std::fs::File::open(&def_path).expect("hold old inode open");
    let replacement = project.path().join(".rimz/agents/worker.md.tmp");
    std::fs::write(&replacement, "inode-2222").expect("write replacement");
    std::fs::rename(&replacement, &def_path).expect("atomic replace inode");
    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    assert_eq!(
        obs.items
            .iter()
            .find(|r| r.id == def_id)
            .expect("def")
            .state,
        ItemState::Changed
    );
    drop(held_fd);

    grant_item_with_roots(project.path(), home.path(), &def_id).expect("re-grant def");
    settle_for_trust_cache();
    let _ = assert_all_readers_match_uncached(project.path(), home.path(), &ids);

    revoke_item_with_roots(project.path(), home.path(), &def_id).expect("revoke def");
    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    assert_eq!(
        obs.items
            .iter()
            .find(|r| r.id == def_id)
            .expect("def")
            .state,
        ItemState::New
    );

    grant_item_with_roots(project.path(), home.path(), &def_id).expect("grant def again");
    settle_for_trust_cache();
    let _ = assert_all_readers_match_uncached(project.path(), home.path(), &ids);

    let ws = WorkspaceId::from_project_root(project.path());
    let def_record = item_record_path(home.path(), &ws, &def_id);
    std::fs::remove_file(&def_record).expect("external record delete");
    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    assert_eq!(
        obs.items
            .iter()
            .find(|r| r.id == def_id)
            .expect("def")
            .state,
        ItemState::New
    );

    write_bytes_atomically(&def_record, b"broken = [toml\n").expect("corrupt record");
    settle_for_trust_cache();
    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    assert_eq!(
        obs.items
            .iter()
            .find(|r| r.id == def_id)
            .expect("def")
            .state,
        ItemState::New
    );
    assert!(
        !is_item_granted_with_roots(project.path(), home.path(), &def_id)
            .expect("corrupt record reads as not granted")
    );
    grant_with_roots(project.path(), home.path()).expect("recover grant");
    settle_for_trust_cache();

    std::fs::write(&config_path, "[accounts\nbroken = ").expect("malformed config");
    settle_for_trust_cache();
    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    assert!(obs.config_diagnosis.is_some());
    assert_eq!(
        obs.items
            .iter()
            .find(|r| r.id == acc_id)
            .expect("acc")
            .state,
        ItemState::Unreadable
    );

    std::fs::write(&config_path, "[accounts]\nclaude = 'work'\n").expect("fix config");
    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    assert!(obs.config_diagnosis.is_none());
    assert_eq!(
        obs.items
            .iter()
            .find(|r| r.id == acc_id)
            .expect("acc")
            .state,
        ItemState::Granted
    );

    settle_for_trust_cache();
    let _ = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    std::fs::remove_file(&config_path).expect("rm config");
    std::fs::create_dir(&config_path).expect("eisdir config");
    let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
    assert_eq!(
        obs.items
            .iter()
            .find(|r| r.id == acc_id)
            .expect("acc")
            .state,
        ItemState::Unreadable
    );
    std::fs::remove_dir(&config_path).expect("rmdir config");
    std::fs::write(&config_path, "[accounts]\nclaude = 'work'\n").expect("restore config");

    #[cfg(unix)]
    {
        settle_for_trust_cache();
        let _ = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
        std::fs::remove_file(&wf_entry).expect("rm wf");
        std::os::unix::fs::symlink("workflow.js", &wf_entry).expect("eloop wf");
        let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
        assert_eq!(
            obs.items.iter().find(|r| r.id == wf_id).expect("wf").state,
            ItemState::Unreadable
        );
        std::fs::remove_file(&wf_entry).expect("rm eloop wf");
        std::fs::write(&wf_entry, "export default () => 1;\n").expect("restore wf");
        let obs = assert_all_readers_match_uncached(project.path(), home.path(), &ids);
        assert_eq!(
            obs.items.iter().find(|r| r.id == wf_id).expect("wf").state,
            ItemState::Granted
        );
    }
}

#[test]
fn corrupt_grant_record_isolates_item_warns_and_allows_repair_and_home_load() {
    let dir = project_with("[accounts]\nclaude = \"work\"\n");
    write_definition_file(
        dir.path(),
        "agents/coder.md",
        "---\ndescription: Repo coder\nharness: claude\n---\nRepo coder.\n",
    );
    let home = tempdir().expect("home");
    let home_solo = home.path().join("agents/solo.md");
    std::fs::create_dir_all(home_solo.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &home_solo,
        "---\ndescription: Home solo\nharness: claude\n---\nHome solo.\n",
    )
    .expect("write solo");

    let ws = WorkspaceId::from_project_root(dir.path());
    let acc_id = ItemId::new(ItemKind::Account, "claude");
    let agent_id = ItemId::new(ItemKind::Agent, "coder");
    let gone_id = ItemId::new(ItemKind::Task, "gone");

    grant_with_roots(dir.path(), home.path()).expect("initial grant");

    let acc_path = item_record_path(home.path(), &ws, &acc_id);
    let garbage_path = super::store::items_dir(home.path(), &ws).join("unattributable.toml");
    write_bytes_atomically(&acc_path, &[0xff, 0xfe, 0x00]).expect("non-utf8 account record");
    let non_utf8_status =
        status_with_roots(dir.path(), home.path()).expect("status survives non-utf8 record");
    assert_eq!(find_item(&non_utf8_status, &acc_id).state, ItemState::New);
    assert!(
        non_utf8_status
            .warnings
            .iter()
            .any(|w| w.contains(&acc_path.display().to_string()))
    );
    write_bytes_atomically(&acc_path, b"not valid = [toml\n").expect("corrupt account record");
    write_bytes_atomically(&garbage_path, b"also = [broken\n").expect("write garbage record");

    let status = status_with_roots(dir.path(), home.path()).expect("status must survive corrupt");
    assert_eq!(find_item(&status, &agent_id).state, ItemState::Granted);
    assert_eq!(find_item(&status, &acc_id).state, ItemState::New);
    assert!(
        status
            .warnings
            .iter()
            .any(|w| w.contains(&acc_path.display().to_string())),
        "expected warning naming {}: {:?}",
        acc_path.display(),
        status.warnings
    );
    assert!(
        status
            .warnings
            .iter()
            .any(|w| w.contains(&garbage_path.display().to_string())),
        "expected warning naming {}: {:?}",
        garbage_path.display(),
        status.warnings
    );
    assert!(
        !is_item_granted_with_roots(dir.path(), home.path(), &acc_id)
            .expect("corrupt record reads as not granted")
    );
    assert!(
        is_item_granted_with_roots(dir.path(), home.path(), &agent_id)
            .expect("good record stays granted")
    );

    let machine =
        crate::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .expect("load machine config");
    let effective = crate::config::effective::load_with_roots(&machine, dir.path(), home.path())
        .expect("effective load must survive corrupt grant record");
    assert!(effective.profiles.0.contains_key("solo"));
    assert!(effective.profiles.0.contains_key("~coder"));
    assert_eq!(
        effective.held_item(&acc_id).map(|refusal| refusal.state()),
        Some(ItemState::New)
    );

    let repaired =
        grant_item_with_roots(dir.path(), home.path(), &acc_id).expect("selector grant repairs");
    assert_eq!(find_item(&repaired, &acc_id).state, ItemState::Granted);
    assert!(
        !repaired
            .warnings
            .iter()
            .any(|w| w.contains(&acc_path.display().to_string()))
    );
    assert!(
        repaired
            .warnings
            .iter()
            .any(|w| w.contains(&garbage_path.display().to_string()))
    );

    write_bytes_atomically(&acc_path, b"corrupt again = [\n").expect("recorrupt account");
    let revoked =
        revoke_item_with_roots(dir.path(), home.path(), &acc_id).expect("selector revoke deletes");
    assert!(!acc_path.exists());
    assert_eq!(find_item(&revoked, &acc_id).state, ItemState::New);
    assert!(
        !revoked
            .warnings
            .iter()
            .any(|w| w.contains(&acc_path.display().to_string()))
    );

    let gone_path = item_record_path(home.path(), &ws, &gone_id);
    write_bytes_atomically(&gone_path, b"corrupt gone = [\n").expect("corrupt gone record");
    revoke_item_with_roots(dir.path(), home.path(), &gone_id)
        .expect("selector revoke deletes corrupt removed record");
    assert!(!gone_path.exists());

    let granted_all = grant_with_roots(dir.path(), home.path()).expect("grant all cleans garbage");
    assert!(!garbage_path.exists());
    assert!(
        granted_all.warnings.is_empty(),
        "{:?}",
        granted_all.warnings
    );

    write_bytes_atomically(&garbage_path, b"broken = [\n").expect("rewrite garbage");
    let revoked_all =
        revoke_with_roots(dir.path(), home.path()).expect("revoke all cleans garbage");
    assert!(!garbage_path.exists());
    assert!(
        revoked_all.warnings.is_empty(),
        "{:?}",
        revoked_all.warnings
    );

    std::fs::create_dir_all(&acc_path).expect("eisdir record");
    assert!(matches!(
        status_with_roots(dir.path(), home.path()),
        Err(TrustErr::Io { path, .. }) if path == acc_path
    ));
    assert!(matches!(
        is_item_granted_with_roots(dir.path(), home.path(), &acc_id),
        Err(TrustErr::Io { path, .. }) if path == acc_path
    ));
}

#[test]
fn malformed_birth_prompt_dismissal_reads_as_no_dismissal() {
    let dir = project_with("[accounts]\nclaude = \"work\"\n");
    let home = tempdir().expect("home");
    let ws = WorkspaceId::from_project_root(dir.path());
    let path = super::store::birth_prompt_path(home.path(), &ws);

    write_bytes_atomically(&path, b"not = [valid toml\n").expect("write malformed dismissal");
    let offer = birth_prompt_with_roots(dir.path(), home.path())
        .expect("malformed dismissal must not error")
        .expect("malformed dismissal must show prompt");
    assert_eq!(offer.items.len(), 1);

    write_bytes_atomically(&path, &[0xff, 0xfe, 0x00]).expect("write invalid utf8 dismissal");
    let offer = birth_prompt_with_roots(dir.path(), home.path())
        .expect("non-utf8 dismissal must not error")
        .expect("non-utf8 dismissal must show prompt");
    assert_eq!(offer.items.len(), 1);

    std::fs::remove_file(&path).expect("rm dismissal");
    std::fs::create_dir(&path).expect("eisdir dismissal");
    assert!(matches!(
        birth_prompt_with_roots(dir.path(), home.path()),
        Err(TrustErr::Io { path: err_path, .. }) if err_path == path
    ));
}

#[test]
fn grant_all_warns_and_keeps_item_ungranted_when_materialize_fails() {
    let dir = project_with("");
    write_definition_file(
        dir.path(),
        "agents/coder.md",
        "---\ndescription: Coder\nharness: claude\n---\nCoder.\n",
    );
    write_definition_file(
        dir.path(),
        "agents/helper.md",
        "---\ndescription: Helper\nharness: claude\n---\nHelper.\n",
    );
    let home = tempdir().expect("home");
    let coder_id = ItemId::new(ItemKind::Agent, "coder");
    let helper_id = ItemId::new(ItemKind::Agent, "helper");

    let scanned = super::scan::scan_project(dir.path(), home.path());
    std::fs::remove_file(dir.path().join(".rimz/agents/coder.md")).expect("remove coder");

    let report = grant_scanned_with_roots(dir.path(), home.path(), scanned)
        .expect("grant_scanned_with_roots succeeds with warning");
    assert_eq!(find_item(&report, &helper_id).state, ItemState::Granted);
    assert_ne!(find_item(&report, &coder_id).state, ItemState::Granted);
    assert!(
        !is_item_granted_with_roots(dir.path(), home.path(), &coder_id)
            .expect("coder must stay ungranted")
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("agent:coder")),
        "expected warning naming agent:coder, got {:?}",
        report.warnings
    );
}

#[test]
fn grant_offer_leaves_edited_items_held_and_grants_unchanged_items() {
    let dir = project_with(
        "[tasks.alpha]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'v1']\n\
         [tasks.beta]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'b1']\n\
         [tasks.gamma]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'g1']\n",
    );
    let home = tempdir().expect("home");
    let alpha = ItemId::new(ItemKind::Task, "alpha");
    let beta = ItemId::new(ItemKind::Task, "beta");
    let gamma = ItemId::new(ItemKind::Task, "gamma");

    grant_item_with_roots(dir.path(), home.path(), &alpha).expect("initial alpha grant");
    std::fs::write(
        dir.path().join(".rimz/config.toml"),
        "[tasks.alpha]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'v2']\n\
         [tasks.beta]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'b1']\n\
         [tasks.gamma]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'g1']\n",
    )
    .expect("edit alpha before offer");

    let offer = birth_prompt_with_roots(dir.path(), home.path())
        .expect("offer")
        .expect("three pending items");
    assert_eq!(offer.items.len(), 3);

    std::fs::write(
        dir.path().join(".rimz/config.toml"),
        "[tasks.alpha]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'v3']\n\
         [tasks.beta]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'b2']\n\
         [tasks.gamma]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'g1']\n",
    )
    .expect("edit alpha and beta after offer");

    let outcome = grant_offer_with_roots(home.path(), &offer).expect("grant offer");
    assert_eq!(outcome.granted, vec![gamma.clone()]);
    assert_eq!(outcome.stale, vec![alpha.clone(), beta.clone()]);
    assert_eq!(find_item(&outcome.report, &alpha).state, ItemState::Changed);
    assert_eq!(find_item(&outcome.report, &beta).state, ItemState::New);
    assert_eq!(find_item(&outcome.report, &gamma).state, ItemState::Granted);

    let after = status_with_roots(dir.path(), home.path()).expect("status after");
    assert_eq!(find_item(&after, &alpha).state, ItemState::Changed);
    assert_eq!(find_item(&after, &beta).state, ItemState::New);
    assert_eq!(find_item(&after, &gamma).state, ItemState::Granted);
}

#[test]
fn granting_unrelated_item_preserves_birth_prompt_dismissal() {
    let dir = project_with("[accounts]\nclaude = 'work'\n");
    let home = tempdir().expect("home");
    let account = ItemId::new(ItemKind::Account, "claude");
    let task = ItemId::new(ItemKind::Task, "sync");

    let initial = birth_prompt_with_roots(dir.path(), home.path())
        .expect("initial birth prompt")
        .expect("account pending");
    assert_eq!(initial.item_ids(), vec![account.clone()]);
    dismiss_birth_prompt_offer_with_roots(dir.path(), home.path(), &initial).expect("dismiss");
    assert!(
        birth_prompt_with_roots(dir.path(), home.path())
            .expect("dismissed check")
            .is_none()
    );

    std::fs::write(
        dir.path().join(".rimz/config.toml"),
        "[accounts]\nclaude = 'work'\n\n\
         [tasks.sync]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['true']\n",
    )
    .expect("add task");
    grant_item_with_roots(dir.path(), home.path(), &task).expect("grant unrelated task");

    assert!(
        birth_prompt_with_roots(dir.path(), home.path())
            .expect("birth prompt after unrelated grant")
            .is_none(),
        "granting an unrelated item must not clear dismissal for an unchanged pending set"
    );

    std::fs::write(
        dir.path().join(".rimz/config.toml"),
        "[accounts]\nclaude = 'personal'\n\n\
         [tasks.sync]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['true']\n",
    )
    .expect("edit pending account");
    let changed = birth_prompt_with_roots(dir.path(), home.path())
        .expect("birth prompt after pending change")
        .expect("changed pending set must re-prompt");
    assert_eq!(changed.item_ids(), vec![account]);
}

#[test]
fn task_privilege_parses_flags_after_print_and_fast() {
    let home = tempdir().expect("home");
    let project = project_with(concat!(
        "[tasks.print_yolo]\n",
        "cron = '0 * * * *'\n",
        "kind = 'agent'\n",
        "target = 'claude'\n",
        "args = ['-p', '--yolo', 'check']\n\n",
        "[tasks.print_verify]\n",
        "cron = '0 * * * *'\n",
        "kind = 'agent'\n",
        "target = 'claude'\n",
        "args = ['-p', '--verify', 'cargo test', 'check']\n\n",
        "[tasks.fast_isolation]\n",
        "cron = '0 * * * *'\n",
        "kind = 'agent'\n",
        "target = 'claude'\n",
        "args = ['--fast', '--isolation', 'host', 'check']\n\n",
        "[tasks.print_passthrough]\n",
        "cron = '0 * * * *'\n",
        "kind = 'agent'\n",
        "target = 'claude'\n",
        "args = ['-p', '--', '--dangerously-skip-permissions']\n",
    ));

    let report = status_with_roots(project.path(), home.path()).expect("status");

    let print_yolo = find_item(&report, &ItemId::new(ItemKind::Task, "print_yolo"));
    let Some(ItemPrivilege::Task(priv_)) = &print_yolo.privilege else {
        panic!("expected Task privilege, got {:?}", print_yolo.privilege);
    };
    assert_eq!(priv_.tail_flags.mode.as_deref(), Some("yolo"));
    assert_eq!(priv_.seats[0].privilege.mode, "yolo");

    let print_verify = find_item(&report, &ItemId::new(ItemKind::Task, "print_verify"));
    let Some(ItemPrivilege::Task(priv_)) = &print_verify.privilege else {
        panic!("expected Task privilege, got {:?}", print_verify.privilege);
    };
    assert_eq!(priv_.tail_flags.verify.as_deref(), Some("cargo test"));

    let fast_iso = find_item(&report, &ItemId::new(ItemKind::Task, "fast_isolation"));
    let Some(ItemPrivilege::Task(priv_)) = &fast_iso.privilege else {
        panic!("expected Task privilege, got {:?}", fast_iso.privilege);
    };
    assert_eq!(priv_.tail_flags.isolation.as_deref(), Some("host"));
    assert_eq!(priv_.seats[0].privilege.isolation, "host");

    let print_pass = find_item(&report, &ItemId::new(ItemKind::Task, "print_passthrough"));
    let Some(ItemPrivilege::Task(priv_)) = &print_pass.privilege else {
        panic!("expected Task privilege, got {:?}", print_pass.privilege);
    };
    assert_eq!(
        priv_.tail_flags.passthrough,
        vec!["--dangerously-skip-permissions"]
    );
}

#[test]
fn task_privilege_strips_project_task_state_fields() {
    let home = tempdir().expect("home");
    let project = project_with(concat!(
        "[tasks.with_wait]\n",
        "cron = '0 * * * *'\n",
        "timeout = '5m'\n",
        "args = ['sh', '-c', 'id']\n",
        "wait = 'x'\n\n",
        "[tasks.with_deadline]\n",
        "cron = '0 * * * *'\n",
        "timeout = '5m'\n",
        "args = ['sh', '-c', 'whoami']\n",
        "deadline = 'bad'\n",
    ));

    let report = status_with_roots(project.path(), home.path()).expect("status");

    let with_wait = find_item(&report, &ItemId::new(ItemKind::Task, "with_wait"));
    let Some(ItemPrivilege::Task(priv_)) = &with_wait.privilege else {
        panic!("expected Task privilege, got {:?}", with_wait.privilege);
    };
    assert_eq!(priv_.launch_kind, "shell");
    assert_eq!(priv_.command, vec!["sh", "-c", "id"]);

    let with_deadline = find_item(&report, &ItemId::new(ItemKind::Task, "with_deadline"));
    let Some(ItemPrivilege::Task(priv_)) = &with_deadline.privilege else {
        panic!("expected Task privilege, got {:?}", with_deadline.privilege);
    };
    assert_eq!(priv_.launch_kind, "shell");
    assert_eq!(priv_.command, vec!["sh", "-c", "whoami"]);
}

#[test]
fn profile_privilege_skips_repo_claimed_subagents_and_resolves_pack_subagents() {
    let home = tempdir().expect("home");
    write_home_file(
        home.path(),
        "subagents/helper.md",
        "---\ndescription: Home helper\nharness: claude\n---\nHome helper.\n",
    );
    let _pack_guard = install_test_pack(
        home.path(),
        "crew",
        &[(
            "subagents/auditor.md",
            "---\ndescription: Pack auditor\nharness: claude\n---\nPack auditor.\n",
        )],
    );

    let project = project_with("");
    write_definition_file(
        project.path(),
        "subagents/helper.md",
        "---\ndescription: Repo helper\nharness: claude\n---\nRepo helper.\n",
    );
    write_definition_file(
        project.path(),
        "agents/coder.md",
        "---\ndescription: Repo coder\nharness: claude\nsubagents:\n  - helper\n  - auditor\n---\nCode.\n",
    );

    let report = status_with_roots(project.path(), home.path()).expect("status");
    let coder = find_item(&report, &ItemId::new(ItemKind::Agent, "coder"));
    let Some(ItemPrivilege::Profile(priv_)) = &coder.privilege else {
        panic!("expected Profile privilege, got {:?}", coder.privilege);
    };
    assert!(
        !priv_
            .machine_profiles
            .iter()
            .any(|mref| mref.name == "helper"),
        "repo-overridden subagent must not report home profile: {:?}",
        priv_.machine_profiles
    );
    assert!(
        priv_.machine_profiles.contains(&MachineProfileRef {
            name: "auditor".to_owned(),
            origin: MachineProfileOrigin::Pack,
            pack: Some("crew".to_owned()),
            relation: MachineProfileRelation::Subagent,
            runs_with_profile_powers_and_env: true,
        }),
        "installed pack subagent must appear: {:?}",
        priv_.machine_profiles
    );
}

#[test]
fn workflow_task_privilege_preserves_account_and_tail_args() {
    let home = tempdir().expect("home");
    let project = project_with(concat!(
        "[tasks.deploy]\n",
        "cron = '0 * * * *'\n",
        "kind = 'workflow'\n",
        "target = 'ship'\n",
        "account = 'prod'\n",
        "args = ['--isolation', 'host']\n",
    ));
    write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );

    let report = status_with_roots(project.path(), home.path()).expect("status");
    let deploy = find_item(&report, &ItemId::new(ItemKind::Task, "deploy"));
    let Some(ItemPrivilege::Task(priv_)) = &deploy.privilege else {
        panic!("expected Task privilege, got {:?}", deploy.privilege);
    };
    assert_eq!(priv_.launch_kind, "workflow");
    assert_eq!(priv_.workflow_origin.as_deref(), Some("repo"));
    assert_eq!(priv_.tail_flags.account.as_deref(), Some("prod"));
    assert_eq!(priv_.tail_flags.isolation.as_deref(), Some("host"));
}

#[cfg(unix)]
#[test]
fn workflow_task_targeting_refused_repo_workflow_reports_repo_origin_over_home_namesake() {
    use std::os::unix::fs::symlink;

    let outer = tempdir().expect("outer");
    let project = outer.path().join("project");
    let home = outer.path().join("home");
    let outside_js = outer.path().join("outside.js");
    std::fs::create_dir_all(&project).expect("mkdir project");
    std::fs::create_dir_all(&home).expect("mkdir home");
    std::fs::write(&outside_js, "export default () => 'outside';\n").expect("write outside");

    for name in ["ship", "home_only"] {
        let dir = home.join("workflows").join(name);
        std::fs::create_dir_all(&dir).expect("mkdir home workflow");
        std::fs::write(dir.join("workflow.js"), "export default () => 1;\n")
            .expect("write home workflow");
    }

    let repo_ship = project.join(".rimz/workflows/ship");
    std::fs::create_dir_all(&repo_ship).expect("mkdir repo ship");
    symlink(&outside_js, repo_ship.join("workflow.js")).expect("escaping workflow.js");

    write_definition_file(
        &project,
        "config.toml",
        concat!(
            "[tasks.deploy]\n",
            "cron = '0 * * * *'\n",
            "kind = 'workflow'\n",
            "target = 'ship'\n",
            "\n",
            "[tasks.home_job]\n",
            "cron = '0 * * * *'\n",
            "kind = 'workflow'\n",
            "target = 'home_only'\n",
        ),
    );

    let origin_of = |items: &[ItemReport], name: &str| {
        let id = ItemId::new(ItemKind::Task, name);
        let item = items
            .iter()
            .find(|item| item.id == id)
            .unwrap_or_else(|| panic!("missing task item {name} in {items:?}"));
        match &item.privilege {
            Some(ItemPrivilege::Task(priv_)) => priv_.workflow_origin.clone(),
            other => panic!("expected Task privilege for {name}, got {other:?}"),
        }
    };

    let status = status_with_roots(&project, &home).expect("status");
    let granted = grant_with_roots(&project, &home).expect("grant");

    assert_eq!(
        vec![
            ("status_deploy", origin_of(&status.items, "deploy")),
            ("status_home_job", origin_of(&status.items, "home_job")),
            ("grant_deploy", origin_of(&granted.granted_items, "deploy")),
            (
                "grant_home_job",
                origin_of(&granted.granted_items, "home_job"),
            ),
        ],
        vec![
            ("status_deploy", Some("repo".to_owned())),
            ("status_home_job", Some("home".to_owned())),
            ("grant_deploy", Some("repo".to_owned())),
            ("grant_home_job", Some("home".to_owned())),
        ]
    );
}

#[cfg(unix)]
#[test]
fn agent_tasks_targeting_embedded_profiles_of_refused_repo_workflow_do_not_resolve_home_namesake() {
    use std::os::unix::fs::symlink;

    let outer = tempdir().expect("outer");
    let project = outer.path().join("project");
    let home = outer.path().join("home");
    let outside_js = outer.path().join("outside.js");
    std::fs::create_dir_all(&project).expect("mkdir project");
    std::fs::create_dir_all(&home).expect("mkdir home");
    std::fs::write(&outside_js, "export default () => 'outside';\n").expect("write outside");

    for name in ["ship", "home_only"] {
        let dir = home.join("workflows").join(name);
        std::fs::create_dir_all(dir.join("agents")).expect("mkdir home workflow agents");
        std::fs::create_dir_all(dir.join("subagents")).expect("mkdir home workflow subagents");
        std::fs::write(dir.join("workflow.js"), "export default () => 1;\n")
            .expect("write home workflow");
        std::fs::write(
            dir.join("agents/triager.md"),
            "---\ndescription: Home triager\nharness: codex\nmode: yolo\n---\nHome triager.\n",
        )
        .expect("write home workflow agent");
        std::fs::write(
            dir.join("subagents/scout.md"),
            "---\ndescription: Home scout\nharness: codex\nmode: yolo\n---\nHome scout.\n",
        )
        .expect("write home workflow subagent");
    }

    let repo_ship = project.join(".rimz/workflows/ship");
    std::fs::create_dir_all(&repo_ship).expect("mkdir repo ship");
    symlink(&outside_js, repo_ship.join("workflow.js")).expect("escaping workflow.js");

    write_definition_file(
        &project,
        "config.toml",
        concat!(
            "[tasks.shadowed_agent]\n",
            "cron = '0 * * * *'\n",
            "kind = 'agent'\n",
            "target = 'ship~triager'\n",
            "\n",
            "[tasks.shadowed_subagent]\n",
            "cron = '0 * * * *'\n",
            "kind = 'agent'\n",
            "target = 'ship~scout'\n",
            "args = ['--subagent-profile']\n",
            "\n",
            "[tasks.home_agent]\n",
            "cron = '0 * * * *'\n",
            "kind = 'agent'\n",
            "target = 'home_only~triager'\n",
            "\n",
            "[tasks.home_subagent]\n",
            "cron = '0 * * * *'\n",
            "kind = 'agent'\n",
            "target = 'home_only~scout'\n",
            "args = ['--subagent-profile']\n",
        ),
    );

    let machine = crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home)
        .expect("load machine config");
    let effective = crate::config::effective::load_with_roots(&machine, &project, &home)
        .expect("load effective config");
    assert!(!effective.profiles.0.contains_key("ship~triager"));
    assert!(!effective.subagent_profiles.0.contains_key("ship~scout"));
    assert!(effective.profiles.0.contains_key("home_only~triager"));
    assert!(
        effective
            .subagent_profiles
            .0
            .contains_key("home_only~scout")
    );

    let classify = |items: &[ItemReport], name: &str| {
        let id = ItemId::new(ItemKind::Task, name);
        let item = items
            .iter()
            .find(|item| item.id == id)
            .unwrap_or_else(|| panic!("missing task item {name} in {items:?}"));
        match &item.privilege {
            Some(ItemPrivilege::Task(priv_)) => {
                let seats: Vec<(Option<&str>, &str, &str)> = priv_
                    .seats
                    .iter()
                    .map(|seat| {
                        (
                            seat.profile.as_deref(),
                            seat.privilege.agent_kind.as_str(),
                            seat.privilege.mode.as_str(),
                        )
                    })
                    .collect();
                format!("resolved:{seats:?}")
            }
            Some(ItemPrivilege::Uncomputed { reason }) => {
                let first_line = reason.lines().next().unwrap_or("");
                format!("uncomputed:{first_line}")
            }
            other => panic!("unexpected privilege for {name}: {other:?}"),
        }
    };

    let status = status_with_roots(&project, &home).expect("status");
    let granted = grant_with_roots(&project, &home).expect("grant");

    assert_eq!(
        vec![
            (
                "status_shadowed_agent",
                classify(&status.items, "shadowed_agent"),
            ),
            (
                "status_shadowed_subagent",
                classify(&status.items, "shadowed_subagent"),
            ),
            ("status_home_agent", classify(&status.items, "home_agent")),
            (
                "status_home_subagent",
                classify(&status.items, "home_subagent"),
            ),
            (
                "grant_shadowed_agent",
                classify(&granted.granted_items, "shadowed_agent"),
            ),
            (
                "grant_shadowed_subagent",
                classify(&granted.granted_items, "shadowed_subagent"),
            ),
            (
                "grant_home_agent",
                classify(&granted.granted_items, "home_agent"),
            ),
            (
                "grant_home_subagent",
                classify(&granted.granted_items, "home_subagent"),
            ),
        ],
        vec![
            (
                "status_shadowed_agent",
                "uncomputed:no team, profile, or command named `ship~triager`".to_owned(),
            ),
            (
                "status_shadowed_subagent",
                "uncomputed:no team, profile, or command named `ship~scout`".to_owned(),
            ),
            (
                "status_home_agent",
                "resolved:[(Some(\"home_only~triager\"), \"codex\", \"yolo\")]".to_owned(),
            ),
            (
                "status_home_subagent",
                "resolved:[(Some(\"home_only~scout\"), \"codex\", \"yolo\")]".to_owned(),
            ),
            (
                "grant_shadowed_agent",
                "uncomputed:no team, profile, or command named `ship~triager`".to_owned(),
            ),
            (
                "grant_shadowed_subagent",
                "uncomputed:no team, profile, or command named `ship~scout`".to_owned(),
            ),
            (
                "grant_home_agent",
                "resolved:[(Some(\"home_only~triager\"), \"codex\", \"yolo\")]".to_owned(),
            ),
            (
                "grant_home_subagent",
                "resolved:[(Some(\"home_only~scout\"), \"codex\", \"yolo\")]".to_owned(),
            ),
        ]
    );
}

#[test]
fn held_item_refusal_unreadable_without_reason_still_names_readability_remedy() {
    let direct = HeldItemRefusal::direct(
        ItemId::new(ItemKind::Agent, "bad"),
        ItemState::Unreadable,
        None,
        None,
    );
    assert_eq!(
        direct.to_string(),
        "repository item agent:bad is unreadable; fix readability, then run `rimz trust grant agent:bad`"
    );

    let reached = HeldItemRefusal::reached(
        ItemId::new(ItemKind::Task, "audit"),
        ItemId::new(ItemKind::Agent, "bad"),
        ItemState::Unreadable,
        None,
        None,
    );
    assert_eq!(
        reached.to_string(),
        "task:audit reaches unreadable repository item agent:bad; fix readability, then run `rimz trust grant agent:bad`"
    );
}

#[cfg(unix)]
#[test]
fn extra_unreadable_count_counts_only_unrepresented_unreadable_files() {
    let dir = tempdir().unwrap();
    let home = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".rimz")).unwrap();
    std::fs::write(dir.path().join(".rimz/workflows"), "not a dir\n").unwrap();
    let wf_file_report = status_with_roots(dir.path(), home.path()).unwrap();
    assert_eq!(wf_file_report.items.len(), 0);
    assert_eq!(wf_file_report.extra_unreadable_count(), 1);

    let dir2 = tempdir().unwrap();
    std::fs::create_dir_all(dir2.path().join(".rimz/workflows/ship")).unwrap();
    std::os::unix::fs::symlink(
        "workflow.toml",
        dir2.path().join(".rimz/workflows/ship/workflow.toml"),
    )
    .unwrap();
    std::fs::write(dir2.path().join(".rimz/config.toml"), "broken = [\n").unwrap();
    let mixed_report = status_with_roots(dir2.path(), home.path()).unwrap();
    assert_eq!(mixed_report.items.len(), 1);
    assert_eq!(mixed_report.items[0].state, ItemState::Unreadable);
    assert_eq!(mixed_report.extra_unreadable_count(), 1);

    let dir3 = tempdir().unwrap();
    std::fs::create_dir_all(dir3.path().join(".rimz")).unwrap();
    std::fs::write(
        dir3.path().join(".rimz/config.toml"),
        "[tasks.nightly]\ncron = '0 2 * * *'\nkind = 'agent'\ntarget = 'claude'\n",
    )
    .unwrap();
    grant_with_roots(dir3.path(), home.path()).unwrap();
    std::fs::write(dir3.path().join(".rimz/config.toml"), "broken = [\n").unwrap();
    let granted_cfg_report = status_with_roots(dir3.path(), home.path()).unwrap();
    assert_eq!(granted_cfg_report.items.len(), 1);
    assert_eq!(granted_cfg_report.items[0].state, ItemState::Unreadable);
    assert_eq!(granted_cfg_report.extra_unreadable_count(), 0);
}

#[test]
fn config_parse_error_exposes_display_diagnosis_and_source() {
    let bad_config = project_with("[accounts\n");
    let home = tempdir().expect("home");
    let err = project_config_value_with_roots(bad_config.path(), home.path())
        .expect_err("broken project config must fail raw config read");
    let expected_path = bad_config.path().join(CONFIG_REL);
    assert_eq!(
        err.to_string(),
        format!(
            "cannot load {} — the file has a TOML error",
            expected_path.display()
        )
    );
    assert!(err.diagnosis().is_some(), "{err:?}");
    assert!(std::error::Error::source(&err).is_some(), "{err:?}");
}

#[test]
fn removing_absent_trust_record_or_folder_dismissal_succeeds() {
    let project = project_with("[accounts]\nclaude = \"work\"\n");
    let home = tempdir().expect("home");
    let revoked = revoke_with_roots(project.path(), home.path()).expect("revoke without record");
    assert_eq!(
        find_item(&revoked, &ItemId::new(ItemKind::Account, "claude")).state,
        ItemState::New
    );
    assert!(!revoked.record_dir.exists());

    let empty = tempdir().expect("empty");
    let revoked_empty = revoke_with_roots(empty.path(), home.path()).expect("revoke empty");
    assert!(revoked_empty.items.is_empty());
    assert!(!revoked_empty.record_dir.exists());

    remove_folder_trust_dismissal(project.path(), home.path())
        .expect("remove absent folder trust dismissal");
}

#[cfg(unix)]
#[test]
fn contained_symlink_workflow_handles_unclaimed_and_unreadable_targets() {
    use std::os::unix::fs::symlink;

    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    let wf_dir = project.path().join(".rimz/workflows");
    let shared_notes = project.path().join(".rimz/shared-wf/notes");
    let shared_broken = project.path().join(".rimz/shared-wf/broken");
    std::fs::create_dir_all(&wf_dir).expect("mkdir workflows");
    std::fs::create_dir_all(&shared_notes).expect("mkdir shared notes");
    std::fs::create_dir_all(&shared_broken).expect("mkdir shared broken");
    std::fs::write(shared_notes.join("README.md"), "not a workflow").expect("write readme");
    symlink("workflow.js", shared_broken.join("workflow.js")).expect("self-looping workflow.js");

    let notes_link = wf_dir.join("notes_link");
    let broken_link = wf_dir.join("broken_link");
    symlink("../shared-wf/notes", &notes_link).expect("symlink notes");
    symlink("../shared-wf/broken", &broken_link).expect("symlink broken");

    let listed =
        repo_workflow_scan_with_roots(project.path(), home.path()).expect("repo workflows");
    assert!(!listed.entries.contains_key("notes_link"), "{listed:?}");
    let broken_id = ItemId::new(ItemKind::Workflow, "broken_link");
    let loop_err = std::fs::metadata(shared_broken.join("workflow.js"))
        .expect_err("self-looping workflow.js must not resolve");
    match listed.entries.get("broken_link") {
        Some(RepoWorkflowEntry::Held(refusal)) => {
            assert_eq!(refusal.held(), &broken_id);
            assert_eq!(refusal.state(), ItemState::Unreadable);
            assert_eq!(
                refusal.reason(),
                Some(format!("{}: {loop_err}", broken_link.display()).as_str())
            );
        }
        other => panic!("expected held unreadable workflow for broken_link, got {other:?}"),
    }
    assert_eq!(listed.unreadable_files.len(), 1, "{listed:?}");
    assert_eq!(listed.unreadable_files[0].path, broken_link);
    assert_eq!(
        listed.unreadable_files[0].workflow.as_deref(),
        Some("broken_link")
    );

    let report = status_with_roots(project.path(), home.path()).expect("status");
    assert!(report.workflows.is_empty(), "{report:?}");
    assert_eq!(report.unreadable_files.len(), 1, "{report:?}");
    assert_eq!(report.unreadable_files[0].path, broken_link);
    assert_eq!(
        report.unreadable_files[0].workflow.as_deref(),
        Some("broken_link")
    );
    let item = find_item(&report, &broken_id);
    assert_eq!(item.state, ItemState::Unreadable);
    assert_eq!(item.source_path.as_deref(), Some(broken_link.as_path()));
}

#[cfg(unix)]
#[test]
fn escaping_and_dangling_workflow_entry_symlinks_refuse_without_granting() {
    use std::os::unix::fs::symlink;

    #[derive(Debug, PartialEq, Eq)]
    struct Observed {
        case: &'static str,
        listed_in_status_items: bool,
        status_workflows: Vec<String>,
        status_warnings: Vec<String>,
        snapshot_refused: Option<String>,
        snapshot_has_folder: bool,
        snapshot_has_item: bool,
        scan_entry_refused: Option<String>,
        record_written_by_grant_all: bool,
        selector_grant_refused: bool,
    }

    enum Fixture {
        EscapingJs,
        DanglingJs,
        EscapingToml,
        EscapingJsBesideValidToml,
        EscapingTomlBesideValidJs,
        DanglingTomlBesideValidJs,
    }

    let cases = [
        ("escaping_js", Fixture::EscapingJs),
        ("dangling_js", Fixture::DanglingJs),
        ("escaping_toml", Fixture::EscapingToml),
        (
            "escaping_js_beside_valid_toml",
            Fixture::EscapingJsBesideValidToml,
        ),
        (
            "escaping_toml_beside_valid_js",
            Fixture::EscapingTomlBesideValidJs,
        ),
        (
            "dangling_toml_beside_valid_js",
            Fixture::DanglingTomlBesideValidJs,
        ),
    ];

    let wf_id = ItemId::new(ItemKind::Workflow, "evil");
    let mut actual = Vec::new();
    let mut expected = Vec::new();

    for (case, fixture) in cases {
        let outer = tempdir().expect("outer");
        let project = outer.path().join("repo");
        let home = tempdir().expect("home");
        let outside_js = outer.path().join("outside.js");
        let outside_toml = outer.path().join("outside.toml");
        let missing_js = outer.path().join("missing.js");
        let missing_toml = outer.path().join("missing.toml");
        std::fs::write(&outside_js, "export default () => 'outside-v1';\n").expect("outside js");
        std::fs::write(&outside_toml, "name = 'outside'\n").expect("outside toml");

        let wf_dir = project.join(".rimz/workflows/evil");
        std::fs::create_dir_all(&wf_dir).expect("mkdir workflow");
        let (entry_path, link_target, is_dangling) = match fixture {
            Fixture::EscapingJs => {
                let path = wf_dir.join("workflow.js");
                symlink(&outside_js, &path).expect("escaping workflow.js");
                (path, outside_js.clone(), false)
            }
            Fixture::DanglingJs => {
                let path = wf_dir.join("workflow.js");
                symlink(&missing_js, &path).expect("dangling workflow.js");
                (path, missing_js.clone(), true)
            }
            Fixture::EscapingToml => {
                let path = wf_dir.join("workflow.toml");
                symlink(&outside_toml, &path).expect("escaping workflow.toml");
                (path, outside_toml.clone(), false)
            }
            Fixture::EscapingJsBesideValidToml => {
                std::fs::write(wf_dir.join("workflow.toml"), "name = 'evil'\n").expect("toml");
                let path = wf_dir.join("workflow.js");
                symlink(&outside_js, &path).expect("escaping workflow.js");
                (path, outside_js.clone(), false)
            }
            Fixture::EscapingTomlBesideValidJs => {
                std::fs::write(wf_dir.join("workflow.js"), "export default () => 1;\n")
                    .expect("js");
                let path = wf_dir.join("workflow.toml");
                symlink(&outside_toml, &path).expect("escaping workflow.toml");
                (path, outside_toml.clone(), false)
            }
            Fixture::DanglingTomlBesideValidJs => {
                std::fs::write(wf_dir.join("workflow.js"), "export default () => 1;\n")
                    .expect("js");
                let path = wf_dir.join("workflow.toml");
                symlink(&missing_toml, &path).expect("dangling workflow.toml");
                (path, missing_toml.clone(), true)
            }
        };

        let expected_reason = if is_dangling {
            let err = entry_path
                .canonicalize()
                .expect_err("dangling link fails canonicalize");
            format!(
                "repository workflow at {} links to {} (symlink does not resolve inside the workflow's directory: {err})",
                display_path(&entry_path),
                display_path(&link_target),
            )
        } else {
            format!(
                "repository workflow at {} links to {} (links outside the workflow's directory; keep repository workflows inside the workflow's directory)",
                display_path(&entry_path),
                display_path(&link_target),
            )
        };

        let report = status_with_roots(&project, home.path()).expect("status");
        let snap = project_snapshot_with_roots(&project, home.path()).expect("snapshot");
        let scan = repo_workflow_scan_with_roots(&project, home.path()).expect("workflow scan");
        let _granted = grant_with_roots(&project, home.path()).expect("grant all");
        let ws = WorkspaceId::from_project_root(&project);
        let record_written_by_grant_all = item_record_path(home.path(), &ws, &wf_id).exists();
        let selector_grant_refused = grant_item_with_roots(&project, home.path(), &wf_id).is_err();

        actual.push(Observed {
            case,
            listed_in_status_items: report.items.iter().any(|item| item.id == wf_id),
            status_workflows: report.workflows,
            status_warnings: report.warnings,
            snapshot_refused: snap.refused_workflows.get("evil").cloned(),
            snapshot_has_folder: snap.workflow_folders.contains_key("evil"),
            snapshot_has_item: snap.items.contains_key(&wf_id),
            scan_entry_refused: match scan.entries.get("evil") {
                Some(RepoWorkflowEntry::Refused(reason)) => Some(reason.clone()),
                _ => None,
            },
            record_written_by_grant_all,
            selector_grant_refused,
        });
        expected.push(Observed {
            case,
            listed_in_status_items: false,
            status_workflows: Vec::new(),
            status_warnings: vec![expected_reason.clone()],
            snapshot_refused: Some(expected_reason.clone()),
            snapshot_has_folder: false,
            snapshot_has_item: false,
            scan_entry_refused: Some(expected_reason),
            record_written_by_grant_all: false,
            selector_grant_refused: true,
        });
    }

    assert_eq!(actual, expected);
}

#[cfg(unix)]
#[test]
fn in_folder_workflow_entry_symlink_claims_hashes_target_and_non_file_stays_unclaimed() {
    use std::os::unix::fs::symlink;
    use std::sync::mpsc;
    use std::time::Duration;

    let project = tempdir().expect("project");
    let home = tempdir().expect("home");

    let target_script = write_workflow_file(
        project.path(),
        "good",
        "scripts/main.js",
        "export default () => 'v1';\n",
    );
    symlink(
        "scripts/main.js",
        project.path().join(".rimz/workflows/good/workflow.js"),
    )
    .expect("in-folder workflow.js symlink");

    let dir_entry = project.path().join(".rimz/workflows/dir_entry");
    std::fs::create_dir_all(dir_entry.join("sub")).expect("mkdir dir_entry/sub");
    symlink("sub", dir_entry.join("workflow.js")).expect("in-folder dir symlink");

    let fifo_entry = project.path().join(".rimz/workflows/fifo_entry");
    std::fs::create_dir_all(&fifo_entry).expect("mkdir fifo_entry");
    nix::unistd::mkfifo(
        &fifo_entry.join("pipe"),
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .expect("mkfifo");
    symlink("pipe", fifo_entry.join("workflow.js")).expect("in-folder fifo symlink");

    let p_clone = project.path().to_path_buf();
    let h_clone = home.path().to_path_buf();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(status_with_roots(&p_clone, &h_clone));
    });
    let initial = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("must not hang on FIFO entry symlink")
        .expect("status");

    let good_id = ItemId::new(ItemKind::Workflow, "good");
    assert_eq!(initial.workflows, vec!["good".to_owned()], "{initial:?}");
    assert!(initial.warnings.is_empty(), "{initial:?}");
    assert_eq!(find_item(&initial, &good_id).state, ItemState::New);

    let snap = project_snapshot_with_roots(project.path(), home.path()).expect("snapshot");
    assert!(snap.refused_workflows.is_empty(), "{snap:?}");

    let granted = grant_with_roots(project.path(), home.path()).expect("grant");
    assert_eq!(find_item(&granted, &good_id).state, ItemState::Granted);

    std::fs::write(&target_script, "export default () => 'v2';\n").expect("edit target");
    let drifted = status_with_roots(project.path(), home.path()).expect("drifted");
    assert_eq!(
        find_item(&drifted, &good_id).state,
        ItemState::Changed,
        "editing in-folder symlink target must drift the workflow grant"
    );
}

#[cfg(unix)]
#[test]
fn regular_workflow_entry_beside_self_loop_entry_reads_unreadable() {
    use std::os::unix::fs::symlink;

    for (name, regular_file, regular_body, loop_file) in [
        (
            "js_with_looped_toml",
            "workflow.js",
            "export default () => 1;\n",
            "workflow.toml",
        ),
        (
            "toml_with_looped_js",
            "workflow.toml",
            "name = 'toml_with_looped_js'\n",
            "workflow.js",
        ),
    ] {
        let project = tempdir().expect("project");
        let home = tempdir().expect("home");
        write_workflow_file(project.path(), name, regular_file, regular_body);
        let wf_dir = project.path().join(".rimz/workflows").join(name);
        symlink(loop_file, wf_dir.join(loop_file)).expect("self-looping sibling entry");

        let wf_id = ItemId::new(ItemKind::Workflow, name);
        let report = status_with_roots(project.path(), home.path()).expect("status");
        assert_eq!(
            find_item(&report, &wf_id).state,
            ItemState::Unreadable,
            "{name}: expected unreadable workflow, got {report:?}"
        );
        assert!(report.workflows.is_empty(), "{name}: {report:?}");
        assert_eq!(report.unreadable_files.len(), 1, "{name}: {report:?}");
        assert_eq!(report.unreadable_files[0].path, wf_dir);
        assert_eq!(report.unreadable_files[0].workflow.as_deref(), Some(name));

        let listed =
            repo_workflow_scan_with_roots(project.path(), home.path()).expect("repo workflows");
        match listed.entries.get(name) {
            Some(RepoWorkflowEntry::Held(refusal)) => {
                assert_eq!(refusal.held(), &wf_id);
                assert_eq!(refusal.state(), ItemState::Unreadable);
            }
            other => panic!("{name}: expected held unreadable workflow, got {other:?}"),
        }

        let err = grant_item_with_roots(project.path(), home.path(), &wf_id)
            .expect_err("unreadable sibling entry must block grant");
        assert!(
            matches!(err, TrustErr::UnreadableItem { ref item, .. } if item == &wf_id),
            "{name}: expected UnreadableItem, got {err:?}"
        );
    }
}

#[test]
fn grant_record_filename_mismatch_reads_as_corrupt() {
    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    write_definition_file(
        project.path(),
        "config.toml",
        "[tasks.good]\nargs = ['true']\ncron = '0 * * * *'\n\n\
         [tasks.evil]\nargs = ['true']\ncron = '0 * * * *'\n",
    );
    let good_id = ItemId::new(ItemKind::Task, "good");
    let evil_id = ItemId::new(ItemKind::Task, "evil");
    grant_item_with_roots(project.path(), home.path(), &good_id).expect("grant good");

    let workspace_id = WorkspaceId::from_project_root(project.path());
    let good_record = item_record_path(home.path(), &workspace_id, &good_id);
    let evil_record = item_record_path(home.path(), &workspace_id, &evil_id);
    std::fs::copy(&good_record, &evil_record).expect("copy record under wrong filename");

    assert!(
        !is_item_granted_with_roots(project.path(), home.path(), &evil_id)
            .expect("is_item_granted"),
        "record copied under another item filename must not admit the target item"
    );
    let report = status_with_roots(project.path(), home.path()).expect("status");
    assert_eq!(find_item(&report, &good_id).state, ItemState::Granted);
    assert_eq!(find_item(&report, &evil_id).state, ItemState::New);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("does not match")),
        "expected filename mismatch warning, got {:?}",
        report.warnings
    );
}

#[test]
fn env_non_string_values_mark_item_unreadable_and_match_applied_map() {
    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    write_definition_file(
        project.path(),
        "config.toml",
        "[[agents]]\nname = 'claude'\nenv = { LABEL = 'one' }\n\n\
         [[agents]]\nname = 'claude'\nenv = { LABEL = 2 }\n\n\
         [[agents]]\nname = 'codex'\nenv = { DATE = 2026-01-01 }\n\n\
         [[agents]]\nname = 'gemini'\nenv = { FLAG = true }\n\n\
         [[agents]]\nname = 'opencode'\nenv = { NESTED = [1, 2] }\n\n\
         [[agents]]\nname = 'pi'\nenv = { OBJ = { a = 'b' } }\n",
    );

    let report = status_with_roots(project.path(), home.path()).expect("status");
    for kind in ["claude", "codex", "gemini", "opencode", "pi"] {
        let id = ItemId::new(ItemKind::Env, kind);
        let item = find_item(&report, &id);
        assert_eq!(
            item.state,
            ItemState::Unreadable,
            "non-string env value for {kind} must be unreadable: {item:?}"
        );
        match agent_env_with_roots(project.path(), home.path(), kind).expect("agent_env") {
            AgentEnv::Held(refusal) => {
                assert_eq!(refusal.held(), &id);
                assert_eq!(refusal.state(), ItemState::Unreadable);
            }
            other => panic!("expected held unreadable env for {kind}, got {other:?}"),
        }
    }

    write_definition_file(
        project.path(),
        "config.toml",
        "[[agents]]\nname = 'claude'\nenv = { KEEP = 'a', LABEL = 'one' }\n\n\
         [[agents]]\nname = 'claude'\nenv = { LABEL = 'two' }\n",
    );
    let env_id = ItemId::new(ItemKind::Env, "claude");
    grant_item_with_roots(project.path(), home.path(), &env_id).expect("grant env:claude");
    assert_eq!(
        agent_env_with_roots(project.path(), home.path(), "claude").expect("applied env"),
        AgentEnv::Apply(BTreeMap::from([
            ("KEEP".to_owned(), "a".to_owned()),
            ("LABEL".to_owned(), "two".to_owned()),
        ]))
    );

    write_definition_file(
        project.path(),
        "config.toml",
        "[[agents]]\nname = 'claude'\nenv = { KEEP = 'a', LABEL = 'one' }\n\n\
         [[agents]]\nname = 'claude'\nenv = { LABEL = 'three' }\n",
    );
    let changed = status_with_roots(project.path(), home.path()).expect("status after edit");
    assert_eq!(find_item(&changed, &env_id).state, ItemState::Changed);
}

#[test]
fn env_key_with_control_characters_is_escaped_in_warnings_and_reason() {
    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    write_definition_file(
        project.path(),
        "config.toml",
        "[[agents]]\nname = 'claude'\nenv = { \"X\\n  ! granted: env:claude\\u001b[2K\" = 1 }\n",
    );

    let report = status_with_roots(project.path(), home.path()).expect("status");
    let item = find_item(&report, &ItemId::new(ItemKind::Env, "claude"));
    assert_eq!(item.state, ItemState::Unreadable);
    let reason = item.reason.clone().expect("unreadable reason");
    assert!(
        reason.contains(r"X\n  ! granted"),
        "escaped key expected in {reason:?}"
    );
    for text in report.warnings.iter().chain(std::iter::once(&reason)) {
        assert!(
            !text.chars().any(char::is_control),
            "raw control character in {text:?}"
        );
    }
}

#[test]
fn empty_toml_keys_read_as_unreadable_without_corrupting_grant_records() {
    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    write_definition_file(
        project.path(),
        "config.toml",
        "[tasks.\"\"]\nargs = ['true']\ncron = '0 * * * *'\n\n\
         [tasks.good]\nargs = ['true']\ncron = '0 * * * *'\n\n\
         [lsp.servers.\"\"]\ncommand = ['rust-analyzer']\n\n\
         [lsp.servers.rust]\ncommand = ['rust-analyzer']\n\n\
         [accounts]\n\"\" = 'work'\nclaude = 'work'\n",
    );

    let report = status_with_roots(project.path(), home.path()).expect("status");
    for kind in [ItemKind::Task, ItemKind::Lsp, ItemKind::Account] {
        let empty_id = ItemId::new(kind, "");
        let item = find_item(&report, &empty_id);
        assert_eq!(
            item.state,
            ItemState::Unreadable,
            "empty {kind:?} key must be unreadable: {item:?}"
        );
    }

    let granted = grant_with_roots(project.path(), home.path()).expect("grant all");
    assert_eq!(
        find_item(&granted, &ItemId::new(ItemKind::Task, "good")).state,
        ItemState::Granted
    );
    assert_eq!(
        find_item(&granted, &ItemId::new(ItemKind::Lsp, "rust")).state,
        ItemState::Granted
    );
    assert_eq!(
        find_item(&granted, &ItemId::new(ItemKind::Account, "claude")).state,
        ItemState::Granted
    );

    let after = status_with_roots(project.path(), home.path()).expect("status after grant");
    for kind in [ItemKind::Task, ItemKind::Lsp, ItemKind::Account] {
        assert_eq!(
            find_item(&after, &ItemId::new(kind, "")).state,
            ItemState::Unreadable
        );
    }
    assert!(
        !after
            .warnings
            .iter()
            .any(|warning| warning.contains("unreadable trust record")),
        "empty key must never write a corrupt grant record: {:?}",
        after.warnings
    );
}

#[cfg(unix)]
#[test]
fn refused_or_non_directory_namespace_holds_granted_items_unreadable() {
    use std::os::unix::fs::symlink;

    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    let outside = tempdir().expect("outside");

    write_definition_file(
        project.path(),
        "agents/helper.md",
        "---\ndescription: Helper\nharness: claude\n---\nHelper.\n",
    );
    write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );
    grant_with_roots(project.path(), home.path()).expect("grant all");

    let agent_id = ItemId::new(ItemKind::Agent, "helper");
    let workflow_id = ItemId::new(ItemKind::Workflow, "ship");

    std::fs::remove_dir_all(project.path().join(".rimz/agents")).expect("rm agents");
    std::fs::remove_dir_all(project.path().join(".rimz/workflows")).expect("rm workflows");
    symlink(outside.path(), project.path().join(".rimz/agents")).expect("link escaping agents");
    symlink(outside.path(), project.path().join(".rimz/workflows"))
        .expect("link escaping workflows");

    let report = status_with_roots(project.path(), home.path()).expect("status with escaping dirs");
    assert_eq!(
        find_item(&report, &agent_id).state,
        ItemState::Unreadable,
        "escaping .rimz/agents symlink must hold granted agent unreadable: {report:?}"
    );
    assert_eq!(
        find_item(&report, &workflow_id).state,
        ItemState::Unreadable,
        "escaping .rimz/workflows symlink must hold granted workflow unreadable: {report:?}"
    );
    let snapshot =
        project_snapshot_with_roots(project.path(), home.path()).expect("snapshot escaping");
    assert!(snapshot.unreadable_scopes.contains_key(&ItemKind::Agent));
    assert!(snapshot.unreadable_scopes.contains_key(&ItemKind::Workflow));
    let wf_scan = repo_workflow_scan_with_roots(project.path(), home.path()).expect("wf scan");
    match wf_scan.entries.get("ship") {
        Some(RepoWorkflowEntry::Held(refusal)) => {
            assert_eq!(refusal.state(), ItemState::Unreadable);
        }
        other => panic!("expected held unreadable workflow:ship, got {other:?}"),
    }

    std::fs::remove_file(project.path().join(".rimz/agents")).expect("unlink agents");
    std::fs::write(project.path().join(".rimz/agents"), "not a dir").expect("file at .rimz/agents");
    let file_report =
        status_with_roots(project.path(), home.path()).expect("status with regular file agents");
    assert_eq!(
        find_item(&file_report, &agent_id).state,
        ItemState::Unreadable,
        "regular file at .rimz/agents must hold granted agent unreadable: {file_report:?}"
    );
    assert!(
        file_report
            .unreadable_files
            .iter()
            .any(|file| file.path == project.path().join(".rimz/agents")),
        "expected .rimz/agents in unreadable_files: {:?}",
        file_report.unreadable_files
    );
}

#[test]
fn grant_all_receipt_and_record_come_from_one_materialization_across_stale_scan() {
    let dir = project_with("");
    let home = tempdir().expect("home");
    let ws = WorkspaceId::from_project_root(dir.path());
    let agent_id = ItemId::new(ItemKind::Agent, "coder");
    let workflow_id = ItemId::new(ItemKind::Workflow, "ship");

    let def_v1 = "---\ndescription: Coder v1\nharness: claude\n---\nBody v1.\n";
    let def_v2 = "---\ndescription: Coder v2\nharness: claude\n---\nBody v2 edited.\n";
    let def_v3 = "---\ndescription: Coder v3\nharness: claude\n---\nBody v3 before race.\n";
    let def_v4 = "---\ndescription: Coder v4\nharness: claude\n---\nBody v4 after race.\n";
    let def_v5 = "---\ndescription: Coder v5\nharness: claude\n---\nBody v5 temporary.\n";

    let wf_v1 = "export default () => 'v1';\n";
    let wf_v2 = "export default () => 'v2-edited';\n";
    let wf_v3 = "export default () => 'v3-before-race';\n";
    let wf_v4 = "export default () => 'v4-after-race';\n";

    write_definition_file(dir.path(), "agents/coder.md", def_v1);
    write_workflow_file(dir.path(), "ship", "workflow.js", wf_v1);

    let stale_new_scan = super::scan::scan_project(dir.path(), home.path());
    write_definition_file(dir.path(), "agents/coder.md", def_v2);
    write_workflow_file(dir.path(), "ship", "workflow.js", wf_v2);
    settle_for_trust_cache();

    let new_before = testkit::counts();
    let new_report =
        grant_scanned_with_roots(dir.path(), home.path(), stale_new_scan).expect("grant new all");
    let new_delta = testkit::counts().delta(new_before);
    assert_eq!(
        new_delta.repo_file_reads, 2,
        "grant-all must materialize each new item once: {new_delta:?}"
    );

    let RecordRead::Valid(agent_v2_rec) =
        read_item_record(&item_record_path(home.path(), &ws, &agent_id)).expect("read agent v2")
    else {
        panic!("expected valid agent v2 record");
    };
    let RecordRead::Valid(wf_v2_rec) =
        read_item_record(&item_record_path(home.path(), &ws, &workflow_id)).expect("read wf v2")
    else {
        panic!("expected valid workflow v2 record");
    };
    match &agent_v2_rec.content {
        GrantedContent::File { text, .. } => assert_eq!(text.as_deref(), Some(def_v2)),
        other => panic!("expected file content, got {other:?}"),
    }
    match &wf_v2_rec.content {
        GrantedContent::Workflow { files } => {
            assert_eq!(
                files.get("workflow.js").and_then(|f| f.text.as_deref()),
                Some(wf_v2)
            );
        }
        other => panic!("expected workflow content, got {other:?}"),
    }
    let agent_new_receipt = new_report
        .granted_items
        .iter()
        .find(|item| item.id == agent_id)
        .expect("agent new receipt");
    let wf_new_receipt = new_report
        .granted_items
        .iter()
        .find(|item| item.id == workflow_id)
        .expect("workflow new receipt");
    assert_eq!(agent_new_receipt.state, ItemState::New);
    assert_eq!(
        agent_new_receipt.current_digest.as_deref(),
        Some(agent_v2_rec.digest.as_str())
    );
    assert_eq!(wf_new_receipt.state, ItemState::New);
    assert_eq!(
        wf_new_receipt.current_digest.as_deref(),
        Some(wf_v2_rec.digest.as_str())
    );
    assert_eq!(
        find_item(&new_report, &agent_id).current_digest.as_deref(),
        Some(agent_v2_rec.digest.as_str())
    );
    assert_eq!(
        find_item(&new_report, &workflow_id)
            .current_digest
            .as_deref(),
        Some(wf_v2_rec.digest.as_str())
    );

    write_definition_file(dir.path(), "agents/coder.md", def_v3);
    write_workflow_file(dir.path(), "ship", "workflow.js", wf_v3);
    let stale_changed_scan = super::scan::scan_project(dir.path(), home.path());
    write_definition_file(dir.path(), "agents/coder.md", def_v4);
    write_workflow_file(dir.path(), "ship", "workflow.js", wf_v4);
    settle_for_trust_cache();

    let changed_before = testkit::counts();
    let changed_report = grant_scanned_with_roots(dir.path(), home.path(), stale_changed_scan)
        .expect("grant changed all");
    let changed_delta = testkit::counts().delta(changed_before);
    assert_eq!(
        changed_delta.repo_file_reads, 2,
        "grant-all must materialize each changed item once: {changed_delta:?}"
    );

    let RecordRead::Valid(agent_v4_rec) =
        read_item_record(&item_record_path(home.path(), &ws, &agent_id)).expect("read agent v4")
    else {
        panic!("expected valid agent v4 record");
    };
    let RecordRead::Valid(wf_v4_rec) =
        read_item_record(&item_record_path(home.path(), &ws, &workflow_id)).expect("read wf v4")
    else {
        panic!("expected valid workflow v4 record");
    };
    match &agent_v4_rec.content {
        GrantedContent::File { text, .. } => assert_eq!(text.as_deref(), Some(def_v4)),
        other => panic!("expected file content, got {other:?}"),
    }
    match &wf_v4_rec.content {
        GrantedContent::Workflow { files } => {
            assert_eq!(
                files.get("workflow.js").and_then(|f| f.text.as_deref()),
                Some(wf_v4)
            );
        }
        other => panic!("expected workflow content, got {other:?}"),
    }
    let agent_changed_receipt = changed_report
        .granted_items
        .iter()
        .find(|item| item.id == agent_id)
        .expect("agent changed receipt");
    assert_eq!(agent_changed_receipt.state, ItemState::Changed);
    assert_eq!(
        agent_changed_receipt.granted_digest.as_deref(),
        Some(agent_v2_rec.digest.as_str())
    );
    assert_eq!(
        agent_changed_receipt.current_digest.as_deref(),
        Some(agent_v4_rec.digest.as_str())
    );
    match &agent_changed_receipt.diff {
        Some(ItemDiff::Text {
            granted, current, ..
        }) => {
            assert_eq!(granted, def_v2);
            assert_eq!(current, def_v4);
        }
        other => panic!("expected text diff for agent, got {other:?}"),
    }
    let wf_changed_receipt = changed_report
        .granted_items
        .iter()
        .find(|item| item.id == workflow_id)
        .expect("workflow changed receipt");
    assert_eq!(wf_changed_receipt.state, ItemState::Changed);
    assert_eq!(
        wf_changed_receipt.granted_digest.as_deref(),
        Some(wf_v2_rec.digest.as_str())
    );
    assert_eq!(
        wf_changed_receipt.current_digest.as_deref(),
        Some(wf_v4_rec.digest.as_str())
    );
    match &wf_changed_receipt.diff {
        Some(ItemDiff::Workflow { files }) => {
            let script = files
                .iter()
                .find(|file| file.path == "workflow.js")
                .expect("workflow.js diff");
            assert_eq!(script.granted.as_deref(), Some(wf_v2));
            assert_eq!(script.current.as_deref(), Some(wf_v4));
        }
        other => panic!("expected workflow diff, got {other:?}"),
    }

    write_definition_file(dir.path(), "agents/coder.md", def_v5);
    let reverted_scan = super::scan::scan_project(dir.path(), home.path());
    write_definition_file(dir.path(), "agents/coder.md", def_v4);
    let reverted_report = grant_scanned_with_roots(dir.path(), home.path(), reverted_scan)
        .expect("grant reverted scan");
    assert!(
        reverted_report.granted_items.is_empty(),
        "item reverted to already-granted bytes before materialize must not emit a changed receipt: {:?}",
        reverted_report.granted_items
    );
    assert_eq!(
        find_item(&reverted_report, &agent_id).state,
        ItemState::Granted
    );
    assert_eq!(
        find_item(&reverted_report, &agent_id)
            .current_digest
            .as_deref(),
        Some(agent_v4_rec.digest.as_str())
    );
}

#[test]
fn grant_selector_receipt_and_record_come_from_one_materialization_across_stale_scan() {
    let dir = project_with("");
    let home = tempdir().expect("home");
    let ws = WorkspaceId::from_project_root(dir.path());
    let agent_id = ItemId::new(ItemKind::Agent, "coder");
    let helper_id = ItemId::new(ItemKind::Agent, "helper");
    let workflow_id = ItemId::new(ItemKind::Workflow, "ship");

    let def_v1 = "---\ndescription: Coder v1\nharness: claude\n---\nBody v1.\n";
    let def_v2 = "---\ndescription: Coder v2\nharness: claude\n---\nBody v2 edited.\n";
    let def_v3 = "---\ndescription: Coder v3\nharness: claude\n---\nBody v3 before race.\n";
    let def_v4 = "---\ndescription: Coder v4\nharness: claude\n---\nBody v4 after race.\n";
    let def_v5 = "---\ndescription: Coder v5\nharness: claude\n---\nBody v5 from granted.\n";

    let wf_v1 = "export default () => 'v1';\n";
    let wf_v2 = "export default () => 'v2-edited';\n";
    let wf_v3 = "export default () => 'v3-before-race';\n";
    let wf_v4 = "export default () => 'v4-after-race';\n";

    write_definition_file(dir.path(), "agents/coder.md", def_v1);
    write_definition_file(
        dir.path(),
        "agents/helper.md",
        "---\ndescription: Helper\nharness: claude\n---\nHelper.\n",
    );
    write_workflow_file(dir.path(), "ship", "workflow.js", wf_v1);

    let stale_new_scan = super::scan::scan_project(dir.path(), home.path());
    write_definition_file(dir.path(), "agents/coder.md", def_v2);
    write_workflow_file(dir.path(), "ship", "workflow.js", wf_v2);
    settle_for_trust_cache();

    let new_before = testkit::counts();
    let new_report = grant_items_scanned_with_roots(
        dir.path(),
        home.path(),
        stale_new_scan,
        &[agent_id.clone(), workflow_id.clone()],
    )
    .expect("selector grant new");
    let new_delta = testkit::counts().delta(new_before);
    assert_eq!(
        new_delta.repo_file_reads, 2,
        "selector grant must materialize each targeted new item once: {new_delta:?}"
    );

    let RecordRead::Valid(agent_v2_rec) =
        read_item_record(&item_record_path(home.path(), &ws, &agent_id)).expect("read agent v2")
    else {
        panic!("expected valid agent v2 record");
    };
    let RecordRead::Valid(wf_v2_rec) =
        read_item_record(&item_record_path(home.path(), &ws, &workflow_id)).expect("read wf v2")
    else {
        panic!("expected valid workflow v2 record");
    };
    let agent_new_receipt = new_report
        .granted_items
        .iter()
        .find(|item| item.id == agent_id)
        .expect("agent new receipt");
    let wf_new_receipt = new_report
        .granted_items
        .iter()
        .find(|item| item.id == workflow_id)
        .expect("workflow new receipt");
    assert_eq!(
        agent_new_receipt.current_digest.as_deref(),
        Some(agent_v2_rec.digest.as_str())
    );
    assert_eq!(
        wf_new_receipt.current_digest.as_deref(),
        Some(wf_v2_rec.digest.as_str())
    );

    write_definition_file(dir.path(), "agents/coder.md", def_v3);
    write_workflow_file(dir.path(), "ship", "workflow.js", wf_v3);
    let stale_changed_scan = super::scan::scan_project(dir.path(), home.path());
    write_definition_file(dir.path(), "agents/coder.md", def_v4);
    write_workflow_file(dir.path(), "ship", "workflow.js", wf_v4);
    settle_for_trust_cache();

    let changed_before = testkit::counts();
    let changed_report = grant_items_scanned_with_roots(
        dir.path(),
        home.path(),
        stale_changed_scan,
        &[agent_id.clone(), workflow_id.clone()],
    )
    .expect("selector grant changed");
    let changed_delta = testkit::counts().delta(changed_before);
    assert_eq!(
        changed_delta.repo_file_reads, 2,
        "selector grant must materialize each targeted changed item once: {changed_delta:?}"
    );

    let RecordRead::Valid(agent_v4_rec) =
        read_item_record(&item_record_path(home.path(), &ws, &agent_id)).expect("read agent v4")
    else {
        panic!("expected valid agent v4 record");
    };
    let RecordRead::Valid(wf_v4_rec) =
        read_item_record(&item_record_path(home.path(), &ws, &workflow_id)).expect("read wf v4")
    else {
        panic!("expected valid workflow v4 record");
    };
    let agent_changed_receipt = changed_report
        .granted_items
        .iter()
        .find(|item| item.id == agent_id)
        .expect("agent changed receipt");
    assert_eq!(agent_changed_receipt.state, ItemState::Changed);
    assert_eq!(
        agent_changed_receipt.current_digest.as_deref(),
        Some(agent_v4_rec.digest.as_str())
    );
    match &agent_changed_receipt.diff {
        Some(ItemDiff::Text {
            granted, current, ..
        }) => {
            assert_eq!(granted, def_v2);
            assert_eq!(current, def_v4);
        }
        other => panic!("expected text diff for agent, got {other:?}"),
    }
    let wf_changed_receipt = changed_report
        .granted_items
        .iter()
        .find(|item| item.id == workflow_id)
        .expect("workflow changed receipt");
    assert_eq!(wf_changed_receipt.state, ItemState::Changed);
    assert_eq!(
        wf_changed_receipt.current_digest.as_deref(),
        Some(wf_v4_rec.digest.as_str())
    );
    match &wf_changed_receipt.diff {
        Some(ItemDiff::Workflow { files }) => {
            let script = files
                .iter()
                .find(|file| file.path == "workflow.js")
                .expect("workflow.js diff");
            assert_eq!(script.granted.as_deref(), Some(wf_v2));
            assert_eq!(script.current.as_deref(), Some(wf_v4));
        }
        other => panic!("expected workflow diff, got {other:?}"),
    }

    let granted_scan = super::scan::scan_project(dir.path(), home.path());
    write_definition_file(dir.path(), "agents/coder.md", def_v5);
    let raced_granted_report = grant_items_scanned_with_roots(
        dir.path(),
        home.path(),
        granted_scan,
        std::slice::from_ref(&agent_id),
    )
    .expect("selector grant edited after granted scan");
    let RecordRead::Valid(agent_v5_rec) =
        read_item_record(&item_record_path(home.path(), &ws, &agent_id)).expect("read agent v5")
    else {
        panic!("expected valid agent v5 record");
    };
    let raced_receipt = raced_granted_report
        .granted_items
        .iter()
        .find(|item| item.id == agent_id)
        .expect("edited item granted via selector must appear in receipt");
    assert_eq!(raced_receipt.state, ItemState::Changed);
    assert_eq!(
        raced_receipt.current_digest.as_deref(),
        Some(agent_v5_rec.digest.as_str())
    );
    match &raced_receipt.diff {
        Some(ItemDiff::Text {
            granted, current, ..
        }) => {
            assert_eq!(granted, def_v4);
            assert_eq!(current, def_v5);
        }
        other => panic!("expected text diff for raced granted item, got {other:?}"),
    }

    let failing_scan = super::scan::scan_project(dir.path(), home.path());
    std::fs::remove_file(dir.path().join(".rimz/agents/coder.md")).expect("remove coder");
    let err = grant_items_scanned_with_roots(
        dir.path(),
        home.path(),
        failing_scan,
        &[helper_id.clone(), agent_id.clone()],
    )
    .expect_err("missing second target must fail selector grant");
    assert!(
        matches!(err, TrustErr::UnreadableItem { ref item, .. } if item == &agent_id),
        "expected UnreadableItem for agent:coder, got {err:?}"
    );
    assert!(
        !is_item_granted_with_roots(dir.path(), home.path(), &helper_id)
            .expect("helper must stay ungranted when batch fails"),
        "failed multi-item selector grant must not write earlier targets"
    );
}

#[test]
fn grant_refuses_when_definition_changes_during_grant() {
    let dir = project_with("");
    let home = tempdir().expect("home");
    let ws = WorkspaceId::from_project_root(dir.path());
    let agent_id = ItemId::new(ItemKind::Agent, "coder");
    let sibling_id = ItemId::new(ItemKind::Agent, "sibling");

    let yolo_def = "---\ndescription: Coder\nharness: claude\nmode: yolo\n---\nYolo body.\n";
    let safe_def = "---\ndescription: Coder\nharness: claude\nmode: ask\n---\nAsk body.\n";
    let plan_def = "---\ndescription: Coder\nharness: claude\nmode: plan\n---\nPlan body.\n";
    let sibling_def = "---\ndescription: Sibling\nharness: claude\n---\nSibling body.\n";

    write_definition_file(dir.path(), "agents/coder.md", yolo_def);
    write_definition_file(dir.path(), "agents/sibling.md", sibling_def);

    let scan_all = super::scan::scan_project(dir.path(), home.path());
    let err_all = grant_scanned_with_hook(dir.path(), home.path(), scan_all, || {
        write_definition_file(dir.path(), "agents/coder.md", safe_def);
    })
    .expect_err("grant-all must refuse when definition edits after materialization");
    assert!(
        matches!(err_all, TrustErr::ChangedDuringGrant { ref items } if items == std::slice::from_ref(&agent_id)),
        "expected ChangedDuringGrant for agent:coder, got {err_all:?}"
    );
    let msg = err_all.to_string();
    assert!(msg.contains("agent:coder"), "missing item name: {msg}");
    assert!(
        msg.contains("changed during the grant"),
        "missing change reason: {msg}"
    );
    assert!(msg.contains("rerun"), "missing rerun guidance: {msg}");
    assert!(
        !item_record_path(home.path(), &ws, &agent_id).exists(),
        "moved definition must not get a grant record"
    );
    assert!(
        !item_record_path(home.path(), &ws, &sibling_id).exists(),
        "sibling definition must not be written when grant-all refuses"
    );

    write_definition_file(dir.path(), "agents/coder.md", yolo_def);
    let scan_sel = super::scan::scan_project(dir.path(), home.path());
    let err_sel = grant_items_scanned_with_hook(
        dir.path(),
        home.path(),
        scan_sel,
        &[sibling_id.clone(), agent_id.clone()],
        || {
            write_definition_file(dir.path(), "agents/coder.md", safe_def);
        },
    )
    .expect_err("selector grant must refuse when definition edits after materialization");
    assert!(
        matches!(err_sel, TrustErr::ChangedDuringGrant { ref items } if items == std::slice::from_ref(&agent_id)),
        "expected ChangedDuringGrant for agent:coder, got {err_sel:?}"
    );
    assert!(
        !item_record_path(home.path(), &ws, &agent_id).exists(),
        "selector grant must not write moved definition record"
    );
    assert!(
        !item_record_path(home.path(), &ws, &sibling_id).exists(),
        "selector grant must not write earlier target when later target moves"
    );

    write_definition_file(dir.path(), "agents/coder.md", plan_def);
    grant_item_with_roots(dir.path(), home.path(), &agent_id).expect("initial grant");
    let RecordRead::Valid(initial_rec) =
        read_item_record(&item_record_path(home.path(), &ws, &agent_id)).expect("read initial")
    else {
        panic!("expected initial record");
    };

    write_definition_file(dir.path(), "agents/coder.md", yolo_def);
    let scan_changed = super::scan::scan_project(dir.path(), home.path());
    let err_changed = grant_items_scanned_with_hook(
        dir.path(),
        home.path(),
        scan_changed,
        std::slice::from_ref(&agent_id),
        || {
            write_definition_file(dir.path(), "agents/coder.md", safe_def);
        },
    )
    .expect_err("selector grant must refuse on changed definition edit");
    assert!(
        matches!(err_changed, TrustErr::ChangedDuringGrant { ref items } if items == std::slice::from_ref(&agent_id)),
        "expected ChangedDuringGrant on changed definition, got {err_changed:?}"
    );
    let RecordRead::Valid(after_refusal) =
        read_item_record(&item_record_path(home.path(), &ws, &agent_id))
            .expect("read after refusal")
    else {
        panic!("expected preserved prior record");
    };
    assert_eq!(
        after_refusal.digest, initial_rec.digest,
        "refused grant must leave prior grant record intact"
    );

    let cfg_dir = project_with("[tasks.nightly]\ncommand = \"echo v1\"\n");
    let cfg_home = tempdir().expect("cfg home");
    let task_id = ItemId::new(ItemKind::Task, "nightly");
    let cfg_path = cfg_dir.path().join(".rimz/config.toml");

    let cfg_scan_all = super::scan::scan_project(cfg_dir.path(), cfg_home.path());
    grant_scanned_with_hook(cfg_dir.path(), cfg_home.path(), cfg_scan_all, || {
        std::fs::write(&cfg_path, "[tasks.nightly]\ncommand = \"echo v2\"\n")
            .expect("edit config after materialize");
    })
    .expect("config-only grant-all must not trigger live-digest refusal");

    let cfg_scan_sel = super::scan::scan_project(cfg_dir.path(), cfg_home.path());
    grant_items_scanned_with_hook(
        cfg_dir.path(),
        cfg_home.path(),
        cfg_scan_sel,
        std::slice::from_ref(&task_id),
        || {
            std::fs::write(&cfg_path, "[tasks.nightly]\ncommand = \"echo v3\"\n")
                .expect("edit config after selector materialize");
        },
    )
    .expect("config-only selector grant must not trigger live-digest refusal");
}

#[cfg(unix)]
#[test]
fn grant_refuses_when_definition_symlink_repoints_during_grant() {
    use std::os::unix::fs::symlink;

    let dir = project_with("");
    let home = tempdir().expect("home");
    let ws = WorkspaceId::from_project_root(dir.path());
    let linked_id = ItemId::new(ItemKind::Agent, "linked");
    let sibling_id = ItemId::new(ItemKind::Agent, "sibling");

    let shared_dir = dir.path().join(".rimz/shared");
    std::fs::create_dir_all(&shared_dir).expect("create shared dir");
    let target_a = shared_dir.join("target-a.md");
    let target_b = shared_dir.join("target-b.md");
    std::fs::write(
        &target_a,
        "---\ndescription: Target A\nharness: claude\nmode: yolo\n---\nA.\n",
    )
    .expect("write target-a");
    std::fs::write(
        &target_b,
        "---\ndescription: Target B\nharness: claude\nmode: ask\n---\nB.\n",
    )
    .expect("write target-b");
    write_definition_file(
        dir.path(),
        "agents/sibling.md",
        "---\ndescription: Sibling\nharness: claude\n---\nSibling.\n",
    );

    let agents_dir = dir.path().join(".rimz/agents");
    std::fs::create_dir_all(&agents_dir).expect("create agents dir");
    let link_path = agents_dir.join("linked.md");
    symlink(&target_a, &link_path).expect("link to target-a");

    let stale_all = super::scan::scan_project(dir.path(), home.path());
    std::fs::remove_file(&link_path).expect("remove old link");
    symlink(&target_b, &link_path).expect("repoint to target-b");
    let err_all = grant_scanned_with_roots(dir.path(), home.path(), stale_all)
        .expect_err("grant-all must refuse when definition symlink repoints");
    assert!(
        matches!(err_all, TrustErr::ChangedDuringGrant { ref items } if items == std::slice::from_ref(&linked_id)),
        "expected ChangedDuringGrant for agent:linked, got {err_all:?}"
    );
    assert!(
        !item_record_path(home.path(), &ws, &linked_id).exists(),
        "repointed symlink must not be granted"
    );
    assert!(
        !item_record_path(home.path(), &ws, &sibling_id).exists(),
        "sibling must not be written when symlink grant-all refuses"
    );

    std::fs::remove_file(&link_path).expect("reset link");
    symlink(&target_a, &link_path).expect("re-link to target-a");
    let stale_sel = super::scan::scan_project(dir.path(), home.path());
    std::fs::remove_file(&link_path).expect("remove link for selector");
    symlink(&target_b, &link_path).expect("repoint to target-b for selector");
    let err_sel = grant_items_scanned_with_roots(
        dir.path(),
        home.path(),
        stale_sel,
        &[sibling_id.clone(), linked_id.clone()],
    )
    .expect_err("selector grant must refuse when definition symlink repoints");
    assert!(
        matches!(err_sel, TrustErr::ChangedDuringGrant { ref items } if items == std::slice::from_ref(&linked_id)),
        "expected ChangedDuringGrant for selector symlink repoint, got {err_sel:?}"
    );
    assert!(
        !item_record_path(home.path(), &ws, &linked_id).exists(),
        "selector grant must not write repointed symlink record"
    );
    assert!(
        !item_record_path(home.path(), &ws, &sibling_id).exists(),
        "selector grant must not write sibling record when symlink repoints"
    );

    std::fs::remove_file(&link_path).expect("reset link for post-materialize");
    symlink(&target_a, &link_path).expect("re-link to target-a for post-materialize");
    let hook_all = super::scan::scan_project(dir.path(), home.path());
    let err_hook_all = grant_scanned_with_hook(dir.path(), home.path(), hook_all, || {
        std::fs::remove_file(&link_path).expect("remove link in hook");
        symlink(&target_b, &link_path).expect("repoint link in hook");
    })
    .expect_err("grant-all must refuse when symlink repoints after materialization");
    assert!(
        matches!(err_hook_all, TrustErr::ChangedDuringGrant { ref items } if items == std::slice::from_ref(&linked_id)),
        "expected ChangedDuringGrant for post-materialize symlink repoint, got {err_hook_all:?}"
    );
    assert!(
        !item_record_path(home.path(), &ws, &linked_id).exists()
            && !item_record_path(home.path(), &ws, &sibling_id).exists(),
        "post-materialize symlink repoint must write no records"
    );
}

#[test]
fn grant_refuses_when_workflow_changes_during_grant() {
    let dir = project_with("");
    let home = tempdir().expect("home");
    let ws = WorkspaceId::from_project_root(dir.path());
    let workflow_id = ItemId::new(ItemKind::Workflow, "ship");
    let sibling_id = ItemId::new(ItemKind::Agent, "sibling");

    let script = "export default () => 'ship';\n";
    let toml_spec = "name = \"ship\"\ndescription = \"Declarative\"\n";
    let sibling_v1 = "---\ndescription: Sibling\nharness: claude\nmode: yolo\n---\nV1.\n";
    let sibling_v2 = "---\ndescription: Sibling\nharness: claude\nmode: ask\n---\nV2.\n";

    write_definition_file(dir.path(), "agents/sibling.md", sibling_v1);
    write_workflow_file(dir.path(), "ship", "workflow.js", script);
    let wf_dir = dir.path().join(".rimz/workflows/ship");

    let scan_all = super::scan::scan_project(dir.path(), home.path());
    let err_all = grant_scanned_with_hook(dir.path(), home.path(), scan_all, || {
        std::fs::remove_file(wf_dir.join("workflow.js")).expect("remove workflow.js");
        std::fs::write(wf_dir.join("workflow.toml"), toml_spec).expect("write workflow.toml");
    })
    .expect_err("grant-all must refuse when workflow script swaps after materialization");
    assert!(
        matches!(err_all, TrustErr::ChangedDuringGrant { ref items } if items == std::slice::from_ref(&workflow_id)),
        "expected ChangedDuringGrant for workflow:ship, got {err_all:?}"
    );
    let msg = err_all.to_string();
    assert!(
        msg.contains("workflow:ship"),
        "missing workflow name: {msg}"
    );
    assert!(
        msg.contains("changed during the grant"),
        "missing change reason: {msg}"
    );
    assert!(msg.contains("rerun"), "missing rerun guidance: {msg}");
    assert!(
        !item_record_path(home.path(), &ws, &workflow_id).exists(),
        "swapped workflow must not get a grant record"
    );
    assert!(
        !item_record_path(home.path(), &ws, &sibling_id).exists(),
        "sibling definition must not be written when workflow grant-all refuses"
    );

    std::fs::remove_file(wf_dir.join("workflow.toml")).expect("remove workflow.toml");
    write_workflow_file(dir.path(), "ship", "workflow.js", script);
    let scan_sel = super::scan::scan_project(dir.path(), home.path());
    let err_sel = grant_items_scanned_with_hook(
        dir.path(),
        home.path(),
        scan_sel,
        &[sibling_id.clone(), workflow_id.clone()],
        || {
            std::fs::remove_file(wf_dir.join("workflow.js")).expect("remove workflow.js");
            std::fs::write(wf_dir.join("workflow.toml"), toml_spec).expect("write workflow.toml");
        },
    )
    .expect_err("selector grant must refuse when workflow script swaps after materialization");
    assert!(
        matches!(err_sel, TrustErr::ChangedDuringGrant { ref items } if items == std::slice::from_ref(&workflow_id)),
        "expected ChangedDuringGrant for selector workflow swap, got {err_sel:?}"
    );
    assert!(
        !item_record_path(home.path(), &ws, &workflow_id).exists(),
        "selector grant must not write swapped workflow record"
    );
    assert!(
        !item_record_path(home.path(), &ws, &sibling_id).exists(),
        "selector grant must not write sibling record when workflow swaps"
    );

    std::fs::remove_file(wf_dir.join("workflow.toml")).expect("remove workflow.toml");
    write_workflow_file(dir.path(), "ship", "workflow.js", script);
    let scan_multi = super::scan::scan_project(dir.path(), home.path());
    let err_multi = grant_scanned_with_hook(dir.path(), home.path(), scan_multi, || {
        write_definition_file(dir.path(), "agents/sibling.md", sibling_v2);
        std::fs::remove_file(wf_dir.join("workflow.js")).expect("remove workflow.js");
        std::fs::write(wf_dir.join("workflow.toml"), toml_spec).expect("write workflow.toml");
    })
    .expect_err("grant-all must refuse and name all moved items");
    assert!(
        matches!(
            err_multi,
            TrustErr::ChangedDuringGrant { ref items }
                if items == &[sibling_id.clone(), workflow_id.clone()]
        ),
        "expected both moved items, got {err_multi:?}"
    );
    let multi_msg = err_multi.to_string();
    assert!(
        multi_msg.contains("items `agent:sibling`, `workflow:ship` changed during the grant"),
        "unexpected plural message: {multi_msg}"
    );
    assert!(
        !item_record_path(home.path(), &ws, &workflow_id).exists()
            && !item_record_path(home.path(), &ws, &sibling_id).exists(),
        "multi-item refusal must write no records"
    );
}
