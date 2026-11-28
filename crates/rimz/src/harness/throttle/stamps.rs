//! The home-wide machine stagger stamp: when the last machine-gated launch was reported.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{Hold, HoldKind, Host, ThrottleError, duration_ms};
use crate::utils::time::format_duration_compact;

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct LaunchStamps {
    machine: Option<u64>,
}

fn read_stamps(host: &dyn Host) -> Result<LaunchStamps, String> {
    let path = host.start_stamps();
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LaunchStamps::default());
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))
}

fn remaining(host: &dyn Host, gap: Duration, stamp: Option<u64>) -> Option<String> {
    let remaining = duration_ms(gap).saturating_sub(host.now_ms().saturating_sub(stamp?));
    (remaining > 0).then(|| format_duration_compact(Duration::from_secs(remaining.div_ceil(1_000))))
}

pub(super) fn machine_hold(host: &dyn Host, gap: Duration) -> Result<Option<Hold>, String> {
    Ok(
        remaining(host, gap, read_stamps(host)?.machine).map(|remaining| Hold {
            kind: HoldKind::Stagger,
            text: format!("next start in {remaining}"),
            kinds: Vec::new(),
        }),
    )
}

pub(super) fn stamp(host: &dyn Host, at_ms: u64) -> super::Result<()> {
    let mut stamps = read_stamps(host).map_err(|detail| ThrottleError::Reading {
        reading: "launch stagger",
        detail,
    })?;
    stamps.machine = Some(at_ms);
    crate::disk::atomic::write_temp_then_rename_cache(&host.start_stamps(), &stamps)
        .map_err(ThrottleError::WriteStamps)
}
