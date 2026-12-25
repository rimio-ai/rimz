//! Machine-lock election and least-used-server pressure relief.

use super::{memory, registry};
use crate::lsp::Result;
use crate::lsp::admission::{self, Headroom};
use registry::StopReason;

pub(super) fn check(policy: &crate::config::LspConfig) -> Result<()> {
    if Headroom::read(policy)?.fits(0) || !crate::lsp::installed::may_stop() {
        return Ok(());
    }
    let Some(_lock) = crate::disk::lock::WorkspaceLock::try_acquire(
        &crate::disk::paths::lsp_runtime_dir().join("admission.lock"),
    )?
    else {
        return Ok(());
    };
    let mut entries = registry::read_entries()?;
    entries.retain(|entry| entry.state.is_running() && entry.broker_is_alive());
    registry::kill_order(&mut entries);
    for mut entry in entries {
        let before = Headroom::read(policy)?;
        if before.fits(0) {
            break;
        }
        let reading = memory::for_entry(&entry);
        entry.peak_rss_kb = entry.peak_rss_kb.max(reading.peak_kb);
        if !crate::lsp::installed::may_stop() {
            return Ok(());
        }
        admission::stop_victim(&entry, StopReason::MemoryPressure, true)?;
        crate::lsp::record_event(
            &entry.root,
            &entry.server,
            "killed",
            admission::relief_details(
                StopReason::MemoryPressure,
                entry.peak_rss_kb,
                reading.rss_kb,
                before,
                memory::sample()?,
                crate::proc::memory::pressure(),
            ),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headroom(available_bytes: u64, swap_free_bytes: u64, reserve_bytes: u64) -> Headroom {
        Headroom {
            available_bytes,
            swap_free_bytes,
            reserve_bytes,
        }
    }

    #[test]
    fn trigger_counts_swap_toward_the_floor() {
        assert!(headroom(150, 0, 100).fits(0));
        assert!(headroom(100, 0, 100).fits(0));
        assert!(!headroom(99, 0, 100).fits(0));
        assert!(
            headroom(40, 60, 100).fits(0),
            "RAM short, RAM + swap enough"
        );
        assert!(!headroom(40, 59, 100).fits(0));
        assert!(headroom(u64::MAX, 1, u64::MAX).fits(0));
    }
}
