use super::chat::render_handle;
use super::*;
use anyhow::bail;

#[derive(Clone, Debug)]
pub(super) struct LiveAgent {
    pub(super) key: AgentKey,
    pub(super) channel: Option<LaneName>,
    pub(super) registered_at: Option<jiff::Timestamp>,
    pub(super) root: bool,
}

pub(super) fn live_agents(store: Option<&rimz::Store>) -> Vec<LiveAgent> {
    store
        .and_then(|store| store.snapshot_cached().ok())
        .map(|snapshot| live_agents_in(&snapshot))
        .unwrap_or_default()
}

pub(super) fn live_agents_in(snapshot: &rimz::store::snapshot::SidebarSnapshot) -> Vec<LiveAgent> {
    snapshot
        .agents
        .iter()
        .filter(|agent| !agent.is_provider_subagent())
        .map(|agent| {
            let channel = agent.lane_name();
            let root = agent.parent_agent_id.is_none();
            LiveAgent {
                key: (agent.kind.clone(), agent.agent_id.clone()),
                channel,
                registered_at: agent.registered_at,
                root,
            }
        })
        .collect()
}

pub(super) fn live_boundary(scope: &Scope, live: &[LiveAgent]) -> Option<jiff::Timestamp> {
    live.iter()
        .filter(|agent| live_agent_in_scope(agent, scope))
        .filter_map(|agent| agent.registered_at)
        .min()
}

fn live_agent_in_scope(agent: &LiveAgent, scope: &Scope) -> bool {
    match &scope.focus_keys {
        Some(keys) => keys.contains(&agent.key),
        None => agent.root && channel_matches(agent.channel.as_ref(), scope.channel.as_deref()),
    }
}

pub(super) fn entry_in_scope(
    entry: &TranscriptEntry,
    scope: &Scope,
    identities: &HashMap<AgentKey, Identity>,
) -> bool {
    scope
        .focus_keys
        .as_ref()
        .is_some_and(|focus| focus.contains(&entry_key(entry)))
        || (channel_matches(entry.channel.as_ref(), scope.channel.as_deref())
            && !identities
                .get(&entry_key(entry))
                .is_some_and(|identity| identity.child))
}

pub(super) fn compare_optional_timestamps(
    left: Option<jiff::Timestamp>,
    right: Option<jiff::Timestamp>,
) -> std::cmp::Ordering {
    match (left, right) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

pub(super) fn entry_matches_focus(
    entry: &TranscriptEntry,
    chat: &ChatLine,
    scope: &Scope,
    identities: &HashMap<AgentKey, Identity>,
) -> bool {
    scope.focus_keys.as_ref().is_none_or(|focus| {
        focus.contains(&entry_key(entry))
            || sender_matches_focus(&chat.from, focus, identities, scope.channel.as_deref())
    })
}

pub(super) fn sender_matches_focus(
    sender: &str,
    focus: &BTreeSet<AgentKey>,
    identities: &HashMap<AgentKey, Identity>,
    channel_filter: Option<&str>,
) -> bool {
    let matches = matching_handle_keys(sender, channel_filter, identities);
    if !matches.is_empty() {
        return matches.iter().all(|key| focus.contains(key));
    }
    exact_session_handle(sender)
        .is_some_and(|session_id| focus.iter().any(|key| key.1.as_str() == session_id))
}

pub(super) fn exact_session_handle(handle: &str) -> Option<&str> {
    let (base, channel) = split_rendered_handle(handle);
    channel
        .is_none()
        .then(|| base.strip_prefix('@'))
        .flatten()
        .filter(|id| !id.is_empty())
}

pub(super) fn resolve_session_identity<'a>(
    handle: &str,
    identities: &'a HashMap<AgentKey, Identity>,
) -> Option<(&'a AgentKey, &'a Identity)> {
    let session_id = exact_session_handle(handle)?;
    let mut matches = identities
        .iter()
        .filter(|(key, _)| key.1.as_str() == session_id);
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

pub(super) fn matching_handle_keys<'a>(
    handle: &str,
    channel_filter: Option<&str>,
    identities: &'a HashMap<AgentKey, Identity>,
) -> Vec<&'a AgentKey> {
    if let Some(session_id) = exact_session_handle(handle) {
        let mut exact: Vec<_> = identities
            .keys()
            .filter(|key| key.1.as_str() == session_id)
            .collect();
        if !exact.is_empty() {
            exact.sort();
            return exact;
        }
    }
    let (base, channel) = split_rendered_handle(handle);
    let mut matches: Vec<_> = identities
        .iter()
        .filter_map(|(key, identity)| {
            (identity.base_handle == base
                && channel_matches(identity.channel.as_ref(), channel.or(channel_filter)))
            .then_some(key)
        })
        .collect();
    matches.sort();
    matches
}

pub(super) fn split_rendered_handle(handle: &str) -> (&str, Option<&str>) {
    handle
        .split_once('#')
        .map_or((handle, None), |(base, channel)| (base, Some(channel)))
}

pub(super) fn dedup_asks(entries: Vec<TranscriptEntry>) -> Vec<TranscriptEntry> {
    let mut latest_asks: HashMap<AgentKey, (usize, jiff::Timestamp)> = HashMap::new();
    let answered_ids = entries
        .iter()
        .filter(|entry| entry.entry == TranscriptKind::Answer)
        .filter_map(|entry| entry.id.clone())
        .collect::<HashSet<_>>();
    for (index, entry) in entries.iter().enumerate() {
        if entry.entry == TranscriptKind::Ask {
            let key = entry_key(entry);
            latest_asks
                .entry(key)
                .and_modify(|prior| {
                    if entry.at >= prior.1 {
                        *prior = (index, entry.at);
                    }
                })
                .or_insert((index, entry.at));
        }
    }
    entries
        .into_iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            if entry.entry == TranscriptKind::Ask {
                let key = entry_key(&entry);
                let is_latest = latest_asks.get(&key).map(|(latest, _)| *latest) == Some(index);
                let is_answered = entry
                    .id
                    .as_ref()
                    .is_some_and(|id| answered_ids.contains(id));
                return (is_latest || is_answered).then_some(entry);
            }
            Some(entry)
        })
        .collect()
}

pub(super) fn build_identities(entries: &[TranscriptEntry]) -> HashMap<AgentKey, Identity> {
    let mut identities = HashMap::new();
    for entry in entries {
        let candidate = Identity {
            base_handle: rimz::agents::petname::sender_handle(
                entry.role.as_deref(),
                entry.name.as_deref(),
                &entry.kind,
            ),
            channel: entry.channel.clone(),
            name: entry.name.clone(),
            profile: entry.profile.clone(),
            role: entry.role.clone(),
            last_at: entry.at,
            rich: entry.role.is_some() || entry.name.is_some() || entry.profile.is_some(),
            child: entry.parent_agent_id.is_some(),
        };
        identities
            .entry(entry_key(entry))
            .and_modify(|existing: &mut Identity| {
                existing.last_at = existing.last_at.max(candidate.last_at);
                if existing.channel.is_none() {
                    existing.channel = candidate.channel.clone();
                }
                existing.child |= candidate.child;
                if candidate.rich && !existing.rich {
                    existing.base_handle = candidate.base_handle.clone();
                    existing.name = candidate.name.clone();
                    existing.profile = candidate.profile.clone();
                    existing.role = candidate.role.clone();
                    existing.rich = true;
                }
            })
            .or_insert(candidate);
    }
    identities
}

#[derive(Clone, Debug)]
pub(super) struct PinnedAgent {
    channel: Option<String>,
    focus: Option<String>,
    include_channel: bool,
    live_focus: Option<FocusTiming>,
    // Bounded to the sessions this one followed launch visits over the follow's life.
    focus_keys: BTreeSet<AgentKey>,
    // Bounded to the (kind, launch key) pairs (and picker-revive rebinds) of this one followed
    // agent; a session with no store row at first read seeds its own session id as its launch
    // key. `expand` queries `launch_members` with this set alone so another kind's `launch_id`
    // colliding with a known-launch session id never joins.
    launches: BTreeSet<(AgentKind, AgentSessionId)>,
}

impl PinnedAgent {
    pub(super) fn from_resolved(
        scope: Scope,
        focus_keys: BTreeSet<AgentKey>,
        store: Option<&rimz::Store>,
        snapshot: &rimz::store::snapshot::SidebarSnapshot,
    ) -> Result<Self> {
        let mut launches = BTreeSet::new();
        for key in &focus_keys {
            let launch = if let Some(row) = snapshot
                .agents
                .iter()
                .find(|agent| agent.kind == key.0 && agent.agent_id == key.1)
            {
                row.launch_key().clone()
            } else if let Some(store) = store
                && let Some(row) = store.audit_rows()?.find(key.0.as_str(), &key.1)
            {
                row.launch_key().clone()
            } else {
                key.1.clone()
            };
            launches.insert((key.0.clone(), launch));
        }
        let mut pin = Self {
            channel: scope.channel,
            focus: scope.focus,
            include_channel: scope.include_channel,
            live_focus: scope.live_focus,
            focus_keys,
            launches,
        };
        pin.expand(snapshot);
        Ok(pin)
    }

    /// Widen `focus_keys` and `launches` from the runtime snapshot by querying
    /// `launch_members` with the pinned kind-scoped launch keys alone.
    pub(super) fn expand(&mut self, snapshot: &rimz::store::snapshot::SidebarSnapshot) {
        loop {
            let mut changed = false;
            let queries = self.launches.clone();
            for (kind, id) in &queries {
                for agent in rimz::agents::state::launch_members(snapshot.agents.iter(), kind, id) {
                    changed |= self
                        .focus_keys
                        .insert((agent.kind.clone(), agent.agent_id.clone()));
                    changed |= self
                        .launches
                        .insert((agent.kind.clone(), agent.launch_key().clone()));
                }
            }
            if !changed {
                break;
            }
        }
    }

    pub(super) fn scope(&self) -> Scope {
        Scope {
            channel: self.channel.clone(),
            focus: self.focus.clone(),
            focus_keys: Some(self.focus_keys.clone()),
            live_focus: self.live_focus.clone(),
            include_channel: self.include_channel,
        }
    }
}

pub(super) fn resolve_scope(
    target: Option<&str>,
    worktree: Option<&str>,
    context: &rimz::address::AddressContext,
    identities: &HashMap<AgentKey, Identity>,
    store: Option<&rimz::Store>,
    snapshot: &rimz::store::snapshot::SidebarSnapshot,
) -> Result<Scope> {
    let project_root = snapshot.project_root.as_deref();
    let current = context.channel.as_ref().map(LaneName::as_str);
    match target {
        None => {
            let channel = worktree.or(current).map(ToOwned::to_owned);
            Ok(Scope::for_channel(channel))
        }
        Some(raw) if raw.starts_with('#') => {
            let channel = raw.trim_start_matches('#');
            if channel.is_empty() {
                bail!("channel target must be `#<name>`");
            }
            reconcile_transcript_channel(raw, Some(channel), worktree, None)?;
            Ok(Scope::for_channel(Some(channel.to_owned())))
        }
        Some(raw) if raw == "@all" || raw.starts_with("@all#") => {
            let (_, inline) = parse_transcript_target(raw)?;
            let channel = reconcile_transcript_channel(raw, inline.as_deref(), worktree, None)?;
            Ok(Scope::for_channel(channel))
        }
        Some(raw) => {
            let (selector, inline) = parse_transcript_target(raw)?;
            let requested_channel =
                reconcile_transcript_channel(raw, inline.as_deref(), worktree, current)?;
            let live_error = match crate::cli::resolve_agent_one_unhinted(
                store, snapshot, raw, worktree, context,
            ) {
                Ok(agent) => {
                    let channel = agent.lane_name().map(String::from);
                    let mut scope = Scope::for_channel(channel);
                    let handle = rimz::agents::petname::sender_handle(
                        agent.role.as_deref(),
                        agent.name.as_deref(),
                        &agent.kind,
                    );
                    scope.focus = Some(render_handle(
                        &handle,
                        rimz::address::lane_label(agent).as_deref(),
                        scope.include_channel,
                    ));
                    scope.focus_keys = Some(BTreeSet::from([(
                        agent.kind.clone(),
                        agent.agent_id.clone(),
                    )]));
                    scope.live_focus = Some(FocusTiming {
                        registered_at: agent.registered_at,
                        turn_started_at: agent.turn_started_at,
                    });
                    return Ok(scope);
                }
                Err(error) if crate::cli::resolution_missed(&error) => error,
                Err(error) => return Err(error),
            };
            let exact_session = exact_session_selector(&selector, identities);
            let explicit_channel = inline.is_some() || worktree.is_some();
            let resolution_channel = (!exact_session)
                .then_some(requested_channel.as_deref())
                .flatten();
            let normalized_channel = resolution_channel.map(|channel| {
                if project_root.is_some() && LaneSelector::parse(Some(channel)).is_trunk() {
                    LaneName::TRUNK
                } else {
                    channel
                }
            });
            let mut matches = matching_identities(&selector, normalized_channel, identities);
            let cross_channel = matches.is_empty()
                && !explicit_channel
                && normalized_channel.is_some()
                && live_miss_allows_cross_channel(&live_error, snapshot, raw, context);
            if cross_channel {
                matches = matching_identities(&selector, None, identities);
            }
            matches.sort_by(|left, right| {
                (&left.1.base_handle, &left.1.channel)
                    .cmp(&(&right.1.base_handle, &right.1.channel))
                    .then_with(|| right.1.last_at.cmp(&left.1.last_at))
                    .then_with(|| right.0.1.cmp(&left.0.1))
            });
            matches.dedup_by(|left, right| {
                left.1.base_handle == right.1.base_handle && left.1.channel == right.1.channel
            });
            let (key, identity) = match matches.as_slice() {
                [] => return crate::cli::resolve_hint(raw, Err(live_error)),
                [one] => *one,
                many => {
                    let unscoped = rimz::address::AddressContext {
                        channel: None,
                        ..context.clone()
                    };
                    let addresses = many
                        .iter()
                        .map(|(key, identity)| {
                            let handle =
                                render_handle(&identity.base_handle, identity.lane_label(), true);
                            if matches!(
                                rimz::address::resolve_many(snapshot, &handle, None, &unscoped),
                                Ok(_) | Err(rimz::address::TargetErr::Ambiguous { .. })
                            ) {
                                key.1.to_string()
                            } else {
                                handle
                            }
                        })
                        .collect::<Vec<_>>();
                    return Err(rimz::address::TargetErr::ambiguous(raw, &addresses).into());
                }
            };
            let channel = if exact_session || cross_channel {
                identity.channel.as_ref().map(LaneName::to_string)
            } else {
                requested_channel.or_else(|| identity.channel.as_ref().map(LaneName::to_string))
            };
            let mut scope = Scope::for_channel(channel);
            scope.focus = Some(render_handle(
                &identity.base_handle,
                identity.lane_label(),
                scope.include_channel,
            ));
            scope.focus_keys = Some(BTreeSet::from([(*key).clone()]));
            Ok(scope)
        }
    }
}

#[cfg(test)]
pub(super) fn single_channel_scope(channel: String) -> Scope {
    Scope::for_channel(Some(channel))
}

pub(super) fn parse_transcript_target(raw: &str) -> Result<(String, Option<String>)> {
    if matches!(raw.split_once('#'), Some((_, ""))) {
        bail!("channel suffix in target `{raw}` must name a channel");
    }
    match rimz::address::parse_selector(raw) {
        Ok(parsed) => Ok(parsed),
        Err(
            rimz::address::TargetErr::NoMatch { .. } | rimz::address::TargetErr::InvalidPaneId(_),
        ) => Ok(split_transcript_target(raw)),
        Err(err) => Err(err.into()),
    }
}

pub(super) fn split_transcript_target(raw: &str) -> (String, Option<String>) {
    raw.split_once('#').map_or_else(
        || (raw.to_owned(), None),
        |(selector, channel)| (selector.to_owned(), Some(channel.to_owned())),
    )
}

pub(super) fn reconcile_transcript_channel(
    raw: &str,
    inline: Option<&str>,
    flag: Option<&str>,
    fallback: Option<&str>,
) -> Result<Option<String>> {
    match rimz::address::reconcile_channel(raw, inline, flag, fallback) {
        Ok(channel) => Ok(channel),
        Err(rimz::address::TargetErr::ChannelMismatch {
            target,
            channel,
            flag,
        }) => bail!("target `{target}` names channel `#{channel}` but --worktree names `{flag}`"),
        Err(err) => Err(err.into()),
    }
}

fn live_miss_allows_cross_channel(
    live_error: &anyhow::Error,
    snapshot: &rimz::store::snapshot::SidebarSnapshot,
    raw: &str,
    context: &rimz::address::AddressContext,
) -> bool {
    match live_error.downcast_ref::<rimz::address::TargetErr>() {
        Some(rimz::address::TargetErr::NoMatch { .. }) => true,
        Some(rimz::address::TargetErr::NoMatchInChannel { .. }) => {
            let unscoped = rimz::address::AddressContext {
                channel: None,
                ..context.clone()
            };
            rimz::address::resolve_many(snapshot, raw, None, &unscoped).is_ok_and(|matches| {
                !matches.is_empty() && matches.iter().all(|agent| agent.session_over())
            })
        }
        _ => false,
    }
}

pub(super) fn matching_identities<'a>(
    selector: &str,
    channel: Option<&str>,
    identities: &'a HashMap<AgentKey, Identity>,
) -> Vec<(&'a AgentKey, &'a Identity)> {
    let selector = selector.strip_prefix('@').unwrap_or(selector);
    if selector.is_empty() {
        return Vec::new();
    }
    let mut exact: Vec<_> = identities
        .iter()
        .filter(|(key, _)| key.1.as_str() == selector)
        .collect();
    if !exact.is_empty() {
        exact.sort_by(|left, right| {
            candidate_label(left.0, left.1).cmp(&candidate_label(right.0, right.1))
        });
        return exact;
    }
    let wanted_handle = format!("@{selector}");
    let mut matches: Vec<_> = identities
        .iter()
        .filter(|(key, identity)| {
            (identity.base_handle == wanted_handle
                || key.0.as_str() == selector
                || identity.name.as_deref() == Some(selector)
                || identity.profile.as_deref().is_some_and(|profile| {
                    profile == selector || rimz::config::display_profile_name(profile) == selector
                })
                || identity.role.as_deref() == Some(selector)
                || key.1.as_str() == selector
                || key.1.as_str().starts_with(selector))
                && channel_matches(identity.channel.as_ref(), channel)
        })
        .collect();
    matches.sort_by(|left, right| {
        candidate_label(left.0, left.1).cmp(&candidate_label(right.0, right.1))
    });
    matches
}

pub(super) fn exact_session_selector(
    selector: &str,
    identities: &HashMap<AgentKey, Identity>,
) -> bool {
    let selector = selector.strip_prefix('@').unwrap_or(selector);
    !selector.is_empty() && identities.keys().any(|key| key.1.as_str() == selector)
}

pub(super) fn candidate_label(key: &AgentKey, identity: &Identity) -> String {
    let handle = render_handle(&identity.base_handle, identity.lane_label(), true);
    format!("{handle} ({})", key.1.as_str())
}

pub(super) fn channel_matches(entry_channel: Option<&LaneName>, filter: Option<&str>) -> bool {
    filter.is_none_or(|filter| LaneSelector::parse(Some(filter)).holds_record(entry_channel))
}

pub(super) fn entry_key(entry: &TranscriptEntry) -> AgentKey {
    (entry.kind.clone(), entry.agent_id.clone())
}
