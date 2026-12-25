//! Checkout selection and semantic query composition over the broker protocol.

use super::*;
use crate::lsp::registry::{self, Entry, State};
use serde_json::json;
use std::io::ErrorKind;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

/// Outline recovery skips qualifiers above this cap and keeps at most this many files.
/// Each container costs a definition and implementation request; each file costs an outline.
const MEMBER_CONTAINER_CAP: usize = 20;

const QUERY_WORKERS: usize = 4;
const CLASSIFICATION_WAIT_MS: u64 = 5_000;
const QUERY_WAIT_MS: u64 = 110_000;

fn bounded_map<T: Sync, R: Send, E: Send>(
    items: &[T],
    map: impl Fn(&T) -> std::result::Result<R, E> + Sync,
) -> std::result::Result<Vec<R>, E> {
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let results = Mutex::new((0..items.len()).map(|_| None).collect::<Vec<_>>());
    std::thread::scope(|scope| {
        for _ in 0..QUERY_WORKERS.min(items.len()) {
            scope.spawn(|| {
                // After an error, claim nothing new: every lower index is already claimed, so the
                // first error in input order still completes and wins.
                while !failed.load(Ordering::Relaxed) {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else {
                        break;
                    };
                    let result = map(item);
                    if result.is_err() {
                        failed.store(true, Ordering::Relaxed);
                    }
                    results
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)[index] = Some(result);
                }
            });
        }
    });
    results
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .into_iter()
        .flatten()
        .collect()
}

#[path = "alias.rs"]
mod alias;

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;

pub enum Output {
    Answer {
        result: Value,
        document_uri: Option<String>,
    },
    Ambiguous {
        name: String,
        symbols: Vec<SymbolInformation>,
        unresolved: usize,
    },
    NotFound {
        name: String,
        symbols: Vec<SymbolInformation>,
        unresolved: usize,
        listed_symbols: usize,
    },
}

impl Output {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Answer { .. } => 0,
            Self::NotFound { .. } => 5,
            Self::Ambiguous { .. } => 6,
        }
    }
}

pub fn select(
    root: &Path,
    entries: &[Entry],
    servers: &BTreeMap<String, crate::config::LspServerConfig>,
    server: Option<&str>,
    path: Option<&Path>,
    server_hint: Option<Surface>,
) -> std::result::Result<Entry, QueryErr> {
    select_with_probe(
        root,
        entries,
        servers,
        server,
        path,
        server_hint,
        registry::socket_denied,
    )
}

/// Whether a registry row belongs to a server kind that answers semantic navigation and outline
/// queries, preferring effective configuration so `kind` edits take effect without broker
/// reconciliation and falling back to the row's recorded kind when the server is not in config.
fn entry_navigates(
    entry: &Entry,
    servers: &BTreeMap<String, crate::config::LspServerConfig>,
) -> bool {
    servers
        .get(&entry.server)
        .map(crate::config::LspServerConfig::resolved_kind)
        .or(entry.kind)
        .unwrap_or(crate::config::LspServerKind::Generic)
        .supports_navigation()
}

pub(in crate::lsp) fn covers_extension(
    servers: &BTreeMap<String, crate::config::LspServerConfig>,
    server: Option<&str>,
    extension: &str,
) -> bool {
    servers.iter().any(|(name, config)| {
        server.map_or_else(
            || config.resolved_kind().supports_navigation(),
            |wanted| name == wanted,
        ) && config.extensions.iter().any(|ext| ext == extension)
    })
}

pub(in crate::lsp) fn matching_entries<'a>(
    root: &'a Path,
    entries: &'a [Entry],
    servers: &'a BTreeMap<String, crate::config::LspServerConfig>,
    server: Option<&'a str>,
    extension: Option<&'a str>,
) -> impl Iterator<Item = &'a Entry> {
    entries.iter().filter(move |entry| {
        if entry.root != root {
            return false;
        }
        if let Some(server) = server {
            return entry.server == server;
        }
        extension.is_none_or(|extension| covers_extension(servers, Some(&entry.server), extension))
            && entry_navigates(entry, servers)
    })
}

fn select_with_probe(
    root: &Path,
    entries: &[Entry],
    servers: &BTreeMap<String, crate::config::LspServerConfig>,
    server: Option<&str>,
    path: Option<&Path>,
    server_hint: Option<Surface>,
    probe: impl FnOnce() -> bool,
) -> std::result::Result<Entry, QueryErr> {
    let extension = path.and_then(Path::extension).and_then(|ext| ext.to_str());
    if server.is_none() && !servers.is_empty() {
        match extension {
            Some(extension) => {
                if !covers_extension(servers, None, extension) {
                    let coverage = servers
                        .iter()
                        .filter(|(_, config)| config.resolved_kind().supports_navigation())
                        .map(|(name, config)| (name.clone(), config.extensions.clone()))
                        .collect();
                    return Err(QueryErr::UncoveredExtension {
                        extension: extension.into(),
                        coverage,
                    });
                }
            }
            None if !servers
                .values()
                .any(|config| config.resolved_kind().supports_navigation()) =>
            {
                return Err(QueryErr::NoNavigatingServer { root: root.into() });
            }
            None => {}
        }
    }
    let matches: Vec<_> = matching_entries(root, entries, servers, server, extension).collect();
    let entry = match matches.as_slice() {
        [] => {
            return Err(ServerErr::Unavailable {
                root: root.into(),
                reason: if servers.is_empty() {
                    UnavailableReason::NoneConfigured
                } else {
                    UnavailableReason::NotRunning
                },
            }
            .into());
        }
        [entry] => *entry,
        several => {
            return Err(QueryErr::MultipleServers {
                root: root.into(),
                servers: several.iter().map(|entry| entry.server.clone()).collect(),
                hint: server_hint,
            });
        }
    };
    if let State::Stopped { reason, .. } = &entry.state {
        return Err(QueryErr::stopped(entry, reason));
    }
    if !registry::is_live(entry) {
        if probe() {
            return Err(LspErr::CommandSandbox.into());
        }
        return Err(ServerErr::Unavailable {
            root: root.into(),
            reason: UnavailableReason::Crashed,
        }
        .into());
    }
    Ok(entry.clone())
}

fn request(entry: &Entry, method: &str, params: Value) -> std::result::Result<Value, QueryErr> {
    request_with_wait(entry, method, params, QUERY_WAIT_MS)
}

/// `request`, except that a server without `method` (MethodNotFound) answers `None`.
fn request_if_supported(
    entry: &Entry,
    method: &str,
    params: Value,
) -> std::result::Result<Option<Value>, QueryErr> {
    match reply(entry, method, params, QUERY_WAIT_MS)? {
        Ok(result) => Ok(Some(result)),
        Err(error) if error["code"] == -32601 => Ok(None),
        Err(error) => Err(LspErr::Protocol(error.to_string()).into()),
    }
}

fn request_with_wait(
    entry: &Entry,
    method: &str,
    params: Value,
    wait_ms: u64,
) -> std::result::Result<Value, QueryErr> {
    reply(entry, method, params, wait_ms)?
        .map_err(|error| LspErr::Protocol(error.to_string()).into())
}

/// The server's result, or the JSON-RPC error object it answered with.
fn reply(
    entry: &Entry,
    method: &str,
    params: Value,
    wait_ms: u64,
) -> std::result::Result<std::result::Result<Value, Value>, QueryErr> {
    // Outlast readiness by 5s; each main query request still reports before a 120s agent shell
    // timeout.
    let socket_timeout = Duration::from_millis(wait_ms) + Duration::from_secs(5);
    let response = registry::request(
        entry,
        &json!({"op": "query", "method": method, "params": params, "wait_ms": wait_ms}),
        socket_timeout,
    )
    .map_err(|error| match error {
        LspErr::Io(error)
            if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
        {
            ServerErr::Unanswered {
                server: entry.server.clone(),
                seconds: socket_timeout.as_secs(),
            }
            .into()
        }
        error => QueryErr::Failed(error),
    })?;
    if let Some(refused) = response.get("refused") {
        return Err(ServerErr::MemoryShort {
            root: entry.root.clone(),
            server: entry.server.clone(),
            shortfall: serde_json::from_value(refused.clone()).ok().map(Box::new),
        }
        .into());
    }
    if let Some(indexing) = response.get("indexing") {
        return Err(ServerErr::Indexing {
            server: entry.server.clone(),
            seconds: indexing["elapsed_ms"].as_u64().unwrap_or(0) / 1000,
        }
        .into());
    }
    if let Some(unanswered) = response.get("unanswered") {
        return Err(ServerErr::Unanswered {
            server: entry.server.clone(),
            seconds: unanswered["after_ms"].as_u64().unwrap_or(0) / 1000,
        }
        .into());
    }
    if let Some(error) = response.get("error") {
        if error["code"] == -32003 {
            let reason = serde_json::from_value(error["message"].clone()).map_err(LspErr::from)?;
            return Err(QueryErr::stopped(entry, &reason));
        }
        return Ok(Err(error.clone()));
    }
    response
        .get("result")
        .cloned()
        .map(Ok)
        .ok_or_else(|| LspErr::Protocol("query response has no result".into()).into())
}

fn uri(root: &Path, path: &Path) -> Result<String> {
    let path = std::fs::canonicalize(root.join(path))?;
    url::Url::from_file_path(path)
        .map(|uri| uri.to_string())
        .map_err(|()| LspErr::Protocol("invalid file URI".into()))
}

/// Fetch an outline for test classification and find names with a short readiness wait.
pub fn classification_outline(entry: &Entry, path: &Path) -> std::result::Result<Value, QueryErr> {
    let uri = uri(&entry.root, path)?;
    request_with_wait(
        entry,
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": uri}}),
        CLASSIFICATION_WAIT_MS,
    )
}

fn request_outlines<'a>(
    entry: &Entry,
    uris: impl IntoIterator<Item = &'a str>,
) -> std::result::Result<BTreeMap<String, Symbols>, QueryErr> {
    let uris: BTreeSet<_> = uris.into_iter().collect();
    if uris.len() > MEMBER_CONTAINER_CAP {
        return Ok(BTreeMap::new());
    }
    let outlines = bounded_map(&uris.into_iter().collect::<Vec<_>>(), |uri| {
        let outline = request(
            entry,
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": uri}}),
        )?;
        if outline.is_null() {
            return Ok::<_, QueryErr>(None);
        }
        Ok(Some((
            uri.to_string(),
            serde_json::from_value(outline).map_err(LspErr::from)?,
        )))
    })?;
    Ok(outlines.into_iter().flatten().collect())
}

fn recovery_files(entry: &Entry, name: &str) -> std::result::Result<Vec<String>, QueryErr> {
    let (files, chain) = file_qualified(name).map_or((None, name), |(file, chain)| {
        (Some(NamedFiles::new(&entry.root, Path::new(file))), chain)
    });
    if let Some(NamedFiles::Exact(path)) = &files {
        return Ok(vec![uri(&entry.root, path)?]);
    }
    let mut qualifier = name_segments(chain);
    qualifier.pop();
    let Some(last) = qualifier.last() else {
        return Ok(Vec::new());
    };
    let containers = resolve_symbol(
        &entry.root,
        &qualifier.join("::"),
        request(entry, "workspace/symbol", json!({"query": last}))?,
    )?;
    let containers = match containers {
        SymbolResolution::Missing { .. } => return Ok(Vec::new()),
        found => found.into_symbols(),
    };
    if containers.len() > MEMBER_CONTAINER_CAP {
        return Ok(Vec::new());
    }
    let locations = bounded_map(&containers, |container| {
        let params = json!({
            "textDocument": {"uri": container.location.uri},
            "position": container.location.range.start,
        });
        let mut definitions: Vec<_> =
            locations(request(entry, "textDocument/definition", params.clone())?)?
                .into_iter()
                .map(|location| location.uri)
                .collect();
        if definitions.is_empty() {
            definitions.push(container.location.uri.clone());
        }
        let implementations = request_if_supported(entry, "textDocument/implementation", params)?;
        let implementations: Vec<_> = locations(implementations.unwrap_or_default())?
            .into_iter()
            .map(|location| location.uri)
            .collect();
        Ok::<_, QueryErr>((definitions, implementations))
    })?;
    let mut files_seen = BTreeSet::new();
    let mut uris = Vec::new();
    for uri in locations
        .iter()
        .flat_map(|(definitions, _)| definitions)
        .chain(
            locations
                .iter()
                .flat_map(|(_, implementations)| implementations),
        )
    {
        if let Some(files) = &files
            && !files.contains(&entry.root, uri)?
        {
            continue;
        }
        if files_seen.insert(uri) {
            uris.push(uri.clone());
            if uris.len() == MEMBER_CONTAINER_CAP {
                break;
            }
        }
    }
    Ok(uris)
}

fn recover_outline(
    entry: &Entry,
    name: &str,
    outlines: &mut BTreeMap<String, Symbols>,
) -> std::result::Result<Option<SymbolResolution>, QueryErr> {
    let files = recovery_files(entry, name)?;
    let missing = files
        .iter()
        .filter(|uri| !outlines.contains_key(*uri))
        .map(String::as_str);
    let fetched = request_outlines(entry, missing)?;
    outlines.extend(fetched);
    let chain = file_qualified(name).map_or(name, |(_, chain)| chain);
    let member = name_segments(chain).pop().unwrap_or_default();
    let candidates = files
        .iter()
        .filter_map(|uri| {
            outlines
                .get(uri)
                .map(|outline| outline_candidates(uri, &member, outline))
        })
        .flatten()
        .collect();
    Ok(match_preferred_symbols(&entry.root, name, candidates)?)
}

pub fn execute(
    entry: &Entry,
    verb: Verb,
    target: &Target,
) -> std::result::Result<Output, QueryErr> {
    let (uri, position) = match (verb, target) {
        (Verb::Find, Target::Find(target)) => {
            return Ok(Output::Answer {
                result: rank_find(
                    &entry.root,
                    target,
                    request(entry, "workspace/symbol", json!({"query": target}))?,
                )?,
                document_uri: None,
            });
        }
        (Verb::Symbols, Target::File(path)) => {
            let uri = uri(&entry.root, path)?;
            return Ok(Output::Answer {
                result: request(
                    entry,
                    "textDocument/documentSymbol",
                    json!({"textDocument": {"uri": uri}}),
                )?,
                document_uri: Some(uri),
            });
        }
        (Verb::Find | Verb::Symbols, _) | (_, Target::Find(_) | Target::File(_)) => {
            return Err(
                LspErr::Protocol(format!("{verb:?} cannot answer target {target:?}")).into(),
            );
        }
        (_, Target::Position { path, position }) => (uri(&entry.root, path)?, *position),
        (_, Target::Symbol(name)) => {
            let symbols = request(
                entry,
                "workspace/symbol",
                json!({"query": name_segments(name).last().cloned().unwrap_or_default()}),
            )?;
            let listed_symbols = symbols.as_array().map_or(0, Vec::len);
            let mut resolution = resolve_symbol(&entry.root, name, symbols)?;
            let mut enriched = false;
            let mut outlines = BTreeMap::new();
            if let SymbolResolution::Missing { candidates } = &resolution
                && name_segments(name).len() > 1
            {
                let narrowed = narrow_candidates(&entry.root, name, candidates)?;
                outlines = request_outlines(
                    entry,
                    narrowed.iter().map(|symbol| symbol.location.uri.as_str()),
                )?;
                let mut rematched = rematch_enriched(&entry.root, name, &narrowed, &outlines)?;
                if rematched.is_none()
                    && candidates
                        .iter()
                        .map(|symbol| &symbol.location.uri)
                        .collect::<BTreeSet<_>>()
                        .len()
                        <= MEMBER_CONTAINER_CAP
                {
                    let requested: BTreeSet<_> =
                        narrowed.iter().map(|symbol| &symbol.location.uri).collect();
                    let remaining: Vec<_> = candidates
                        .iter()
                        .filter(|symbol| !requested.contains(&symbol.location.uri))
                        .cloned()
                        .collect();
                    outlines.extend(request_outlines(
                        entry,
                        remaining.iter().map(|symbol| symbol.location.uri.as_str()),
                    )?);
                    rematched = rematch_enriched(&entry.root, name, candidates, &outlines)?;
                }
                if let Some(rematched) = rematched {
                    resolution = rematched;
                    enriched = true;
                }
            }
            // At most COLLAPSE_CAP ranked candidates, or one unique match.
            let definition = |symbols: &[SymbolInformation]| {
                bounded_map(symbols, |symbol| {
                    Ok::<_, QueryErr>(locations(request(
                        entry,
                        "textDocument/definition",
                        json!({
                            "textDocument": {"uri": symbol.location.uri},
                            "position": symbol.location.range.start,
                        }),
                    )?)?)
                })
            };
            let mut unresolved = 0;
            let resolution = match resolution {
                SymbolResolution::Missing { mut candidates } => {
                    if let Some(recovered) = recover_outline(entry, name, &mut outlines)? {
                        recovered
                    } else {
                        for symbol in &mut candidates {
                            let outline = outlines.get(&symbol.location.uri);
                            enrich_available_container(symbol, outline);
                        }
                        let (resolution, unresolved) =
                            collapse_ranked(&entry.root, name, candidates, definition)?;
                        return Ok(Output::NotFound {
                            name: name.clone(),
                            symbols: resolution.into_symbols(),
                            unresolved,
                            listed_symbols,
                        });
                    }
                }
                SymbolResolution::Unique(symbol) => collapse_symbols(vec![symbol], definition)?,
                SymbolResolution::Ambiguous(mut symbols) => {
                    if !enriched {
                        let outlines = request_outlines(
                            entry,
                            symbols.iter().map(|symbol| symbol.location.uri.as_str()),
                        )?;
                        if enrich_containers(&mut symbols, &outlines) {
                            symbols = prefer_exact(&entry.root, name, symbols)?;
                        }
                    }
                    let (resolution, remaining) =
                        collapse_ranked(&entry.root, name, symbols, definition)?;
                    unresolved = remaining;
                    resolution
                }
            };
            match resolution {
                SymbolResolution::Missing { .. } => {
                    unreachable!("collapse_symbols receives a nonempty match set")
                }
                SymbolResolution::Ambiguous(symbols) => {
                    return Ok(Output::Ambiguous {
                        name: name.clone(),
                        symbols,
                        unresolved,
                    });
                }
                SymbolResolution::Unique(symbol) => {
                    (symbol.location.uri, symbol.location.range.start)
                }
            }
        }
    };
    let mut params = json!({"textDocument": {"uri": uri}, "position": position});
    let method = match verb {
        Verb::Def => "textDocument/definition",
        Verb::Refs => {
            params["context"] = json!({"includeDeclaration": true});
            "textDocument/references"
        }
        Verb::Hover => "textDocument/hover",
        Verb::Impl => "textDocument/implementation",
        Verb::Callers | Verb::Callees => "textDocument/prepareCallHierarchy",
        Verb::Symbols | Verb::Find => {
            unreachable!("answered or refused before position resolution")
        }
    };
    let mut result = request(entry, method, params)?;
    // rust-analyzer lists no alias-spelled use; the alias pass adds them.
    let rust_analyzer = entry.kind == Some(crate::config::LspServerKind::RustAnalyzer);
    if verb == Verb::Refs && rust_analyzer {
        result = alias::references(entry, &uri, position, result)?;
    }
    if matches!(verb, Verb::Callers | Verb::Callees) {
        let method = if verb == Verb::Callers {
            "callHierarchy/incomingCalls"
        } else {
            "callHierarchy/outgoingCalls"
        };
        let mut calls = Vec::new();
        // One request per prepared item (normally one); four in flight, no item-count cap.
        let results = bounded_map(
            result.as_array().map(Vec::as_slice).unwrap_or_default(),
            |item| request(entry, method, json!({"item": item})),
        )?;
        for result in results {
            if let Some(results) = result.as_array() {
                calls.extend(results.iter().cloned());
            }
        }
        if verb == Verb::Callers
            && rust_analyzer
            && result.as_array().is_some_and(|items| !items.is_empty())
        {
            calls.extend(alias::incoming_calls(entry, &uri, position)?);
        }
        result = Value::Array(calls);
    }
    Ok(Output::Answer {
        result,
        document_uri: Some(uri),
    })
}
