use super::TrustState;
use super::item::{ItemReport, ItemState};

pub fn room_trust_state_bridge(items: &[ItemReport], has_unreadable_scope: bool) -> TrustState {
    if items.is_empty() && !has_unreadable_scope {
        return TrustState::NoConfig;
    }
    if !has_unreadable_scope && items.iter().all(|item| item.state == ItemState::Granted) {
        return TrustState::Trusted;
    }
    if items.iter().all(|item| item.granted_digest.is_none()) {
        return TrustState::Untrusted;
    }
    TrustState::Stale
}
