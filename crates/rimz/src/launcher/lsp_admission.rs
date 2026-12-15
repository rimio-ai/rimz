//! Pre-pane language-server admission and required-server waits.

use crate::lsp::admission::{self, AdmissionRequest, WaitQueue};
use crate::lsp::reconcile::{self, Scope};
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

pub fn admit(
    checkout: &Path,
    machine: &crate::config::MachineConfig,
    interaction: &mut dyn super::Interaction,
) -> Result<()> {
    let workspace = crate::workspace::WorkspaceResolver::resolve(checkout, None)?;
    let no_project_servers = machine.lsp.servers.is_empty()
        && match crate::trust::project_config_text(workspace.launch_repo_root()) {
            Ok(Some(text)) => toml::from_str::<toml::Value>(&text).is_ok_and(|value| {
                value.get("lsp").is_none_or(|lsp| {
                    lsp.as_table().is_some_and(|lsp| {
                        lsp.get("servers").is_none_or(|servers| {
                            servers.as_table().is_some_and(toml::Table::is_empty)
                        })
                    })
                })
            }),
            Ok(None) => true,
            Err(_) => false,
        };
    let effective = if no_project_servers {
        None
    } else {
        Some(crate::config::effective::load(
            machine,
            workspace.launch_repo_root(),
        )?)
    };
    let empty_held = BTreeMap::new();
    let (servers, held_servers) = match &effective {
        Some(effective) => (&effective.lsp_servers, &effective.held_lsp_servers),
        None => (&machine.lsp.servers, &empty_held),
    };
    reconcile::run_logging(
        Scope::Checkout {
            checkout,
            project: workspace.launch_repo_root(),
        },
        servers,
        held_servers,
        "before launch admission",
    );
    if servers.is_empty() && held_servers.is_empty() {
        return Ok(());
    }
    let runtime = crate::RuntimePaths::for_project_root(&workspace.project_root)?;
    let request = AdmissionRequest {
        root: checkout,
        project: workspace.launch_repo_root(),
        servers,
        held_servers,
        policy: &machine.lsp,
        runtime: &runtime,
    };
    let mut queue = WaitQueue::default();
    let mut shown = Vec::new();
    loop {
        let result = admission::admit_launch(&request, &mut queue)?;
        for message in result.ignored_untrusted {
            interaction.notice(super::Notice::LspIgnored(&message))?;
        }
        for message in result.startup_refused {
            interaction.notice(super::Notice::LspRefused(&message))?;
        }
        if result.wait_for_required.is_empty() {
            return Ok(());
        }
        let positions: Vec<_> = result
            .wait_for_required
            .iter()
            .map(|wait| (wait.shortfall.server.clone(), wait.position))
            .collect();
        if positions == shown {
            std::thread::sleep(Duration::from_secs(5));
            continue;
        }
        shown = positions;
        for wait in result.wait_for_required {
            interaction.notice(super::Notice::LspWait(&wait))?;
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}
