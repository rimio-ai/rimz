use super::Result;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub rss_kb: u64,
    pub swap_kb: u64,
    pub peak_kb: u64,
}

pub(super) fn tree(pid: u32) -> Reading {
    tree_with(pid, crate::proc::tree_memory_kb, |pid| {
        crate::proc::tree_totals(pid).map(|totals| totals.rss_kb)
    })
}

pub fn for_entry(entry: &super::registry::Entry) -> Reading {
    if !entry.state.is_running() {
        return Reading::default();
    }
    entry
        .server_pid
        .filter(|pid| {
            crate::proc::process_liveness(*pid, entry.server_start_token.as_deref())
                == crate::proc::ProcessLiveness::Live
        })
        .map_or_else(Reading::default, tree)
}

fn tree_with(
    pid: u32,
    status: impl FnOnce(u32) -> Option<crate::proc::TreeMemory>,
    rss: impl FnOnce(u32) -> Option<u64>,
) -> Reading {
    match status(pid) {
        Some(status) => Reading {
            rss_kb: status.rss_kb,
            swap_kb: status.swap_kb,
            peak_kb: status
                .peak_rss_kb
                .max(status.rss_kb.saturating_add(status.swap_kb)),
        },
        None => {
            let rss_kb = rss(pid).unwrap_or(0);
            Reading {
                rss_kb,
                swap_kb: 0,
                peak_kb: rss_kb,
            }
        }
    }
}

pub(super) fn free_bytes(available_bytes: u64, swap_free_bytes: u64) -> u64 {
    available_bytes.saturating_add(swap_free_bytes)
}

pub(super) fn sample() -> Result<crate::proc::memory::Memory> {
    crate::proc::memory::sample().map_err(|error| match error {
        crate::proc::memory::MemoryErr::Io(error) => error.into(),
        crate::proc::memory::MemoryErr::Invalid(message) => super::LspErr::Protocol(message),
    })
}

pub(super) fn raise_oom_score(pid: u32) {
    #[cfg(target_os = "linux")]
    raise_oom_score_at(std::path::Path::new(&format!("/proc/{pid}/oom_score_adj")));
    #[cfg(not(target_os = "linux"))]
    let _ = pid;
}

#[cfg(any(target_os = "linux", test))]
fn raise_oom_score_at(path: &std::path::Path) {
    if let Err(error) = std::fs::write(path, "800") {
        tracing::debug!(%error, path = %path.display(), "cannot raise language-server oom_score_adj");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_peak_uses_high_water_with_sampled_floor() {
        for (peak, rss, expected) in [
            (Some(200), Some(100), 200),
            (Some(100), Some(200), 250),
            (None, Some(100), 100),
            (Some(100), None, 100),
            (None, None, 0),
        ] {
            assert_eq!(
                tree_with(
                    1,
                    |_| peak.map(|peak_rss_kb| crate::proc::TreeMemory {
                        rss_kb: rss.unwrap_or(0),
                        peak_rss_kb,
                        swap_kb: 50,
                    }),
                    |_| rss,
                ),
                Reading {
                    rss_kb: rss.unwrap_or(0),
                    swap_kb: if peak.is_some() { 50 } else { 0 },
                    peak_kb: expected
                }
            );
        }
    }

    #[test]
    fn tree_uses_status_rss_without_second_walk() {
        let reading = tree_with(
            1,
            |_| {
                Some(crate::proc::TreeMemory {
                    rss_kb: 120,
                    peak_rss_kb: 150,
                    swap_kb: 40,
                })
            },
            |_| panic!("fallback rss walk must not run when status walk succeeded"),
        );
        assert_eq!(
            reading,
            Reading {
                rss_kb: 120,
                swap_kb: 40,
                peak_kb: 160,
            }
        );
    }

    #[test]
    fn raise_oom_score_ignores_missing_or_unwritable_proc_entry() {
        let dir = tempfile::tempdir().unwrap();
        let writable = dir.path().join("oom_score_adj");
        raise_oom_score_at(&writable);
        assert_eq!(std::fs::read_to_string(&writable).unwrap(), "800");
        raise_oom_score_at(dir.path());
        raise_oom_score_at(&dir.path().join("missing/oom_score_adj"));
        raise_oom_score(u32::MAX);
    }
}
