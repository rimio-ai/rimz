use super::super::*;
use jiff::SignedDuration;
use jiff::tz::TimeZone;
use rimz::agents::account::ProviderRecord;
use rimz::agents::{AgentAccount, ResetGrant, SpendTally, SpendWindow};
use rimz::config::MachineConfig;
use rimz::ids::LoginName;
use rimz::room::AgentStateCounts;
use rimz::store::snapshot::{RemoteControlBadge, SidebarProviderPanel};

#[test]
fn account_label_titles_use_the_theme_with_or_without_a_panel() {
    let mut config: MachineConfig = toml::from_str("[theme.providers.codex]\nproduct_name = 'Code'\n[accounts.codex.team-1]\nhome = '/accounts/team-1'\n").unwrap();
    config.accounts.codex.get_mut("team-1").unwrap().label = Some("work".to_owned());
    let catalog = LoginCatalog::from_config(&config.accounts).unwrap();
    let kind = AgentKind::new_unchecked("codex");
    let login = catalog.select(&kind, &"team-1".parse().unwrap()).unwrap();
    let mut provider = panel("codex");
    provider.account = login.name().clone();
    provider.product_name = "Code · work".to_owned();
    for panel in [None, Some(&provider)] {
        let report = build_report(
            &login,
            None,
            panel,
            &ProviderSpendingCache::default(),
            &ReportContext {
                now: Timestamp::UNIX_EPOCH,
                day_cutoff_secs: None,
                config: &config,
                installed: &BTreeSet::new(),
                rate_limits: &RateLimitsCache::default(),
                spend_step: &|_| SpendStep::Subscription,
            },
        );
        assert_eq!(report.product_name, "Code · work");
        assert_eq!(report.account.to_string(), "codex@team-1");
    }
}

#[test]
fn account_labels_have_a_conditional_column_detail_row_and_nullable_json() {
    let mut config: MachineConfig = toml::from_str("[accounts.codex.team-1]\nhome = '/accounts/team-1'\n[accounts.codex.team-2]\nhome = '/accounts/team-2'\n[accounts.claude.personal]\nhome = '/accounts/personal'\n[accounts.use]\nclaude = 'missing'\n").unwrap();
    config.accounts.codex.get_mut("team-1").unwrap().label = Some("work".to_owned());
    config.accounts.codex.get_mut("team-2").unwrap().label = Some(" bad".to_owned());
    let catalog = LoginCatalog::from_config(&config.accounts).unwrap();
    let mut rows = account_rows(
        &config,
        &catalog,
        &AccountStanding::machine_only(&config),
        &BTreeMap::from([("HOME".to_owned(), "/home/u".to_owned())]),
        None,
        &BTreeMap::new(),
        &BTreeMap::new(),
        Timestamp::UNIX_EPOCH,
        &|| false,
    );
    rows.retain(|row| matches!(row.kind.as_str(), "claude" | "codex"));
    let mut out = anstream::StripStream::new(Vec::new());
    write_overview(
        &mut out,
        &rows,
        Timestamp::UNIX_EPOCH,
        &TimeZone::UTC,
        &BTreeMap::new(),
        true,
    )
    .unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    assert_eq!(text.matches("LABEL").count(), 1, "{text}");
    let header = text.lines().find(|line| line.contains("LABEL")).unwrap();
    assert_eq!(&cells(header)[..3], ["NAME", "LABEL", "PLAN"]);
    insta::assert_snapshot!("account_labels_overview", text);

    let row = rows
        .iter()
        .find(|row| row.account.to_string() == "codex@team-1")
        .unwrap();
    let mut out = anstream::StripStream::new(Vec::new());
    super::write_pretty(
        &mut out,
        std::slice::from_ref(row),
        Timestamp::UNIX_EPOCH,
        &TimeZone::UTC,
        &BTreeMap::new(),
        &multiple_account_kinds(&rows),
    )
    .unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    assert!(text.contains("Codex · codex@team-1"), "{text}");
    assert!(
        text.lines()
            .any(|line| line.trim_start().starts_with("label:") && line.ends_with("work")),
        "{text}"
    );
    insta::assert_snapshot!("account_labels_detail", text);
    for row in rows {
        let json = serde_json::to_value(&row).unwrap();
        let expected = if row.account.to_string() == "codex@team-1" {
            serde_json::json!("work")
        } else {
            serde_json::Value::Null
        };
        assert_eq!(json.get("label"), Some(&expected), "{json}");
    }
}

fn merged(reports: &[ProviderReport], now: Timestamp) -> Vec<AccountRow> {
    reports
        .iter()
        .map(|report| AccountRow {
            kind: report.account.kind.clone(),
            account: report.account.clone(),
            home: Some(if report.account.name.is_default() {
                PathBuf::from(format!("/home/u/.{}", report.account.kind))
            } else {
                PathBuf::from(format!("/accounts/{}", report.account.name))
            }),
            history: None,
            label: None,
            machine_default: false,
            problem: None,
            setup_error: None,
            start_command: None,
            status: AccountStatus::Ready,
            entitlement: report.entitlement,
            selection: AccountSelection::default(),
            default_for: Scopes::default(),
            live: AccountAgents::default(),
            auto_redeem: None,
            windows: report
                .windows
                .iter()
                .cloned()
                .map(|window| AccountWindowView::new(window, now))
                .collect(),
            window_readings: report.window_readings,
            quota_week: None,
            extra_credits: report.extra_credits.clone(),
            reset_credits: report.reset_credits.clone(),
            balance: report.balance.clone(),
            spend_step: Some(report.spend_step),
            metered: report.metered,
            login: Some(report.status),
            login_at: report.login_at,
            check_failed: report.check_failed,
            pool: report.pool.clone(),
            product_name: report.product_name.clone(),
            probed_at: report.probed_at,
            probe_error: report.probe_error.clone(),
            plan: report.plan.clone(),
            plan_label: report.plan_label.clone(),
            plan_key: report.plan_key,
            capacity: report.capacity,
            account_id: report.account_id.clone(),
            sub_provider: report.sub_provider.clone(),
            account_scope: report.account_scope.clone(),
            version: report.version.clone(),
            spending: report.spending.clone(),
            day_budget: report.day_budget,
            month_budget: report.month_budget,
            installed: report.installed,
            now,
        })
        .collect()
}

fn mark_standing(reports: &mut [AccountRow], standing: &AccountStanding) {
    for report in reports {
        report.selection = standing.selection(&report.account);
        report.default_for = standing.scopes(&report.kind, &report.account.name);
        report.machine_default = report.default_for.contains(Scope::NewRooms);
    }
}

fn write_pretty(
    out: &mut impl std::io::Write,
    reports: &[AccountRow],
    now: Timestamp,
    time_zone: &TimeZone,
) -> std::io::Result<()> {
    super::write_pretty(
        out,
        reports,
        now,
        time_zone,
        &BTreeMap::new(),
        &multiple_account_kinds(reports),
    )
}

fn assemble_reports(
    logins: &[ProviderLogin],
    accounts: &AccountsCache,
    panels: BTreeMap<LoginKey, SidebarProviderPanel>,
    spending: &ProviderSpendingCache,
    filter: Option<&str>,
) -> Vec<AccountRow> {
    merged(
        &super::assemble_reports(
            logins,
            accounts,
            panels,
            spending,
            filter,
            &ReportContext {
                now: Timestamp::UNIX_EPOCH,
                day_cutoff_secs: None,
                config: &MachineConfig::default(),
                installed: &rimz::agents::known_kinds().map(str::to_owned).collect(),
                rate_limits: &RateLimitsCache::default(),
                spend_step: &|_| SpendStep::Subscription,
            },
        ),
        Timestamp::UNIX_EPOCH,
    )
}

fn record(probed_at_ms: u64, ok: bool, account: Option<AgentAccount>) -> ProviderRecord {
    ProviderRecord {
        consecutive_failures: 0,
        version_probed_at_ms: None,
        inputs_stamp: None,
        profile: None,
        probe_error: None,
        login: None,
        probed_at_ms,
        ok,
        account,
        login_at_ms: None,
        stamps: Default::default(),
        live_credentials: Default::default(),
    }
}

fn account(plan: &str, metered: bool) -> AgentAccount {
    AgentAccount {
        plan: Some(plan.to_owned()),
        metered: Some(metered),
        version: Some("1.2.3".to_owned()),
        ..Default::default()
    }
}

fn panel(kind: &str) -> SidebarProviderPanel {
    SidebarProviderPanel {
        account: Default::default(),
        kind: kind.to_owned(),
        sub_provider: None,
        account_scope: ProviderAccountScope::KindWide,
        entitlement: Default::default(),
        account_key: None,
        product_name: rimz::agents::spec_by_kind(kind)
            .unwrap()
            .display_name
            .to_owned(),
        art: Vec::new(),
        art_tints: Vec::new(),
        color: 0,
        color_rgb: None,
        color_role: None,
        version: Some("1.2.3".to_owned()),
        plan: Some(rimz::store::snapshot::ProviderPlan {
            tier: "max".to_owned(),
            name: None,
        }),
        metered: true,
        undecided: false,
        logged_in: false,
        alternates: Vec::new(),
        remote_control: RemoteControlBadge::Hidden,
        active_sessions: 0,
        spending: None,
        day_budget: None,
        month_budget: None,
        extra_credits: None,
        reset_credits: None,
        balance: None,
        redeem_forecast: None,
        window_placeholders: Vec::new(),
        windows: Vec::new(),
    }
}

#[test]
fn unlimited_credits_render_in_overview_and_detail() {
    let mut provider = panel("codex");
    provider.extra_credits = Some(ExtraCredits::Unlimited);
    let reports = group("codex", vec![("default", provider)]);
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let text = overview(&reports, now, &BTreeMap::new(), false);
    assert!(text.contains('∞'), "{text}");
    let mut out = anstream::StripStream::new(Vec::new());
    write_pretty(&mut out, &reports, now, &TimeZone::UTC).unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    assert!(text.contains("unlimited"), "{text}");
}

#[test]
fn plan_label_key_and_capacity_come_from_one_reading() {
    let config = MachineConfig::default();
    let context = ReportContext {
        now: Timestamp::UNIX_EPOCH,
        day_cutoff_secs: None,
        config: &config,
        installed: &BTreeSet::new(),
        rate_limits: &RateLimitsCache::default(),
        spend_step: &|_| SpendStep::Subscription,
    };
    let named = |plan: &str, name: Option<&str>| AgentAccount {
        plan_name: name.map(str::to_owned),
        ..account(plan, true)
    };
    let reading = |kind: &str, tier: &str| SidebarProviderPanel {
        plan: Some(rimz::store::snapshot::ProviderPlan {
            tier: tier.to_owned(),
            name: None,
        }),
        ..panel(kind)
    };
    let codex_record = AgentAccount {
        plan: None,
        ..account("", true)
    };
    let cases = [
        // The record's tier and profile name, with no panel.
        ("claude", Some(named("max_20x", Some("Ultra"))), None),
        ("claude", Some(named("max_20x", None)), None),
        ("claude", Some(named("team_standard", None)), None),
        ("claude", Some(named("team", None)), None),
        // A panel reading wins over the record, for every field.
        (
            "claude",
            Some(named("max_20x", Some("Ultra"))),
            Some(reading("claude", "max_5x")),
        ),
        // Codex's tier reaches the panel from usage; its record has none.
        (
            "codex",
            Some(codex_record.clone()),
            Some(reading("codex", "pro")),
        ),
        (
            "codex",
            Some(codex_record.clone()),
            Some(reading("codex", "team")),
        ),
        ("codex", Some(codex_record), Some(reading("codex", "free"))),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(kind, account, panel)| {
            let report = build_report(
                &ProviderLogin::default_for(AgentKind::new_unchecked(*kind)),
                Some(&record(1, true, account.clone())),
                panel.as_ref(),
                &ProviderSpendingCache::default(),
                &context,
            );
            (
                report.plan,
                report.plan_label,
                report.plan_key,
                report
                    .capacity
                    .map(|capacity| (capacity.units, capacity.unit)),
            )
        })
        .collect();
    let claude = |units| Some((units, "claude_pro_week_percent"));
    let codex = |units| Some((units, "chatgpt_plus_week_percent"));
    let some = |value: &str| Some(value.to_owned());
    assert_eq!(
        actual,
        [
            (
                some("max_20x"),
                some("Claude Ultra"),
                Some("ultra"),
                claude(1000)
            ),
            (
                some("max_20x"),
                some("Claude Max 20x"),
                Some("ultra"),
                claude(1000)
            ),
            (
                some("team_standard"),
                some("Claude Team Standard"),
                Some("team_standard"),
                claude(125)
            ),
            (some("team"), some("Claude Team"), None, None),
            (
                some("max_5x"),
                some("Claude Max 5x"),
                Some("max"),
                claude(500)
            ),
            (
                some("pro"),
                some("ChatGPT Pro 200"),
                Some("pro_200"),
                codex(2000)
            ),
            (
                some("team"),
                some("ChatGPT Team"),
                Some("team_standard"),
                codex(100)
            ),
            (some("free"), some("ChatGPT Free"), None, None),
        ]
    );
    let row = &merged(
        &[build_report(
            &ProviderLogin::default_for(AgentKind::new_unchecked("claude")),
            Some(&record(1, true, Some(named("max_20x", None)))),
            None,
            &ProviderSpendingCache::default(),
            &context,
        )],
        context.now,
    )[0];
    let json = serde_json::to_value(row).unwrap();
    assert_eq!(json["plan_key"], "ultra");
    assert_eq!(
        json["capacity"],
        serde_json::json!({
            "units": 1000,
            "unit": "claude_pro_week_percent",
            "source": "builtin"
        })
    );
}

#[test]
fn a_plan_without_a_five_hour_limit_reports_the_lifted_window() {
    let mut ultra = panel("claude");
    ultra.plan = Some(rimz::store::snapshot::ProviderPlan {
        tier: "max_20x".to_owned(),
        name: Some("Ultra".to_owned()),
    });
    ultra.windows = vec![
        RateLimitWindow {
            duration_mins: Some(300),
            source: rimz::agents::context::WindowSource::Authoritative,
            lifted: true,
            ..Default::default()
        },
        RateLimitWindow {
            duration_mins: Some(10_080),
            used_percentage: Some(40),
            ..Default::default()
        },
    ];
    let rows = group("claude", vec![("default", ultra)]);
    let json = serde_json::to_value(&rows[0]).unwrap();
    assert_eq!(json["plan_key"], "ultra");
    assert_eq!(
        json["windows"][0],
        serde_json::json!({
            "duration_mins": 300,
            "source": "authoritative",
            "lifted": true,
            "state": "lifted"
        })
    );
}

#[test]
fn undecided_report_keeps_unknown_metering_with_or_without_a_panel() {
    let login = ProviderLogin::default_for(AgentKind::new_unchecked("pi"));
    let record = record(
        1,
        true,
        Some(AgentAccount {
            provisional: true,
            plan: Some("max_20x".into()),
            plan_name: Some("Ultra".into()),
            ..Default::default()
        }),
    );
    let mut panel = panel("pi");
    panel.undecided = true;
    panel.metered = false;
    panel.plan = None;
    let config = MachineConfig::default();
    let context = ReportContext {
        now: Timestamp::UNIX_EPOCH,
        day_cutoff_secs: None,
        config: &config,
        installed: &BTreeSet::new(),
        rate_limits: &RateLimitsCache::default(),
        spend_step: &|_| SpendStep::Subscription,
    };
    let outcomes: Vec<_> = [Some(&panel), None]
        .into_iter()
        .map(|panel| {
            let report = build_report(
                &login,
                Some(&record),
                panel,
                &ProviderSpendingCache::default(),
                &context,
            );
            (
                report.plan,
                report.plan_label,
                report.plan_key,
                report.capacity,
                report.metered,
            )
        })
        .collect();
    assert_eq!(
        outcomes,
        [
            (None, None, None, None, None),
            (None, None, None, None, None)
        ]
    );
}

#[test]
fn detail_includes_the_account_home_without_a_pace_legend() {
    let config: MachineConfig =
        toml::from_str("[accounts.claude.work]\nhome = '/accounts/work'\n").unwrap();
    let catalog = LoginCatalog::from_config(&config.accounts).unwrap();
    let ambient = BTreeMap::from([
        ("HOME".to_owned(), "/home/u".to_owned()),
        ("CLAUDE_CONFIG_DIR".to_owned(), "/accounts/work".to_owned()),
    ]);
    let reports = account_rows(
        &config,
        &catalog,
        &AccountStanding::machine_only(&config),
        &ambient,
        None,
        &BTreeMap::new(),
        &BTreeMap::new(),
        Timestamp::UNIX_EPOCH,
        &|| false,
    );
    let reports: Vec<_> = reports
        .into_iter()
        .filter(|row| row.kind.as_str() == "claude")
        .collect();
    assert_eq!(
        reports[0].home.as_deref(),
        Some(std::path::Path::new("/home/u/.claude"))
    );
    assert_eq!(
        reports[1].home.as_deref(),
        Some(std::path::Path::new("/accounts/work"))
    );
    let mut out = anstream::StripStream::new(Vec::new());
    super::write_pretty(
        &mut out,
        &reports,
        Timestamp::UNIX_EPOCH,
        &TimeZone::UTC,
        &BTreeMap::new(),
        &multiple_account_kinds(&reports),
    )
    .unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    assert!(text.contains("home"), "{text}");
    assert!(text.contains("/accounts/work"), "{text}");
    assert!(text.contains("/home/u/.claude"), "{text}");
    assert!(!text.contains("pace:"), "{text}");
}

#[test]
fn lapsed_provider_report_does_not_restore_the_cached_plan() {
    let mut value = serde_json::to_value(panel("claude")).unwrap();
    value["plan"] = serde_json::Value::Null;
    value["entitlement"] = serde_json::json!({"lapsed":{"since_ms":1_700_000_000_000_u64}});
    let provider: SidebarProviderPanel = serde_json::from_value(value).unwrap();
    let reports = group("claude", vec![("default", provider.clone())]);
    let named = record(
        1,
        true,
        Some(AgentAccount {
            plan_name: Some("Ultra".into()),
            ..account("max_20x", true)
        }),
    );
    let config = MachineConfig::default();
    let report = build_report(
        &ProviderLogin::default_for(AgentKind::new_unchecked("claude")),
        Some(&named),
        Some(&provider),
        &ProviderSpendingCache::default(),
        &ReportContext {
            now: Timestamp::UNIX_EPOCH,
            day_cutoff_secs: None,
            config: &config,
            installed: &BTreeSet::new(),
            rate_limits: &RateLimitsCache::default(),
            spend_step: &|_| SpendStep::Subscription,
        },
    );
    assert_eq!(
        (
            report.plan,
            report.plan_label,
            report.plan_key,
            report.capacity
        ),
        (None, None, None, None)
    );
    assert_eq!(reports[0].plan_label, None);
    assert_eq!(
        serde_json::to_value(&reports[0]).unwrap()["entitlement"],
        serde_json::json!({"lapsed":{"since_ms":1_700_000_000_000_u64}})
    );
    let text = overview(
        &reports,
        Timestamp::from_second(1_700_000_000).unwrap(),
        &BTreeMap::new(),
        true,
    );
    assert!(text.contains("lapsed"));
    assert!(!text.contains("Claude Pro"));
    insta::assert_snapshot!(text);

    let mut rows = reports;
    rows[0].installed = false;
    let mut out = anstream::StripStream::new(Vec::new());
    super::write_pretty(
        &mut out,
        &rows,
        Timestamp::UNIX_EPOCH,
        &TimeZone::UTC,
        &BTreeMap::new(),
        &multiple_account_kinds(&rows),
    )
    .unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    assert!(
        text.lines().next().unwrap().contains("not installed"),
        "{text}"
    );
}

fn account_fixture() -> AccountsCache {
    AccountsCache {
        logins: BTreeMap::from([
            (
                rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("claude")),
                record(1_000, true, Some(account("max", true))),
            ),
            (
                rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("codex")),
                record(2_000, true, None),
            ),
            (
                rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("copilot")),
                record(
                    3_000,
                    false,
                    Some(AgentAccount {
                        account_id: Some("octocat".to_owned()),
                        ..Default::default()
                    }),
                ),
            ),
            (
                rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("pi")),
                record(4_000, true, Some(account("openai-oauth", false))),
            ),
        ]),
    }
}

fn default_logins() -> Vec<ProviderLogin> {
    rimz::agents::known_kinds()
        .map(|kind| ProviderLogin::default_for(AgentKind::new_unchecked(kind)))
        .collect()
}

fn ordered_kinds(provider_list: &[&str], spending: &ProviderSpendingCache) -> Vec<String> {
    let provider_list: Vec<_> = provider_list
        .iter()
        .map(|kind| (*kind).to_owned())
        .collect();
    let mut logins = default_logins();
    logins.sort_by_key(|login| provider_order(login.kind(), &provider_list, spending));
    logins
        .iter()
        .map(|login| login.kind().as_str().to_owned())
        .collect()
}

fn month(sessions: u32) -> SpendTally {
    SpendTally {
        month: SpendWindow {
            sessions,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn provider_order_puts_configured_kinds_first_and_ignores_all() {
    let mut spending = ProviderSpendingCache::default();
    spending.spending.by_provider = BTreeMap::from([
        ("claude".to_owned(), month(100)),
        ("codex".to_owned(), month(50)),
    ]);
    for provider_list in [
        &["pi", "codex"][..],
        &["all", "pi", "codex"],
        &["pi", "all", "codex"],
        &["pi", "codex", "all"],
        &["unknown", "pi", "codex", "pi", "all"],
    ] {
        let kinds = ordered_kinds(provider_list, &spending);
        assert_eq!(&kinds[..3], ["pi", "codex", "claude"], "{provider_list:?}");
        assert_eq!(kinds.len(), rimz::agents::known_kinds().count());
    }
    assert_eq!(
        &ordered_kinds(&["claude", "codex", "pi", "opencode"], &spending)[..4],
        ["claude", "codex", "pi", "opencode"]
    );
}

#[test]
fn provider_order_uses_month_sessions_across_accounts() {
    let mut spending = ProviderSpendingCache::default();
    spending.spending.by_provider = BTreeMap::from([
        ("claude".to_owned(), month(20)),
        ("codex".to_owned(), month(30)),
        ("pi".to_owned(), month(u32::MAX)),
        ("opencode".to_owned(), month(10)),
    ]);
    spending.spending.by_login = BTreeMap::from([
        ("claude@default".parse().unwrap(), month(20)),
        ("codex@default".parse().unwrap(), month(0)),
        ("codex@work".parse().unwrap(), month(30)),
    ]);
    assert_eq!(
        &ordered_kinds(&[], &spending)[..4],
        ["pi", "codex", "claude", "opencode"]
    );
}

#[test]
fn provider_order_breaks_month_ties_and_missing_entries_by_registry_order() {
    let mut spending = ProviderSpendingCache::default();
    let mut codex = month(5);
    codex.week.sessions = 5;
    codex.year.sessions = 100;
    spending.spending.by_provider = BTreeMap::from([
        ("claude".to_owned(), month(5)),
        ("codex".to_owned(), codex),
        ("pi".to_owned(), month(10)),
        ("opencode".to_owned(), month(0)),
    ]);
    let expected: Vec<_> = std::iter::once("pi")
        .chain(rimz::agents::known_kinds().filter(|kind| *kind != "pi"))
        .collect();
    assert_eq!(ordered_kinds(&[], &spending), expected);
    assert_eq!(
        ordered_kinds(&[], &ProviderSpendingCache::default()),
        rimz::agents::known_kinds().collect::<Vec<_>>()
    );
}

#[test]
fn provider_order_preserves_default_then_alphabetical_named_accounts() {
    let mut logins = Vec::new();
    for kind in ["claude", "codex"] {
        let kind = AgentKind::new_unchecked(kind);
        logins.push(ProviderLogin::default_for(kind.clone()));
        for name in ["alpha", "zulu"] {
            logins.push(
                ProviderLogin::named(
                    kind.clone(),
                    name.parse().unwrap(),
                    format!("/accounts/{kind}/{name}").into(),
                )
                .unwrap(),
            );
        }
    }
    let provider_list = vec!["codex".to_owned(), "claude".to_owned()];
    let spending = ProviderSpendingCache::default();
    logins.sort_by_key(|login| provider_order(login.kind(), &provider_list, &spending));
    assert_eq!(
        logins
            .iter()
            .map(|login| login.key().to_string())
            .collect::<Vec<_>>(),
        [
            "codex@default",
            "codex@alpha",
            "codex@zulu",
            "claude@default",
            "claude@alpha",
            "claude@zulu",
        ]
    );
}

fn default_panels(panels: Vec<SidebarProviderPanel>) -> BTreeMap<LoginKey, SidebarProviderPanel> {
    panels
        .into_iter()
        .map(|panel| {
            (
                LoginKey::default_for(AgentKind::new_unchecked(&panel.kind)),
                panel,
            )
        })
        .collect()
}

#[test]
fn report_assembly_covers_auth_states_raw_accounts_and_filters() {
    let accounts = account_fixture();
    let mut spending = ProviderSpendingCache::default();
    spending.spending.by_provider.insert(
        "qwen".to_owned(),
        SpendTally {
            year: SpendWindow {
                usd: 1.0,
                sessions: 1,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let reports = assemble_reports(
        &default_logins(),
        &accounts,
        default_panels(vec![panel("claude")]),
        &spending,
        None,
    );

    assert_eq!(
        reports
            .iter()
            .map(|report| report.kind.as_str())
            .collect::<Vec<_>>(),
        rimz::agents::known_kinds().collect::<Vec<_>>()
    );
    assert_eq!(reports[0].login, Some(ProviderStatus::LoggedIn));
    assert!(reports[0].metered.is_some_and(|metered| metered));
    let copilot = reports
        .iter()
        .find(|report| report.kind.as_str() == "copilot")
        .unwrap();
    assert_eq!(copilot.login, Some(ProviderStatus::Unavailable));
    assert_eq!(copilot.account_id.as_deref(), Some("octocat"));
    let pi = reports
        .iter()
        .find(|report| report.kind.as_str() == "pi")
        .unwrap();
    assert_eq!(pi.login, Some(ProviderStatus::LoggedIn));
    assert_eq!(pi.plan.as_deref(), Some("openai-oauth"));
    assert_eq!(pi.plan_label.as_deref(), Some("Openai Oauth"));
    assert_eq!(pi.metered, Some(false));

    let filtered = assemble_reports(
        &default_logins(),
        &accounts,
        BTreeMap::new(),
        &spending,
        Some("pi"),
    );
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].kind.as_str(), "pi");
    let logged_out = assemble_reports(
        &default_logins(),
        &accounts,
        BTreeMap::new(),
        &spending,
        Some("codex"),
    );
    assert_eq!(logged_out.len(), 1);
    assert_eq!(logged_out[0].login, Some(ProviderStatus::LoggedOut));
}

fn week(usd: f64) -> SpendTally {
    SpendTally {
        week: SpendWindow {
            usd,
            sessions: 1,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn machine_using(kind: &str, name: &str) -> MachineConfig {
    MachineConfig {
        accounts: toml::from_str(&format!(
            "[{kind}.{name}]\nhome = \"/accounts/{name}\"\n[use]\n{kind} = \"{name}\"\n"
        ))
        .unwrap(),
        ..Default::default()
    }
}

#[test]
fn undeclared_or_unread_selections_mark_no_report_active() {
    let logins = vec![ProviderLogin::default_for(AgentKind::new_unchecked(
        "claude",
    ))];
    let mut machine = MachineConfig::default();
    machine
        .accounts
        .use_accounts
        .insert(AgentKind::new_unchecked("claude"), "gone".parse().unwrap());
    for standing in [
        AccountStanding::machine_only(&machine),
        AccountStanding::unread(&MachineConfig::default(), String::new()),
    ] {
        let mut reports = assemble_reports(
            &logins,
            &AccountsCache::default(),
            BTreeMap::new(),
            &ProviderSpendingCache::default(),
            None,
        );
        mark_standing(&mut reports, &standing);
        assert!(
            reports.iter().all(|report| !report.selection.active),
            "{standing:?}"
        );
    }
}

#[test]
fn named_accounts_carry_their_own_spend_and_default_never_reads_kind_wide() {
    let kind = AgentKind::new_unchecked("claude");
    let logins = vec![
        ProviderLogin::default_for(kind.clone()),
        ProviderLogin::named(kind, "work".parse().unwrap(), "/accounts/work".into()).unwrap(),
    ];
    let accounts = AccountsCache {
        logins: logins
            .iter()
            .map(|login| (login.key(), record(1_000, true, Some(account("max", true)))))
            .collect(),
    };
    let mut named_panel = panel("claude");
    named_panel.product_name = "Claude · work".to_owned();
    named_panel.day_budget = Some(DailyBudgetView {
        cap_usd: 20.0,
        spend_usd: 3.0,
        parked: false,
    });
    let panels = BTreeMap::from([
        (logins[0].key(), panel("claude")),
        (logins[1].key(), named_panel.clone()),
    ]);
    let mut spending = ProviderSpendingCache::default();
    spending
        .spending
        .by_provider
        .insert("claude".to_owned(), week(99.0));
    spending
        .spending
        .by_login
        .insert(logins[1].key(), week(12.0));
    let mut reports = assemble_reports(&logins, &accounts, panels, &spending, Some("claude"));
    assert_eq!(
        reports
            .iter()
            .map(|report| (report.kind.as_str(), report.account.name.as_str()))
            .collect::<Vec<_>>(),
        [("claude", "default"), ("claude", "work")]
    );
    assert_eq!(reports[0].spending, None, "default never reads by_provider");
    assert_eq!(
        reports[1].spending.as_ref().map(|spend| &spend.week),
        Some(&week(12.0).week)
    );
    assert_eq!(reports[1].day_budget, named_panel.day_budget);

    mark_standing(
        &mut reports,
        &AccountStanding::machine_only(&machine_using("claude", "work")),
    );
    assert!(!reports[0].selection.active && reports[1].selection.active);
    let json = serde_json::to_value(&reports).unwrap();
    assert_eq!(json[0]["default_for"], serde_json::json!([]));
    assert_eq!(json[1]["default_for"], serde_json::json!(["new_rooms"]));
    assert_eq!(json[1]["active"], true);

    let mut out = anstream::StripStream::new(Vec::new());
    super::write_pretty(
        &mut out,
        &reports,
        Timestamp::from_second(1).unwrap(),
        &TimeZone::UTC,
        &BTreeMap::from([(AgentKind::new_unchecked("claude"), Deciding::Machine)]),
        &multiple_account_kinds(&reports),
    )
    .unwrap();
    let pretty = String::from_utf8(out.into_inner()).unwrap();
    assert!(
        pretty.contains("● next launch from here (machine default)"),
        "{pretty}"
    );
    insta::assert_snapshot!("provider_named_detail", pretty);
    let unprobed = assemble_reports(
        &logins,
        &AccountsCache::default(),
        BTreeMap::new(),
        &ProviderSpendingCache::default(),
        None,
    );
    assert_eq!(
        unprobed
            .iter()
            .map(|report| report.account.name.as_str())
            .collect::<Vec<_>>(),
        ["default", "work"],
        "a kind with named accounts always reports its default"
    );
}

fn window(minutes: u32, used: u8, resets_in: Option<i64>, now: Timestamp) -> RateLimitWindow {
    RateLimitWindow {
        used_percentage: Some(used),
        resets_at: resets_in.map(|secs| now + SignedDuration::from_secs(secs)),
        duration_mins: Some(minutes),
        observed_at: Some(now),
        ..Default::default()
    }
}

fn overview(
    reports: &[AccountRow],
    now: Timestamp,
    deciding: &BTreeMap<String, Deciding>,
    all: bool,
) -> String {
    let mut out = anstream::StripStream::new(Vec::new());
    write_overview(
        &mut out,
        reports,
        now,
        &TimeZone::UTC,
        &deciding
            .iter()
            .map(|(kind, source)| (AgentKind::new_unchecked(kind), *source))
            .collect(),
        all,
    )
    .unwrap();
    String::from_utf8(out.into_inner()).unwrap()
}

/// One kind's logged-in accounts, `default` first, each with its panel.
fn group(kind: &str, rows: Vec<(&str, SidebarProviderPanel)>) -> Vec<AccountRow> {
    let kind = AgentKind::new_unchecked(kind);
    let (logins, panels): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .map(|(name, panel)| {
            let name: LoginName = name.parse().unwrap();
            let login = if name.is_default() {
                ProviderLogin::default_for(kind.clone())
            } else {
                let home = format!("/accounts/{name}").into();
                ProviderLogin::named(kind.clone(), name, home).unwrap()
            };
            (login, panel)
        })
        .unzip();
    let accounts = AccountsCache {
        logins: logins
            .iter()
            .map(|login| (login.key(), record(1_000, true, Some(account("pro", true)))))
            .collect(),
    };
    let panels = logins.iter().map(ProviderLogin::key).zip(panels).collect();
    assemble_reports(
        &logins,
        &accounts,
        panels,
        &ProviderSpendingCache::default(),
        None,
    )
}

/// A table line's cells: columns are separated by two or more spaces.
fn cells(line: &str) -> Vec<&str> {
    line.split("  ")
        .map(str::trim)
        .filter(|cell| !cell.is_empty())
        .collect()
}

#[test]
fn overview_keeps_account_choices_and_collects_single_logins() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let claude = AgentKind::new_unchecked("claude");
    let named = |name: &str| {
        ProviderLogin::named(
            claude.clone(),
            name.parse().unwrap(),
            format!("/accounts/{name}").into(),
        )
        .unwrap()
    };
    let logins = vec![
        ProviderLogin::default_for(claude.clone()),
        named("spare"),
        named("work"),
        ProviderLogin::default_for(AgentKind::new_unchecked("pi")),
    ];
    let accounts = AccountsCache {
        logins: BTreeMap::from([
            (
                logins[0].key(),
                record(1_000, true, Some(account("max", true))),
            ),
            (logins[1].key(), record(1_000, true, None)),
            (
                logins[2].key(),
                record(1_000, true, Some(account("max", true))),
            ),
            (
                logins[3].key(),
                record(1_000, true, Some(account("openai-oauth", false))),
            ),
        ]),
    };
    let mut default_panel = panel("claude");
    default_panel.version = Some("2.1.274".to_owned());
    default_panel.windows = vec![
        window(5 * 60, 62, Some(83 * 60), now),
        window(7 * 24 * 60, 14, Some(4 * 86_400 + 2 * 3_600), now),
    ];
    default_panel.extra_credits = Some(ExtraCredits::known(Some(12.4), Some(37.6), Some(50.0)));
    default_panel.reset_credits = Some(ResetCredits {
        count: 2,
        soonest_expiry: Some(now + SignedDuration::from_secs(3 * 86_400)),
        expiries: Vec::new(),
        effect: rimz::agents::RedeemEffect::KeepsSchedule,
        grants: Vec::new(),
    });
    let mut work_panel = panel("claude");
    work_panel.version = None;
    work_panel.windows = vec![
        window(7 * 24 * 60, 30, Some(86_400), now),
        RateLimitWindow {
            scope: Some(rimz::agents::RateLimitWindowScope {
                id: "fable".to_owned(),
                label: "Fable".to_owned(),
            }),
            ..window(7 * 24 * 60, 31, None, now)
        },
    ];
    work_panel.extra_credits = Some(ExtraCredits::Disabled);
    let panels = BTreeMap::from([
        (logins[0].key(), default_panel),
        (logins[2].key(), work_panel),
    ]);
    let mut spending = ProviderSpendingCache::default();
    spending
        .spending
        .by_login
        .insert(logins[0].key(), week(2_742.9));
    spending
        .spending
        .by_login
        .insert(logins[2].key(), week(12.0));
    let mut reports = assemble_reports(&logins, &accounts, panels, &spending, None);
    mark_standing(
        &mut reports,
        &AccountStanding::machine_only(&machine_using("claude", "work")),
    );
    let text = overview(&reports, now, &BTreeMap::new(), false);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0], "Claude · v1.2.3 · shared pool $2,742.90 spent in 7d",
        "{text}"
    );
    assert_eq!(
        cells(lines[1]),
        [
            "NAME",
            "PLAN",
            "5h LEFT",
            "7d LEFT",
            "Fable LEFT",
            "EXTRA LEFT",
            "RESET CREDITS",
            "AGENTS",
            "SPEND 7d",
            "READING"
        ],
        "{text}"
    );
    assert!(lines[2].starts_with("   default"), "{text}");
    assert!(
        lines[3].contains("spare") && lines[3].contains("logged out"),
        "{text}"
    );
    assert!(lines[4].starts_with("●  work"), "{text}");
    assert_eq!(
        cells(lines[4])[5],
        "69%",
        "a sub-cap with no reset reads its own remainder: {text}"
    );
    assert!(
        lines.iter().all(|line| line.trim_end() == *line),
        "{text:?}"
    );
    assert!(text.contains("Other providers\n"), "{text}");
    assert!(
        text.lines().any(|line| line.trim_start().starts_with("Pi ")
            && line.contains("Openai Oauth")
            && line.ends_with("v1.2.3")),
        "{text}"
    );
    assert!(text.contains("default"), "{text}");
    assert_eq!(
        text.matches("● next launch from here (this room)").count(),
        1,
        "{text}"
    );
    assert!(!text.contains('○'), "{text}");
    insta::assert_snapshot!("provider_overview", text);
}

#[test]
fn overview_separates_readings_healthy_logins_and_unchecked_providers() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let mut reading = panel("copilot");
    reading.windows = vec![window(60, 30, Some(1_800), now)];
    let mut reports = group("copilot", vec![("default", reading)]);
    reports[0].selection.active = true;
    let mut other_panel = panel("opencode");
    other_panel.spending = Some(std::sync::Arc::new(week(1.25)));
    let mut other = group("opencode", vec![("default", other_panel)]);
    other[0].sub_provider = Some("openai".to_owned());
    other[0].live.agents = Some(2);
    reports.extend(other);
    for kind in [
        "grok",
        "qwen",
        "antigravity",
        "pi",
        "claude",
        "muse",
        "kiro",
        "droid",
    ] {
        let mut rows = group(kind, vec![("default", panel(kind))]);
        match kind {
            "grok" => {
                rows[0].plan_label = None;
                rows[0].version = None;
            }
            "qwen" | "antigravity" => {
                rows[0].login = Some(ProviderStatus::Unavailable);
                rows[0].probe_error = Some("account source unavailable".to_owned());
            }
            "pi" => rows[0].login = Some(ProviderStatus::Unavailable),
            "claude" => {
                rows[0].login = Some(ProviderStatus::Unavailable);
                rows[0].probed_at = None;
            }
            "droid" => rows[0].installed = false,
            _ => {}
        }
        reports.extend(rows);
    }
    let text = overview(&reports, now, &BTreeMap::new(), false);
    assert!(text.contains("Other providers"), "{text}");
    assert!(
        text.lines().any(|line| line.starts_with("   NAME")),
        "{text}"
    );
    let header = text.lines().find(|line| line.contains("PROVIDER")).unwrap();
    assert_eq!(
        cells(header),
        [
            "PROVIDER", "LOGIN", "READING", "AGENTS", "SPEND 7d", "VERSION"
        ]
    );
    assert!(text.contains("never read"), "{text}");
    assert!(text.contains("$1.25"), "{text}");
    assert!(
        text.contains("antigravity, qwen (login read failed: account source unavailable)"),
        "{text}"
    );
    let unchecked = text
        .lines()
        .find(|line| line.starts_with("Not checked,"))
        .unwrap();
    assert!(
        unchecked.ends_with(
            "pi (login read failed) · claude (not probed yet) · kiro, muse (no login check)"
        ),
        "{text}"
    );
    assert!(!text.contains("droid"), "{text}");
    assert!(!text.contains('●') && !text.contains('○'), "{text}");
    assert!(
        !text.contains("\n\n\n") && !text.ends_with("\n\n"),
        "{text:?}"
    );
    let other_section = text.split("Other providers\n").nth(1).unwrap();
    assert!(!other_section.contains("\n\nNot checked"), "{text}");
    let grok = other_section
        .lines()
        .find(|line| line.trim_start().starts_with("Grok "))
        .unwrap();
    assert!(grok.contains("logged in") && grok.ends_with('–'), "{text}");
    let all = overview(&reports, now, &BTreeMap::new(), true);
    let other = all.split("Other providers\n").nth(1).expect(&all);
    for state in [
        "probe failed",
        "not probed",
        "no login check",
        "not installed",
    ] {
        assert!(other.contains(state), "{all}");
    }
    assert!(other.contains("Droid"), "{all}");
    assert!(!all.contains("Not checked"), "{all}");
}

#[test]
fn only_multiple_accounts_contribute_markers_and_the_legend() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let mut reports = group(
        "codex",
        vec![("default", panel("codex")), ("work", panel("codex"))],
    );
    reports[0].selection.active = true;
    let mut single = group("copilot", vec![("default", panel("copilot"))]);
    single[0].selection.active = true;
    single[0].windows = vec![AccountWindowView::new(
        window(60, 30, Some(1_800), now),
        now,
    )];
    reports.extend(single);
    let deciding = BTreeMap::from([
        ("codex".to_owned(), Deciding::Room),
        ("copilot".to_owned(), Deciding::Machine),
    ]);
    let text = overview(&reports, now, &deciding, true);
    assert!(
        text.contains("● next launch from here (this room)"),
        "{text}"
    );
    assert_eq!(text.matches('●').count(), 2, "{text}");
    let mut out = anstream::StripStream::new(Vec::new());
    write_pretty(&mut out, &reports[2..], now, &TimeZone::UTC).unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    assert!(!text.contains('●') && !text.contains('○'), "{text}");
    assert!(!text.contains("next launch"), "{text}");
}

#[test]
fn a_single_login_earns_a_table_for_credits_but_not_for_logged_out_cache() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    for reset in [false, true] {
        let mut reports = group("grok", vec![("default", panel("grok"))]);
        if reset {
            reports[0].reset_credits = Some(ResetCredits {
                count: 1,
                soonest_expiry: None,
                expiries: Vec::new(),
                effect: rimz::agents::RedeemEffect::KeepsSchedule,
                grants: Vec::new(),
            });
        } else {
            reports[0].extra_credits = Some(ExtraCredits::Disabled);
        }
        let text = overview(&reports, now, &BTreeMap::new(), false);
        assert!(
            text.lines().any(|line| line.starts_with("   NAME")),
            "{text}"
        );
        assert!(!text.contains("Other providers"), "{text}");
        reports[0].login = Some(ProviderStatus::LoggedOut);
        let text = overview(&reports, now, &BTreeMap::new(), false);
        assert!(
            !text.contains("NAME") && !text.contains("Other providers"),
            "{text}"
        );
    }
}

#[test]
fn rounded_zero_heading_spend_has_no_tally_or_pool_members() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    for usd in [0.0, 0.001] {
        let mut default = panel("claude");
        default.spending = Some(std::sync::Arc::new(week(usd)));
        let mut reports = group(
            "claude",
            vec![("default", default), ("work", panel("claude"))],
        );
        reports[1].pool = reports[0].pool.clone();
        for standalone in [false, true] {
            if standalone {
                reports[1].pool = reports[1].account.clone();
            }
            let text = overview(&reports, now, &BTreeMap::new(), false);
            assert!(
                !text.contains("spent in 7d") && !text.contains("shared by"),
                "{text}"
            );
        }
    }
}

#[test]
fn needs_you_orders_structured_repairs_and_keeps_detail_problems() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let row = |kind: &str, name: &str| group(kind, vec![(name, panel(kind))]).remove(0);
    let mut kimi = row("kimi", "default");
    kimi.read(
        Some(&LoginReading {
            status: ProviderStatus::LoggedOut,
            ..super::logged_in(Vec::new())
        }),
        || "kimi".to_owned(),
    );
    let mut pi = row("pi", "default");
    pi.read(
        Some(&LoginReading {
            entitlement: Entitlement::Lapsed { since_ms: 100 },
            ..super::logged_in(Vec::new())
        }),
        String::new,
    );
    let mut rows = vec![kimi, pi];
    for (kind, name, error) in [
        (
            "hermes",
            "default",
            BirthLoginErr::HooksUntrusted {
                kind: AgentKind::new_unchecked("hermes"),
                name: LoginName::default_login(),
                home: Box::new("/home/u/.hermes".into()),
                env_key: None,
                hooks: "rimz-start, rimz-stop".into(),
                fix: "launch hermes in a terminal and answer y to each RimZ hook prompt".into(),
                choice: None,
            },
        ),
        (
            "codex",
            "gone",
            BirthLoginErr::MachineUnknown {
                kind: AgentKind::new_unchecked("codex"),
                name: "gone".parse().unwrap(),
                configured: Vec::new(),
                path: "/home/u/.rimz/config.toml".into(),
            },
        ),
        (
            "codex",
            "work",
            BirthLoginErr::MissingHome {
                kind: AgentKind::new_unchecked("codex"),
                name: "work".parse().unwrap(),
                home: "/accounts/work".into(),
            },
        ),
        (
            "claude",
            "default",
            BirthLoginErr::HooksMissing {
                kind: AgentKind::new_unchecked("claude"),
                name: LoginName::default_login(),
                home: "/home/u/.claude".into(),
            },
        ),
        (
            "claude",
            "off",
            BirthLoginErr::HooksDisabled {
                kind: AgentKind::new_unchecked("claude"),
                name: "off".parse().unwrap(),
                reason: "all hooks disabled".into(),
                fix: "enable hooks".into(),
            },
        ),
        (
            "claude",
            "trust",
            BirthLoginErr::HooksUntrusted {
                kind: AgentKind::new_unchecked("claude"),
                name: "trust".parse().unwrap(),
                home: Box::new("/accounts/trust".into()),
                env_key: Some("CLAUDE_CONFIG_DIR"),
                hooks: "start-hook".into(),
                fix: "trust hooks".into(),
                choice: None,
            },
        ),
    ] {
        let mut row = row(kind, name);
        row.status = AccountStatus::of(Some(&error));
        row.problem = Some(error.to_string());
        if row.status == AccountStatus::HooksUntrusted {
            row.start_command = Some(format!("rimz agents {kind} --account {name}"));
        }
        row.setup_error = Some(error);
        rows.push(row);
    }
    let mut absent = row("omp", "default");
    absent.read(
        Some(&LoginReading {
            status: ProviderStatus::LoggedOut,
            ..super::logged_in(Vec::new())
        }),
        || "omp".to_owned(),
    );
    absent.installed = false;
    rows.push(absent);
    let mut out = anstream::StripStream::new(Vec::new());
    write_overview(
        &mut out,
        &rows,
        now,
        &TimeZone::UTC,
        &BTreeMap::new(),
        false,
    )
    .unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    assert!(text.contains("Needs you\n"), "{text}");
    let needs = text.split("Needs you\n").nth(1).expect(&text);
    let lines = needs.lines().collect::<Vec<_>>();
    let position = |kind| {
        lines
            .iter()
            .position(|line| line.trim_start().starts_with(kind))
            .unwrap()
    };
    assert!(
        position("hermes") < position("pi") && position("pi") < position("kimi"),
        "{text}"
    );
    let hermes = lines[position("hermes")];
    assert_eq!(
        cells(hermes),
        [
            "hermes",
            "hooks untrusted",
            "launch hermes in a terminal and answer y to each RimZ hook prompt"
        ]
    );
    assert!(!hermes.contains("rimz-start"), "{text}");
    assert!(needs.contains("run rimz accounts add codex work"), "{text}");
    assert!(needs.contains("codex@work"), "{text}");
    assert!(needs.contains("run rimz hooks install claude"), "{text}");
    assert!(needs.contains("enable hooks"), "{text}");
    assert!(
        needs.contains("trust hooks, started as `rimz agents claude --account trust`"),
        "{text}"
    );
    assert!(needs.contains("no Pi access"), "{text}");
    assert!(needs.contains("log in once: kimi"), "{text}");
    let unavailable = rows
        .iter()
        .find(|row| row.account.to_string() == "codex@gone")
        .unwrap();
    assert!(
        needs.contains(unavailable.problem.as_deref().unwrap()),
        "{text}"
    );
    assert!(
        !needs
            .lines()
            .any(|line| line.trim_start().starts_with("omp ")),
        "{text}"
    );
    assert!(!text.ends_with("\n\n"), "{text:?}");
    let hermes = rows
        .iter()
        .find(|row| row.kind.as_str() == "hermes")
        .unwrap();
    let mut out = anstream::StripStream::new(Vec::new());
    super::write_pretty(
        &mut out,
        std::slice::from_ref(hermes),
        now,
        &TimeZone::UTC,
        &BTreeMap::new(),
        &BTreeSet::new(),
    )
    .unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    assert!(text.contains("rimz-start, rimz-stop"), "{text}");
}

#[test]
fn table_window_cells_show_what_is_left() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let mut default_panel = panel("codex");
    default_panel.windows = vec![
        window(5 * 60, 45, Some(70 * 60), now),
        window(7 * 24 * 60, 1, Some(7 * 86_400), now),
        window(30 * 24 * 60, 99, None, now),
    ];
    let mut team_panel = panel("codex");
    team_panel.windows = vec![
        RateLimitWindow {
            used_percentage: None,
            ..window(5 * 60, 0, None, now)
        },
        RateLimitWindow {
            lifted: true,
            ..window(7 * 24 * 60, 0, None, now)
        },
        RateLimitWindow {
            duration_mins: None,
            scope: Some(rimz::agents::RateLimitWindowScope {
                id: "spark".to_owned(),
                label: "Spark".to_owned(),
            }),
            ..window(0, 70, None, now)
        },
    ];
    let mut reports = group(
        "codex",
        vec![("default", default_panel), ("team", team_panel)],
    );
    reports[0].selection.active = true;

    let text = overview(&reports, now, &BTreeMap::new(), false);
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines[2].contains("default") && lines[2].contains("55% · 1h10m · 0.6x"),
        "{text}"
    );
    assert!(lines[2].contains("100% · ready"), "{text}");
    assert!(
        lines[3].contains("team") && lines[3].contains("no limit"),
        "{text}"
    );
    assert!(text.contains("AGENTS") && text.contains("shared"), "{text}");

    let mut raw = Vec::new();
    write_overview(
        &mut raw,
        &reports,
        now,
        &TimeZone::UTC,
        &BTreeMap::new(),
        false,
    )
    .unwrap();
    let raw = String::from_utf8(raw).unwrap();
    let painted = |style: anstyle::Style, text: &str| {
        format!("{}{text}{}", style.render(), style.render_reset())
    };
    assert!(
        raw.contains(&format!(
            "{} {}",
            painted(render::palette::budget(55), "55%"),
            painted(render::palette::body(), "· 1h10m")
        )),
        "only the percent takes the budget tone: {raw:?}"
    );
    assert_ne!(
        render::palette::budget(55),
        render::palette::budget(5),
        "the tone follows what is left"
    );

    let mut claude = panel("claude");
    claude.windows = vec![
        RateLimitWindow {
            duration_mins: Some(300),
            source: rimz::agents::context::WindowSource::Authoritative,
            lifted: true,
            ..Default::default()
        },
        window(10_080, 40, Some(86_400), now),
    ];
    let reports = group("claude", vec![("default", claude)]);
    let text = overview(&reports, now, &BTreeMap::new(), false);
    let table: Vec<_> = text.lines().collect();
    let five_column = cells(table[1])
        .iter()
        .position(|cell| *cell == "5h LEFT")
        .unwrap();
    assert_eq!(cells(table[2])[five_column], "no limit", "{text}");
}

#[test]
fn new_rooms_default_is_marked_unless_the_row_is_the_active_one() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let pretty = |reports: &[AccountRow], now| {
        let mut out = anstream::StripStream::new(Vec::new());
        write_pretty(&mut out, reports, now, &TimeZone::UTC).unwrap();
        String::from_utf8(out.into_inner()).unwrap()
    };
    let mut reports = group(
        "codex",
        vec![("default", panel("codex")), ("team", panel("codex"))],
    );
    let marks = |reports: &[AccountRow]| -> Vec<String> {
        overview(reports, now, &BTreeMap::new(), false)
            .lines()
            .skip(2)
            .take(reports.len())
            .map(|line| line.chars().take(1).collect())
            .collect()
    };

    mark_standing(
        &mut reports,
        &AccountStanding::unread(&machine_using("codex", "team"), String::new()),
    );
    assert_eq!(marks(&reports), [" ", "○"], "unread layers mark no launch");
    for text in [
        overview(&reports, now, &BTreeMap::new(), false),
        pretty(&reports, now),
    ] {
        assert!(text.contains("○ new rooms"), "{text}");
        assert!(
            !text.contains("● next launch from here (this room)"),
            "{text}"
        );
    }
    reports[0].selection.active = true;
    assert_eq!(marks(&reports), ["●", "○"]);
    for text in [
        overview(&reports, now, &BTreeMap::new(), false),
        pretty(&reports, now),
    ] {
        assert!(
            text.contains("● next launch from here (this room)   ○ new rooms"),
            "{text}"
        );
    }
    mark_standing(
        &mut reports,
        &AccountStanding::machine_only(&machine_using("codex", "team")),
    );
    assert_eq!(marks(&reports), [" ", "●"], "one row never takes both");
    for text in [
        overview(&reports, now, &BTreeMap::new(), false),
        pretty(&reports, now),
    ] {
        assert!(
            text.contains("● next launch from here (this room)"),
            "{text}"
        );
        assert!(!text.contains('○'), "{text}");
    }
}

#[test]
fn reset_cell_marks_its_countdown_as_an_expiry() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let banked = |count, soonest_expiry: Option<Timestamp>| SidebarProviderPanel {
        reset_credits: Some(ResetCredits {
            count,
            soonest_expiry,
            expiries: Vec::new(),
            effect: rimz::agents::RedeemEffect::KeepsSchedule,
            grants: Vec::new(),
        }),
        ..panel("codex")
    };
    let days = |days: i64| now + SignedDuration::from_secs(days * 86_400);
    let flat = |count, expiries: Vec<Timestamp>| SidebarProviderPanel {
        reset_credits: Some(ResetCredits {
            count,
            soonest_expiry: expiries.iter().min().copied(),
            expiries,
            effect: rimz::agents::RedeemEffect::KeepsSchedule,
            grants: Vec::new(),
        }),
        ..panel("codex")
    };
    let labelled = SidebarProviderPanel {
        reset_credits: Some(ResetCredits {
            count: 4,
            soonest_expiry: Some(days(3)),
            expiries: vec![days(3), days(9), days(9), days(9)],
            effect: rimz::agents::RedeemEffect::KeepsSchedule,
            grants: vec![
                ResetGrant {
                    count: 1,
                    expiry: Some(days(3)),
                    label: Some("launch".to_owned()),
                    ..Default::default()
                },
                ResetGrant {
                    count: 3,
                    expiry: Some(days(9)),
                    label: Some("free".to_owned()),
                    ..Default::default()
                },
            ],
        }),
        ..panel("codex")
    };
    let reports = group(
        "codex",
        vec![
            ("default", banked(2, Some(days(3)))),
            ("due", banked(4, Some(now))),
            ("bare", banked(1, None)),
            ("none", banked(0, None)),
            ("unknown", panel("codex")),
            ("shared", flat(2, vec![days(3), days(3)])),
            ("one", flat(1, vec![days(3)])),
            (
                "alldue",
                flat(2, vec![now, now - SignedDuration::from_secs(60)]),
            ),
            ("somedue", flat(3, vec![now, now, days(1)])),
            ("labelled", labelled),
        ],
    );
    let text = overview(&reports, now, &BTreeMap::new(), false);
    let rows = text
        .lines()
        .skip(1)
        .take(reports.len() + 1)
        .map(|line| (cells(line)[0], cells(line)[2]))
        .collect::<BTreeMap<_, _>>();
    for (name, cell) in [
        ("NAME", "RESET CREDITS"),
        ("default", "2 · 1 exp 3d00h"),
        ("due", "4 · 1 due"),
        ("bare", "1"),
        ("none", "-"),
        ("unknown", "–"),
        ("shared", "2 · exp 3d00h"),
        ("one", "1 · exp 3d00h"),
        ("alldue", "2 · due"),
        ("somedue", "3 · 2 due"),
        ("labelled", "4 · 1 exp 3d00h"),
    ] {
        assert_eq!(rows.get(name), Some(&cell), "{name}: {text}");
    }
}

#[test]
fn block_reads_a_reset_less_sub_cap_at_its_own_remainder() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let sub_cap = |used| RateLimitWindow {
        scope: Some(rimz::agents::RateLimitWindowScope {
            id: "fable".to_owned(),
            label: "Fable".to_owned(),
        }),
        ..window(7 * 24 * 60, used, None, now)
    };
    assert_eq!(
        block_window(&sub_cap(31), now).as_deref(),
        Some("69% left · resets –")
    );
}

#[test]
fn unknown_kind_error_lists_registered_providers() {
    let error = validate_kind("wat").unwrap_err().to_string();
    assert!(error.contains("unknown provider kind `wat`"));
    assert!(error.contains("claude, codex"));
}

#[test]
fn provider_contract_names_pool_and_separates_today_from_headline() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let (accounts, panel, spending) = protocol_fixture(now);
    let reports = assemble_reports(
        &default_logins(),
        &accounts,
        default_panels(vec![panel]),
        &spending,
        Some("claude"),
    );
    let json = serde_json::to_value(&reports).unwrap();
    assert_eq!(json[0]["account"], "claude@default");
    assert_eq!(json[0]["pool"], "claude@default");
    assert_eq!(json[0]["spending"]["today"], serde_json::Value::Null);
    assert!(json[0]["spending"]["headline"].is_object());
    assert_eq!(json[0]["spending"]["window"], "session");
    assert!(json[0].get("active_sessions").is_none());
    assert_eq!(json[0]["agents"], serde_json::Value::Null);
}

#[test]
fn unprobed_kinds_are_grouped_without_earning_own_tables() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let reports = assemble_reports(
        &default_logins(),
        &AccountsCache::default(),
        BTreeMap::new(),
        &ProviderSpendingCache::default(),
        Some("kiro"),
    );
    assert_eq!(reports.len(), 1);
    let reports = assemble_reports(
        &default_logins(),
        &AccountsCache::default(),
        BTreeMap::new(),
        &ProviderSpendingCache::default(),
        None,
    );
    let text = overview(&reports, now, &BTreeMap::new(), false);
    assert!(text.starts_with("Not checked, launches proceed:"), "{text}");
    assert!(text.contains("kiro"), "{text}");
    assert!(!text.contains("NAME"), "{text}");
}

#[test]
fn logged_out_kind_with_spend_history_still_shows_its_login_fix() {
    let login = ProviderLogin::default_for(AgentKind::new_unchecked("claude"));
    let accounts = AccountsCache {
        logins: BTreeMap::from([(login.key(), record(1_000, true, None))]),
    };
    let mut spending = ProviderSpendingCache::default();
    spending.spending.by_login.insert(login.key(), week(123.0));
    let reports = assemble_reports(&[login], &accounts, BTreeMap::new(), &spending, None);
    assert_eq!(reports[0].spending.as_ref().unwrap().week.usd, 123.0);
    let mut rows = reports;
    rows[0].read(
        Some(&LoginReading {
            status: ProviderStatus::LoggedOut,
            ..super::logged_in(Vec::new())
        }),
        || "claude".to_owned(),
    );
    let text = super::text(&rows, &[], None);
    assert!(text.contains("Needs you\n"), "{text}");
    assert!(text.contains("log in once: claude"), "{text}");
    assert!(!text.contains("NAME"), "{text}");
    assert!(!text.contains("spent in 7d"), "{text}");
}

#[test]
fn low_account_prints_facts_without_advice() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let with_usage = |used| SidebarProviderPanel {
        windows: vec![window(7 * 24 * 60, used, Some(86_400), now)],
        ..panel("codex")
    };
    let mut reports = group(
        "codex",
        vec![("default", with_usage(92)), ("team", with_usage(5))],
    );
    reports[0].selection.active = true;
    let text = overview(
        &reports,
        now,
        &BTreeMap::from([("codex".to_owned(), Deciding::Room)]),
        true,
    );
    assert!(!text.contains("rimz accounts use"), "{text}");
    assert!(!text.contains("pace:"), "{text}");
    assert!(
        text.contains("● next launch from here (this room)"),
        "{text}"
    );
}

#[test]
fn shared_pool_spend_appears_once_with_standalone_spend_in_its_row() {
    let config = MachineConfig {
        accounts: toml::from_str("[claude.a]\nhome = '/accounts/a'\n[claude.b]\nhome = '/accounts/b'\n[claude.solo]\nhome = '/accounts/solo'\nhistory = 'standalone'\n").unwrap(),
        ..Default::default()
    };
    let catalog = LoginCatalog::from_config(&config.accounts).unwrap();
    let mut logins: Vec<_> = catalog
        .all()
        .filter(|login| login.kind().as_str() == "claude")
        .cloned()
        .collect();
    logins.sort_by_key(|login| (!login.name().is_default(), login.name().clone()));
    let accounts = AccountsCache {
        logins: logins
            .iter()
            .map(|login| (login.key(), record(1_000, true, Some(account("max", true)))))
            .collect(),
    };
    let mut spending = ProviderSpendingCache::default();
    spending
        .spending
        .by_login
        .insert("claude@default".parse().unwrap(), week(123.0));
    spending
        .spending
        .by_login
        .insert("claude@solo".parse().unwrap(), week(17.0));
    let reports = assemble_reports(&logins, &accounts, BTreeMap::new(), &spending, None);
    let text = overview(
        &reports,
        Timestamp::from_second(1_700_000_000).unwrap(),
        &BTreeMap::new(),
        false,
    );
    assert_eq!(text.matches("$123.00").count(), 1, "{text}");
    assert!(text.contains("shared pool $123.00 spent in 7d"), "{text}");
    assert!(
        text.lines()
            .any(|line| line.contains("solo") && line.contains("$17.00")),
        "{text}"
    );
    insta::assert_snapshot!("provider_shared_pool", text);
}

#[test]
fn missing_readings_follow_the_accounts_quota_surface() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    for (kind, provider, metered, expected) in [
        ("opencode", Some("openai"), true, true),
        ("copilot", None, true, true),
        ("pi", Some("openai"), true, false),
        ("pi", Some("openai-codex"), false, false),
        ("grok", None, true, true),
        ("grok", Some("dev@example.com"), true, true),
        ("grok", None, false, false),
        ("amp", None, true, false),
    ] {
        let mut reports = group(kind, vec![("default", panel(kind))]);
        reports[0].sub_provider = provider.map(str::to_owned);
        reports[0].metered = Some(metered);
        let text = overview(&reports, now, &BTreeMap::new(), false);
        assert_eq!(text.contains("READING"), expected, "{kind}: {text}");
        assert_eq!(text.contains("never read"), expected, "{kind}: {text}");
        let mut out = anstream::StripStream::new(Vec::new());
        write_pretty(&mut out, &reports, now, &TimeZone::UTC).unwrap();
        let text = String::from_utf8(out.into_inner()).unwrap();
        if metered {
            assert_eq!(text.contains("usage:"), expected, "{kind}: {text}");
        } else {
            assert!(text.contains("no limit"), "{text}");
            assert!(!text.contains("never read"), "{text}");
        }

        reports[0].windows.push(AccountWindowView::new(
            RateLimitWindow {
                observed_at: Some(now),
                ..Default::default()
            },
            now,
        ));
        let text = overview(&reports, now, &BTreeMap::new(), false);
        assert_eq!(
            text.contains("no reading since 2023-11-14"),
            metered,
            "{text}"
        );
    }
}

#[test]
fn grok_named_quota_window_renders_percentage_and_reset_in_overview_and_show() {
    let now: Timestamp = "2026-12-02T12:00:00Z".parse().unwrap();
    let reset: Timestamp = "2026-12-03T14:53:24Z".parse().unwrap();
    let mut grok_panel = panel("grok");
    grok_panel.plan = Some(rimz::store::snapshot::ProviderPlan {
        tier: "Free".to_owned(),
        name: None,
    });
    grok_panel.metered = true;
    grok_panel.windows = vec![RateLimitWindow {
        scope: Some(rimz::agents::RateLimitWindowScope {
            id: "quota".to_owned(),
            label: "lim".to_owned(),
        }),
        used_percentage: Some(3),
        resets_at: Some(reset),
        duration_mins: None,
        observed_at: Some(now),
        ..Default::default()
    }];
    let reports = group("grok", vec![("default", grok_panel)]);
    let text = overview(&reports, now, &BTreeMap::new(), false);
    assert!(text.contains("lim LEFT"), "{text}");
    assert!(text.contains("Grok Free"), "{text}");
    assert!(text.contains("97% · 1d02h"), "{text}");

    let mut out = anstream::StripStream::new(Vec::new());
    write_pretty(&mut out, &reports, now, &TimeZone::UTC).unwrap();
    let detail = String::from_utf8(out.into_inner()).unwrap();
    assert!(detail.contains("lim"), "{detail}");
    assert!(detail.contains("97% left · resets in 1d02h"), "{detail}");
}

#[test]
fn failed_probe_and_missing_readings_have_reasons() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let mut accounts = AccountsCache::default();
    let mut failed = record(1_700_000_000_000, false, None);
    failed.probe_error = Some(rimz::agents::account::AccountProbeError::TimedOut);
    accounts
        .logins
        .insert("claude@default".parse().unwrap(), failed);
    let reports = assemble_reports(
        &default_logins(),
        &accounts,
        BTreeMap::new(),
        &ProviderSpendingCache::default(),
        Some("claude"),
    );
    let text = overview(&reports, now, &BTreeMap::new(), true);
    assert!(text.contains("probe failed"), "{text}");
    assert!(text.contains("never read"), "{text}");
    assert_eq!(
        serde_json::to_value(&reports).unwrap()[0]["probe_error"],
        "timed out"
    );
}

#[test]
fn a_failed_check_shows_the_kept_answer_with_its_marker() {
    use rimz::agents::account::RecordedLogin;
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let attempt_ms = 1_700_000_000_000 - 3 * 60_000;
    let kept = |login, account| ProviderRecord {
        probe_error: Some(rimz::agents::account::AccountProbeError::SpawnFailed),
        consecutive_failures: 1,
        login: Some(login),
        login_at_ms: Some(attempt_ms - 60_000),
        ..record(attempt_ms, false, account)
    };
    let mut accounts = AccountsCache::default();
    accounts.logins.insert(
        "claude@default".parse().unwrap(),
        kept(RecordedLogin::LoggedOut, None),
    );
    accounts.logins.insert(
        "codex@default".parse().unwrap(),
        kept(RecordedLogin::LoggedIn, Some(account("pro", false))),
    );
    let reports = assemble_reports(
        &default_logins(),
        &accounts,
        BTreeMap::new(),
        &ProviderSpendingCache::default(),
        None,
    );
    let healthy = overview(&reports, now, &BTreeMap::new(), false);
    let unchecked = healthy
        .lines()
        .find(|line| line.starts_with("Not checked"))
        .unwrap();
    assert!(
        !unchecked.contains("claude") && !unchecked.contains("codex"),
        "a kept answer leaves the unchecked group: {healthy}"
    );
    let text = overview(&reports, now, &BTreeMap::new(), true);
    assert!(text.contains("logged out · check failed 3m ago"), "{text}");
    assert_eq!(text.matches("check failed 3m ago").count(), 2, "{text}");
    assert!(!text.contains("probe failed"), "{text}");
    assert!(!text.contains("login read failed"), "{text}");
    let codex = text
        .lines()
        .find(|line| line.contains("check failed") && !line.contains("logged out"))
        .unwrap();
    assert!(
        !codex.contains("logged in"),
        "the plan label stands: {codex}"
    );

    let json = serde_json::to_value(&reports).unwrap();
    let row = |account: &str| {
        json.as_array()
            .unwrap()
            .iter()
            .find(|row| row["account"] == account)
            .unwrap()
            .clone()
    };
    for (account, login) in [
        ("claude@default", "logged_out"),
        ("codex@default", "logged_in"),
    ] {
        let row = row(account);
        assert_eq!(row["login"], login, "{row}");
        assert_eq!(row["login_at"], "2023-11-14T22:09:20Z", "{row}");
        assert_eq!(row["probed_at"], "2023-11-14T22:10:20Z", "{row}");
        assert_eq!(row["probe_error"], "could not start", "{row}");
    }

    let mut out = anstream::StripStream::new(Vec::new());
    write_pretty(&mut out, &reports, now, &TimeZone::UTC).unwrap();
    let shown = String::from_utf8(out.into_inner()).unwrap();
    assert!(
        shown.contains("logged out · check failed 3m ago"),
        "{shown}"
    );
    assert_eq!(shown.matches("check failed 3m ago").count(), 2, "{shown}");
}

#[test]
fn local_day_spend_uses_the_configured_timezone_and_agents_use_login_not_pool() {
    let now: Timestamp = "2026-10-15T02:00:00Z".parse().unwrap();
    let config: MachineConfig =
        toml::from_str("timezone = 'America/New_York'\n[sidebar]\nspend_window = '24h'\n[accounts.claude.work]\nhome = '/accounts/work'\n").unwrap();
    let key: LoginKey = "claude@default".parse().unwrap();
    let catalog = LoginCatalog::from_config(&config.accounts).unwrap();
    let logins: Vec<_> = catalog
        .all()
        .filter(|login| login.kind() == &key.kind)
        .cloned()
        .collect();
    let mut spending = ProviderSpendingCache::default();
    spending.spending.by_login.insert(
        key.clone(),
        SpendTally {
            headline: SpendWindow {
                usd: 90.0,
                ..Default::default()
            },
            ..week(123.0)
        },
    );
    spending.day_by_login.insert(
        key.clone(),
        SpendWindow {
            usd: 12.0,
            ..Default::default()
        },
    );
    let cutoff: Timestamp = "2026-10-14T04:00:00Z".parse().unwrap();
    spending.day_cutoff_secs = cutoff.as_second() as u64;
    let idle = |idle| LoginLiveAgents {
        counts: AgentStateCounts {
            idle,
            ..Default::default()
        },
        awake: Vec::new(),
    };
    let agents = BTreeMap::from([(key, idle(3)), ("claude@work".parse().unwrap(), idle(7))]);
    let context = ReportContext {
        now,
        day_cutoff_secs: now
            .to_zoned_datetime(config.time_zone())
            .start_of_day()
            .ok()
            .map(|day| day.timestamp().as_second().max(0) as u64),
        config: &config,
        installed: &rimz::agents::known_kinds().map(str::to_owned).collect(),
        rate_limits: &RateLimitsCache::default(),
        spend_step: &|_| SpendStep::Subscription,
    };
    let render = |spending: &ProviderSpendingCache| {
        let reports = super::assemble_reports(
            &logins,
            &AccountsCache::default(),
            BTreeMap::new(),
            spending,
            None,
            &context,
        );
        let mut rows = super::rows_at(
            &config,
            &AccountStanding::machine_only(&config),
            Some(&agents),
            &BTreeMap::new(),
        );
        rows.retain(|row| row.kind.as_str() == "claude");
        for row in &mut rows {
            row.apply(
                reports
                    .iter()
                    .find(|report| report.account == row.account)
                    .unwrap(),
            );
        }
        serde_json::to_value(rows).unwrap()
    };
    let json = render(&spending);
    assert_eq!(json[0]["spending"]["today"]["usd"], 12.0);
    assert_eq!(json[0]["spending"]["headline"]["usd"], 90.0);
    assert_eq!(json[0]["spending"]["window"], "24h");
    assert_eq!(json[0]["agents"], 3);
    assert_eq!(json[1]["pool"], "claude@default");
    assert_eq!(json[1]["spending"]["today"]["usd"], 12.0);
    assert_eq!(json[1]["agents"], 7);
    spending.day_by_login.clear();
    let idle = render(&spending);
    assert_eq!(idle[0]["spending"]["today"]["usd"], 0.0);
    assert_eq!(idle[1]["spending"]["today"]["usd"], 0.0);
    assert_eq!(idle[0]["spending"]["headline"]["usd"], 90.0);
    spending.day_cutoff_secs -= 86_400;
    assert_eq!(
        render(&spending)[0]["spending"]["today"],
        serde_json::Value::Null
    );
}

#[test]
fn absent_binary_is_hidden_unless_all_lists_its_login_state() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let logins = [ProviderLogin::default_for(AgentKind::new_unchecked("kiro"))];
    let accounts = AccountsCache {
        logins: BTreeMap::from([(logins[0].key(), record(1_000, true, None))]),
    };
    let installed = BTreeSet::new();
    let config = MachineConfig::default();
    let context = ReportContext {
        now,
        day_cutoff_secs: None,
        config: &config,
        installed: &installed,
        rate_limits: &RateLimitsCache::default(),
        spend_step: &|_| SpendStep::Subscription,
    };
    let reports = merged(
        &super::assemble_reports(
            &logins,
            &accounts,
            BTreeMap::new(),
            &ProviderSpendingCache::default(),
            None,
            &context,
        ),
        now,
    );
    let text = overview(&reports, now, &BTreeMap::new(), false);
    assert!(text.contains("No provider is set up here"), "{text}");
    assert!(!text.contains("kiro"), "{text}");
    let text = overview(&reports, now, &BTreeMap::new(), true);
    assert!(
        text.contains("Other providers")
            && text.contains("not installed")
            && !text.contains("NAME")
            && !text.contains("Not checked"),
        "{text}"
    );
    let reports = assemble_reports(
        &logins,
        &accounts,
        BTreeMap::new(),
        &ProviderSpendingCache::default(),
        None,
    );
    let text = overview(&reports, now, &BTreeMap::new(), false);
    assert!(
        text.contains("no login check") && !text.contains("logged out"),
        "{text}"
    );
    let reports = assemble_reports(
        &logins,
        &AccountsCache::default(),
        BTreeMap::new(),
        &ProviderSpendingCache::default(),
        None,
    );
    let text = overview(&reports, now, &BTreeMap::new(), false);
    assert!(text.contains("no login check"), "{text}");
}

#[test]
fn heading_prefers_active_version_and_detail_dates_missing_readings() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let mut active = panel("claude");
    active.version = Some("9.9.9".to_owned());
    active.windows = vec![RateLimitWindow {
        observed_at: Some(now - SignedDuration::from_secs(60)),
        ..Default::default()
    }];
    let mut reports = group(
        "claude",
        vec![("default", panel("claude")), ("work", active)],
    );
    reports[1].selection.active = true;
    let text = overview(&reports, now, &BTreeMap::new(), true);
    assert!(text.starts_with("Claude · v9.9.9"), "{text}");
    assert!(text.contains("no reading since 2023-11-14"), "{text}");
    let mut out = anstream::StripStream::new(Vec::new());
    write_pretty(&mut out, &reports, now, &TimeZone::UTC).unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    assert!(text.contains("probed:"), "{text}");
    assert!(text.contains("read 1m ago"), "{text}");
}

fn protocol_fixture(
    now: Timestamp,
) -> (AccountsCache, SidebarProviderPanel, ProviderSpendingCache) {
    let mut provider = panel("claude");
    provider.account_key = Some("must-not-leak".to_owned());
    provider.active_sessions = 2;
    provider.windows = vec![
        RateLimitWindow {
            used_percentage: Some(62),
            resets_at: Some(now + SignedDuration::from_secs(83 * 60)),
            duration_mins: Some(5 * 60),
            observed_at: Some(now),
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(14),
            resets_at: Some(now + SignedDuration::from_secs(4 * 86_400 + 2 * 3_600)),
            duration_mins: Some(7 * 24 * 60),
            observed_at: Some(now),
            ..Default::default()
        },
    ];
    provider.extra_credits = Some(ExtraCredits::known(Some(12.4), None, Some(50.0)));
    provider.reset_credits = Some(ResetCredits {
        count: 2,
        soonest_expiry: Some(now + SignedDuration::from_secs(3 * 86_400)),
        expiries: vec![
            now + SignedDuration::from_secs(3 * 86_400),
            now + SignedDuration::from_secs(5 * 86_400),
        ],
        effect: rimz::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    });
    provider.spending = Some(
        SpendTally {
            week: SpendWindow {
                usd: 31.2,
                tokens: 12_000,
                sessions: 3,
                ..Default::default()
            },
            month: SpendWindow {
                usd: 118.75,
                tokens: 48_000,
                sessions: 9,
                ..Default::default()
            },
            year: SpendWindow {
                usd: 400.0,
                tokens: 160_000,
                sessions: 20,
                ..Default::default()
            },
            ..Default::default()
        }
        .into(),
    );
    provider.day_budget = Some(DailyBudgetView {
        cap_usd: 25.0,
        spend_usd: 8.1,
        parked: false,
    });
    let accounts = AccountsCache {
        logins: BTreeMap::from([(
            rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("claude")),
            record(
                u64::try_from(now.as_millisecond()).unwrap(),
                true,
                Some(AgentAccount {
                    plan: Some("max".to_owned()),
                    account_id: Some("acct_123".to_owned()),
                    metered: Some(true),
                    version: Some("1.2.3".to_owned()),
                    ..Default::default()
                }),
            ),
        )]),
    };
    let mut spending = ProviderSpendingCache::default();
    spending.spending.by_provider.insert(
        "claude".to_owned(),
        provider.spending.as_deref().cloned().unwrap(),
    );
    (accounts, provider, spending)
}

#[test]
fn month_budget_survives_account_json_and_text_detail() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let mut provider = panel("claude");
    provider.month_budget = Some(DailyBudgetView {
        cap_usd: 10.0,
        spend_usd: 12.0,
        parked: true,
    });
    let reports = assemble_reports(
        &default_logins(),
        &AccountsCache::default(),
        default_panels(vec![provider]),
        &ProviderSpendingCache::default(),
        Some("claude"),
    );
    let json = serde_json::to_value(&reports[0]).unwrap();
    assert_eq!(json["day_budget"], serde_json::Value::Null);
    assert_eq!(
        json["month_budget"],
        serde_json::json!({"cap_usd":10.0, "spend_usd":12.0, "parked":true})
    );
    let mut out = anstream::StripStream::new(Vec::new());
    write_pretty(&mut out, &reports, now, &TimeZone::UTC).unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    assert!(text.contains("$12.00 of $10.00/month · parked"), "{text}");
}

#[test]
fn pretty_report_is_stable_and_json_omits_account_keys() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let (accounts, panel, spending) = protocol_fixture(now);
    let reports = assemble_reports(
        &default_logins(),
        &accounts,
        default_panels(vec![panel]),
        &spending,
        Some("claude"),
    );
    let mut out = anstream::StripStream::new(Vec::new());
    let time_zone = TimeZone::get("America/New_York").unwrap();
    write_pretty(&mut out, &reports, now, &time_zone).unwrap();
    let pretty = String::from_utf8(out.into_inner()).unwrap();
    insta::assert_snapshot!("provider_report_pretty", pretty);

    let json = serde_json::to_string_pretty(&reports).unwrap();
    assert!(!json.contains("account_key"));
    assert!(!json.contains("must-not-leak"));
}

#[test]
fn paid_credit_step_marks_the_extra_cell_and_line_as_paying() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let (accounts, panel, spending) = protocol_fixture(now);
    let mut reports = assemble_reports(
        &default_logins(),
        &accounts,
        default_panels(vec![panel]),
        &spending,
        Some("claude"),
    );
    let render = |reports: &[AccountRow]| {
        let mut out = anstream::StripStream::new(Vec::new());
        write_pretty(&mut out, reports, now, &TimeZone::UTC).unwrap();
        let pretty = String::from_utf8(out.into_inner()).unwrap();
        (overview(reports, now, &BTreeMap::new(), false), pretty)
    };
    let (table, pretty) = render(&reports);
    assert!(!table.contains("paying") && !pretty.contains("paying"));
    assert_eq!(
        serde_json::to_value(&reports[0]).unwrap()["spend_step"],
        "subscription"
    );

    reports[0].spend_step = Some(SpendStep::PaidCredit);
    let (table, pretty) = render(&reports);
    assert!(table.contains("  $12.40 used · paying"), "{table}");
    let extra = pretty
        .lines()
        .find(|line| line.trim_start().starts_with("extra"))
        .unwrap_or_else(|| panic!("no extra line: {pretty}"));
    assert!(extra.ends_with(" · paying"), "{pretty}");
    assert_eq!(
        serde_json::to_value(&reports[0]).unwrap()["spend_step"],
        "paid_credit"
    );
}

#[test]
fn pretty_report_hides_zero_reset_credits() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let (accounts, mut panel, spending) = protocol_fixture(now);
    panel.reset_credits = Some(ResetCredits {
        count: 0,
        soonest_expiry: None,
        expiries: Vec::new(),
        effect: rimz::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    });
    let reports = assemble_reports(
        &default_logins(),
        &accounts,
        default_panels(vec![panel]),
        &spending,
        Some("claude"),
    );
    let mut out = anstream::StripStream::new(Vec::new());
    write_pretty(&mut out, &reports, now, &TimeZone::UTC).unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    assert!(!text.contains("reset credits"), "{text}");
}

fn rendered_resets(reset: &ResetCredits, now: Timestamp, time_zone: &TimeZone) -> String {
    let mut rows = KeyVals::new().indent(2);
    rows.push_lines("reset credits", reset_credit_lines(reset, now, time_zone));
    let mut out = anstream::StripStream::new(Vec::new());
    rows.render(&mut out).unwrap();
    String::from_utf8(out.into_inner()).unwrap()
}

fn flat_resets(count: u32, soonest: Option<Timestamp>, expiries: Vec<Timestamp>) -> ResetCredits {
    ResetCredits {
        count,
        soonest_expiry: soonest,
        expiries,
        effect: rimz::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    }
}

fn granted_resets(grants: Vec<ResetGrant>) -> ResetCredits {
    let mut expiries: Vec<_> = grants
        .iter()
        .flat_map(|grant| std::iter::repeat_n(grant.expiry, grant.count as usize))
        .flatten()
        .collect();
    expiries.sort_unstable();
    ResetCredits {
        count: grants.iter().map(|grant| grant.count).sum(),
        soonest_expiry: expiries.first().copied(),
        expiries,
        effect: rimz::agents::RedeemEffect::KeepsSchedule,
        grants,
    }
}

fn labelled(count: u32, expiry: Option<Timestamp>, label: &str) -> ResetGrant {
    ResetGrant {
        count,
        expiry,
        label: Some(label.to_owned()),
        ..Default::default()
    }
}

#[test]
fn reset_detail_lists_each_grant_by_deadline_with_its_label() {
    let now: Timestamp = "2026-11-10T04:24:04Z".parse().unwrap();
    let launch: Timestamp = "2026-11-17T07:59:00Z".parse().unwrap();
    let free: Timestamp = "2026-12-16T04:59:00Z".parse().unwrap();
    let reset = granted_resets(vec![
        labelled(
            1,
            Some(launch),
            "New model launch: one Fable reset for Pro and Team Standard, launch week only",
        ),
        labelled(2, Some(free), "Free limit reset"),
        labelled(1, Some(free), "Free limit reset"),
    ]);
    let zone = TimeZone::fixed(jiff::tz::offset(8));
    assert_eq!(
        rendered_resets(&reset, now, &zone),
        "  reset credits: 4 credits\n                 in 7d03h  · 2026-11-17 15:59 +08:00 · 1 × New model launch: one Fable reset for Pro and Team Standard, launch week only\n                 in 36d00h · 2026-12-16 12:59 +08:00 · 3 × Free limit reset\n"
    );
}

#[test]
fn reset_detail_shows_every_flat_expiry_folded_by_deadline() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let day = |days: i64| now + SignedDuration::from_secs(days * 86_400);
    let reset = flat_resets(
        5,
        Some(day(1)),
        vec![day(4), day(1), day(3), day(1), day(2)],
    );
    assert_eq!(
        rendered_resets(&reset, now, &TimeZone::UTC),
        "  reset credits: 5 credits\n                 in 1d00h · 2023-11-15 22:13 +00:00 · 2 credits\n                 in 2d00h · 2023-11-16 22:13 +00:00 · 1 credit\n                 in 3d00h · 2023-11-17 22:13 +00:00 · 1 credit\n                 in 4d00h · 2023-11-18 22:13 +00:00 · 1 credit\n"
    );
}

#[test]
fn reset_detail_respects_count_marks_due_and_lists_undated_credits_last() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let hour = |hours: i64| now + SignedDuration::from_hours(hours);
    let utc = TimeZone::UTC;
    assert_eq!(
        rendered_resets(
            &flat_resets(1, Some(hour(1)), vec![hour(2), hour(1)]),
            now,
            &utc
        ),
        "  reset credits: 1 credit\n                 in 1h00m · 2023-11-14 23:13 +00:00 · 1 credit\n"
    );
    assert_eq!(
        rendered_resets(&flat_resets(4, Some(hour(6)), Vec::new()), now, &utc),
        "  reset credits: 4 credits\n                 in 6h00m · 2023-11-15 04:13 +00:00 · 1 credit\n                 expiry unknown · 3 credits\n"
    );
    assert_eq!(
        rendered_resets(
            &flat_resets(
                3,
                Some(now),
                vec![now - SignedDuration::from_secs(60), hour(30)]
            ),
            now,
            &utc
        ),
        "  reset credits: 3 credits\n                 due      · 2023-11-14 22:12 +00:00 · 1 credit\n                 in 1d06h · 2023-11-16 04:13 +00:00 · 1 credit\n                 expiry unknown · 1 credit\n"
    );
    assert_eq!(
        rendered_resets(&flat_resets(2, None, Vec::new()), now, &utc),
        "  reset credits: 2 credits\n                 expiry unknown · 2 credits\n"
    );
}

#[test]
fn reset_detail_marks_unusable_grants_and_prints_labels_on_one_line() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let day = |days: i64| now + SignedDuration::from_secs(days * 86_400);
    let reset = granted_resets(vec![
        labelled(1, Some(day(2)), "Launch\nreset \u{1b}[31mnow"),
        ResetGrant {
            paused: true,
            ..labelled(1, Some(day(2)), "Free limit reset")
        },
        ResetGrant {
            starts_at: Some(day(1)),
            ..labelled(2, Some(day(2)), "Free limit reset")
        },
        ResetGrant {
            starts_at: Some(now - SignedDuration::from_secs(60)),
            ..labelled(1, Some(day(3)), "Free limit reset")
        },
        labelled(1, Some(day(3)), "Free limit reset"),
        labelled(1, None, " \t "),
    ]);
    assert_eq!(
        rendered_resets(&reset, now, &TimeZone::UTC),
        "  reset credits: 7 credits\n                 in 2d00h · 2023-11-16 22:13 +00:00 · 1 × Launch reset [31mnow\n                 in 2d00h · 2023-11-16 22:13 +00:00 · 1 × Free limit reset · paused\n                 in 2d00h · 2023-11-16 22:13 +00:00 · 2 × Free limit reset · starts in 1d00h\n                 in 3d00h · 2023-11-17 22:13 +00:00 · 2 × Free limit reset\n                 expiry unknown · 1 credit\n"
    );
}

#[test]
fn provider_block_colours_dollar_percent_and_pace_tokens() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let (accounts, panel, spending) = protocol_fixture(now);
    let reports = assemble_reports(
        &default_logins(),
        &accounts,
        default_panels(vec![panel]),
        &spending,
        Some("claude"),
    );
    let mut raw = Vec::new();
    write_pretty(&mut raw, &reports, now, &TimeZone::UTC).unwrap();
    let raw = String::from_utf8(raw).unwrap();
    let painted = |style: anstyle::Style, value: &str| {
        format!("{}{value}{}", style.render(), style.render_reset())
    };
    let money = |value: &str| painted(render::palette::money(), value);

    assert!(
        raw.contains(&format!(
            "{} used · {} limit",
            money("$12.40"),
            money("$50.00")
        )),
        "{raw:?}"
    );
    assert!(
        raw.contains(&format!(
            "7d {} · 30d {}",
            money("$31.20"),
            money("$118.75")
        )),
        "{raw:?}"
    );
    assert!(
        raw.contains(&format!("{} of {}/day", money("$8.10"), money("$25.00"))),
        "{raw:?}"
    );
    let rows: Vec<&str> = raw.lines().skip(1).collect();
    assert_eq!(
        rows[4],
        format!(
            "  {}            {} left · resets in 1h23m · pace {} · read 0s ago",
            painted(render::palette::muted(), "5h:"),
            painted(render::palette::budget(38), "38%"),
            painted(
                render::palette::pace(reports[0].windows[0].pace(now).unwrap()),
                "0.9x"
            )
        ),
        "{raw:?}"
    );
    let coloured = [
        "$12.40", "$50.00", "$31.20", "$118.75", "$8.10", "$25.00", "38%", "86%", "0.9x", "0.3x",
        "–",
    ];
    assert!(raw.contains(&painted(render::palette::faint(), "–")));
    let labels: usize = rows
        .iter()
        .map(|row| {
            row.matches(&render::palette::muted().render().to_string())
                .count()
        })
        .sum();
    assert_eq!(
        rows.iter()
            .map(|row| row.matches("\u{1b}[").count())
            .sum::<usize>(),
        (labels + coloured.len()) * 2,
        "nothing else in the body is coloured: {raw:?}"
    );
}

fn block_window(window: &RateLimitWindow, now: Timestamp) -> Option<String> {
    let mut rows = KeyVals::new();
    rows.push_spans("w", window_spans(window, now)?);
    let mut out = anstream::StripStream::new(Vec::new());
    rows.render(&mut out).unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    Some(text.trim_end().strip_prefix("w: ").unwrap().to_owned())
}

#[test]
fn window_rendering_marks_ready_lifted_and_unknown_states() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let ready = RateLimitWindow {
        used_percentage: Some(1),
        resets_at: Some(now + SignedDuration::from_secs(5 * 3_600)),
        duration_mins: Some(5 * 60),
        ..Default::default()
    };
    assert_eq!(
        block_window(&ready, now).as_deref(),
        Some("100% left · ready")
    );
    let aged_ready = RateLimitWindow {
        used_percentage: Some(1),
        observed_at: Some(now - SignedDuration::from_mins(10)),
        resets_at: Some(now - SignedDuration::from_mins(10) + SignedDuration::from_secs(5 * 3_600)),
        duration_mins: Some(5 * 60),
        ..Default::default()
    };
    assert_eq!(
        block_window(&aged_ready, now).as_deref(),
        Some("100% left · ready")
    );
    let month = RateLimitWindow {
        fixed_period: true,
        ..window(43_200, 0, Some(31 * 86_400), now)
    };
    assert_eq!(
        block_window(&month, now).as_deref(),
        Some("100% left · resets in 31d00h · pace –")
    );
    assert_eq!(
        block_window(&window(5 * 60, 45, Some(70 * 60), now), now).as_deref(),
        Some("55% left · resets in 1h10m · pace 0.6x")
    );
    assert_eq!(
        block_window(
            &RateLimitWindow {
                used_percentage: Some(30),
                ..Default::default()
            },
            now
        )
        .as_deref(),
        Some("70% left · resets –")
    );
    assert_eq!(
        block_window(
            &RateLimitWindow {
                lifted: true,
                ..Default::default()
            },
            now
        )
        .as_deref(),
        Some("no limit")
    );
    assert_eq!(block_window(&RateLimitWindow::default(), now), None);
}

#[test]
fn detail_pace_gates_the_floor_and_omits_blank_states() {
    let now = Timestamp::UNIX_EPOCH;
    for (secs, expected) in [
        (17_101, "80% left · resets in 4h45m · pace –"),
        (17_100, "80% left · resets in 4h45m · pace 4.0x"),
        (17_099, "80% left · resets in 4h44m · pace 4.0x"),
    ] {
        assert_eq!(
            block_window(&window(300, 20, Some(secs), now), now).as_deref(),
            Some(expected)
        );
    }
    for (blank, expected) in [
        (
            window(300, 100, Some(17_100), now),
            "0% left · resets in 4h45m",
        ),
        (
            RateLimitWindow {
                duration_mins: None,
                ..window(300, 20, Some(17_100), now)
            },
            "80% left · resets in 4h45m",
        ),
        (
            window(300, 20, Some(18_001), now),
            "80% left · resets in 5h00m",
        ),
    ] {
        assert_eq!(block_window(&blank, now).as_deref(), Some(expected));
    }
}

#[test]
fn report_rows_show_the_panel_plan_and_windows_for_every_adapter() {
    // The panel is the cached account record folded with the rate-limit
    // cache, the one view every surface shares; a usage cache's own plan
    // never stands in for the record's.
    use rimz::agents::account::{RateLimitCacheEntry, RateLimitsCache};
    let dir = tempfile::tempdir().unwrap();
    let workspace = rimz::ids::WorkspaceId::from_project_root(dir.path());
    let runtime = rimz::RuntimePaths::under(workspace, dir.path()).unwrap();
    let config = MachineConfig::default();
    let now = rimz::utils::time::unix_now_ms();
    let window = RateLimitWindow {
        used_percentage: Some(33),
        duration_mins: Some(300),
        ..Default::default()
    };
    let logins: Vec<_> = rimz::agents::all_definitions()
        .map(|definition| {
            ProviderLogin::default_for(AgentKind::new_unchecked(definition.spec().kind))
        })
        .collect();
    let mut limits = RateLimitsCache::default();
    let mut credits = serde_json::Map::new();
    for login in &logins {
        limits.entries.insert(
            rimz::agents::account::AccountUsageKey::new(login.key(), Default::default()),
            RateLimitCacheEntry {
                limits: rimz::agents::AgentRateLimits {
                    windows: vec![window.clone()],
                },
                ..Default::default()
            },
        );
        credits.insert(
            login.key().to_string(),
            serde_json::json!({"observed_at_ms": now, "ok": true, "plan": "credits-plan"}),
        );
    }
    rimz::disk::atomic::write_temp_then_rename_cache(
        &RateLimitsCache::shared_path(&runtime),
        &limits,
    )
    .unwrap();
    rimz::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_credits_path(),
        &serde_json::json!({"refreshed_at_ms": now, "logins": credits}),
    )
    .unwrap();
    let panels = rimz::sidebar::enrich::provider_panels_from_caches(
        &runtime,
        &rimz::agents::RoomLoginSet::native(),
        &config,
        logins
            .iter()
            .map(|login| (login.key(), account("record-plan", true)))
            .collect(),
        &ProviderSpendingCache::default(),
        Timestamp::now(),
    );
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for login in &logins {
        let kind = login.kind().as_str();
        let report = build_report(
            login,
            Some(&record(now, true, Some(account("record-plan", true)))),
            panels.iter().find(|panel| panel.kind == kind),
            &ProviderSpendingCache::default(),
            &ReportContext {
                now: Timestamp::UNIX_EPOCH,
                day_cutoff_secs: None,
                config: &config,
                installed: &BTreeSet::new(),
                rate_limits: &RateLimitsCache::default(),
                spend_step: &|_| SpendStep::Subscription,
            },
        );
        actual.push((kind.to_owned(), report.plan, report.windows));
        expected.push((
            kind.to_owned(),
            Some("record-plan".to_owned()),
            vec![window.clone()],
        ));
    }
    assert_eq!(actual, expected);
}

#[test]
fn a_probe_result_the_query_could_not_publish_survives_the_re_read() {
    let key = LoginKey::default_for(AgentKind::new_unchecked("codex"));
    let cache = |record: ProviderRecord| AccountsCache {
        logins: BTreeMap::from([(key.clone(), record)]),
    };
    let queried = cache(record(2_000, true, Some(account("plus", true))));
    // The re-read file holds an older probe: the query's own result was never published.
    let stale = cache(record(1_000, true, Some(account("team", true))));
    let kept = with_republished_records(queried.clone(), stale);
    assert_eq!(
        kept.logins[&key].account.as_ref().unwrap().plan.as_deref(),
        Some("plus")
    );
    // A published probe with a usage plan merged after it reads the newer plan.
    let merged = cache(record(2_000, true, Some(account("pro", true))));
    let shown = with_republished_records(queried, merged);
    assert_eq!(
        shown.logins[&key].account.as_ref().unwrap().plan.as_deref(),
        Some("pro")
    );
}

#[test]
fn capacity_json_reports_override_source_and_expires_in_configured_timezone() {
    let config: MachineConfig = toml::from_str(
        r#"
timezone = "America/New_York"

[accounts.capacity.codex]
team_standard = { units = 160, until = "2026-12-31" }

[accounts.capacity.antigravity]
ultra = { units = 500 }
"#,
    )
    .unwrap();
    let render = |kind: &str, tier: &str, now: &str| {
        let now: Timestamp = now.parse().unwrap();
        let context = ReportContext {
            now,
            day_cutoff_secs: None,
            config: &config,
            installed: &BTreeSet::new(),
            rate_limits: &RateLimitsCache::default(),
            spend_step: &|_| SpendStep::Subscription,
        };
        let report = build_report(
            &ProviderLogin::default_for(AgentKind::new_unchecked(kind)),
            Some(&record(1, true, Some(account(tier, true)))),
            None,
            &ProviderSpendingCache::default(),
            &context,
        );
        serde_json::to_value(&merged(&[report], now)[0]).unwrap()["capacity"].clone()
    };
    // 2027-01-01T04:59:59Z is 2026-12-31 23:59:59 EST: still active.
    assert_eq!(
        render("codex", "team", "2027-01-01T04:59:59Z"),
        serde_json::json!({
            "units": 160,
            "unit": "chatgpt_plus_week_percent",
            "source": "override",
            "until": "2026-12-31"
        })
    );
    // One second later is 2027-01-01 00:00:00 EST: expired, falls back to built-in without `until`.
    assert_eq!(
        render("codex", "team", "2027-01-01T05:00:00Z"),
        serde_json::json!({
            "units": 100,
            "unit": "chatgpt_plus_week_percent",
            "source": "builtin"
        })
    );
    // Undated override emits `source: "override"` with no `until`.
    assert_eq!(
        render("antigravity", "Google AI Ultra", "2027-01-01T05:00:00Z"),
        serde_json::json!({
            "units": 500,
            "unit": "google_ai_pro_week_percent",
            "source": "override"
        })
    );
}

#[test]
fn window_json_reports_state_and_remaining_percentage_for_every_state() {
    let now: Timestamp = "2026-06-15T12:00:00Z".parse().unwrap();
    let observed = now - jiff::SignedDuration::from_mins(20);
    let mut provider = panel("codex");
    provider.windows = vec![
        // Lifted window: no remaining_percentage.
        RateLimitWindow {
            duration_mins: Some(300),
            source: rimz::agents::context::WindowSource::Authoritative,
            lifted: true,
            ..Default::default()
        },
        // Unknown usage even with a far future reset: `unknown`, not `ready`, no
        // remaining_percentage.
        RateLimitWindow {
            duration_mins: Some(10_080),
            used_percentage: None,
            resets_at: Some(observed + jiff::SignedDuration::from_hours(24 * 7)),
            observed_at: Some(observed),
            ..Default::default()
        },
        // Stamped not-started window aged past NOT_STARTED_GRACE: `ready`, 100 remaining.
        RateLimitWindow {
            duration_mins: Some(300),
            used_percentage: Some(1),
            resets_at: Some(observed + jiff::SignedDuration::from_hours(5)),
            observed_at: Some(observed),
            ..Default::default()
        },
        // Reset-less unscoped placeholder: `ready`, 100 remaining.
        RateLimitWindow {
            duration_mins: Some(300),
            used_percentage: Some(0),
            resets_at: None,
            observed_at: Some(observed),
            ..Default::default()
        },
        // Spent window: `spent`, 0 remaining.
        RateLimitWindow {
            duration_mins: Some(300),
            used_percentage: Some(100),
            resets_at: Some(now + jiff::SignedDuration::from_hours(2)),
            observed_at: Some(observed),
            ..Default::default()
        },
        // Active mid-window: `active`, 60 remaining.
        RateLimitWindow {
            duration_mins: Some(10_080),
            used_percentage: Some(40),
            resets_at: Some(now + jiff::SignedDuration::from_hours(48)),
            observed_at: Some(observed),
            ..Default::default()
        },
        // Started window at 0% used: `active` (clock has begun), 100 remaining.
        RateLimitWindow {
            duration_mins: Some(300),
            used_percentage: Some(0),
            resets_at: Some(now + jiff::SignedDuration::from_hours(1)),
            observed_at: Some(observed),
            ..Default::default()
        },
        // Elapsed window without a duration (projection could not roll): `unknown`, no
        // remaining_percentage.
        RateLimitWindow {
            duration_mins: None,
            used_percentage: Some(100),
            resets_at: Some(now - jiff::SignedDuration::from_mins(5)),
            observed_at: Some(observed),
            ..Default::default()
        },
        // Window resetting exactly at `now` without a duration: `unknown`, no
        // remaining_percentage.
        RateLimitWindow {
            duration_mins: None,
            used_percentage: Some(40),
            resets_at: Some(now),
            observed_at: Some(observed),
            ..Default::default()
        },
    ];
    let config = MachineConfig::default();
    let context = ReportContext {
        now,
        day_cutoff_secs: None,
        config: &config,
        installed: &BTreeSet::new(),
        rate_limits: &RateLimitsCache::default(),
        spend_step: &|_| SpendStep::Subscription,
    };
    let report = build_report(
        &ProviderLogin::default_for(AgentKind::new_unchecked("codex")),
        None,
        Some(&provider),
        &ProviderSpendingCache::default(),
        &context,
    );
    let json = serde_json::to_value(&merged(&[report], now)[0]).unwrap();
    let states: Vec<_> = json["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|window| {
            (
                window["state"].as_str().map(str::to_owned),
                window
                    .get("remaining_percentage")
                    .and_then(serde_json::Value::as_u64),
            )
        })
        .collect();
    assert_eq!(
        states,
        vec![
            (Some("lifted".to_owned()), None),
            (Some("unknown".to_owned()), None),
            (Some("ready".to_owned()), Some(100)),
            (Some("ready".to_owned()), Some(100)),
            (Some("spent".to_owned()), Some(0)),
            (Some("active".to_owned()), Some(60)),
            (Some("active".to_owned()), Some(100)),
            (Some("unknown".to_owned()), None),
            (Some("unknown".to_owned()), None),
        ]
    );
}

#[test]
fn cached_panel_projection_and_window_state_share_one_clock() {
    use rimz::agents::account::{AccountUsageKey, RateLimitCacheEntry, RateLimitsCache};
    let dir = tempfile::tempdir().unwrap();
    let workspace = rimz::ids::WorkspaceId::from_project_root(dir.path());
    let runtime = rimz::RuntimePaths::under(workspace, dir.path()).unwrap();
    let config = MachineConfig::default();
    let login = ProviderLogin::default_for(AgentKind::new_unchecked("codex"));
    // Place the shared clock far ahead of wall time so an elapsed reset is
    // rolled only if `provider_panels_from_caches` actually uses `now`.
    let now = Timestamp::now() + jiff::SignedDuration::from_hours(48);
    let reset = now - jiff::SignedDuration::from_mins(5);
    let observed = now - jiff::SignedDuration::from_hours(1);
    let weekly_reset = now + jiff::SignedDuration::from_hours(100);
    let mut limits = RateLimitsCache::default();
    limits.entries.insert(
        AccountUsageKey::new(login.key(), Default::default()),
        RateLimitCacheEntry {
            limits: rimz::agents::AgentRateLimits {
                windows: vec![
                    RateLimitWindow {
                        duration_mins: Some(300),
                        used_percentage: Some(100),
                        resets_at: Some(reset),
                        observed_at: Some(observed),
                        source: rimz::agents::context::WindowSource::Authoritative,
                        ..Default::default()
                    },
                    RateLimitWindow {
                        duration_mins: Some(10_080),
                        used_percentage: Some(25),
                        resets_at: Some(weekly_reset),
                        observed_at: Some(observed),
                        source: rimz::agents::context::WindowSource::Authoritative,
                        ..Default::default()
                    },
                ],
            },
            ..Default::default()
        },
    );
    rimz::disk::atomic::write_temp_then_rename_cache(
        &RateLimitsCache::shared_path(&runtime),
        &limits,
    )
    .unwrap();
    let panels = rimz::sidebar::enrich::provider_panels_from_caches(
        &runtime,
        &rimz::agents::RoomLoginSet::native(),
        &config,
        BTreeMap::from([(login.key(), account("plus", true))]),
        &ProviderSpendingCache::default(),
        now,
    );
    let report = build_report(
        &login,
        None,
        panels.iter().find(|panel| panel.kind == "codex"),
        &ProviderSpendingCache::default(),
        &ReportContext {
            now,
            day_cutoff_secs: None,
            config: &config,
            installed: &BTreeSet::new(),
            rate_limits: &RateLimitsCache::default(),
            spend_step: &|_| SpendStep::Subscription,
        },
    );
    let json = serde_json::to_value(&merged(&[report], now)[0]).unwrap();
    let five_hour = json["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|window| window["duration_mins"] == 300)
        .expect("5h window");
    // Projected at `now`, the elapsed 5h window rolled forward past `now` and reads `ready`, 100%.
    let projected_reset: Timestamp = five_hour["resets_at"].as_str().unwrap().parse().unwrap();
    assert!(
        projected_reset > now,
        "reset must be ahead of now: {five_hour}"
    );
    assert_eq!(five_hour["state"], "ready");
    assert_eq!(five_hour["remaining_percentage"], 100);
}

#[test]
fn window_readings_separate_not_started_from_lapsed_and_read_unprojected_cache() {
    use rimz::agents::account::{AccountUsageKey, RateLimitCacheEntry, RateLimitsCache};
    use rimz::agents::context::WindowSource;

    let now = Timestamp::now()
        .round(jiff::Unit::Second)
        .expect("whole second")
        + SignedDuration::from_hours(48);
    let at = |secs: i64| now + SignedDuration::from_secs(secs);
    let win = |mins, used, resets_at, observed_at| RateLimitWindow {
        duration_mins: Some(mins),
        used_percentage: used,
        resets_at,
        observed_at: Some(observed_at),
        source: WindowSource::Authoritative,
        ..Default::default()
    };

    let build_json = |kind: &str,
                      account_fact: AgentAccount,
                      scope: ProviderAccountScope,
                      cached_windows: Vec<RateLimitWindow>,
                      record: Option<ProviderRecord>,
                      mutate_panel: &dyn Fn(&mut SidebarProviderPanel)| {
        let dir = tempfile::tempdir().unwrap();
        let workspace = rimz::ids::WorkspaceId::from_project_root(dir.path());
        let runtime = rimz::RuntimePaths::under(workspace, dir.path()).unwrap();
        let config = MachineConfig::default();
        let login = ProviderLogin::default_for(AgentKind::new_unchecked(kind));
        let mut limits = RateLimitsCache::default();
        limits.entries.insert(
            AccountUsageKey::new(login.key(), scope.clone()),
            RateLimitCacheEntry {
                scope,
                limits: rimz::agents::AgentRateLimits {
                    windows: cached_windows,
                },
                ..Default::default()
            },
        );
        rimz::disk::atomic::write_temp_then_rename_cache(
            &RateLimitsCache::shared_path(&runtime),
            &limits,
        )
        .unwrap();
        let mut panels = rimz::sidebar::enrich::provider_panels_from_caches(
            &runtime,
            &rimz::agents::RoomLoginSet::native(),
            &config,
            BTreeMap::from([(login.key(), account_fact)]),
            &ProviderSpendingCache::default(),
            now,
        );
        let mut panel = panels.iter_mut().find(|panel| panel.kind == kind);
        if let Some(panel) = panel.as_deref_mut() {
            mutate_panel(panel);
        }
        let report = build_report(
            &login,
            record.as_ref(),
            panel.as_deref(),
            &ProviderSpendingCache::default(),
            &ReportContext {
                now,
                day_cutoff_secs: None,
                config: &config,
                installed: &BTreeSet::new(),
                rate_limits: &limits,
                spend_step: &|_| SpendStep::Subscription,
            },
        );
        serde_json::to_value(&merged(&[report], now)[0]).unwrap()
    };

    // 1. Lapsed 5h beside active 7d: panel `windows` rolls 5h to `ready`, while
    //    `window_readings["5h"]` reports `clock: "lapsed"`, `remaining_percentage: 100`.
    let lapsed_5h = build_json(
        "codex",
        account("plus", true),
        ProviderAccountScope::KindWide,
        vec![
            win(300, Some(100), Some(at(-300)), at(-3_600)),
            win(10_080, Some(25), Some(at(100 * 3_600)), at(-3_600)),
        ],
        None,
        &|_| {},
    );

    // 2. Fresh not-started 5h beside active 7d: panel `windows` is also `ready`, while
    //    `window_readings["5h"]` reports `clock: "not_started"` (distinct from `lapsed`).
    let fresh_5h = build_json(
        "codex",
        account("plus", true),
        ProviderAccountScope::KindWide,
        vec![
            win(300, Some(1), Some(at(-30 + 5 * 3_600)), at(-30)),
            win(10_080, Some(25), Some(at(100 * 3_600)), at(-30)),
        ],
        None,
        &|_| {},
    );

    // 3. Lapsed 7d (longest window expired): panel `windows` wipes BOTH windows to `unknown`, while
    //    `window_readings` still projects both from unprojected cache (`lapsed`, 100%).
    let lapsed_7d = build_json(
        "codex",
        account("plus", true),
        ProviderAccountScope::KindWide,
        vec![
            win(300, Some(60), Some(at(-7_200)), at(-10_800)),
            win(10_080, Some(80), Some(at(-60)), at(-10_800)),
        ],
        None,
        &|_| {},
    );

    // 4. Antigravity spent week + bare 5h: raw `windows` keeps 5h `unknown` without
    //    `remaining_percentage`, while `window_readings["5h"]` reads 0% with null clock/reset.
    let antigravity_spent = build_json(
        "antigravity",
        account("pro", true),
        ProviderAccountScope::KindWide,
        vec![
            win(300, None, None, at(-60)),
            win(10_080, Some(100), Some(at(3 * 86_400)), at(-60)),
        ],
        None,
        &|_| {},
    );

    // 5. Sub-provider-scoped panel (Pi/Anthropic) reads its scoped cache entry.
    let pi_scope = ProviderAccountScope::sub_provider("anthropic", "oauth");
    let pi_account = AgentAccount {
        scope: pi_scope.clone(),
        sub_provider: Some("anthropic".to_owned()),
        ..account("max_5x", true)
    };
    let pi_scoped = build_json(
        "pi",
        pi_account,
        pi_scope,
        vec![win(300, Some(35), Some(at(3_600)), at(-60))],
        None,
        &|_| {},
    );

    // 6. Suppressed rows (lapsed entitlement, unmetered, logged out, pre-floor cache) return nulls.
    let lapsed_entitlement = build_json(
        "claude",
        account("pro", true),
        ProviderAccountScope::KindWide,
        vec![win(300, Some(20), Some(at(3_600)), at(-60))],
        None,
        &|panel| {
            panel.entitlement = Entitlement::Lapsed { since_ms: 1 };
            panel.windows.clear();
        },
    );
    let unmetered = build_json(
        "claude",
        account("api", false),
        ProviderAccountScope::KindWide,
        vec![win(300, Some(20), Some(at(3_600)), at(-60))],
        None,
        &|_| {},
    );
    let logged_out_record = ProviderRecord {
        login: Some(rimz::agents::account::RecordedLogin::LoggedOut),
        login_at_ms: Some(at(-30).as_millisecond() as u64),
        ..ProviderRecord::default()
    };
    let logged_out = build_json(
        "claude",
        account("pro", true),
        ProviderAccountScope::KindWide,
        vec![win(300, Some(20), Some(at(3_600)), at(-60))],
        Some(logged_out_record),
        &|_| {},
    );
    let mut floored_record = ProviderRecord::default();
    floored_record.stamps.floor_at_ms = Some(at(-10).as_millisecond() as u64);
    let floored = build_json(
        "codex",
        account("plus", true),
        ProviderAccountScope::KindWide,
        vec![win(300, Some(20), Some(at(3_600)), at(-60))],
        Some(floored_record),
        &|_| {},
    );

    let win_state = |json: &serde_json::Value, mins: u64| {
        json["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["duration_mins"] == mins)
            .map(|w| w["state"].clone())
    };
    let actual = vec![
        ("lapsed_5h_raw_state", win_state(&lapsed_5h, 300).unwrap()),
        ("lapsed_5h_projected", lapsed_5h["window_readings"].clone()),
        ("fresh_5h_raw_state", win_state(&fresh_5h, 300).unwrap()),
        ("fresh_5h_projected", fresh_5h["window_readings"].clone()),
        (
            "lapsed_7d_raw_5h_state",
            win_state(&lapsed_7d, 300).unwrap(),
        ),
        (
            "lapsed_7d_raw_7d_state",
            win_state(&lapsed_7d, 10_080).unwrap(),
        ),
        ("lapsed_7d_projected", lapsed_7d["window_readings"].clone()),
        (
            "antigravity_raw_5h_state",
            win_state(&antigravity_spent, 300).unwrap(),
        ),
        (
            "antigravity_projected",
            antigravity_spent["window_readings"].clone(),
        ),
        ("pi_scoped_projected", pi_scoped["window_readings"].clone()),
        (
            "lapsed_entitlement",
            lapsed_entitlement["window_readings"].clone(),
        ),
        ("unmetered", unmetered["window_readings"].clone()),
        ("logged_out", logged_out["window_readings"].clone()),
        ("floored", floored["window_readings"].clone()),
    ];
    let expected = vec![
        ("lapsed_5h_raw_state", serde_json::json!("ready")),
        (
            "lapsed_5h_projected",
            serde_json::json!({
                "5h": {
                    "remaining_percentage": 100,
                    "resets_at": null,
                    "lifted": false,
                    "clock": "lapsed",
                },
                "7d": {
                    "remaining_percentage": 75,
                    "resets_at": at(100 * 3_600).to_string(),
                    "lifted": false,
                    "clock": "running",
                },
            }),
        ),
        ("fresh_5h_raw_state", serde_json::json!("ready")),
        (
            "fresh_5h_projected",
            serde_json::json!({
                "5h": {
                    "remaining_percentage": 100,
                    "resets_at": null,
                    "lifted": false,
                    "clock": "not_started",
                },
                "7d": {
                    "remaining_percentage": 75,
                    "resets_at": at(100 * 3_600).to_string(),
                    "lifted": false,
                    "clock": "running",
                },
            }),
        ),
        ("lapsed_7d_raw_5h_state", serde_json::json!("unknown")),
        ("lapsed_7d_raw_7d_state", serde_json::json!("unknown")),
        (
            "lapsed_7d_projected",
            serde_json::json!({
                "5h": {
                    "remaining_percentage": 100,
                    "resets_at": null,
                    "lifted": false,
                    "clock": "lapsed",
                },
                "7d": {
                    "remaining_percentage": 100,
                    "resets_at": null,
                    "lifted": false,
                    "clock": "lapsed",
                },
            }),
        ),
        ("antigravity_raw_5h_state", serde_json::json!("unknown")),
        (
            "antigravity_projected",
            serde_json::json!({
                "5h": {
                    "remaining_percentage": 0,
                    "resets_at": null,
                    "lifted": false,
                    "clock": null,
                },
                "7d": {
                    "remaining_percentage": 0,
                    "resets_at": at(3 * 86_400).to_string(),
                    "lifted": false,
                    "clock": "running",
                },
            }),
        ),
        (
            "pi_scoped_projected",
            serde_json::json!({
                "5h": {
                    "remaining_percentage": 65,
                    "resets_at": at(3_600).to_string(),
                    "lifted": false,
                    "clock": "running",
                },
                "7d": null,
            }),
        ),
        (
            "lapsed_entitlement",
            serde_json::json!({ "5h": null, "7d": null }),
        ),
        ("unmetered", serde_json::json!({ "5h": null, "7d": null })),
        ("logged_out", serde_json::json!({ "5h": null, "7d": null })),
        ("floored", serde_json::json!({ "5h": null, "7d": null })),
    ];
    assert_eq!(actual, expected);
}

#[test]
fn row_json_reports_awake_agents_and_auto_redeem_policy() {
    let config: MachineConfig = toml::from_str(
        r#"
[accounts.codex.work]
home = "/srv/codex-work"

[harness.auto_redeem]
level = "paced"
min_gain = "48h"

[harness.auto_redeem.codex]
min_gain = "24h"
spend_order = "resets_first"
"#,
    )
    .unwrap();
    let catalog = LoginCatalog::from_config(&config.accounts).unwrap();
    let standing = AccountStanding::machine_only(&config);
    let ambient = BTreeMap::from([("HOME".to_owned(), "/home/u".to_owned())]);
    let now: Timestamp = "2026-06-15T12:00:00Z".parse().unwrap();
    let codex_work: LoginKey = "codex@work".parse().unwrap();
    let awake = vec![
        rimz::room::AwakeAgent {
            id: "a-new".into(),
            name: Some("coder".to_owned()),
            workspace_id: rimz::ids::WorkspaceId::parse("ws_000000000000000000000001").unwrap(),
            state: rimz::room::AwakeAgentState::Running,
            last_activity: now,
        },
        rimz::room::AwakeAgent {
            id: "a-old".into(),
            name: None,
            workspace_id: rimz::ids::WorkspaceId::parse("ws_000000000000000000000002").unwrap(),
            state: rimz::room::AwakeAgentState::Idle,
            last_activity: now - jiff::SignedDuration::from_mins(5),
        },
    ];
    let live = BTreeMap::from([(
        codex_work.clone(),
        LoginLiveAgents {
            counts: AgentStateCounts {
                running: 1,
                waiting: 0,
                idle: 1,
                hibernated: 2,
            },
            awake: awake.clone(),
        },
    )]);
    let with_inventory = account_rows(
        &config,
        &catalog,
        &standing,
        &ambient,
        Some(&live),
        &BTreeMap::new(),
        &BTreeMap::new(),
        now,
        &|| false,
    );
    let find = |rows: &[AccountRow], account: &str| {
        serde_json::to_value(
            rows.iter()
                .find(|row| row.account.to_string() == account)
                .unwrap(),
        )
        .unwrap()
    };
    let work_json = find(&with_inventory, "codex@work");
    assert_eq!(work_json["agents"], 4);
    assert_eq!(
        work_json["awake_agents"],
        serde_json::json!([
            {
                "id": "a-new",
                "name": "coder",
                "workspace_id": "ws_000000000000000000000001",
                "state": "running",
                "last_activity": "2026-06-15T12:00:00Z"
            },
            {
                "id": "a-old",
                "name": null,
                "workspace_id": "ws_000000000000000000000002",
                "state": "idle",
                "last_activity": "2026-06-15T11:55:00Z"
            }
        ])
    );
    assert_eq!(
        work_json["auto_redeem"],
        serde_json::json!({
            "level": "paced",
            "min_gain_secs": 86_400,
            "spend_order": "resets_first"
        })
    );
    // Claude cannot pace, so inherited `paced` reads `gain`.
    let claude_json = find(&with_inventory, "claude@default");
    assert_eq!(claude_json["agents"], 0);
    assert_eq!(claude_json["awake_agents"], serde_json::json!([]));
    assert_eq!(
        claude_json["auto_redeem"],
        serde_json::json!({
            "level": "gain",
            "min_gain_secs": 172_800,
            "spend_order": "credits_first"
        })
    );
    // Unserved kind reports `auto_redeem: null`.
    let agy_json = find(&with_inventory, "antigravity@default");
    assert_eq!(agy_json["auto_redeem"], serde_json::Value::Null);

    // Default config reports built-in defaults for supported kinds and `null` for unserved ones.
    let defaults = MachineConfig::default();
    let default_catalog = LoginCatalog::from_config(&defaults.accounts).unwrap();
    let default_rows = account_rows(
        &defaults,
        &default_catalog,
        &AccountStanding::machine_only(&defaults),
        &ambient,
        None,
        &BTreeMap::new(),
        &BTreeMap::new(),
        now,
        &|| false,
    );
    let expected_default = serde_json::json!({
        "level": "rescue",
        "min_gain_secs": 259_200,
        "spend_order": "credits_first"
    });
    assert_eq!(
        find(&default_rows, "codex@default")["auto_redeem"],
        expected_default
    );
    assert_eq!(
        find(&default_rows, "claude@default")["auto_redeem"],
        expected_default
    );
    assert_eq!(
        find(&default_rows, "antigravity@default")["auto_redeem"],
        serde_json::Value::Null
    );

    // Explicit `level = "paced"` on Claude also reads `gain`.
    let claude_paced: MachineConfig =
        toml::from_str("[harness.auto_redeem.claude]\nlevel = \"paced\"\n").unwrap();
    let claude_paced_catalog = LoginCatalog::from_config(&claude_paced.accounts).unwrap();
    let claude_paced_rows = account_rows(
        &claude_paced,
        &claude_paced_catalog,
        &AccountStanding::machine_only(&claude_paced),
        &ambient,
        None,
        &BTreeMap::new(),
        &BTreeMap::new(),
        now,
        &|| false,
    );
    assert_eq!(
        find(&claude_paced_rows, "claude@default")["auto_redeem"],
        serde_json::json!({
            "level": "gain",
            "min_gain_secs": 259_200,
            "spend_order": "credits_first"
        })
    );

    // Without inventory, `agents`, `agent_states`, and `awake_agents` are all `null`.
    let without_inventory = account_rows(
        &config,
        &catalog,
        &standing,
        &ambient,
        None,
        &BTreeMap::new(),
        &BTreeMap::new(),
        now,
        &|| false,
    );
    let claude_no_inv = find(&without_inventory, "claude@default");
    assert_eq!(claude_no_inv["agents"], serde_json::Value::Null);
    assert_eq!(claude_no_inv["agent_states"], serde_json::Value::Null);
    assert_eq!(claude_no_inv["awake_agents"], serde_json::Value::Null);
}

#[test]
fn wallet_balance_renders_in_accounts_overview_detail_and_json_without_changing_extra_credits() {
    use rimz::agents::WalletBalance;

    let mut provider = panel("deepseek");
    provider.metered = false;
    provider.plan = None;
    provider.extra_credits = Some(ExtraCredits::known(Some(12.4), None, None));
    provider.balance = Some(vec![WalletBalance {
        currency: "CNY".to_owned(),
        amount: 42.5,
        bonus: Some(10.0),
    }]);
    let reports = group("deepseek", vec![("default", provider)]);
    let now = Timestamp::from_second(1_700_000_000).unwrap();

    let text = overview(&reports, now, &BTreeMap::new(), false);
    assert!(text.contains("BALANCE"), "{text}");
    assert!(text.contains("¥42.50"), "{text}");
    assert!(text.contains("¥10.00"), "{text}");
    assert!(text.contains("$12.40 used"), "{text}");

    let mut out = anstream::StripStream::new(Vec::new());
    write_pretty(&mut out, &reports, now, &TimeZone::UTC).unwrap();
    let detail = String::from_utf8(out.into_inner()).unwrap();
    assert!(
        detail.contains("balance") && detail.contains("¥42.50"),
        "{detail}"
    );
    assert!(
        detail.contains("bonus") && detail.contains("¥10.00"),
        "{detail}"
    );
    assert!(detail.contains("$12.40 used"), "{detail}");

    let json = serde_json::to_value(&reports).unwrap();
    assert_eq!(
        json[0]["balance"],
        serde_json::json!([
            {"currency": "CNY", "amount": 42.5, "bonus": 10.0}
        ])
    );
    assert_eq!(
        json[0]["extra_credits"],
        serde_json::json!({"known": {"used_usd": 12.4}})
    );

    // Multi-currency balances keep reported order without CNY-first reordering.
    let mut multi = panel("deepseek");
    multi.metered = false;
    multi.balance = Some(vec![
        WalletBalance {
            currency: "USD".to_owned(),
            amount: 12.0,
            bonus: None,
        },
        WalletBalance {
            currency: "CNY".to_owned(),
            amount: 42.5,
            bonus: Some(10.0),
        },
    ]);
    let multi_reports = group("deepseek", vec![("default", multi)]);
    let multi_text = overview(&multi_reports, now, &BTreeMap::new(), false);
    assert!(multi_text.contains("$12.00, ¥42.50"), "{multi_text}");
    let mut multi_out = anstream::StripStream::new(Vec::new());
    write_pretty(&mut multi_out, &multi_reports, now, &TimeZone::UTC).unwrap();
    let multi_detail = String::from_utf8(multi_out.into_inner()).unwrap();
    assert!(multi_detail.contains("$12.00 · ¥42.50"), "{multi_detail}");

    // Accounts without a balance omit the key in JSON.
    let plain = group("claude", vec![("default", panel("claude"))]);
    let plain_json = serde_json::to_value(&plain).unwrap();
    assert!(plain_json[0].get("balance").is_none());
}

#[test]
fn account_row_login_surface_pins_every_builtin_and_plugins() {
    let builtins: Vec<_> = rimz::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let logged_out = LoginReading {
        status: ProviderStatus::LoggedOut,
        entitlement: Entitlement::default(),
        metered: None,
        windows: Vec::new(),
        extra_credits: None,
        reset_credits: None,
        balance: None,
        spend_step: SpendStep::Subscription,
    };
    let render_plan_cell = |row: &AccountRow| -> String {
        let mut table = render::Table::new(["PLAN"]);
        table.row(vec![plan_cell(row, now)]);
        let mut out = anstream::StripStream::new(Vec::new());
        table.render(&mut out).unwrap();
        let text = String::from_utf8(out.into_inner()).unwrap();
        text.lines().nth(1).unwrap_or_default().trim().to_owned()
    };
    let inspect = |kind: &'static str| {
        let mut row = group(kind, vec![("default", panel(kind))])
            .pop()
            .expect("one row");
        row.installed = true;
        row.status = AccountStatus::Ready;
        row.login = Some(ProviderStatus::LoggedIn);
        row.probed_at = Some(now);
        row.plan_label = Some("Pro".to_owned());

        let logged_in_state = match row.state() {
            RowState::LoggedIn => "logged_in",
            RowState::NoLoginCheck => "no_login_check",
            _ => "other",
        };
        let plan_text = render_plan_cell(&row);

        row.read(Some(&logged_out), || format!("rimz start {kind}"));
        let read_logged_out = row.status == AccountStatus::LoggedOut
            && row
                .problem
                .as_deref()
                .is_some_and(|problem| problem.contains("is logged out; log in once:"))
            && row.start_command.is_some();

        (kind, read_logged_out, logged_in_state, plan_text)
    };

    let mut actual: Vec<_> = builtins
        .iter()
        .map(|definition| inspect(definition.spec().kind))
        .collect();
    actual.sort_unstable_by_key(|(kind, _, _, _)| *kind);
    let expected = [
        ("amp", true),
        ("antigravity", true),
        ("claude", true),
        ("codex", true),
        ("copilot", true),
        ("deepseek", true),
        ("droid", false),
        ("grok", true),
        ("hermes", false),
        ("kimi", true),
        ("kiro", false),
        ("minimax", false),
        ("muse", false),
        ("omp", true),
        ("opencode", true),
        ("pi", true),
        ("qoder", false),
        ("qwen", true),
    ]
    .map(|(kind, has_login_surface)| {
        if has_login_surface {
            (kind, true, "logged_in", "Pro".to_owned())
        } else {
            (kind, false, "no_login_check", "no login check".to_owned())
        }
    });
    assert_eq!(actual, expected);

    let account_manifest = r#"protocol = 1
kind = "accountbot"
display-name = "Account Bot"
process-names = ["accountbot"]
emits = ["session_start"]
setup-doc = "README.md"
[probes]
account = ["./account"]
"#;
    let _plugins = rimz::agents::registry::overlay_test_plugins(&[
        ("testbot", rimz::agents::registry::TEST_FULL_PLUGIN_MANIFEST),
        (
            "minimalbot",
            rimz::agents::registry::TEST_MINIMAL_PLUGIN_MANIFEST,
        ),
        ("accountbot", account_manifest),
    ]);
    assert_eq!(
        inspect("accountbot"),
        ("accountbot", true, "logged_in", "Pro".to_owned())
    );
    for kind in ["testbot", "minimalbot"] {
        assert_eq!(
            inspect(kind),
            (kind, false, "no_login_check", "no login check".to_owned())
        );
    }
}
