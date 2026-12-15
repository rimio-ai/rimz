use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{
    ClaimResolution, ItemFate, ItemType, PackClaim, PackItem, PackName, Problem, ResolvedPacks,
};

const SCRIPT: &str = "workflow.js";

pub(crate) struct InstalledWorkflows {
    resolved: BTreeMap<String, ClaimResolution>,
    items: Vec<PackItem>,
    problems: Vec<(PackName, Problem)>,
}

impl InstalledWorkflows {
    pub(crate) fn load(agents_home: &Path) -> std::io::Result<Self> {
        Self::from_packs(agents_home, &super::resolve(agents_home))
    }

    pub(crate) fn from_packs(
        agents_home: &Path,
        resolved: &ResolvedPacks,
    ) -> std::io::Result<Self> {
        let home = crate::disk::paths::workflows_dir_under(agents_home);
        let mut home_claims = BTreeMap::new();
        match std::fs::read_dir(&home) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    if let Some(name) = path.file_name().and_then(std::ffi::OsStr::to_str)
                        && path.is_dir()
                    {
                        home_claims.insert(name.to_owned(), path);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut shipped = Vec::new();
        let mut problems = Vec::new();
        for pack in &resolved.packs {
            let root = crate::disk::paths::workflows_dir_under(&pack.root);
            let entries = match std::fs::read_dir(&root) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    problems.push((pack.name.clone(), problem(&root, &error)));
                    continue;
                }
            };
            for entry in entries {
                let path = match entry {
                    Ok(entry) => entry.path(),
                    Err(error) => {
                        problems.push((pack.name.clone(), problem(&root, &error)));
                        break;
                    }
                };
                let Some(name) = workflow_name(&path) else {
                    continue;
                };
                let has_legacy_table = crate::disk::paths::workflow_spec_file(&path).is_file();
                let has_script = path.join(SCRIPT).is_file();
                if !has_legacy_table && !has_script {
                    continue;
                }
                shipped.push((pack, name, path));
            }
        }
        shipped.sort_by(|a, b| (&a.1, &a.2).cmp(&(&b.1, &b.2)));
        let resolved = super::resolve_claims(
            home_claims,
            shipped.iter().map(|(pack, name, path)| PackClaim {
                name: name.clone(),
                kind: ItemType::Workflows,
                pack: pack.name.clone(),
                path: path.clone(),
                excluded: pack.excluded.contains(ItemType::Workflows, name),
            }),
        );
        let items = shipped
            .into_iter()
            .map(|(pack, name, path)| {
                let fate = pack
                    .excluded
                    .fate(ItemType::Workflows, &name)
                    .unwrap_or_else(|| ItemFate::from(&resolved[&name]));
                PackItem {
                    pack: pack.name.clone(),
                    kind: ItemType::Workflows,
                    name,
                    path,
                    fate,
                }
            })
            .collect();
        Ok(Self {
            resolved,
            items,
            problems,
        })
    }

    pub(crate) fn find(&self, name: &str) -> Result<Option<&Path>, &str> {
        match self.resolved.get(name) {
            None => Ok(None),
            Some(ClaimResolution::Home(path)) => Ok(Some(path)),
            Some(ClaimResolution::Pack(claim)) => Ok(Some(&claim.path)),
            Some(ClaimResolution::Conflict { message, .. }) => Err(message),
        }
    }

    pub(crate) fn active(&self) -> impl Iterator<Item = (&str, &Path)> {
        self.resolved
            .iter()
            .filter_map(|(name, claim)| match claim {
                ClaimResolution::Home(path) => Some((name.as_str(), path.as_path())),
                ClaimResolution::Pack(claim) => Some((name.as_str(), claim.path.as_path())),
                ClaimResolution::Conflict { .. } => None,
            })
    }

    pub(crate) fn entries(&self) -> impl Iterator<Item = (&str, &ClaimResolution, Vec<&PackName>)> {
        self.resolved.iter().map(|(name, resolution)| {
            let mut overrides = Vec::new();
            if matches!(resolution, ClaimResolution::Home(_)) {
                overrides.extend(self.items.iter().filter_map(|item| {
                    (item.name == *name && matches!(item.fate, ItemFate::Overridden { .. }))
                        .then_some(&item.pack)
                }));
                overrides.sort();
                overrides.dedup();
            }
            (name.as_str(), resolution, overrides)
        })
    }

    pub(crate) fn into_pack_items(
        mut self,
        check: impl Fn(&Path) -> Result<(), String>,
    ) -> (Vec<PackItem>, Vec<(PackName, Problem)>) {
        for item in &mut self.items {
            if item.fate != ItemFate::Loads {
                continue;
            }
            if let Err(message) = check(&item.path) {
                item.fate = ItemFate::Failed {
                    message: super::one_line(&message),
                };
            }
        }
        (self.items, self.problems)
    }
}

enum EntryFile {
    Absent,
    File(PathBuf),
    NonFile,
}

fn check_entry_file(
    dir: &Path,
    canon_dir: &mut Option<PathBuf>,
    path: &Path,
) -> Result<EntryFile, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(EntryFile::Absent),
        Err(error) => return Err(format!("reading {}: {error}", path.display())),
    };
    if !meta.file_type().is_symlink() {
        return Ok(if meta.is_file() {
            EntryFile::File(path.to_path_buf())
        } else {
            EntryFile::NonFile
        });
    }
    let root = match canon_dir {
        Some(root) => root,
        None => match dir.canonicalize() {
            Ok(root) => canon_dir.insert(root),
            Err(error) => return Err(format!("reading {}: {error}", dir.display())),
        },
    };
    let target = match path.canonicalize() {
        Ok(target) if target.starts_with(root) => target,
        Ok(_) => {
            return Err(format!(
                "{} links outside the workflow's directory",
                path.display()
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "{} links outside the workflow's directory",
                path.display()
            ));
        }
        Err(error) => return Err(format!("reading {}: {error}", path.display())),
    };
    match std::fs::metadata(&target) {
        Ok(target_meta) if target_meta.is_file() => Ok(EntryFile::File(target)),
        Ok(_) => Ok(EntryFile::NonFile),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "{} links outside the workflow's directory",
            path.display()
        )),
        Err(error) => Err(format!("reading {}: {error}", path.display())),
    }
}

pub(crate) fn require_script(dir: &Path) -> Result<PathBuf, String> {
    let mut canon_dir = None;
    let script = dir.join(SCRIPT);
    let table = crate::disk::paths::workflow_spec_file(dir);
    let script_entry = check_entry_file(dir, &mut canon_dir, &script)?;
    let table_entry = check_entry_file(dir, &mut canon_dir, &table)?;
    if let EntryFile::File(resolved) = script_entry {
        return Ok(resolved);
    }
    if matches!(table_entry, EntryFile::File(_)) {
        return Err(format!(
            "{} is a table-format workflow, a format RimZ no longer runs; write its steps as a \
             script in {} (`rimz workflow types` prints the globals a script calls)",
            table.display(),
            script.display()
        ));
    }
    Err(format!("{}: no {SCRIPT} here", dir.display()))
}

pub(crate) fn refuse_embedded_trees(
    dir: &Path,
    installed_name: Option<&str>,
) -> Result<(), String> {
    if installed_name.is_some_and(super::safe_name) {
        return Ok(());
    }
    let mut trees = Vec::new();
    if dir.join("agents").is_dir() {
        trees.push("`agents/`");
    }
    if dir.join("subagents").is_dir() {
        trees.push("`subagents/`");
    }
    if trees.is_empty() {
        return Ok(());
    }
    let trees = if trees.len() == 1 {
        format!("embedded definition tree {}", trees[0])
    } else {
        format!("embedded definition trees {}", trees.join(" and "))
    };
    if let Some(name) = installed_name {
        Err(format!(
            "{} holds {trees}, and workflow folder name {name:?} cannot hold embedded \
             definitions; rename the workflow directory to use only ASCII letters, digits, `_`, \
             and `-`",
            dir.display()
        ))
    } else {
        let workflows = crate::disk::paths::workflows_dir_under(&crate::disk::paths::agents_home());
        Err(format!(
            "{} holds {trees}; install this folder under .rimz/workflows/, {}, or in a pack and \
             start it by name",
            dir.display(),
            workflows.display()
        ))
    }
}

fn workflow_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    (!name.starts_with('.')).then(|| name.to_owned())
}

fn problem(path: &Path, error: &std::io::Error) -> Problem {
    Problem {
        path: path.to_owned(),
        message: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path) {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join(SCRIPT), "").unwrap();
    }

    fn refuse_bad_prefixed_on_two_lines(dir: &Path) -> Result<(), String> {
        let name = dir.file_name().unwrap().to_str().unwrap();
        match name.starts_with("bad") {
            true => Err(format!("{name}: refused\nsecond line")),
            false => Ok(()),
        }
    }

    #[test]
    fn home_wins_packs_claim_by_name_and_exclusions_and_conflicts_hold() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let source = root.path().join("source");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(
            source.join("rimz-packs.toml"),
            "[[pack]]\nname = 'crew'\ndescription = 'Crew'\npath = 'crew'\n\
             [[pack]]\nname = 'tools'\ndescription = 'Tools'\npath = 'tools'\n",
        )
        .unwrap();
        for dir in [
            "crew/workflows/ship",
            "crew/workflows/both",
            "crew/workflows/mine",
            "crew/workflows/.draft",
            "tools/workflows/both",
        ] {
            write(&source.join(dir));
        }
        std::fs::create_dir_all(source.join("crew/workflows/notes")).unwrap();
        write(&home.join("workflows/mine"));
        write(&home.join("workflows/own"));
        write(&home.join("workflows/.draft"));
        write(&home.join("workflows/group/nested"));
        crate::packs::install(&home, &source).unwrap();
        let entry = home.join("packs/source");
        let installed = InstalledWorkflows::load(&home).unwrap();
        let conflict = installed.find("both").unwrap_err().to_owned();
        assert!(
            conflict.starts_with("pack conflict for `both`: crew (")
                && conflict.contains("), tools ("),
            "{conflict}"
        );
        for (name, dir) in [
            ("group", home.join("workflows/group")),
            ("mine", home.join("workflows/mine")),
            ("ship", entry.join("crew/workflows/ship")),
        ] {
            assert_eq!(installed.find(name), Ok(Some(dir.as_path())), "{name}");
        }
        assert_eq!(installed.find("notes"), Ok(None));
        assert_eq!(
            installed.find(".draft"),
            Ok(Some(home.join("workflows/.draft").as_path())),
            "a home dot entry resolves by name while a pack's stays unclaimed"
        );
        let conflicting = InstalledWorkflows::load(&home)
            .unwrap()
            .into_pack_items(refuse_bad_prefixed_on_two_lines)
            .0;
        assert!(
            conflicting
                .iter()
                .filter(|item| item.name == "both")
                .all(|item| matches!(item.fate, ItemFate::Conflict { .. })),
            "{conflicting:?}"
        );

        crate::packs::exclude(
            &home,
            &"tools".parse().unwrap(),
            &crate::packs::ExclusionTarget::Type(ItemType::Workflows),
        )
        .unwrap();
        crate::packs::exclude(
            &home,
            &"crew".parse().unwrap(),
            &crate::packs::ExclusionTarget::Item(crate::packs::ItemKey {
                kind: ItemType::Workflows,
                name: "ship".into(),
            }),
        )
        .unwrap();
        let installed = InstalledWorkflows::load(&home).unwrap();
        assert_eq!(
            installed.find("both"),
            Ok(Some(entry.join("crew/workflows/both").as_path()))
        );
        assert_eq!(installed.find("ship"), Ok(None));
        for name in ["bad-syntax", "bad-binary"] {
            write(&source.join("crew/workflows").join(name));
        }
        let installed = InstalledWorkflows::load(&home).unwrap();
        assert!(installed.find("bad-syntax").unwrap().is_some());
        let (failed, fates): (Vec<_>, Vec<_>) = installed
            .into_pack_items(refuse_bad_prefixed_on_two_lines)
            .0
            .into_iter()
            .map(|item| (item.pack.as_str().to_owned(), item.name, item.fate))
            .partition(|(_, _, fate)| matches!(fate, ItemFate::Failed { .. }));
        let failed: Vec<_> = failed
            .iter()
            .map(|(_, name, fate)| (name.as_str(), fate.problem().unwrap()))
            .collect();
        assert_eq!(
            failed.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            ["bad-binary", "bad-syntax"],
            "{failed:?}"
        );
        for (_, message) in &failed {
            assert_eq!(message.lines().count(), 1, "{message:?}");
        }
        assert_eq!(
            fates,
            [
                ("crew".to_owned(), "both".to_owned(), ItemFate::Loads),
                ("tools".into(), "both".into(), ItemFate::ExcludedType),
                (
                    "crew".into(),
                    "mine".into(),
                    ItemFate::Overridden {
                        path: home.join("workflows/mine")
                    }
                ),
                ("crew".into(), "ship".into(), ItemFate::Excluded),
            ]
        );
    }

    #[test]
    fn entries_reports_origin_overrides_and_conflicts_in_name_order() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let source = root.path().join("source");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(
            source.join("rimz-packs.toml"),
            "[[pack]]\nname = 'crew'\ndescription = 'Crew'\npath = 'crew'\n\
             [[pack]]\nname = 'tools'\ndescription = 'Tools'\npath = 'tools'\n",
        )
        .unwrap();
        for dir in [
            "crew/workflows/both",
            "crew/workflows/drop",
            "crew/workflows/override-one",
            "crew/workflows/override-two",
            "crew/workflows/ship",
            "tools/workflows/both",
            "tools/workflows/override-two",
        ] {
            write(&source.join(dir));
        }
        write(&home.join("workflows/local"));
        write(&home.join("workflows/override-one"));
        write(&home.join("workflows/override-two"));
        crate::packs::install(&home, &source).unwrap();
        crate::packs::exclude(
            &home,
            &"crew".parse().unwrap(),
            &crate::packs::ExclusionTarget::Item(crate::packs::ItemKey {
                kind: ItemType::Workflows,
                name: "drop".into(),
            }),
        )
        .unwrap();

        let installed = InstalledWorkflows::load(&home).unwrap();
        let summary: Vec<_> = installed
            .entries()
            .map(|(name, resolution, overrides)| {
                let kind = match resolution {
                    ClaimResolution::Home(_) => "home".to_owned(),
                    ClaimResolution::Pack(claim) => format!("pack:{}", claim.pack),
                    ClaimResolution::Conflict { claims, .. } => format!(
                        "conflict:{}",
                        claims
                            .iter()
                            .map(|claim| claim.pack.as_str())
                            .collect::<Vec<_>>()
                            .join(",")
                    ),
                };
                let overrides: Vec<&str> = overrides.into_iter().map(PackName::as_str).collect();
                (name.to_owned(), kind, overrides)
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("both".into(), "conflict:crew,tools".into(), vec![]),
                ("local".into(), "home".into(), vec![]),
                ("override-one".into(), "home".into(), vec!["crew"]),
                ("override-two".into(), "home".into(), vec!["crew", "tools"]),
                ("ship".into(), "pack:crew".into(), vec![]),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn require_script_refuses_escaping_and_dangling_entry_symlinks_and_resolves_contained_target() {
        use std::os::unix::fs::symlink;

        let outer = tempfile::tempdir().unwrap();
        let outside_js = outer.path().join("outside.js");
        let outside_toml = outer.path().join("outside.toml");
        std::fs::write(&outside_js, "export default () => 'outside';\n").unwrap();
        std::fs::write(&outside_toml, "name = 'outside'\n").unwrap();

        let make_dir = |name: &str| {
            let dir = outer.path().join("workflows").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        };

        let escaping_js = make_dir("escaping_js");
        symlink(&outside_js, escaping_js.join("workflow.js")).unwrap();

        let dangling_outside = make_dir("dangling_outside");
        symlink(
            outer.path().join("missing.js"),
            dangling_outside.join("workflow.js"),
        )
        .unwrap();

        let dangling_rel = make_dir("dangling_rel");
        symlink("missing.js", dangling_rel.join("workflow.js")).unwrap();

        let escaping_toml = make_dir("escaping_toml");
        symlink(&outside_toml, escaping_toml.join("workflow.toml")).unwrap();

        let escaping_toml_beside_js = make_dir("escaping_toml_beside_js");
        std::fs::write(
            escaping_toml_beside_js.join("workflow.js"),
            "export default () => 1;\n",
        )
        .unwrap();
        symlink(&outside_toml, escaping_toml_beside_js.join("workflow.toml")).unwrap();

        let dangling_toml_beside_js = make_dir("dangling_toml_beside_js");
        std::fs::write(
            dangling_toml_beside_js.join("workflow.js"),
            "export default () => 1;\n",
        )
        .unwrap();
        symlink(
            "missing.toml",
            dangling_toml_beside_js.join("workflow.toml"),
        )
        .unwrap();

        let escaping_js_beside_toml = make_dir("escaping_js_beside_toml");
        std::fs::write(
            escaping_js_beside_toml.join("workflow.toml"),
            "name = 'x'\n",
        )
        .unwrap();
        symlink(&outside_js, escaping_js_beside_toml.join("workflow.js")).unwrap();

        let contained_file = make_dir("contained_file");
        std::fs::create_dir_all(contained_file.join("scripts")).unwrap();
        let target_js = contained_file.join("scripts/main.js");
        std::fs::write(&target_js, "export default () => 'ok';\n").unwrap();
        symlink("scripts/main.js", contained_file.join("workflow.js")).unwrap();

        let contained_non_file = make_dir("contained_non_file");
        std::fs::create_dir_all(contained_non_file.join("sub")).unwrap();
        symlink("sub", contained_non_file.join("workflow.js")).unwrap();

        let self_loop = make_dir("self_loop");
        symlink("workflow.js", self_loop.join("workflow.js")).unwrap();

        let actual = vec![
            ("escaping_js", require_script(&escaping_js)),
            ("dangling_outside", require_script(&dangling_outside)),
            ("dangling_rel", require_script(&dangling_rel)),
            ("escaping_toml", require_script(&escaping_toml)),
            (
                "escaping_toml_beside_js",
                require_script(&escaping_toml_beside_js),
            ),
            (
                "dangling_toml_beside_js",
                require_script(&dangling_toml_beside_js),
            ),
            (
                "escaping_js_beside_toml",
                require_script(&escaping_js_beside_toml),
            ),
            ("contained_file", require_script(&contained_file)),
            ("contained_non_file", require_script(&contained_non_file)),
        ];
        let expected = vec![
            (
                "escaping_js",
                Err(format!(
                    "{} links outside the workflow's directory",
                    escaping_js.join("workflow.js").display()
                )),
            ),
            (
                "dangling_outside",
                Err(format!(
                    "{} links outside the workflow's directory",
                    dangling_outside.join("workflow.js").display()
                )),
            ),
            (
                "dangling_rel",
                Err(format!(
                    "{} links outside the workflow's directory",
                    dangling_rel.join("workflow.js").display()
                )),
            ),
            (
                "escaping_toml",
                Err(format!(
                    "{} links outside the workflow's directory",
                    escaping_toml.join("workflow.toml").display()
                )),
            ),
            (
                "escaping_toml_beside_js",
                Err(format!(
                    "{} links outside the workflow's directory",
                    escaping_toml_beside_js.join("workflow.toml").display()
                )),
            ),
            (
                "dangling_toml_beside_js",
                Err(format!(
                    "{} links outside the workflow's directory",
                    dangling_toml_beside_js.join("workflow.toml").display()
                )),
            ),
            (
                "escaping_js_beside_toml",
                Err(format!(
                    "{} links outside the workflow's directory",
                    escaping_js_beside_toml.join("workflow.js").display()
                )),
            ),
            ("contained_file", Ok(target_js.canonicalize().unwrap())),
            (
                "contained_non_file",
                Err(format!(
                    "{}: no workflow.js here",
                    contained_non_file.display()
                )),
            ),
        ];
        assert_eq!(actual, expected);

        let loop_err =
            require_script(&self_loop).expect_err("self-looping workflow.js must refuse");
        assert!(
            loop_err.starts_with(&format!(
                "reading {}: ",
                self_loop.join("workflow.js").display()
            )),
            "{loop_err}"
        );
    }
}
