//! Fleet spending engine: shared `SPENDING_TTL`-gated transcript-history
//! walk feeding the enrichment spine's global `value_tally`, per-workspace
//! `workspace_value_tally`, and per-provider dashboard folds.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use crate::RuntimePaths;
use crate::agents::pricing;
use crate::disk::single_flight::{Coalesced, coalesce};
use crate::utils::time::unix_now_ms;

use super::service::SpendingServiceRequest;
use super::{
    FleetWalk, HeadlineSpec, ProviderSpendingCache, SESSION_GAP_SECS, SPENDING_STALE_GRACE,
    SilentWalk, SpendProgress, SpendScope, SpendTally, Spending, SpendingCaches, SpendingDiskCache,
    SpendingFile, SpendingWalkResult, SpendingWalker, WalkObserver, WalkRequest,
    WorkspaceSpendingCache, read_provider_spending_cache,
};

const SPENDING_WAIT_STEP: Duration = Duration::from_millis(20);
const SPENDING_WAIT_STEPS: u32 = 15;

/// Rebuild saved spend days directly under this namespace's producer lock.
pub fn rebuild_spending_history(
    runtime: &RuntimePaths,
    headline: &HeadlineSpec,
    scope: super::RebuildScope,
    progress: &mut dyn FnMut(SpendProgress),
) -> Result<super::RebuildReport, super::RebuildErr> {
    use crate::disk::lock::{LockErr, WorkspaceLock};

    runtime.ensure_shared_dirs()?;
    let _guard = WorkspaceLock::acquire_with_timeout(
        &runtime.shared_spending_lock(),
        Duration::from_secs(5),
    )
    .map_err(|error| match error {
        LockErr::Timeout { .. } => super::RebuildErr::ProducerBusy,
        error => super::RebuildErr::ProducerLock(error),
    })?;
    drop(super::rebuild::maintenance(&runtime.spending_history)?);
    let mut walker = SpendingWalker::new();
    let now_secs = super::unix_secs_now();
    let files = walker.discover_spending_files(now_secs);
    if !walker.spending_discovery_is_authoritative() {
        return Err(super::RebuildErr::DiscoveryIncomplete);
    }
    let mut rebuild = super::rebuild::RebuildRun::new(scope);
    let request = SpendingServiceRequest::global(headline.clone());
    walk_fleet_spending_files(
        &mut walker,
        &RequestContext::new(runtime, &request),
        FleetWalk::Rebuild(&mut rebuild),
        progress,
        Arc::from(files),
        now_secs,
    );
    rebuild.report
}

/// Walk every provider's transcript history into a fleet-wide and per-provider
/// [`Spending`](crate::agents::spending::Spending), publishing the stamped
/// result to the persistent shared `provider-spending.json` — the cache consumer
/// tabs read instead of walking, and the producer's own global gate: a walk
/// from today in its published history zone and younger than
/// [`SPENDING_TTL`](crate::agents::spending::SPENDING_TTL) serves
/// the published provider totals without a global transcript walk or price-book
/// load.
///
/// The stale walk is single-flighted across every workspace for this user. The
/// elected producer reads the persistent shared `spending.json` cache, refreshes
/// only files whose mtime changed, writes it back if anything was updated, and
/// loads the shared price book (a TTL-gated remote refresh) so Codex's token
/// counts become dollars. When only this room's workspace tally is missing or
/// stale, the producer joins the same spending-lock election and derives a
/// scope-only tally from the shared `spending.json` entry cache, publishing only
/// when it wins. A timeout fallback grace-serves the last published provider
/// totals while they are bounded-stale, then computes a seeded local result for
/// its own frame and leaves the shared files to the elected producer.
///
/// Every registered adapter is discovered fleet-wide
/// ([`spending_sources`](crate::agents::AgentDefinition::spending_sources)) so each
/// counts on the same footing, and the dashboard panel and fleet store read
/// one provider's spend the same way regardless of which project it ran in.
pub(super) fn serve_request(
    walker: &mut SpendingWalker,
    runtime: &RuntimePaths,
    request: &SpendingServiceRequest,
    progress: &mut dyn FnMut(SpendProgress),
) -> SpendingCaches {
    let context = RequestContext::new(runtime, request);
    compute_fleet_spending(walker, &context, false, progress)
}

/// The one-shot answer with no owner: the current-version provider
/// publication at any age, as held stats uses on a refresh error, with the request's
/// matching workspace sidecar, the sole surviving sidecar, or an empty tally.
/// `None` means nothing usable was ever published and the caller must walk.
pub(super) fn current_publication(
    runtime: &RuntimePaths,
    request: &SpendingServiceRequest,
) -> Option<SpendingCaches> {
    let provider = super::cached_provider_spending(&runtime.shared_provider_spending_path());
    if !provider.is_current_version() {
        return None;
    }
    let workspace = RequestContext::new(runtime, request)
        .published_workspace()
        .or_else(|| sole_published_workspace_cache(runtime))
        .unwrap_or_default();
    Some(SpendingCaches {
        provider,
        workspace,
    })
}

pub(super) fn serve_direct(
    runtime: &RuntimePaths,
    request: &SpendingServiceRequest,
) -> SpendingCaches {
    serve_one_shot(runtime, request, &mut |_| {})
}

/// The sole current-version sidecar after a scope miss; twin of
/// `sidebar::refresh::sole_published_workspace_cache`. The producer prunes old
/// sidecars, so exactly one survivor is the room's last publication.
fn sole_published_workspace_cache(runtime: &RuntimePaths) -> Option<WorkspaceSpendingCache> {
    let mut published = runtime.workspace_spending_files().into_iter();
    let candidate = published.next()?;
    if published.next().is_some() {
        return None;
    }
    let cache = super::read_workspace_spending_cache(&candidate);
    cache.is_current_version().then_some(cache)
}

/// Run one account-global spending refresh directly in this process. The CLI
/// uses this path to retain per-file progress without traversing the framed
/// warm-owner transport.
#[doc(hidden)]
pub fn refresh_global_spending_direct(
    runtime: &RuntimePaths,
    headline: &HeadlineSpec,
    progress: &mut dyn FnMut(SpendProgress),
) -> ProviderSpendingCache {
    let request = SpendingServiceRequest::global(headline.clone());
    Arc::unwrap_or_clone(serve_one_shot(runtime, &request, progress).provider)
}

fn serve_one_shot(
    runtime: &RuntimePaths,
    request: &SpendingServiceRequest,
    progress: &mut dyn FnMut(SpendProgress),
) -> SpendingCaches {
    let context = RequestContext::new(runtime, request);
    compute_fleet_spending(&mut SpendingWalker::new(), &context, true, progress)
}

/// Serve a fully fresh durable result without waiting for the warm walker. The
/// service calls this before its try-lock so concurrent workspace requests do
/// not queue behind an unrelated cold walk.
pub(super) fn fresh_publication(
    runtime: &RuntimePaths,
    request: &SpendingServiceRequest,
) -> Option<SpendingCaches> {
    RequestContext::new(runtime, request).fresh_publication()
}

struct RequestContext<'a> {
    runtime: &'a RuntimePaths,
    request: &'a SpendingServiceRequest,
    scope: SpendScope,
    scope_hash: Option<String>,
}

impl<'a> RequestContext<'a> {
    fn new(runtime: &'a RuntimePaths, request: &'a SpendingServiceRequest) -> Self {
        let scope = SpendScope::for_workspace(
            request.project_root.as_deref(),
            &request.worktree_roots,
            request.worktree_home.as_deref(),
        );
        let scope_hash = (!scope.is_empty()).then(|| scope.hash());
        Self {
            runtime,
            request,
            scope,
            scope_hash,
        }
    }

    fn fresh_publication(&self) -> Option<SpendingCaches> {
        let now_ms = unix_now_ms();
        let provider =
            super::cached_provider_spending(&self.runtime.shared_provider_spending_path());
        if !provider.is_fresh(now_ms) {
            return None;
        }
        self.fresh_workspace(now_ms)
            .map(|workspace| SpendingCaches {
                provider,
                workspace,
            })
    }

    fn fresh_workspace(&self, now_ms: u64) -> Option<WorkspaceSpendingCache> {
        let Some(scope_hash) = self.scope_hash.as_deref() else {
            return Some(Default::default());
        };
        let path = self.runtime.workspace_spending_path(scope_hash);
        let cache = super::publish::cached_workspace_spending(&path);
        cache.is_fresh(now_ms, scope_hash).then(|| (*cache).clone())
    }

    fn publication_within_grace(&self) -> Option<SpendingCaches> {
        let provider =
            super::cached_provider_spending(&self.runtime.shared_provider_spending_path());
        provider
            .is_fresh_within(unix_now_ms(), SPENDING_STALE_GRACE)
            .then(|| SpendingCaches {
                provider,
                workspace: self.published_workspace().unwrap_or_default(),
            })
    }

    fn published_workspace(&self) -> Option<WorkspaceSpendingCache> {
        let scope_hash = self.scope_hash.as_deref()?;
        let path = self.runtime.workspace_spending_path(scope_hash);
        let cache = super::read_workspace_spending_cache(&path);
        (cache.is_current_version() && cache.scope_hash == scope_hash).then_some(cache)
    }

    fn caches(&self, result: SpendingWalkResult, refreshed_at_ms: u64) -> SpendingCaches {
        let provider = ProviderSpendingCache::from_walk(&result, refreshed_at_ms).into();
        let (scope_hash, scoped) = match self.scope_hash.as_deref() {
            Some(scope_hash) => (scope_hash, result.workspace),
            None => ("", Default::default()),
        };
        SpendingCaches {
            provider,
            workspace: WorkspaceSpendingCache::from_scoped(scope_hash, refreshed_at_ms, scoped),
        }
    }

    fn publish(&self, caches: &SpendingCaches) -> bool {
        let provider_written = super::write_provider_spending_cache(
            &self.runtime.shared_provider_spending_path(),
            &caches.provider,
        );
        if let Some(scope_hash) = self.scope_hash.as_deref() {
            publish_workspace(self.runtime, scope_hash, &caches.workspace);
        }
        provider_written
    }
}

fn compute_fleet_spending(
    walker: &mut SpendingWalker,
    context: &RequestContext<'_>,
    allow_local_fallback: bool,
    progress: &mut dyn FnMut(SpendProgress),
) -> SpendingCaches {
    if let Some(caches) = context.fresh_publication() {
        return caches;
    }

    let runtime = context.runtime;
    let guard = match coalesce(
        &runtime.shared_spending_lock(),
        SPENDING_WAIT_STEP,
        SPENDING_WAIT_STEPS,
        || context.fresh_publication(),
    ) {
        Coalesced::Shared(caches) => return caches,
        Coalesced::Produce(guard) => Some(guard),
        Coalesced::ProduceLocal => None,
    };
    let publish = guard.is_some();
    let provider = read_provider_spending_cache(&runtime.shared_provider_spending_path());
    let now_secs = super::unix_secs_now();
    let mut discovered: Option<Arc<[SpendingFile]>> = None;
    if provider.is_fresh(unix_now_ms()) {
        let Some(scope_hash) = context.scope_hash.as_deref() else {
            return SpendingCaches {
                provider: provider.into(),
                workspace: Default::default(),
            };
        };
        let files = match walker.published_discovery_for(
            &runtime.shared_spending_cursor_path(),
            provider.refreshed_at_ms,
        ) {
            Some(files) => files,
            None => {
                Arc::clone(discovered.insert(Arc::from(walker.discover_spending_files(now_secs))))
            }
        };
        if let Some(workspace) = workspace_cache_from_shared_entries(
            walker, context, scope_hash, &provider, &files, publish, now_secs,
        ) {
            return SpendingCaches {
                provider: provider.into(),
                workspace,
            };
        }
    }
    let mode = if publish {
        FleetWalk::Publish
    } else if let Some(caches) = context.publication_within_grace() {
        return caches;
    } else if allow_local_fallback {
        FleetWalk::Local
    } else {
        return SpendingCaches {
            provider: current_provider_spending_cache(runtime).into(),
            workspace: context.published_workspace().unwrap_or_default(),
        };
    };
    let files = discovered.unwrap_or_else(|| Arc::from(walker.discover_spending_files(now_secs)));
    walk_fleet_spending_files(walker, context, mode, progress, files, now_secs)
}

pub fn current_provider_spending_cache(runtime: &RuntimePaths) -> ProviderSpendingCache {
    let cache = read_provider_spending_cache(&runtime.shared_provider_spending_path());
    if cache.is_current_version() {
        cache
    } else {
        ProviderSpendingCache::default()
    }
}

fn serve_prev_on_young_regression(
    prev: WorkspaceSpendingCache,
    next: WorkspaceSpendingCache,
    now_ms: u64,
) -> WorkspaceSpendingCache {
    if prev.is_current_version()
        && prev.scope_hash == next.scope_hash
        && next.tally.headline.usd < prev.tally.headline.usd
        && now_ms.saturating_sub(prev.refreshed_at_ms) < SESSION_GAP_SECS * 1_000
        && prev.headline_cutoff_secs == next.headline_cutoff_secs
        && prev.day_cutoff_secs == next.day_cutoff_secs
    {
        prev
    } else {
        next
    }
}

fn walk_fleet_spending_files(
    walker: &mut SpendingWalker,
    context: &RequestContext<'_>,
    mode: FleetWalk<'_>,
    progress: &mut dyn FnMut(SpendProgress),
    files: Arc<[SpendingFile]>,
    now_secs: u64,
) -> SpendingCaches {
    let runtime = context.runtime;
    let publish = !matches!(mode, FleetWalk::Local);
    if publish && let Err(error) = super::history::migrate(runtime, now_secs) {
        tracing::warn!(%error, "failed to migrate shared spending history");
    }
    progress(SpendProgress {
        finished_files: 0,
        total_files: files.len(),
    });
    if files.is_empty() && !walker.spending_discovery_is_authoritative() {
        // A non-authoritative empty scan retains prior publications; an
        // authoritative empty index publishes recorded days without live rows.
        let published = read_provider_spending_cache(&runtime.shared_provider_spending_path());
        if !published.spending.total.is_zero() {
            walker.clear_published_discovery();
            let _maintenance = publish
                .then(|| super::history::maintain(&runtime.spending_history, now_secs))
                .flatten();
            return SpendingCaches {
                provider: published.into(),
                workspace: context.published_workspace().unwrap_or_default(),
            };
        }
    }

    let stamp_before = files.is_empty().then(unix_now_ms);
    let cache_path = runtime.shared_spending_cursor_path();
    // The price book exists only to price the walk, so its load (and TTL-gated
    // remote refresh, including the unknown-model chase) rides the stale arm
    // with it. A local fallback reads the shared pricing cache without writing;
    // only the producer refreshes it while holding the spending lock.
    let prices = if files.is_empty() {
        Default::default()
    } else if publish {
        let unknowns = walker.recorded_unknown_models(&cache_path, &files, now_secs);
        pricing::load_for_spending(runtime, &unknowns)
    } else {
        pricing::cached_book(&runtime.shared_pricing_table_path())
    };
    let user_inputs = walker.user_inputs();
    let walk = WalkRequest {
        history: &runtime.spending_history,
        files: &files,
        prices: &prices,
        now_secs,
        origin_overrides: &context.request.origin_overrides,
        user_inputs: user_inputs.as_slice(),
        scope: Some(&context.scope),
        spec: &context.request.headline,
    };
    let mut silent = SilentWalk;
    let mut publishing;
    let observer: &mut dyn WalkObserver = if publish && !files.is_empty() {
        publishing = PublishingWalkObserver {
            context,
            walk: &walk,
            progress,
            accounts: walker.discovery.history_accounts.clone(),
            closed_days: Default::default(),
        };
        &mut publishing
    } else {
        &mut silent
    };
    let result = walker.walk_inner(&cache_path, &walk, mode, observer);
    let stats = result.stats;
    let refreshed_at_ms = stamp_before.unwrap_or_else(unix_now_ms);
    let caches = context.caches(result, refreshed_at_ms);
    if publish {
        // Stamp the empty result too: an agentless machine must not re-run
        // the (empty) discovery readdirs every tick.
        if context.publish(&caches) {
            walker.remember_published_discovery(refreshed_at_ms, files);
        } else {
            walker.clear_published_discovery();
        }
    }
    spawn_rebuild_if_requested(runtime, &stats);
    caches
}

fn spawn_rebuild_if_requested(runtime: &RuntimePaths, stats: &super::WalkStats) {
    if stats.rebuild_requested
        && let Err(error) = crate::child_process::spawn_detached_rimz(
            runtime,
            ["stats", "--rebuild", "--unattended"],
            "saved spend rebuild",
        )
    {
        tracing::warn!(%error, "failed to start saved spend rebuild");
    }
}

struct PublishingWalkObserver<'a> {
    context: &'a RequestContext<'a>,
    walk: &'a WalkRequest<'a>,
    progress: &'a mut dyn FnMut(SpendProgress),
    accounts: Vec<super::discovery::HistoryAccount>,
    closed_days: super::closed_days::ClosedDays,
}

impl WalkObserver for PublishingWalkObserver<'_> {
    fn on_file(&mut self, progress: SpendProgress) {
        (self.progress)(progress);
    }

    fn on_interval(&mut self, cache: &SpendingDiskCache) {
        let WalkRequest {
            history,
            files,
            now_secs,
            user_inputs,
            scope,
            spec,
            ..
        } = *self.walk;
        let roles = super::session_roles::load_history(history, now_secs);
        let recorded = self.closed_days.load(history, &self.accounts).ok();
        let result = super::aggregate_counted_rollups(
            files,
            cache,
            &super::CountedRows::new(files, cache),
            scope,
            super::HeadlineContext {
                user_inputs,
                now_secs,
                spec,
            },
            super::HistoryContext {
                roles: Some(&roles),
                spend: recorded,
            },
        );
        let published =
            read_provider_spending_cache(&self.context.runtime.shared_provider_spending_path());
        if published.is_current_version()
            && lowers_published_year(&published.spending, &result.spending)
        {
            return;
        }
        let published_scoped_year = self
            .context
            .published_workspace()
            .map_or(0.0, |workspace| workspace.tally.year.usd);
        if published_scoped_year > result.workspace.tally.year.usd {
            return;
        }
        self.context
            .publish(&self.context.caches(result, unix_now_ms()));
    }
}

/// Whether publishing `partial` would lower any published fleet, provider, or
/// login figure. `year` is the widest window, so a row the partial has not
/// reached yet lowers it. Only a finished walk may lower a published figure: a
/// fresh walker resumes from a cursor file that can trail the publication.
fn lowers_published_year(published: &Spending, partial: &Spending) -> bool {
    fn lowers<K: Ord>(
        published: &BTreeMap<K, SpendTally>,
        partial: &BTreeMap<K, SpendTally>,
    ) -> bool {
        published.iter().any(|(key, tally)| {
            tally.year.usd > partial.get(key).map_or(0.0, |tally| tally.year.usd)
        })
    }
    published.total.year.usd > partial.total.year.usd
        || lowers(&published.by_provider, &partial.by_provider)
        || lowers(&published.by_login, &partial.by_login)
}

fn workspace_cache_from_shared_entries(
    walker: &mut SpendingWalker,
    context: &RequestContext<'_>,
    scope_hash: &str,
    provider: &ProviderSpendingCache,
    files: &[SpendingFile],
    publish: bool,
    now_secs: u64,
) -> Option<WorkspaceSpendingCache> {
    let cursor_path = context.runtime.shared_spending_cursor_path();
    walker.apply_origin_overrides(
        &cursor_path,
        &context.request.origin_overrides,
        publish,
        now_secs,
    );
    let user_inputs = walker.user_inputs();
    let cached = walker.scoped_from_cache(
        &cursor_path,
        files,
        user_inputs.as_slice(),
        &context.scope,
        now_secs,
        &context.request.headline,
    );
    if !provider.spending.total.is_zero() && !cached.has_discovered_file {
        return None;
    }
    let workspace = serve_prev_on_young_regression(
        context.published_workspace().unwrap_or_default(),
        WorkspaceSpendingCache::from_scoped(scope_hash, provider.refreshed_at_ms, cached.scoped),
        unix_now_ms(),
    );
    if publish && workspace.refreshed_at_ms == provider.refreshed_at_ms {
        publish_workspace(context.runtime, scope_hash, &workspace);
    }
    Some(workspace)
}

fn publish_workspace(runtime: &RuntimePaths, scope_hash: &str, cache: &WorkspaceSpendingCache) {
    super::write_workspace_spending_cache(&runtime.workspace_spending_path(scope_hash), cache);
    prune_workspace_spending_siblings(runtime, scope_hash);
}

fn prune_workspace_spending_siblings(runtime: &RuntimePaths, current_scope_hash: &str) {
    let current = runtime.workspace_spending_path(current_scope_hash);
    for path in runtime.workspace_spending_files() {
        if path != current {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests;
