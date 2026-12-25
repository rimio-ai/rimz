use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::mux::CommandSpec;

use super::{RemoteTarget, link::PortsScope};

const MAX_CANDIDATE_PORTS: usize = 32;
pub const MAX_ACTIVE_FORWARDS: usize = 16;
const CLOSE_MISSING_REPORTS: u8 = 3;
const LOCAL_PORT_SCAN: u16 = 16;

#[derive(Debug, PartialEq, Eq)]
pub struct Listener {
    port: u16,
    pub inode: u64,
}

pub fn candidate_listeners(tcp: &str, tcp6: &str, own_uid: u32) -> Vec<Listener> {
    tcp.lines()
        .chain(tcp6.lines())
        .filter_map(|line| candidate_listener(line, own_uid))
        .collect()
}

pub fn candidate_ports(listeners: &[Listener], room_inodes: &BTreeSet<u64>) -> Vec<u16> {
    listeners
        .iter()
        .filter(|listener| room_inodes.contains(&listener.inode))
        .map(|listener| listener.port)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(MAX_CANDIDATE_PORTS)
        .collect()
}

fn candidate_listener(line: &str, own_uid: u32) -> Option<Listener> {
    let mut columns = line.split_whitespace();
    columns.next()?;
    let local = columns.next()?;
    columns.next()?;
    if columns.next()? != "0A" || columns.nth(3)?.parse::<u32>().ok()? != own_uid {
        return None;
    }
    let inode = columns.nth(1)?.parse().ok()?;
    let (address, port) = local.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    (port >= 1024 && loopback_or_wildcard(address)).then_some(Listener { port, inode })
}

fn loopback_or_wildcard(address: &str) -> bool {
    let Some(mut bytes) = decode_hex(address) else {
        return false;
    };
    for word in bytes.chunks_exact_mut(4) {
        word.reverse();
    }
    match bytes.len() {
        4 => {
            let address = Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]);
            address.is_loopback() || address.is_unspecified()
        }
        16 => {
            let Ok(octets) = <[u8; 16]>::try_from(bytes) else {
                return false;
            };
            let address = Ipv6Addr::from(octets);
            address.is_loopback() || address.is_unspecified()
        }
        _ => false,
    }
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if !matches!(value.len(), 8 | 32) {
        return None;
    }
    value
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let pair = std::str::from_utf8(pair).ok()?;
            u8::from_str_radix(pair, 16).ok()
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalPortChoice {
    pub tried: u16,
    pub local: Option<u16>,
    pub newly_exhausted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortAction {
    Open(u16),
    Reopen(u16),
    Close { remote: u16, local: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ForwardState {
    Forwarded,
    Reopening,
    Limit,
    Refused {
        error: String,
    },
    NoLocalPort,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardRecord {
    pub target: String,
    pub host: String,
    pub pid: u32,
    pub started_at_ms: u64,
    pub at_ms: u64,
    pub auto_forward: bool,
    pub forwards: Vec<ForwardEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardEntry {
    pub remote: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<u16>,
    #[serde(flatten)]
    pub state: ForwardState,
    pub since_ms: u64,
}

impl ForwardState {
    fn occupies_slot(&self) -> bool {
        matches!(self, Self::Forwarded | Self::Reopening)
    }
}

#[derive(Clone, Copy, Debug)]
enum OpenOrigin {
    Report,
    MasterReplacement,
}

impl OpenOrigin {
    fn action(self, remote: u16) -> PortAction {
        match self {
            Self::Report => PortAction::Open(remote),
            Self::MasterReplacement => PortAction::Reopen(remote),
        }
    }
}

#[derive(Debug)]
struct ListenerForward {
    missing: u8,
    state: ForwardState,
    since_ms: u64,
    origin: OpenOrigin,
}

impl ListenerForward {
    fn set_state(&mut self, state: ForwardState, now_ms: u64) {
        if self.state != state {
            self.state = state;
            self.since_ms = now_ms;
        }
    }
}

#[derive(Debug, Default)]
pub struct PortSync {
    baseline: Option<BTreeSet<u16>>,
    forwards: BTreeMap<u16, ListenerForward>,
    pins: BTreeMap<u16, u16>,
}

impl PortSync {
    pub fn snapshot(&self) -> Vec<ForwardEntry> {
        self.forwards
            .iter()
            .filter(|(_, forward)| {
                forward.state != ForwardState::Reopening
                    || matches!(forward.origin, OpenOrigin::MasterReplacement)
            })
            .map(|(remote, forward)| ForwardEntry {
                remote: *remote,
                local: self.pins.get(remote).copied(),
                state: forward.state.clone(),
                since_ms: forward.since_ms,
            })
            .collect()
    }

    pub fn observe(
        &mut self,
        now_ms: u64,
        report: &[u16],
        ports_scope: Option<PortsScope>,
    ) -> Vec<PortAction> {
        let report = report.iter().copied().collect::<BTreeSet<_>>();
        if ports_scope != Some(PortsScope::Room) && self.baseline.is_none() {
            self.baseline = Some(report);
            return Vec::new();
        }
        let baseline = self
            .baseline
            .as_ref()
            .filter(|_| ports_scope != Some(PortsScope::Room));

        let mut actions = Vec::new();
        self.forwards.retain(|remote, forward| {
            if report.contains(remote) {
                forward.missing = 0;
                return true;
            }
            if !forward.state.occupies_slot() {
                return false;
            }
            forward.missing = forward.missing.saturating_add(1);
            if forward.missing < CLOSE_MISSING_REPORTS {
                return true;
            }
            if forward.state == ForwardState::Forwarded
                && let Some(local) = self.pins.get(remote)
            {
                actions.push(PortAction::Close {
                    remote: *remote,
                    local: *local,
                });
            }
            false
        });

        let mut active = self
            .forwards
            .values()
            .filter(|forward| forward.state.occupies_slot())
            .count();
        for remote in report
            .iter()
            .filter(|remote| baseline.is_none_or(|baseline| !baseline.contains(*remote)))
        {
            let forward = self.forwards.entry(*remote).or_insert(ListenerForward {
                missing: 0,
                state: ForwardState::Limit,
                since_ms: now_ms,
                origin: OpenOrigin::Report,
            });
            if forward.state.occupies_slot()
                || matches!(forward.state, ForwardState::Refused { .. })
            {
                continue;
            }
            if active >= MAX_ACTIVE_FORWARDS {
                forward.set_state(ForwardState::Limit, now_ms);
                continue;
            }
            if forward.state != ForwardState::NoLocalPort {
                forward.set_state(ForwardState::Reopening, now_ms);
            }
            active += 1;
            actions.push(forward.origin.action(*remote));
        }
        actions
    }

    pub fn mark_open_failed(&mut self, now_ms: u64, remote: u16, error: String) {
        if let Some(forward) = self.forwards.get_mut(&remote) {
            forward.set_state(ForwardState::Refused { error }, now_ms);
        }
    }

    pub fn choose_local_port(
        &mut self,
        now_ms: u64,
        remote: u16,
        mut available: impl FnMut(u16) -> bool,
        mut fallback: impl FnMut() -> Option<u16>,
    ) -> LocalPortChoice {
        let tried = self.pins.get(&remote).copied().unwrap_or(remote);
        let was_exhausted = self
            .forwards
            .get(&remote)
            .is_some_and(|forward| forward.state == ForwardState::NoLocalPort);
        let reserved = |candidate| {
            self.pins
                .iter()
                .any(|(owner, local)| *owner != remote && *local == candidate)
        };
        let local = (tried..=tried.saturating_add(LOCAL_PORT_SCAN))
            .find(|candidate| !reserved(*candidate) && available(*candidate))
            .or_else(|| {
                for _ in 0..=self.pins.len() {
                    let candidate = fallback()?;
                    if !reserved(candidate) && available(candidate) {
                        return Some(candidate);
                    }
                }
                None
            });
        if let Some(local) = local {
            self.pins.insert(remote, local);
            if let Some(forward) = self.forwards.get_mut(&remote) {
                forward.set_state(ForwardState::Reopening, now_ms);
            }
        } else if let Some(forward) = self.forwards.get_mut(&remote) {
            forward.set_state(ForwardState::NoLocalPort, now_ms);
        }
        LocalPortChoice {
            tried,
            local,
            newly_exhausted: local.is_none() && !was_exhausted,
        }
    }

    pub fn mark_opened(&mut self, now_ms: u64, remote: u16) {
        if let Some(forward) = self.forwards.get_mut(&remote) {
            forward.set_state(ForwardState::Forwarded, now_ms);
        }
    }

    pub fn mark_master_lost(&mut self, now_ms: u64) {
        for forward in self.forwards.values_mut() {
            if forward.state == ForwardState::Forwarded {
                forward.set_state(ForwardState::Reopening, now_ms);
                forward.origin = OpenOrigin::MasterReplacement;
            }
        }
    }

    pub fn reopen_active(&self) -> Vec<PortAction> {
        self.forwards
            .iter()
            .filter_map(|(remote, forward)| {
                (forward.state == ForwardState::Reopening).then_some(forward.origin.action(*remote))
            })
            .collect()
    }
}

pub fn open_spec(
    target: &RemoteTarget,
    control_path: &Path,
    local: u16,
    remote: u16,
) -> CommandSpec {
    let forward = format!("127.0.0.1:{local}:localhost:{remote}");
    super::control_command(target, control_path, &["forward", "-L", &forward])
}

pub fn cancel_spec(
    target: &RemoteTarget,
    control_path: &Path,
    local: u16,
    remote: u16,
) -> CommandSpec {
    let forward = format!("127.0.0.1:{local}:localhost:{remote}");
    super::control_command(target, control_path, &["cancel", "-L", &forward])
}

#[cfg(test)]
mod tests;
