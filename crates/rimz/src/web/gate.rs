use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};

use super::{Result, WebAuth, WebCredential, WebErr};

const MAX_REQUEST_HEAD: usize = 64 * 1024;
const MAX_HEADERS: usize = 128;
const MAX_CHUNK_LINE: usize = 8 * 1024;
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const HEAD_DEADLINE: Duration = Duration::from_secs(30);
const MAX_UNAUTHENTICATED: usize = 64;
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
const UNAUTHORIZED: &[u8] =
    b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const BASIC_UNAUTHORIZED: &[u8] = b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"RimZ\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

struct RequestAuth {
    upstream_authorization: String,
    sign_in: SignIn,
}

enum SignIn {
    Tokens(Vec<WebCredential>),
    TrustedHeader {
        header: String,
        allowed_users: Vec<String>,
    },
    Open,
}

impl SignIn {
    fn allows(&self, headers: &[httparse::Header<'_>]) -> bool {
        match self {
            Self::Tokens(tokens) => basic_authenticated(headers, tokens),
            Self::TrustedHeader {
                header,
                allowed_users,
            } => single_header_value(headers, header).is_some_and(|identity| {
                !identity.is_empty()
                    && (allowed_users.is_empty()
                        || allowed_users
                            .iter()
                            .any(|allowed| allowed.as_bytes() == identity))
            }),
            Self::Open => true,
        }
    }

    fn unauthorized_response(&self) -> &'static [u8] {
        match self {
            Self::Tokens(_) => BASIC_UNAUTHORIZED,
            Self::TrustedHeader { .. } | Self::Open => UNAUTHORIZED,
        }
    }
}

fn single_header_value<'a>(headers: &[httparse::Header<'a>], name: &str) -> Option<&'a [u8]> {
    let mut matches = headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case(name));
    let first = matches.next()?;
    matches.next().is_none().then_some(first.value.trim_ascii())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Cidr {
    V4 { network: u32, prefix: u8 },
    V6 { network: u128, prefix: u8 },
}

impl Cidr {
    pub(super) fn parse(value: &str) -> Result<Self> {
        let (address, prefix) = value
            .split_once('/')
            .map_or((value, None), |(address, prefix)| (address, Some(prefix)));
        let address = address
            .parse::<IpAddr>()
            .map_err(|err| invalid(value, err.to_string()))?;
        match address {
            IpAddr::V4(address) => {
                let prefix = parse_prefix(value, prefix, 32)?;
                Ok(Self::V4 {
                    network: address.to_bits(),
                    prefix,
                })
            }
            IpAddr::V6(address) => {
                let prefix = parse_prefix(value, prefix, 128)?;
                Ok(Self::V6 {
                    network: address.to_bits(),
                    prefix,
                })
            }
        }
    }

    pub(super) fn contains(&self, address: IpAddr) -> bool {
        match (self, address) {
            (Self::V4 { network, prefix }, IpAddr::V4(address)) => prefix_matches(
                u128::from(*network),
                u128::from(address.to_bits()),
                *prefix,
                32,
            ),
            (Self::V6 { network, prefix }, IpAddr::V6(address)) => {
                prefix_matches(*network, address.to_bits(), *prefix, 128)
            }
            (Self::V4 { .. }, IpAddr::V6(_)) | (Self::V6 { .. }, IpAddr::V4(_)) => false,
        }
    }
}

fn parse_prefix(value: &str, prefix: Option<&str>, width: u8) -> Result<u8> {
    let Some(prefix) = prefix else {
        return Ok(width);
    };
    let prefix = prefix
        .parse::<u8>()
        .map_err(|err| invalid(value, format!("invalid prefix length: {err}")))?;
    if prefix > width {
        return Err(invalid(
            value,
            format!("prefix length {prefix} exceeds {width}"),
        ));
    }
    Ok(prefix)
}

fn prefix_matches(network: u128, address: u128, prefix: u8, width: u8) -> bool {
    if prefix == 0 {
        return true;
    }
    let shift = u32::from(width - prefix);
    network >> shift == address >> shift
}

fn invalid(value: &str, reason: String) -> WebErr {
    WebErr::InvalidTrustedProxy {
        value: value.to_owned(),
        reason,
    }
}

pub(super) fn peer_allowed(peer: IpAddr, allow: &[Cidr]) -> bool {
    let peer = match peer {
        IpAddr::V6(address) => address.to_ipv4_mapped().map_or(peer, IpAddr::V4),
        IpAddr::V4(_) => peer,
    };
    peer.is_loopback() || allow.iter().any(|cidr| cidr.contains(peer))
}

fn public_peer_allowed(peer: IpAddr, allow: &[Cidr], trusted_header: bool) -> bool {
    (!trusted_header && allow.is_empty()) || peer_allowed(peer, allow)
}

fn basic_authenticated(headers: &[httparse::Header<'_>], tokens: &[WebCredential]) -> bool {
    let Some(value) = single_header_value(headers, "Authorization")
        .and_then(|value| std::str::from_utf8(value).ok())
    else {
        return false;
    };
    let Some((scheme, encoded)) = value.split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("Basic") {
        return false;
    }
    let Ok(decoded) = STANDARD.decode(encoded.trim()) else {
        return false;
    };
    let Ok(decoded) = std::str::from_utf8(&decoded) else {
        return false;
    };
    let Some((name, secret)) = decoded.split_once(':') else {
        return false;
    };
    tokens.iter().fold(false, |matched, token| {
        matched
            | (constant_time_equal(name.as_bytes(), token.username.as_bytes())
                & constant_time_equal(secret.as_bytes(), token.secret.as_bytes()))
    })
}

fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    let mut difference = left.len() ^ right.len();
    for (index, byte) in right.iter().enumerate() {
        difference |= usize::from(left.get(index).copied().unwrap_or(0) ^ byte);
    }
    difference == 0
}

pub(super) fn serve(
    listen: SocketAddr,
    upstream: SocketAddr,
    allow: Vec<Cidr>,
    auth: WebAuth,
    auth_users: Vec<String>,
) -> Result<()> {
    let (credential, tokens) = super::ttyd::gate_credentials()?;
    let listener = TcpListener::bind(listen).map_err(|source| WebErr::GateIo {
        action: "binding its listener",
        source,
    })?;
    let sign_in = match auth {
        WebAuth::Basic => SignIn::Tokens(tokens),
        WebAuth::TrustedHeader { header } => SignIn::TrustedHeader {
            header,
            allowed_users: auth_users,
        },
    };
    let trusted_header = matches!(sign_in, SignIn::TrustedHeader { .. });
    let request_auth = Arc::new(RequestAuth {
        upstream_authorization: credential.authorization(),
        sign_in,
    });
    accept_loop(
        listener,
        "accepting a connection",
        |peer| public_peer_allowed(peer, &allow, trusted_header),
        || (upstream, Arc::clone(&request_auth)),
    )
}

struct TunnelTarget {
    upstream: SocketAddr,
    auth: Arc<RequestAuth>,
}

impl TunnelTarget {
    fn new(forward_port: u16, credential: &WebCredential) -> Self {
        Self {
            upstream: SocketAddr::from(([127, 0, 0, 1], forward_port)),
            auth: Arc::new(RequestAuth {
                upstream_authorization: credential.authorization(),
                sign_in: SignIn::Open,
            }),
        }
    }
}

pub struct TunnelRelay {
    target: Arc<Mutex<TunnelTarget>>,
}

impl TunnelRelay {
    pub fn spawn(
        listener: TcpListener,
        forward_port: u16,
        credential: &WebCredential,
    ) -> io::Result<Self> {
        let target = Arc::new(Mutex::new(TunnelTarget::new(forward_port, credential)));
        let served = Arc::clone(&target);
        std::thread::Builder::new()
            .name("rimz-web-tunnel-relay".to_owned())
            .spawn(move || {
                if let Err(error) = accept_loop(
                    listener,
                    "accepting a tunnel relay connection",
                    |peer| peer_allowed(peer, &[]),
                    || {
                        let current = served.lock().unwrap_or_else(PoisonError::into_inner);
                        (current.upstream, Arc::clone(&current.auth))
                    },
                ) {
                    tracing::error!(%error, "local web tunnel relay stopped");
                }
            })?;
        Ok(Self { target })
    }

    pub fn retarget(&self, forward_port: u16, credential: &WebCredential) {
        *self.target.lock().unwrap_or_else(PoisonError::into_inner) =
            TunnelTarget::new(forward_port, credential);
    }
}

fn accept_loop(
    listener: TcpListener,
    accept_action: &'static str,
    allow_peer: impl Fn(IpAddr) -> bool,
    mut next_target: impl FnMut() -> (SocketAddr, Arc<RequestAuth>),
) -> Result<()> {
    let unauthenticated = UnauthenticatedSlots::new(MAX_UNAUTHENTICATED);
    loop {
        let (client, peer) = match listener.accept() {
            Ok(connection) => connection,
            Err(source) => match classify_accept_error(&source) {
                AcceptErrorAction::Retry => continue,
                AcceptErrorAction::Backoff => {
                    tracing::warn!(
                        %source,
                        action = accept_action,
                        "pausing web gate accept loop after accept error"
                    );
                    std::thread::sleep(ACCEPT_BACKOFF);
                    continue;
                }
                AcceptErrorAction::Fatal => {
                    return Err(WebErr::GateIo {
                        action: accept_action,
                        source,
                    });
                }
            },
        };
        if !allow_peer(peer.ip()) {
            continue;
        }
        let Some(slot) = unauthenticated.acquire() else {
            continue;
        };
        let (upstream, auth) = next_target();
        let _ = std::thread::Builder::new().spawn(move || {
            relay_authorized(
                client,
                || TcpStream::connect_timeout(&upstream, UPSTREAM_CONNECT_TIMEOUT),
                &auth,
                HeadLimits {
                    deadline: HEAD_DEADLINE,
                    slot: Some(slot),
                },
            );
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AcceptErrorAction {
    Retry,
    Backoff,
    Fatal,
}

fn classify_accept_error(error: &io::Error) -> AcceptErrorAction {
    if matches!(
        error.kind(),
        io::ErrorKind::Interrupted
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::WouldBlock
    ) {
        return AcceptErrorAction::Retry;
    }
    match error.raw_os_error() {
        Some(nix::libc::EPROTO) => AcceptErrorAction::Retry,
        Some(nix::libc::EBADF | nix::libc::EFAULT | nix::libc::EINVAL | nix::libc::ENOTSOCK) => {
            AcceptErrorAction::Fatal
        }
        _ => AcceptErrorAction::Backoff,
    }
}

struct UnauthenticatedSlots(Arc<AtomicUsize>, usize);

impl UnauthenticatedSlots {
    fn new(limit: usize) -> Self {
        Self(Arc::new(AtomicUsize::new(0)), limit)
    }

    fn acquire(&self) -> Option<UnauthenticatedSlot> {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |held| {
                (held < self.1).then_some(held + 1)
            })
            .ok()
            .map(|_| UnauthenticatedSlot(self.0.clone()))
    }
}

struct UnauthenticatedSlot(Arc<AtomicUsize>);

struct HeadLimits {
    deadline: Duration,
    slot: Option<UnauthenticatedSlot>,
}

impl Drop for UnauthenticatedSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum RequestAction {
    Forward {
        head: Vec<u8>,
        content_length: u64,
        head_request: bool,
        upgrade: bool,
    },
    Unauthorized,
    Close,
}

fn relay_authorized(
    mut client: TcpStream,
    mut connect_upstream: impl FnMut() -> io::Result<TcpStream>,
    auth: &RequestAuth,
    mut limits: HeadLimits,
) {
    let _ = client.set_nodelay(true);
    let Ok(client_read) = client.try_clone() else {
        return;
    };
    let mut client_read = BufReader::new(client_read);
    let mut connection = None;

    loop {
        let deadline = Instant::now() + limits.deadline;
        let action =
            match read_until_delimiter(&mut client_read, b"\r\n\r\n", MAX_REQUEST_HEAD, || {
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .filter(|remaining| !remaining.is_zero())
                    .ok_or(io::ErrorKind::TimedOut)?;
                client.set_read_timeout(Some(remaining))
            }) {
                Ok(Some(head)) => rewrite_request_head(&head, auth),
                Ok(None) => break,
                Err(_) => RequestAction::Close,
            };
        if client.set_read_timeout(None).is_err() {
            break;
        }
        let RequestAction::Forward {
            head,
            content_length,
            head_request,
            upgrade,
        } = action
        else {
            if action == RequestAction::Unauthorized {
                let _ = client.write_all(auth.sign_in.unauthorized_response());
                let _ = client.shutdown(Shutdown::Both);
            }
            break;
        };
        drop(limits.slot.take());
        let Ok((upstream, upstream_read)) = connection.get_or_insert_with(|| {
            let upstream = connect_upstream()?;
            let _ = upstream.set_nodelay(true);
            let reader = BufReader::new(upstream.try_clone()?);
            Ok::<_, io::Error>((upstream, reader))
        }) else {
            break;
        };
        if upstream.write_all(&head).is_err()
            || copy_exact(&mut client_read, upstream, content_length).is_err()
        {
            break;
        }
        match relay_response(upstream_read, &mut client, head_request, upgrade) {
            Ok(ResponseAction::NextRequest) => {}
            Ok(ResponseAction::Upgrade) => {
                if let Some(Ok((upstream, upstream_read))) = connection.take() {
                    splice_buffered(client_read, upstream_read, client, upstream);
                }
                return;
            }
            Ok(ResponseAction::Close) | Err(_) => break,
        }
    }
    if let Some(Ok((upstream, _))) = connection {
        let _ = upstream.shutdown(Shutdown::Write);
    }
    let _ = client.shutdown(Shutdown::Read);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResponseAction {
    NextRequest,
    Upgrade,
    Close,
}

fn relay_response(
    upstream: &mut impl BufRead,
    client: &mut impl Write,
    head_request: bool,
    upgrade_request: bool,
) -> io::Result<ResponseAction> {
    loop {
        let Some(head) = read_until_delimiter(upstream, b"\r\n\r\n", MAX_REQUEST_HEAD, || Ok(()))?
        else {
            return Ok(ResponseAction::Close);
        };
        let response = parse_response_head(&head).ok_or(io::ErrorKind::InvalidData)?;
        client.write_all(&head)?;
        if response.status == 101 {
            return Ok(if upgrade_request {
                ResponseAction::Upgrade
            } else {
                ResponseAction::Close
            });
        }
        if (100..200).contains(&response.status) {
            continue;
        }

        let no_body = head_request || matches!(response.status, 204 | 304);
        if !no_body {
            if response.chunked {
                relay_chunked(upstream, client)?;
            } else if let Some(content_length) = response.content_length {
                copy_exact(upstream, client, content_length)?;
            } else {
                io::copy(upstream, client)?;
                return Ok(ResponseAction::Close);
            }
        }
        return Ok(if response.connection_close {
            ResponseAction::Close
        } else {
            ResponseAction::NextRequest
        });
    }
}

struct ResponseHead {
    status: u16,
    content_length: Option<u64>,
    chunked: bool,
    connection_close: bool,
}

fn parse_response_head(head: &[u8]) -> Option<ResponseHead> {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut response = httparse::Response::new(&mut headers);
    let httparse::Status::Complete(parsed_len) = response.parse(head).ok()? else {
        return None;
    };
    if parsed_len != head.len() {
        return None;
    }
    let status = response.code?;
    let mut content_length = parse_content_length(response.headers)?;
    let mut chunked = false;
    let mut transfer_encoded = false;
    let mut connection_close = response.version == Some(0);
    for header in response.headers.iter() {
        if header.name.eq_ignore_ascii_case("Transfer-Encoding") {
            transfer_encoded = true;
            chunked |= has_chunked_token(header.value);
        }
        if header.name.eq_ignore_ascii_case("Connection") {
            for token in header_tokens(header.value) {
                if token.eq_ignore_ascii_case(b"close") {
                    connection_close = true;
                } else if response.version == Some(0) && token.eq_ignore_ascii_case(b"keep-alive") {
                    connection_close = false;
                }
            }
        }
    }
    if transfer_encoded {
        content_length = None;
    }
    Some(ResponseHead {
        status,
        content_length,
        chunked,
        connection_close,
    })
}

fn relay_chunked(reader: &mut impl BufRead, writer: &mut impl Write) -> io::Result<()> {
    loop {
        let line = read_crlf_line(reader, MAX_CHUNK_LINE)?;
        writer.write_all(&line)?;
        let size = line
            .strip_suffix(b"\r\n")
            .and_then(|line| line.split(|byte| *byte == b';').next())
            .and_then(|size| std::str::from_utf8(size.trim_ascii()).ok())
            .and_then(|size| u64::from_str_radix(size, 16).ok())
            .ok_or(io::ErrorKind::InvalidData)?;
        if size == 0 {
            loop {
                let trailer = read_crlf_line(reader, MAX_REQUEST_HEAD)?;
                writer.write_all(&trailer)?;
                if trailer == b"\r\n" {
                    return Ok(());
                }
            }
        }
        copy_exact(reader, writer, size)?;
        let mut ending = [0_u8; 2];
        reader.read_exact(&mut ending)?;
        if ending != *b"\r\n" {
            return Err(io::ErrorKind::InvalidData.into());
        }
        writer.write_all(&ending)?;
    }
}

fn read_crlf_line(reader: &mut impl BufRead, limit: usize) -> io::Result<Vec<u8>> {
    let line = read_until_delimiter(reader, b"\r\n", limit, || Ok(()))?
        .filter(|line| line.ends_with(b"\r\n"))
        .ok_or(io::ErrorKind::UnexpectedEof)?;
    Ok(line)
}

fn copy_exact(reader: &mut impl Read, writer: &mut impl Write, length: u64) -> io::Result<()> {
    if io::copy(&mut reader.take(length), writer)? == length {
        Ok(())
    } else {
        Err(io::ErrorKind::UnexpectedEof.into())
    }
}

fn splice_buffered(
    mut client_read: impl Read + Send + 'static,
    mut upstream_read: impl Read,
    mut client_write: TcpStream,
    mut upstream_write: TcpStream,
) {
    std::thread::spawn(move || {
        let _ = io::copy(&mut client_read, &mut upstream_write);
        let _ = upstream_write.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut upstream_read, &mut client_write);
    let _ = client_write.shutdown(Shutdown::Write);
}

fn read_until_delimiter(
    reader: &mut impl BufRead,
    delimiter: &[u8],
    limit: usize,
    mut before_fill: impl FnMut() -> io::Result<()>,
) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    loop {
        before_fill()?;
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok((!bytes.is_empty()).then_some(bytes));
        }
        let mut consumed = 0;
        for byte in available {
            if bytes.len() == limit {
                return Err(io::ErrorKind::InvalidData.into());
            }
            bytes.push(*byte);
            consumed += 1;
            if bytes.ends_with(delimiter) {
                reader.consume(consumed);
                return Ok(Some(bytes));
            }
        }
        reader.consume(consumed);
    }
}

fn parse_content_length(headers: &[httparse::Header<'_>]) -> Option<Option<u64>> {
    let mut content_length = None;
    for header in headers {
        if !header.name.eq_ignore_ascii_case("Content-Length") {
            continue;
        }
        let value = std::str::from_utf8(header.value.trim_ascii())
            .ok()?
            .parse::<u64>()
            .ok()?;
        if content_length.is_some_and(|existing| existing != value) {
            return None;
        }
        content_length = Some(value);
    }
    Some(content_length)
}

fn has_chunked_token(value: &[u8]) -> bool {
    header_tokens(value).any(|token| token.eq_ignore_ascii_case(b"chunked"))
}

fn rewrite_request_head(head: &[u8], auth: &RequestAuth) -> RequestAction {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut request = httparse::Request::new(&mut headers);
    let Ok(httparse::Status::Complete(parsed_len)) = request.parse(head) else {
        return RequestAction::Close;
    };
    if parsed_len != head.len() {
        return RequestAction::Close;
    }
    let (Some(method), Some(path), Some(version)) = (request.method, request.path, request.version)
    else {
        return RequestAction::Close;
    };
    if !auth.sign_in.allows(request.headers) {
        return RequestAction::Unauthorized;
    }
    let Some(content_length) = parse_content_length(request.headers) else {
        return RequestAction::Close;
    };
    if request
        .headers
        .iter()
        .any(|header| header.name.eq_ignore_ascii_case("Transfer-Encoding"))
    {
        return RequestAction::Close;
    }
    let mut upgrade = false;
    let mut rewritten = Vec::with_capacity(head.len() + auth.upstream_authorization.len() + 24);
    let _ = write!(rewritten, "{method} {path} HTTP/1.{version}\r\n");
    for header in request.headers.iter() {
        if header.name.eq_ignore_ascii_case("Authorization") {
            continue;
        }
        if header.name.eq_ignore_ascii_case("Upgrade")
            && header.value.trim_ascii().eq_ignore_ascii_case(b"websocket")
        {
            upgrade = true;
        }
        let _ = write!(rewritten, "{}: ", header.name);
        rewritten.extend_from_slice(header.value);
        rewritten.extend_from_slice(b"\r\n");
    }
    let _ = write!(
        rewritten,
        "Authorization: {}\r\n\r\n",
        auth.upstream_authorization
    );
    RequestAction::Forward {
        head: rewritten,
        content_length: content_length.unwrap_or(0),
        head_request: method.eq_ignore_ascii_case("HEAD"),
        upgrade,
    }
}

fn header_tokens(value: &[u8]) -> impl Iterator<Item = &[u8]> {
    value.split(|byte| *byte == b',').map(<[u8]>::trim_ascii)
}

#[cfg(test)]
mod tests;
