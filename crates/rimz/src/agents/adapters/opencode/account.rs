//! OpenCode account path and active-provider discovery.

use std::collections::BTreeMap;

use super::database;
use crate::agents::AccountUsageProbe;
use crate::agents::delegated_account::{Adapter, UsedProvider, probe_account, probe_account_usage};

pub(super) fn probe(login_env: &BTreeMap<String, String>) -> crate::agents::account::AccountProbe {
    probe_account(
        Adapter::OpenCode,
        database::load_credentials(login_env),
        || used_provider(login_env),
    )
}

pub(super) fn used_provider(login_env: &BTreeMap<String, String>) -> UsedProvider {
    database::latest_message_provider(login_env).map_or(UsedProvider::Silent, UsedProvider::Named)
}

pub(super) fn probe_usage(
    login_env: &BTreeMap<String, String>,
    sub_provider: Option<&str>,
) -> AccountUsageProbe {
    probe_account_usage(
        Adapter::OpenCode,
        database::load_credentials(login_env),
        || used_provider(login_env),
        login_env,
        sub_provider,
    )
}
