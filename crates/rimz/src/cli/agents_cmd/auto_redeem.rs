//! `rimz agents auto-redeem` — the hidden helper that consumes a Codex or
//! Claude reset credit after the room host finds a useful redemption.

use anyhow::{Context, Result};

use rimz::agents::spending::quota::RedeemTrigger;
use rimz::config::MachineConfig;
use rimz::harness::auto_redeem::AutoRedeemRequest;

use crate::cli::{RedeemAttempt, record_redeem_attempt, runtime_paths_for};

pub(super) fn run_auto_redeem(request: AutoRedeemRequest) -> Result<()> {
    let runtime = runtime_paths_for(request.workspace_id)?;
    let config = MachineConfig::load().context("loading auto-redeem config")?;
    let resolved_login = rimz::agents::session_login(
        &request.login.kind,
        Some(&request.login.name),
        &config.accounts,
    )
    .ok();
    let ambient = rimz::agents::ambient_env();

    let read_at_ms = rimz::utils::time::unix_now_ms();
    let result = rimz::harness::auto_redeem::execute_auto_redeem(
        &runtime,
        &request.login,
        request.reason,
        request.request_id,
        &config.harness.auto_redeem,
    );
    match result {
        Ok(Some(redeemed)) => {
            let published = redeemed.usage.is_some();
            record_redeem_attempt(RedeemAttempt {
                runtime: &runtime,
                login: &request.login,
                resolved_login: resolved_login.as_ref(),
                ambient: &ambient,
                request_id: request.request_id,
                trigger: RedeemTrigger::Auto,
                report: &redeemed.report,
                usage: redeemed
                    .usage
                    .map(|(identity, snapshot)| (identity, snapshot, read_at_ms)),
                error: None,
            });
            if published {
                let _ = rimz::wakeup::wake_store_delta(&runtime, None, None);
            }
        }
        Ok(None) => {}
        Err(err) => {
            if let Some(report) = err.attempted_report() {
                record_redeem_attempt(RedeemAttempt {
                    runtime: &runtime,
                    login: &request.login,
                    resolved_login: resolved_login.as_ref(),
                    ambient: &ambient,
                    request_id: request.request_id,
                    trigger: RedeemTrigger::Auto,
                    report,
                    usage: None,
                    error: Some(err.to_string()),
                });
            }
            return Err(err)
                .with_context(|| format!("redeeming {} reset credit", request.login.kind));
        }
    }
    Ok(())
}
