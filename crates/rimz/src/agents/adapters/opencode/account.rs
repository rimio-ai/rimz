//! OpenCode account path and active-provider discovery.

use std::collections::BTreeMap;

use super::database;
use crate::agents::AccountUsageProbe;
use crate::agents::delegated_account::{Adapter, Config, UsedProvider};

const ACCOUNT_KEY_DOMAIN: &[u8] = b"rimz/opencode-oauth-account-key/v1";

fn config(login_env: &BTreeMap<String, String>) -> Config<'_> {
    Config {
        adapter: Adapter::OpenCode,
        load_credentials: Box::new(move || database::load_credentials(login_env)),
        used_provider: Box::new(move || {
            database::latest_message_provider(login_env)
                .map_or(UsedProvider::Silent, UsedProvider::Named)
        }),
        api_key_types: &["key"],
        account_key_domain: ACCOUNT_KEY_DOMAIN,
    }
}

pub(super) fn probe(login_env: &BTreeMap<String, String>) -> crate::agents::account::AccountProbe {
    crate::agents::delegated_account::probe_account(&config(login_env))
}

#[cfg(test)]
pub(super) fn used_provider(login_env: &BTreeMap<String, String>) -> UsedProvider {
    database::latest_message_provider(login_env).map_or(UsedProvider::Silent, UsedProvider::Named)
}

pub(super) fn probe_usage(
    login_env: &BTreeMap<String, String>,
    sub_provider: Option<&str>,
) -> AccountUsageProbe {
    crate::agents::delegated_account::probe_account_usage(
        &config(login_env),
        login_env,
        sub_provider,
    )
}
