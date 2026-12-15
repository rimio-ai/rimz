use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::disk::paths;
use crate::packs::{ClaimResolution, InstalledWorkflows, PackName};
use crate::trust::{HeldItemRefusal, RepoWorkflowEntry, RepoWorkflowScan, TrustErr};

#[derive(Debug, thiserror::Error)]
pub enum WorkflowPrecedenceErr {
    #[error(transparent)]
    Held(#[from] HeldItemRefusal),
    #[error("{name}: {reason}")]
    Refused { name: String, reason: String },
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    Trust(#[from] TrustErr),
    #[error("reading {path}: {source}")]
    InstalledIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkflowOrigin {
    Repo {
        overrides_home: bool,
        overrides: Vec<PackName>,
    },
    Home {
        overrides: Vec<PackName>,
    },
    Pack(PackName),
}

impl WorkflowOrigin {
    pub fn is_repo(&self) -> bool {
        matches!(self, Self::Repo { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedWorkflow {
    pub name: String,
    pub dir: PathBuf,
    pub origin: WorkflowOrigin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkflowCatalogItem {
    Resolved(ResolvedWorkflow),
    Held {
        name: String,
        overrides_home: bool,
        overrides: Vec<PackName>,
        refusal: HeldItemRefusal,
    },
    Refused {
        name: String,
        overrides_home: bool,
        overrides: Vec<PackName>,
        reason: String,
    },
    Conflict {
        name: String,
        packs: Vec<PackName>,
        message: String,
    },
}

pub struct InstalledWorkflowCatalog {
    repo: RepoWorkflowScan,
    installed: InstalledWorkflows,
}

impl InstalledWorkflowCatalog {
    pub fn load(project_root: &Path) -> Result<Self, WorkflowPrecedenceErr> {
        Self::load_with_roots(project_root, &paths::rimz_home(), &paths::agents_home())
    }

    pub fn load_with_roots(
        project_root: &Path,
        config_root: &Path,
        agents_home: &Path,
    ) -> Result<Self, WorkflowPrecedenceErr> {
        let repo = crate::trust::repo_workflow_scan_with_roots(project_root, config_root)?;
        let installed = InstalledWorkflows::load(agents_home).map_err(|source| {
            WorkflowPrecedenceErr::InstalledIo {
                path: paths::workflows_dir_under(agents_home),
                source,
            }
        })?;
        Ok(Self { repo, installed })
    }

    pub fn is_granted_repo(&self, name: &str) -> bool {
        matches!(
            self.repo.entries.get(name),
            Some(RepoWorkflowEntry::Granted(_))
        )
    }

    fn resolve_machine_in(
        installed: &InstalledWorkflows,
        name: &str,
    ) -> Result<Option<ResolvedWorkflow>, WorkflowPrecedenceErr> {
        let found = installed
            .find(name)
            .map_err(|conflict| WorkflowPrecedenceErr::Conflict(conflict.to_string()))?;
        Ok(found.map(|dir| {
            let origin = match machine_entry(installed, name) {
                Some((ClaimResolution::Home(_), overrides)) => WorkflowOrigin::Home {
                    overrides: overrides.into_iter().cloned().collect(),
                },
                Some((ClaimResolution::Pack(claim), _)) => WorkflowOrigin::Pack(claim.pack.clone()),
                _ => WorkflowOrigin::Home {
                    overrides: Vec::new(),
                },
            };
            ResolvedWorkflow {
                name: name.to_owned(),
                dir: dir.to_owned(),
                origin,
            }
        }))
    }

    pub fn resolve_machine(
        agents_home: &Path,
        name: &str,
    ) -> Result<Option<ResolvedWorkflow>, WorkflowPrecedenceErr> {
        let installed = InstalledWorkflows::load(agents_home).map_err(|source| {
            WorkflowPrecedenceErr::InstalledIo {
                path: paths::workflows_dir_under(agents_home),
                source,
            }
        })?;
        Self::resolve_machine_in(&installed, name)
    }

    pub fn resolve(&self, name: &str) -> Result<Option<ResolvedWorkflow>, WorkflowPrecedenceErr> {
        match self.repo.entries.get(name) {
            Some(RepoWorkflowEntry::Held(refusal)) => {
                return Err(WorkflowPrecedenceErr::Held(refusal.clone()));
            }
            Some(RepoWorkflowEntry::Refused(reason)) => {
                return Err(WorkflowPrecedenceErr::Refused {
                    name: crate::packs::one_line(name),
                    reason: reason.clone(),
                });
            }
            Some(RepoWorkflowEntry::Granted(dir)) => {
                let entry = machine_entry(&self.installed, name);
                let (overrides_home, overrides) = repo_overrides(entry.as_ref());
                return Ok(Some(ResolvedWorkflow {
                    name: name.to_owned(),
                    dir: dir.clone(),
                    origin: WorkflowOrigin::Repo {
                        overrides_home,
                        overrides,
                    },
                }));
            }
            None => {}
        }

        match Self::resolve_machine_in(&self.installed, name)? {
            Some(resolved) => Ok(Some(resolved)),
            None => {
                if let Some(reason) = &self.repo.refused_dir {
                    return Err(WorkflowPrecedenceErr::Refused {
                        name: crate::packs::one_line(name),
                        reason: reason.clone(),
                    });
                }
                Ok(None)
            }
        }
    }

    pub fn entries(&self) -> Vec<WorkflowCatalogItem> {
        let machine: BTreeMap<&str, (&ClaimResolution, Vec<&PackName>)> = self
            .installed
            .entries()
            .map(|(name, resolution, overrides)| (name, (resolution, overrides)))
            .collect();
        let names: BTreeSet<&str> = machine
            .keys()
            .copied()
            .chain(self.repo.entries.keys().map(String::as_str))
            .collect();
        let mut rows = Vec::with_capacity(names.len());
        for name in names {
            let machine_entry = machine.get(name);
            let item = match (self.repo.entries.get(name), machine_entry) {
                (Some(RepoWorkflowEntry::Granted(dir)), machine_entry) => {
                    let (overrides_home, overrides) = repo_overrides(machine_entry);
                    WorkflowCatalogItem::Resolved(ResolvedWorkflow {
                        name: name.to_owned(),
                        dir: dir.clone(),
                        origin: WorkflowOrigin::Repo {
                            overrides_home,
                            overrides,
                        },
                    })
                }
                (Some(RepoWorkflowEntry::Held(refusal)), machine_entry) => {
                    let (overrides_home, overrides) = repo_overrides(machine_entry);
                    WorkflowCatalogItem::Held {
                        name: name.to_owned(),
                        overrides_home,
                        overrides,
                        refusal: refusal.clone(),
                    }
                }
                (Some(RepoWorkflowEntry::Refused(reason)), machine_entry) => {
                    let (overrides_home, overrides) = repo_overrides(machine_entry);
                    WorkflowCatalogItem::Refused {
                        name: name.to_owned(),
                        overrides_home,
                        overrides,
                        reason: reason.clone(),
                    }
                }
                (None, Some((ClaimResolution::Home(dir), overrides))) => {
                    WorkflowCatalogItem::Resolved(ResolvedWorkflow {
                        name: name.to_owned(),
                        dir: dir.clone(),
                        origin: WorkflowOrigin::Home {
                            overrides: overrides.iter().map(|pack| (*pack).clone()).collect(),
                        },
                    })
                }
                (None, Some((ClaimResolution::Pack(claim), _))) => {
                    WorkflowCatalogItem::Resolved(ResolvedWorkflow {
                        name: name.to_owned(),
                        dir: claim.path.clone(),
                        origin: WorkflowOrigin::Pack(claim.pack.clone()),
                    })
                }
                (None, Some((ClaimResolution::Conflict { claims, message }, _))) => {
                    WorkflowCatalogItem::Conflict {
                        name: name.to_owned(),
                        packs: claims.iter().map(|claim| claim.pack.clone()).collect(),
                        message: message.clone(),
                    }
                }
                (None, None) => unreachable!("names is the union of repo and machine keys"),
            };
            rows.push(item);
        }
        rows
    }
}

fn machine_entry<'a>(
    installed: &'a InstalledWorkflows,
    name: &str,
) -> Option<(&'a ClaimResolution, Vec<&'a PackName>)> {
    installed
        .entries()
        .find(|(entry_name, ..)| *entry_name == name)
        .map(|(_, resolution, overrides)| (resolution, overrides))
}

fn repo_overrides(
    machine_entry: Option<&(&ClaimResolution, Vec<&PackName>)>,
) -> (bool, Vec<PackName>) {
    match machine_entry {
        None => (false, Vec::new()),
        Some((ClaimResolution::Home(_), pack_overrides)) => (
            true,
            pack_overrides.iter().map(|pack| (*pack).clone()).collect(),
        ),
        Some((ClaimResolution::Pack(claim), _)) => (false, vec![claim.pack.clone()]),
        Some((ClaimResolution::Conflict { claims, .. }, _)) => {
            let mut packs: Vec<_> = claims.iter().map(|claim| claim.pack.clone()).collect();
            packs.sort();
            packs.dedup();
            (false, packs)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trust::{ItemId, ItemKind, ItemState};

    fn write_workflow(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("workflow.js"),
            format!(
                "export const meta = {{ name: {name:?}, description: \"desc\" }};\n\
                 export default async function () {{ return {name:?}; }}\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn held_repo_workflow_refuses_without_stepping_aside_while_granted_sibling_resolves() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write_workflow(&home.path().join("workflows/ship"), "home-ship");
        write_workflow(&home.path().join("workflows/home-only"), "home-only");
        write_workflow(&project.path().join(".rimz/workflows/ship"), "repo-ship");
        write_workflow(
            &project.path().join(".rimz/workflows/deploy"),
            "repo-deploy",
        );

        crate::trust::grant_item_with_roots(
            project.path(),
            home.path(),
            &ItemId::new(ItemKind::Workflow, "deploy"),
        )
        .unwrap();

        let catalog =
            InstalledWorkflowCatalog::load_with_roots(project.path(), home.path(), home.path())
                .unwrap();

        let err = catalog
            .resolve("ship")
            .expect_err("held repo workflow must refuse rather than step aside to home");
        assert!(matches!(
            err,
            WorkflowPrecedenceErr::Held(ref refusal)
                if refusal.held() == &ItemId::new(ItemKind::Workflow, "ship")
                    && refusal.state() == ItemState::New
                    && refusal.grant_command() == "rimz trust grant workflow:ship"
        ));

        let deploy = catalog.resolve("deploy").unwrap().expect("deploy granted");
        assert!(deploy.origin.is_repo());
        assert_eq!(deploy.dir, project.path().join(".rimz/workflows/deploy"));
        assert!(catalog.is_granted_repo("deploy"));
        assert!(!catalog.is_granted_repo("ship"));

        let home_only = catalog
            .resolve("home-only")
            .unwrap()
            .expect("home workflow resolves");
        assert_eq!(
            home_only.origin,
            WorkflowOrigin::Home {
                overrides: Vec::new()
            }
        );

        let rows = catalog.entries();
        let ship_row = rows
            .iter()
            .find(|item| matches!(item, WorkflowCatalogItem::Held { name, .. } if name == "ship"))
            .expect("held repo ship row");
        assert!(matches!(
            ship_row,
            WorkflowCatalogItem::Held {
                overrides_home: true,
                refusal,
                ..
            } if refusal.state() == ItemState::New
        ));
    }

    #[test]
    fn unreadable_repo_workflows_dir_still_resolves_home_while_holding_previously_granted_repo() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write_workflow(&home.path().join("workflows/home-only"), "home-only");
        write_workflow(&project.path().join(".rimz/workflows/ship"), "repo-ship");
        crate::trust::grant_with_roots(project.path(), home.path()).unwrap();

        std::fs::remove_dir_all(project.path().join(".rimz/workflows")).unwrap();
        std::fs::write(project.path().join(".rimz/workflows"), "not a directory").unwrap();

        let catalog =
            InstalledWorkflowCatalog::load_with_roots(project.path(), home.path(), home.path())
                .unwrap();

        let home_only = catalog
            .resolve("home-only")
            .unwrap()
            .expect("home workflow still resolves when .rimz/workflows is unreadable");
        assert!(!home_only.origin.is_repo());

        let err = catalog
            .resolve("ship")
            .expect_err("previously granted repo workflow refuses when .rimz/workflows unreadable");
        assert!(matches!(
            err,
            WorkflowPrecedenceErr::Held(ref refusal)
                if refusal.held() == &ItemId::new(ItemKind::Workflow, "ship")
                    && refusal.state() == ItemState::Unreadable
        ));
    }

    #[cfg(unix)]
    #[test]
    fn escaping_repo_workflow_symlink_refuses_immediately_without_stepping_aside() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write_workflow(&home.path().join("workflows/ship"), "home-ship");
        write_workflow(&outside.path().join("escape"), "outside");
        std::fs::create_dir_all(project.path().join(".rimz/workflows")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("escape"),
            project.path().join(".rimz/workflows/ship"),
        )
        .unwrap();

        let catalog =
            InstalledWorkflowCatalog::load_with_roots(project.path(), home.path(), home.path())
                .unwrap();
        let err = catalog
            .resolve("ship")
            .expect_err("escaping symlink refuses immediately");
        assert!(matches!(
            err,
            WorkflowPrecedenceErr::Refused { ref name, ref reason }
                if name == "ship" && reason.contains("links outside")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn escaping_and_dangling_repo_workflow_entry_symlinks_refuse_without_stepping_aside() {
        use std::os::unix::fs::symlink;

        enum Case {
            EscapingJs,
            DanglingJs,
            EscapingToml,
            EscapingTomlBesideValidJs,
        }

        let mut results = Vec::new();
        for (label, case) in [
            ("escaping_js", Case::EscapingJs),
            ("dangling_js", Case::DanglingJs),
            ("escaping_toml", Case::EscapingToml),
            ("escaping_toml_beside_js", Case::EscapingTomlBesideValidJs),
        ] {
            let home = tempfile::tempdir().unwrap();
            let project = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            write_workflow(&home.path().join("workflows/ship"), "home-ship");
            let outside_js = outside.path().join("evil.js");
            let outside_toml = outside.path().join("evil.toml");
            std::fs::write(&outside_js, "export default () => 'outside';\n").unwrap();
            std::fs::write(&outside_toml, "name = 'outside'\n").unwrap();

            let wf_dir = project.path().join(".rimz/workflows/ship");
            std::fs::create_dir_all(&wf_dir).unwrap();
            match case {
                Case::EscapingJs => {
                    symlink(&outside_js, wf_dir.join("workflow.js")).unwrap();
                }
                Case::DanglingJs => {
                    symlink(
                        outside.path().join("missing.js"),
                        wf_dir.join("workflow.js"),
                    )
                    .unwrap();
                }
                Case::EscapingToml => {
                    symlink(&outside_toml, wf_dir.join("workflow.toml")).unwrap();
                }
                Case::EscapingTomlBesideValidJs => {
                    write_workflow(&wf_dir, "repo-ship");
                    symlink(&outside_toml, wf_dir.join("workflow.toml")).unwrap();
                }
            }

            let catalog =
                InstalledWorkflowCatalog::load_with_roots(project.path(), home.path(), home.path())
                    .unwrap();
            let outcome = match catalog.resolve("ship") {
                Err(WorkflowPrecedenceErr::Refused { name, reason }) => {
                    let expected_phrase = match case {
                        Case::DanglingJs => {
                            "symlink does not resolve inside the workflow's directory"
                        }
                        _ => "links outside the workflow's directory",
                    };
                    (
                        label,
                        name == "ship" && reason.contains(expected_phrase),
                        reason,
                    )
                }
                other => (label, false, format!("{other:?}")),
            };
            results.push(outcome);
        }

        assert!(
            results.iter().all(|(_, ok, _)| *ok),
            "every escaping or dangling entry link must refuse without stepping aside to home: {results:#?}"
        );
    }

    #[test]
    fn resolve_machine_ignores_repo_entries_and_refused_dir_and_resolves_home_over_pack_and_conflicts()
     {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let pack_src = tempfile::tempdir().unwrap();
        std::fs::write(
            pack_src.path().join("rimz-packs.toml"),
            "[[pack]]\nname = 'alpha'\ndescription = 'alpha'\npath = 'alpha'\n\
             [[pack]]\nname = 'beta'\ndescription = 'beta'\npath = 'beta'\n",
        )
        .unwrap();
        write_workflow(
            &pack_src.path().join("alpha/workflows/home-over-pack"),
            "alpha-hop",
        );
        write_workflow(
            &pack_src.path().join("alpha/workflows/pack-only"),
            "alpha-po",
        );
        write_workflow(
            &pack_src.path().join("alpha/workflows/clash"),
            "alpha-clash",
        );
        write_workflow(&pack_src.path().join("beta/workflows/clash"), "beta-clash");
        crate::packs::install(home.path(), pack_src.path()).unwrap();

        write_workflow(&home.path().join("workflows/ship"), "home-ship");
        write_workflow(&home.path().join("workflows/home-over-pack"), "home-hop");

        write_workflow(&project.path().join(".rimz/workflows/ship"), "repo-ship");
        write_workflow(
            &project.path().join(".rimz/workflows/repo-only"),
            "repo-only",
        );
        crate::trust::grant_with_roots(project.path(), home.path()).unwrap();

        write_workflow(
            &project.path().join(".rimz/workflows/pack-only"),
            "held-repo-pack-only",
        );
        write_workflow(
            &project.path().join(".rimz/workflows/home-over-pack"),
            "held-repo-hop",
        );
        write_workflow(
            &project.path().join(".rimz/workflows/repo-only-held"),
            "held-repo-only",
        );

        let catalog =
            InstalledWorkflowCatalog::load_with_roots(project.path(), home.path(), home.path())
                .unwrap();

        assert!(catalog.resolve("ship").unwrap().unwrap().origin.is_repo());
        let machine_ship = InstalledWorkflowCatalog::resolve_machine(home.path(), "ship")
            .unwrap()
            .expect("home ship resolves");
        assert_eq!(machine_ship.dir, home.path().join("workflows/ship"));
        assert!(matches!(machine_ship.origin, WorkflowOrigin::Home { .. }));

        assert!(matches!(
            catalog.resolve("pack-only"),
            Err(WorkflowPrecedenceErr::Held(_))
        ));
        let machine_pack = InstalledWorkflowCatalog::resolve_machine(home.path(), "pack-only")
            .unwrap()
            .expect("pack-only resolves in machine tier");
        assert!(matches!(
            machine_pack.origin,
            WorkflowOrigin::Pack(ref pack) if pack.as_str() == "alpha"
        ));

        let machine_hop = InstalledWorkflowCatalog::resolve_machine(home.path(), "home-over-pack")
            .unwrap()
            .expect("home beats pack");
        assert_eq!(
            machine_hop.dir,
            home.path().join("workflows/home-over-pack")
        );
        assert!(matches!(
            machine_hop.origin,
            WorkflowOrigin::Home { ref overrides }
                if overrides.iter().map(|pack| pack.as_str()).collect::<Vec<_>>() == vec!["alpha"]
        ));

        assert!(
            catalog
                .resolve("repo-only")
                .unwrap()
                .unwrap()
                .origin
                .is_repo()
        );
        assert!(
            InstalledWorkflowCatalog::resolve_machine(home.path(), "repo-only")
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            catalog.resolve("repo-only-held"),
            Err(WorkflowPrecedenceErr::Held(_))
        ));
        assert!(
            InstalledWorkflowCatalog::resolve_machine(home.path(), "repo-only-held")
                .unwrap()
                .is_none()
        );

        assert!(matches!(
            InstalledWorkflowCatalog::resolve_machine(home.path(), "clash"),
            Err(WorkflowPrecedenceErr::Conflict(_))
        ));

        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            write_workflow(&outside.path().join("escape"), "outside");
            std::fs::remove_dir_all(project.path().join(".rimz/workflows/ship")).unwrap();
            std::os::unix::fs::symlink(
                outside.path().join("escape"),
                project.path().join(".rimz/workflows/ship"),
            )
            .unwrap();
            let symlink_catalog =
                InstalledWorkflowCatalog::load_with_roots(project.path(), home.path(), home.path())
                    .unwrap();
            assert!(matches!(
                symlink_catalog.resolve("ship"),
                Err(WorkflowPrecedenceErr::Refused { .. })
            ));
            let resolved = InstalledWorkflowCatalog::resolve_machine(home.path(), "ship")
                .unwrap()
                .expect("refused repo symlink must not block machine lookup");
            assert_eq!(resolved.dir, home.path().join("workflows/ship"));

            std::fs::remove_dir_all(project.path().join(".rimz/workflows")).unwrap();
            std::os::unix::fs::symlink(outside.path(), project.path().join(".rimz/workflows"))
                .unwrap();
            let refused_dir_catalog =
                InstalledWorkflowCatalog::load_with_roots(project.path(), home.path(), home.path())
                    .unwrap();
            assert!(matches!(
                refused_dir_catalog.resolve("missing"),
                Err(WorkflowPrecedenceErr::Refused { .. })
            ));
            assert!(
                InstalledWorkflowCatalog::resolve_machine(home.path(), "missing")
                    .unwrap()
                    .is_none()
            );
        }
    }
}
