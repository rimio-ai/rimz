use std::sync::mpsc;

use super::*;

fn parse(value: &str) -> Cidr {
    Cidr::parse(value).expect("valid CIDR")
}

fn trusted_auth(allowed_users: &[&str]) -> RequestAuth {
    RequestAuth {
        upstream_authorization: "Basic cmltejphYmNk".to_owned(),
        sign_in: SignIn::TrustedHeader {
            header: "X-Forwarded-User".to_owned(),
            allowed_users: allowed_users
                .iter()
                .map(|user| (*user).to_owned())
                .collect(),
        },
    }
}

fn basic_auth(tokens: &[WebCredential]) -> RequestAuth {
    RequestAuth {
        upstream_authorization: "Basic upstream".to_owned(),
        sign_in: SignIn::Tokens(tokens.to_vec()),
    }
}

fn open_auth() -> RequestAuth {
    RequestAuth {
        upstream_authorization: "Basic cmltejphYmNk".to_owned(),
        sign_in: SignIn::Open,
    }
}

fn read_request_head(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    read_until_delimiter(reader, b"\r\n\r\n", MAX_REQUEST_HEAD, || Ok(()))
}

fn rewrite_trusted(head: &[u8]) -> RequestAction {
    rewrite_request_head(head, &trusted_auth(&[]))
}

#[test]
fn cidrs_match_their_address_family_and_prefix() {
    assert!(parse("10.20.0.0/16").contains("10.20.4.5".parse().expect("IP")));
    assert!(!parse("10.20.0.0/16").contains("10.21.4.5".parse().expect("IP")));
    assert!(parse("fd00::/8").contains("fd12::1".parse().expect("IP")));
    assert!(!parse("fd00::/8").contains("fe80::1".parse().expect("IP")));
    assert!(!parse("10.0.0.0/8").contains("::ffff:10.0.0.1".parse().expect("IP")));
}

#[test]
fn bare_ips_and_zero_prefixes_parse() {
    assert!(parse("192.0.2.4").contains("192.0.2.4".parse().expect("IP")));
    assert!(!parse("192.0.2.4").contains("192.0.2.5".parse().expect("IP")));
    assert!(parse("2001:db8::1").contains("2001:db8::1".parse().expect("IP")));
    assert!(parse("0.0.0.0/0").contains("203.0.113.2".parse().expect("IP")));
    assert!(parse("::/0").contains("2001:db8::2".parse().expect("IP")));
}

#[test]
fn invalid_cidrs_return_typed_errors() {
    for value in ["", "10.0.0.0/33", "2001:db8::/129", "10.0.0.0/nope"] {
        assert!(matches!(
            Cidr::parse(value),
            Err(WebErr::InvalidTrustedProxy { value: actual, .. }) if actual == value
        ));
    }
}

#[test]
fn public_basic_admission_preserves_each_modes_reach() {
    let peer = "192.0.2.1".parse().expect("IP");
    assert!(public_peer_allowed(peer, &[], false));
    assert!(!public_peer_allowed(peer, &[], true));
    assert!(!public_peer_allowed(peer, &[parse("10.0.0.0/8")], false));
    assert!(public_peer_allowed(peer, &[parse("192.0.2.0/24")], false));
    assert!(!peer_allowed(peer, &[]), "tunnel stays loopback-only");
    assert!(
        !basic_authenticated(&[], &[]),
        "admitted peers still need a token"
    );
    assert_eq!(
        rewrite_request_head(b"GET / HTTP/1.1\r\nHost: local\r\n\r\n", &basic_auth(&[])),
        RequestAction::Unauthorized
    );
}

#[test]
fn basic_auth_requires_one_header_and_a_matching_named_token() {
    let tokens = [WebCredential {
        username: "alice".to_owned(),
        secret: "secret".to_owned(),
    }];
    let valid = httparse::Header {
        name: "Authorization",
        value: b"Basic YWxpY2U6c2VjcmV0",
    };
    assert!(basic_authenticated(&[valid], &tokens));
    assert!(basic_authenticated(
        &[httparse::Header {
            name: "Authorization",
            value: b"Basic   YWxpY2U6c2VjcmV0",
        }],
        &tokens
    ));
    let RequestAction::Forward { head, .. } = rewrite_request_head(
        b"GET / HTTP/1.1\r\nAuthorization: Basic YWxpY2U6c2VjcmV0\r\n\r\n",
        &basic_auth(&tokens),
    ) else {
        panic!("valid token forwards");
    };
    let head = String::from_utf8(head).expect("request");
    assert!(head.contains("Authorization: Basic upstream\r\n"));
    assert!(!head.contains("YWxpY2U6c2VjcmV0"));
    assert!(!basic_authenticated(&[], &tokens));
    assert!(!basic_authenticated(&[valid, valid], &tokens));
    for value in [
        b"Basic YWxpY2U6YmFk".as_slice(),
        b"Bearer YWxpY2U6c2VjcmV0",
        b"Basic %%%",
        b"Basic Ym9iOnNlY3JldA==",
    ] {
        assert!(!basic_authenticated(
            &[httparse::Header {
                name: "authorization",
                value
            }],
            &tokens
        ));
    }
}

#[test]
fn peers_require_a_match_except_for_loopback() {
    let allow = [parse("10.0.0.0/8")];
    assert!(peer_allowed("10.2.3.4".parse().expect("IP"), &allow));
    assert!(!peer_allowed("192.0.2.1".parse().expect("IP"), &allow));
    assert!(peer_allowed("127.0.0.1".parse().expect("IP"), &[]));
    assert!(peer_allowed("::1".parse().expect("IP"), &[]));
    assert!(peer_allowed("::ffff:127.0.0.1".parse().expect("IP"), &[]));
    assert!(peer_allowed("::ffff:10.2.3.4".parse().expect("IP"), &allow));
}

#[test]
fn trusted_header_rewrites_authorization_and_rejects_missing_or_chunked() {
    let RequestAction::Forward {
        head,
        content_length,
        head_request,
        upgrade,
    } = rewrite_trusted(
        b"POST /x HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\nAuthorization: Bearer attacker\r\nContent-Length: 4\r\n\r\n",
    ) else {
        panic!("trusted request forwards");
    };
    let head = String::from_utf8(head).expect("rewritten head");
    assert!(head.contains("Authorization: Basic cmltejphYmNk\r\n"));
    assert!(!head.contains("Bearer attacker"));
    assert_eq!(content_length, 4);
    assert!(!head_request);
    assert!(!upgrade);

    assert_eq!(
        rewrite_trusted(b"GET / HTTP/1.1\r\nHost: local\r\n\r\n"),
        RequestAction::Unauthorized
    );
    assert_eq!(
        rewrite_trusted(
            b"POST / HTTP/1.1\r\nX-Forwarded-User: alice\r\nTransfer-Encoding: chunked\r\n\r\n",
        ),
        RequestAction::Close
    );
}

#[test]
fn request_with_any_transfer_encoding_closes_without_connecting_upstream() {
    use std::sync::atomic::{AtomicBool, Ordering};

    for request in [
        b"POST / HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\nTransfer-Encoding: gzip\r\n\r\n"
            .as_slice(),
        b"POST / HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\nTransfer-Encoding: gzip\r\nContent-Length: 4\r\n\r\n",
        b"POST / HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\nTransfer-Encoding: identity\r\n\r\n",
        b"POST / HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\ntransfer-encoding: \r\n\r\n",
        b"POST / HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\nTransfer-Encoding: chunked\r\n\r\n",
    ] {
        assert_eq!(
            rewrite_trusted(request),
            RequestAction::Close,
            "trusted auth must reject {:?}",
            String::from_utf8_lossy(request)
        );
        assert_eq!(
            rewrite_request_head(request, &open_auth()),
            RequestAction::Close,
            "tunnel relay must reject {:?}",
            String::from_utf8_lossy(request)
        );
    }

    let (mut client, gate_client) = tcp_pair();
    let connected = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&connected);
    let gate = spawn_trusted_relay(gate_client, move || {
        connected.store(true, Ordering::SeqCst);
        let (upstream, _peer) = tcp_pair();
        Ok(upstream)
    });
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    client
        .write_all(
            b"POST /x HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\nTransfer-Encoding: gzip\r\nContent-Length: 4\r\n\r\nbody",
        )
        .expect("write transfer-encoded request");
    client.shutdown(Shutdown::Write).expect("shutdown write");
    let mut response = String::new();
    client
        .read_to_string(&mut response)
        .expect("read closed transfer-encoded request");
    gate.join().expect("gate");
    assert_eq!(response, "");
    assert!(
        !observed.load(Ordering::SeqCst),
        "non-chunked Transfer-Encoding must close before connecting upstream"
    );
}

#[test]
fn trusted_header_enforces_the_user_allowlist_and_single_occurrence() {
    let allowlisted = trusted_auth(&["alice"]);

    assert!(matches!(
        rewrite_request_head(
            b"GET / HTTP/1.1\r\nX-Forwarded-User:  alice \t\r\n\r\n",
            &allowlisted,
        ),
        RequestAction::Forward { .. }
    ));
    assert_eq!(
        rewrite_request_head(
            b"GET / HTTP/1.1\r\nX-Forwarded-User: Alice\r\n\r\n",
            &allowlisted,
        ),
        RequestAction::Unauthorized
    );

    for auth in [trusted_auth(&[]), allowlisted] {
        assert_eq!(
            rewrite_request_head(
                b"GET / HTTP/1.1\r\nX-Forwarded-User: alice\r\nX-Forwarded-User: alice\r\n\r\n",
                &auth,
            ),
            RequestAction::Unauthorized
        );
    }
}

#[test]
fn tunnel_relay_replaces_client_authorization_without_a_trusted_header() {
    let RequestAction::Forward { head, .. } = rewrite_request_head(
        b"GET / HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\nX-Forwarded-User: alice\r\nAuthorization: Bearer attacker\r\n\r\n",
        &open_auth(),
    ) else {
        panic!("tunnel request forwards");
    };
    let head = String::from_utf8(head).expect("rewritten head");
    assert!(head.contains("Authorization: Basic cmltejphYmNk\r\n"));
    assert!(!head.contains("Bearer attacker"));
}

#[test]
fn chunked_response_framing_is_relayed_without_rewriting() {
    let chunked = b"4\r\nWiki\r\n5;kind=test\r\npedia\r\n0\r\nTrailer: yes\r\n\r\n";
    let mut input = BufReader::new(std::io::Cursor::new(
        [chunked.as_slice(), b"next-response"].concat(),
    ));
    let mut output = Vec::new();

    relay_chunked(&mut input, &mut output).expect("relay chunked body");

    assert_eq!(output, chunked);
    let mut remaining = String::new();
    input
        .read_to_string(&mut remaining)
        .expect("read remaining response");
    assert_eq!(remaining, "next-response");
}

#[test]
fn idle_client_times_out_without_connecting_upstream() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (mut client, gate_client) = tcp_pair();
    let connected = Arc::new(AtomicBool::new(false));
    let observed = connected.clone();
    let gate = std::thread::spawn(move || {
        relay_authorized(
            gate_client,
            || {
                connected.store(true, Ordering::SeqCst);
                let (upstream, _peer) = tcp_pair();
                Ok(upstream)
            },
            &basic_auth(&[]),
            HeadLimits {
                deadline: Duration::from_millis(30),
                slot: None,
            },
        );
    });
    client
        .set_read_timeout(Some(Duration::from_secs(1)))
        .expect("timeout");
    let result = client.read(&mut [0]);
    client.shutdown(Shutdown::Both).expect("close");
    gate.join().expect("gate");
    assert!(
        matches!(result, Ok(0)),
        "idle client must close on head timeout: {result:?}"
    );
    assert!(
        !observed.load(Ordering::SeqCst),
        "idle client must not connect upstream"
    );
}

#[test]
fn dripping_client_closes_at_the_whole_head_deadline() {
    let (mut client, gate_client) = tcp_pair();
    let gate = std::thread::spawn(move || {
        relay_authorized(
            gate_client,
            || panic!("a head that never completes must not connect upstream"),
            &basic_auth(&[]),
            HeadLimits {
                deadline: Duration::from_millis(100),
                slot: None,
            },
        );
    });
    let mut dripper = client.try_clone().expect("clone client");
    let drip = std::thread::spawn(move || {
        for byte in b"GET / HTTP/1.1\r\nX-Pad: "
            .iter()
            .chain(std::iter::repeat(&b'a'))
        {
            if dripper.write_all(&[*byte]).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    let started = Instant::now();
    let result = client.read(&mut [0]);
    let elapsed = started.elapsed();
    gate.join().expect("gate");
    drip.join().expect("drip");
    let gate_reset_with_unread_drip_byte =
        || matches!(&result, Err(e) if e.kind() == io::ErrorKind::ConnectionReset);
    assert!(
        matches!(&result, Ok(0)) || gate_reset_with_unread_drip_byte(),
        "dripping client must close at the head deadline: {result:?}"
    );
    assert!(elapsed < Duration::from_secs(1), "closed after {elapsed:?}");
}

#[test]
fn unauthenticated_slots_cap_until_released() {
    let slots = UnauthenticatedSlots::new(2);
    let first = slots.acquire().expect("first slot");
    let _second = slots.acquire().expect("second slot");
    assert!(slots.acquire().is_none(), "a third peer is refused");
    drop(first);
    assert!(slots.acquire().is_some(), "a released slot is reusable");
}

#[test]
fn authorized_request_releases_its_unauthenticated_slot() {
    let slots = UnauthenticatedSlots::new(1);
    let tokens = [WebCredential {
        username: "alice".to_owned(),
        secret: "secret".to_owned(),
    }];
    let (mut client, gate_client) = tcp_pair();
    let (gate_upstream, mut upstream) = tcp_pair();
    let slot = slots.acquire().expect("slot");
    let gate = std::thread::spawn(move || {
        let mut gate_upstream = Some(gate_upstream);
        relay_authorized(
            gate_client,
            || {
                gate_upstream
                    .take()
                    .ok_or(io::ErrorKind::NotConnected.into())
            },
            &basic_auth(&tokens),
            HeadLimits {
                deadline: Duration::from_secs(30),
                slot: Some(slot),
            },
        );
    });
    client
        .write_all(b"GET / HTTP/1.1\r\nAuthorization: Basic YWxpY2U6c2VjcmV0\r\n\r\n")
        .expect("write request");
    let mut reader = BufReader::new(upstream.try_clone().expect("clone upstream"));
    read_request_head(&mut reader)
        .expect("read forwarded head")
        .expect("forwarded head");
    assert!(
        slots.acquire().is_some(),
        "an authorized connection frees its slot while it stays open"
    );
    upstream
        .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
        .expect("write response");
    client.shutdown(Shutdown::Both).expect("close client");
    gate.join().expect("gate");
}

#[test]
fn unauthorized_client_does_not_connect_upstream() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (mut client, gate_client) = tcp_pair();
    let connected = Arc::new(AtomicBool::new(false));
    let observed = connected.clone();
    let gate = std::thread::spawn(move || {
        relay_authorized(
            gate_client,
            || {
                connected.store(true, Ordering::SeqCst);
                let (upstream, _peer) = tcp_pair();
                Ok(upstream)
            },
            &basic_auth(&[]),
            HeadLimits {
                deadline: Duration::from_millis(30),
                slot: None,
            },
        );
    });
    client
        .write_all(b"GET / HTTP/1.1\r\n\r\n")
        .expect("request");
    let mut response = String::new();
    client.read_to_string(&mut response).expect("response");
    gate.join().expect("gate");
    assert!(response.starts_with("HTTP/1.1 401"));
    assert!(
        !observed.load(Ordering::SeqCst),
        "unauthorized client must not connect upstream"
    );
}

#[test]
fn missing_trusted_header_returns_unauthorized() {
    let (mut client, gate_client) = tcp_pair();
    let (gate_upstream, upstream) = tcp_pair();
    let gate = std::thread::spawn(move || {
        relay_authorized(
            gate_client,
            || gate_upstream.try_clone(),
            &trusted_auth(&[]),
            HeadLimits {
                deadline: Duration::from_secs(30),
                slot: None,
            },
        );
    });
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: local\r\n\r\n")
        .expect("write unauthenticated request");
    client
        .shutdown(Shutdown::Write)
        .expect("finish unauthenticated request");
    let mut response = String::new();
    client
        .read_to_string(&mut response)
        .expect("read unauthorized response");
    assert_eq!(response, String::from_utf8_lossy(UNAUTHORIZED));
    gate.join().expect("gate thread");
    drop(upstream);
}

#[test]
fn keep_alive_requests_are_each_rewritten() {
    let (mut client, gate_client) = tcp_pair();
    let (gate_upstream, mut upstream) = tcp_pair();
    let gate = std::thread::spawn(move || {
        relay_authorized(
            gate_client,
            || gate_upstream.try_clone(),
            &trusted_auth(&[]),
            HeadLimits {
                deadline: Duration::from_secs(30),
                slot: None,
            },
        );
    });
    let upstream_thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(upstream.try_clone().expect("clone upstream"));
        for path in ["/one", "/two"] {
            let head = read_request_head(&mut reader)
                .expect("read request")
                .expect("request head");
            let text = String::from_utf8(head).expect("request text");
            assert!(
                text.starts_with(&format!("GET {path} HTTP/1.1\r\n")),
                "{text}"
            );
            assert!(
                text.contains("Authorization: Basic cmltejphYmNk\r\n"),
                "{text}"
            );
            upstream
                .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                .expect("write response");
        }
    });
    let mut reader = BufReader::new(client.try_clone().expect("clone client"));
    for path in ["/one", "/two"] {
        write!(
            client,
            "GET {path} HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\n\r\n"
        )
        .expect("write request");
        let response = read_request_head(&mut reader)
            .expect("read response")
            .expect("response head");
        assert!(response.starts_with(b"HTTP/1.1 204 No Content"));
    }
    client.shutdown(Shutdown::Both).expect("close client");
    upstream_thread.join().expect("upstream thread");
    gate.join().expect("gate thread");
}

#[test]
fn tunnel_relay_rewrites_each_keep_alive_request() {
    let (mut client, gate_client) = tcp_pair();
    let (gate_upstream, mut upstream) = tcp_pair();
    let gate = std::thread::spawn(move || {
        relay_authorized(
            gate_client,
            || gate_upstream.try_clone(),
            &open_auth(),
            HeadLimits {
                deadline: Duration::from_secs(30),
                slot: None,
            },
        );
    });
    let upstream_thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(upstream.try_clone().expect("clone upstream"));
        for path in ["/one", "/two"] {
            let head = read_request_head(&mut reader)
                .expect("read request")
                .expect("request head");
            let text = String::from_utf8(head).expect("request text");
            assert!(text.starts_with(&format!("GET {path} HTTP/1.1\r\n")));
            assert!(text.contains("Authorization: Basic cmltejphYmNk\r\n"));
            upstream
                .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                .expect("write response");
        }
    });
    let mut reader = BufReader::new(client.try_clone().expect("clone client"));
    for path in ["/one", "/two"] {
        write!(client, "GET {path} HTTP/1.1\r\nHost: local\r\n\r\n").expect("write request");
        let response = read_request_head(&mut reader)
            .expect("read response")
            .expect("response head");
        assert!(response.starts_with(b"HTTP/1.1 204 No Content"));
    }
    client.shutdown(Shutdown::Both).expect("close client");
    upstream_thread.join().expect("upstream thread");
    gate.join().expect("gate thread");
}

#[test]
fn rejected_websocket_upgrade_keeps_rewriting_requests() {
    let (mut client, gate_client) = tcp_pair();
    let (gate_upstream, mut upstream) = tcp_pair();
    let gate = std::thread::spawn(move || {
        relay_authorized(
            gate_client,
            || gate_upstream.try_clone(),
            &trusted_auth(&[]),
            HeadLimits {
                deadline: Duration::from_secs(30),
                slot: None,
            },
        );
    });
    let upstream_thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(upstream.try_clone().expect("clone upstream"));
        let upgrade = read_request_head(&mut reader)
            .expect("read upgrade request")
            .expect("upgrade request");
        assert!(
            upgrade
                .windows(b"Upgrade: websocket".len())
                .any(|bytes| bytes == b"Upgrade: websocket")
        );
        upstream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .expect("reject upgrade");
        let second = read_request_head(&mut reader)
            .expect("read second request")
            .expect("second request");
        let second = String::from_utf8(second).expect("second request text");
        assert!(second.starts_with("GET /two HTTP/1.1\r\n"), "{second}");
        assert!(
            second.contains("Authorization: Basic cmltejphYmNk\r\n"),
            "{second}"
        );
        upstream
            .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
            .expect("write second response");
    });
    let mut reader = BufReader::new(client.try_clone().expect("clone client"));
    client
        .write_all(b"GET /ws HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n")
        .expect("write upgrade request");
    let rejected = read_request_head(&mut reader)
        .expect("read rejected upgrade")
        .expect("rejected upgrade response");
    assert!(rejected.starts_with(b"HTTP/1.1 200 OK"));
    client
        .write_all(b"GET /two HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\n\r\n")
        .expect("write second request");
    let response = read_request_head(&mut reader)
        .expect("read second response")
        .expect("second response");
    assert!(response.starts_with(b"HTTP/1.1 204 No Content"));
    client.shutdown(Shutdown::Both).expect("close client");
    upstream_thread.join().expect("upstream thread");
    gate.join().expect("gate thread");
}

#[test]
fn safari_websocket_without_authorization_is_injected_and_spliced() {
    let (mut client, gate_client) = tcp_pair();
    let (gate_upstream, mut upstream) = tcp_pair();
    let (sent, received) = mpsc::channel();
    let gate = std::thread::spawn(move || {
        relay_authorized(
            gate_client,
            || gate_upstream.try_clone(),
            &open_auth(),
            HeadLimits {
                deadline: Duration::from_secs(30),
                slot: None,
            },
        );
    });
    let upstream_thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(upstream.try_clone().expect("clone upstream"));
        let head = read_request_head(&mut reader)
            .expect("read upgrade")
            .expect("upgrade head");
        let head = String::from_utf8(head).expect("upgrade text");
        assert!(head.contains("Upgrade: websocket\r\n"), "{head}");
        assert!(
            head.contains("Authorization: Basic cmltejphYmNk\r\n"),
            "{head}"
        );
        upstream
            .write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\nserver-frame")
            .expect("write upgrade response");
        let mut raw = [0_u8; 12];
        reader.read_exact(&mut raw).expect("read raw client frame");
        sent.send(raw).expect("report raw frame");
    });
    client
        .write_all(b"GET /ws HTTP/1.1\r\nHost: local\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\nclient-frame")
        .expect("write upgrade");
    assert_eq!(received.recv().expect("raw client frame"), *b"client-frame");
    client
        .shutdown(Shutdown::Write)
        .expect("finish client frames");
    let mut response = String::new();
    client
        .read_to_string(&mut response)
        .expect("read raw response");
    assert!(response.ends_with("server-frame"), "{response:?}");
    upstream_thread.join().expect("upstream thread");
    gate.join().expect("gate thread");
}

fn tcp_pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind pair listener");
    let address = listener.local_addr().expect("pair address");
    let first = TcpStream::connect(address).expect("connect pair");
    let (second, _) = listener.accept().expect("accept pair");
    (first, second)
}

fn spawn_trusted_relay<F>(
    gate_client: TcpStream,
    connect_upstream: F,
) -> std::thread::JoinHandle<()>
where
    F: FnMut() -> io::Result<TcpStream> + Send + 'static,
{
    std::thread::spawn(move || {
        relay_authorized(
            gate_client,
            connect_upstream,
            &trusted_auth(&[]),
            HeadLimits {
                deadline: Duration::from_secs(30),
                slot: None,
            },
        );
    })
}

#[test]
fn gate_enforces_content_length_and_partial_chunk_line_framing() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let (mut client, gate_client) = tcp_pair();
    let connected = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&connected);
    let gate = spawn_trusted_relay(gate_client, move || {
        connected.store(true, Ordering::SeqCst);
        let (upstream, _peer) = tcp_pair();
        Ok(upstream)
    });
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    client
        .write_all(
            b"POST /x HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\nContent-Length: 4\r\nContent-Length: 5\r\n\r\nbody",
        )
        .expect("write conflicting request");
    client.shutdown(Shutdown::Write).expect("shutdown write");
    let mut response = String::new();
    client
        .read_to_string(&mut response)
        .expect("read closed conflicting request");
    gate.join().expect("gate");
    assert_eq!(response, "");
    assert!(
        !observed.load(Ordering::SeqCst),
        "conflicting request Content-Length must close before connecting upstream"
    );

    let (mut client, gate_client) = tcp_pair();
    let (gate_upstream, mut upstream) = tcp_pair();
    let gate = spawn_trusted_relay(gate_client, move || gate_upstream.try_clone());
    let upstream_thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(upstream.try_clone().expect("clone upstream"));
        let head = read_request_head(&mut reader)
            .expect("read request head")
            .expect("request head");
        let mut body = [0_u8; 4];
        reader.read_exact(&mut body).expect("read request body");
        upstream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .expect("write response");
        (String::from_utf8(head).expect("request UTF-8"), body)
    });
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    client
        .write_all(
            b"POST /x HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\nContent-Length: 4\r\nContent-Length:  4 \r\n\r\nbody",
        )
        .expect("write duplicate-length request");
    client.shutdown(Shutdown::Write).expect("shutdown write");
    let mut response = String::new();
    client
        .read_to_string(&mut response)
        .expect("read duplicate-length response");
    let (forwarded_head, forwarded_body) = upstream_thread.join().expect("upstream");
    gate.join().expect("gate");
    assert_eq!(
        response,
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
    );
    assert!(
        forwarded_head.starts_with("POST /x HTTP/1.1\r\n"),
        "{forwarded_head}"
    );
    assert!(
        forwarded_head.contains("Authorization: Basic cmltejphYmNk\r\n"),
        "{forwarded_head}"
    );
    assert_eq!(&forwarded_body, b"body");

    let (mut client, gate_client) = tcp_pair();
    let (gate_upstream, mut upstream) = tcp_pair();
    let gate = spawn_trusted_relay(gate_client, move || gate_upstream.try_clone());
    let upstream_thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(upstream.try_clone().expect("clone upstream"));
        read_request_head(&mut reader)
            .expect("read request")
            .expect("request head");
        upstream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Length: 5\r\n\r\nbody")
            .expect("write conflicting response");
    });
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\n\r\n")
        .expect("write request");
    client.shutdown(Shutdown::Write).expect("shutdown write");
    let mut response = String::new();
    client
        .read_to_string(&mut response)
        .expect("read closed conflicting response");
    upstream_thread.join().expect("upstream");
    gate.join().expect("gate");
    assert_eq!(response, "");

    let (mut client, gate_client) = tcp_pair();
    let (gate_upstream, mut upstream) = tcp_pair();
    let gate = spawn_trusted_relay(gate_client, move || gate_upstream.try_clone());
    let upstream_thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(upstream.try_clone().expect("clone upstream"));
        read_request_head(&mut reader)
            .expect("read request")
            .expect("request head");
        upstream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Length:  4 \r\nConnection: close\r\n\r\nbody",
            )
            .expect("write duplicate response");
    });
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\n\r\n")
        .expect("write request");
    client.shutdown(Shutdown::Write).expect("shutdown write");
    let mut response = String::new();
    client
        .read_to_string(&mut response)
        .expect("read duplicate response");
    upstream_thread.join().expect("upstream");
    gate.join().expect("gate");
    assert_eq!(
        response,
        "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Length:  4 \r\nConnection: close\r\n\r\nbody"
    );

    let (mut client, gate_client) = tcp_pair();
    let (gate_upstream, mut upstream) = tcp_pair();
    let gate = spawn_trusted_relay(gate_client, move || gate_upstream.try_clone());
    let upstream_thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(upstream.try_clone().expect("clone upstream"));
        read_request_head(&mut reader)
            .expect("read request")
            .expect("request head");
        upstream
            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5;cut")
            .expect("write truncated chunked response");
    });
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: local\r\nX-Forwarded-User: alice\r\n\r\n")
        .expect("write request");
    client.shutdown(Shutdown::Write).expect("shutdown write");
    let mut response = String::new();
    client
        .read_to_string(&mut response)
        .expect("read truncated chunked response");
    upstream_thread.join().expect("upstream");
    gate.join().expect("gate");
    assert_eq!(
        response,
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n"
    );
}

#[test]
fn tunnel_relay_retarget_routes_next_connection_with_new_credential() {
    let accept_one = |listener: TcpListener, body: &'static str| {
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept upstream");
            let mut reader = BufReader::new(stream.try_clone().expect("clone upstream"));
            let head = read_request_head(&mut reader)
                .expect("read forwarded head")
                .expect("forwarded head");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("write upstream response");
            String::from_utf8(head).expect("forwarded head UTF-8")
        })
    };

    let relay_listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind relay");
    let relay_addr = relay_listener.local_addr().expect("relay addr");
    let first_listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind first upstream");
    let first_port = first_listener.local_addr().expect("first addr").port();
    let second_listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind second upstream");
    let second_port = second_listener.local_addr().expect("second addr").port();

    let cred = |secret: String| WebCredential {
        username: "rimz-upstream".to_owned(),
        secret,
    };
    let first_cred = cred("first".to_owned());
    let second_cred = cred("second".to_owned());
    let first_auth = "Basic cmltei11cHN0cmVhbTpmaXJzdA==";
    let second_auth = "Basic cmltei11cHN0cmVhbTpzZWNvbmQ=";

    let first_upstream = accept_one(first_listener, "first");
    let relay =
        TunnelRelay::spawn(relay_listener, first_port, &first_cred).expect("spawn tunnel relay");

    let mut first_client = TcpStream::connect(relay_addr).expect("connect first");
    first_client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    first_client
        .write_all(
            b"GET /one HTTP/1.1\r\nHost: local\r\nAuthorization: Bearer stale\r\nConnection: close\r\n\r\n",
        )
        .expect("write first request");
    first_client.shutdown(Shutdown::Write).expect("shutdown");
    let mut first_response = String::new();
    first_client
        .read_to_string(&mut first_response)
        .expect("read first response");
    assert_eq!(
        first_response,
        "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nfirst"
    );
    let first_head = first_upstream.join().expect("first upstream");
    assert!(
        first_head.starts_with("GET /one HTTP/1.1\r\n"),
        "{first_head}"
    );
    assert!(
        first_head.contains(&format!("Authorization: {first_auth}\r\n")),
        "{first_head}"
    );
    assert!(!first_head.contains("Bearer stale"), "{first_head}");

    relay.retarget(second_port, &second_cred);
    drop(relay);

    let second_upstream = accept_one(second_listener, "second");
    let mut second_client = TcpStream::connect(relay_addr).expect("connect second");
    second_client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    second_client
        .write_all(b"GET /two HTTP/1.1\r\nHost: local\r\nConnection: close\r\n\r\n")
        .expect("write second request");
    second_client.shutdown(Shutdown::Write).expect("shutdown");
    let mut second_response = String::new();
    second_client
        .read_to_string(&mut second_response)
        .expect("read second response");
    assert_eq!(
        second_response,
        "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecond"
    );
    let second_head = second_upstream.join().expect("second upstream");
    assert!(
        second_head.starts_with("GET /two HTTP/1.1\r\n"),
        "{second_head}"
    );
    assert!(
        second_head.contains(&format!("Authorization: {second_auth}\r\n")),
        "{second_head}"
    );
    assert!(!second_head.contains(first_auth), "{second_head}");
}

#[test]
fn accept_loop_survives_emfile_and_serves_connection_once_fds_free() {
    use std::os::fd::AsRawFd as _;

    if std::env::var_os("RIMZ_TEST_GATE_ACCEPT_EMFILE").is_none() {
        let output = std::process::Command::new(std::env::current_exe().expect("test exe"))
            .args([
                "--exact",
                "web::gate::tests::accept_loop_survives_emfile_and_serves_connection_once_fds_free",
                "--nocapture",
            ])
            .env("RIMZ_TEST_GATE_ACCEPT_EMFILE", "1")
            .output()
            .expect("run isolated EMFILE subprocess");
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    struct RestoreNofile {
        soft: nix::libc::rlim_t,
        hard: nix::libc::rlim_t,
    }

    impl Drop for RestoreNofile {
        fn drop(&mut self) {
            let _ = nix::sys::resource::setrlimit(
                nix::sys::resource::Resource::RLIMIT_NOFILE,
                self.soft,
                self.hard,
            );
        }
    }

    let gate_listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind gate");
    let gate_addr = gate_listener.local_addr().expect("gate addr");
    let upstream_listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind upstream");
    let upstream_addr = upstream_listener.local_addr().expect("upstream addr");

    let upstream_thread = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = upstream_listener.accept().expect("accept upstream");
            let mut reader = BufReader::new(stream.try_clone().expect("clone upstream"));
            read_request_head(&mut reader)
                .expect("read forwarded head")
                .expect("forwarded head");
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .expect("write upstream response");
        }
    });

    let auth = Arc::new(open_auth());
    let (exit_tx, exit_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = accept_loop(
            gate_listener,
            "accepting a test connection",
            |peer| peer_allowed(peer, &[]),
            || (upstream_addr, Arc::clone(&auth)),
        );
        let _ = exit_tx.send(result);
    });

    let mut warmup = TcpStream::connect(gate_addr).expect("connect warmup");
    warmup
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("warmup timeout");
    warmup
        .write_all(b"GET /warmup HTTP/1.1\r\nHost: local\r\nConnection: close\r\n\r\n")
        .expect("write warmup");
    let mut warmup_response = String::new();
    warmup
        .read_to_string(&mut warmup_response)
        .expect("read warmup");
    assert_eq!(
        warmup_response,
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
    );
    drop(warmup);

    let (soft, hard) =
        nix::sys::resource::getrlimit(nix::sys::resource::Resource::RLIMIT_NOFILE).expect("rlimit");
    let probe = std::fs::File::open("/dev/null").expect("probe fd");
    let target_soft = nix::libc::rlim_t::try_from(probe.as_raw_fd())
        .expect("non-negative fd")
        .saturating_add(16)
        .min(hard);
    drop(probe);

    let restore = RestoreNofile { soft, hard };
    nix::sys::resource::setrlimit(
        nix::sys::resource::Resource::RLIMIT_NOFILE,
        target_soft,
        hard,
    )
    .expect("lower RLIMIT_NOFILE");

    let mut fillers = Vec::new();
    loop {
        match std::fs::File::open("/dev/null") {
            Ok(file) => fillers.push(file),
            Err(err) if err.raw_os_error() == Some(nix::libc::EMFILE) => break,
            Err(err) => panic!("unexpected open error while filling fds: {err}"),
        }
    }
    assert!(!fillers.is_empty(), "expected at least one filler fd");
    let _ = fillers.pop();

    let queued = TcpStream::connect(gate_addr).expect("connect while accept hits EMFILE");
    let during_emfile = exit_rx.recv_timeout(Duration::from_millis(200));
    drop(queued);
    fillers.clear();
    drop(restore);

    assert!(
        matches!(during_emfile, Err(mpsc::RecvTimeoutError::Timeout)),
        "accept_loop must survive EMFILE instead of exiting: {during_emfile:?}"
    );

    let mut client = TcpStream::connect(gate_addr).expect("connect after EMFILE recovery");
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("client timeout");
    client
        .write_all(b"GET /after-emfile HTTP/1.1\r\nHost: local\r\nConnection: close\r\n\r\n")
        .expect("write request after EMFILE");
    let mut response = String::new();
    client
        .read_to_string(&mut response)
        .expect("read relayed response after EMFILE");
    assert_eq!(
        response,
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
    );
    upstream_thread.join().expect("upstream thread");
    assert!(
        matches!(exit_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "accept_loop should still be running"
    );
}

#[test]
fn classify_accept_error_distinguishes_transient_backoff_and_fatal() {
    for error in [
        io::Error::from(io::ErrorKind::Interrupted),
        io::Error::from(io::ErrorKind::ConnectionAborted),
        io::Error::from(io::ErrorKind::ConnectionReset),
        io::Error::from(io::ErrorKind::WouldBlock),
        io::Error::from_raw_os_error(nix::libc::EPROTO),
    ] {
        assert_eq!(
            classify_accept_error(&error),
            AcceptErrorAction::Retry,
            "{error:?}"
        );
    }

    let backoff_errors = [
        io::Error::from_raw_os_error(nix::libc::EMFILE),
        io::Error::from_raw_os_error(nix::libc::ENFILE),
        io::Error::from_raw_os_error(nix::libc::ENOBUFS),
        io::Error::from_raw_os_error(nix::libc::ENOMEM),
        io::Error::from(io::ErrorKind::OutOfMemory),
        io::Error::from_raw_os_error(nix::libc::ENETDOWN),
        io::Error::from_raw_os_error(nix::libc::ENOPROTOOPT),
        io::Error::from_raw_os_error(nix::libc::EHOSTDOWN),
        io::Error::from_raw_os_error(nix::libc::EHOSTUNREACH),
        io::Error::from_raw_os_error(nix::libc::EOPNOTSUPP),
        io::Error::from_raw_os_error(nix::libc::ENETUNREACH),
        io::Error::from_raw_os_error(nix::libc::EPERM),
        #[cfg(target_os = "linux")]
        io::Error::from_raw_os_error(nix::libc::ENONET),
    ];
    for error in backoff_errors {
        assert_eq!(
            classify_accept_error(&error),
            AcceptErrorAction::Backoff,
            "{error:?}"
        );
    }

    for error in [
        io::Error::from_raw_os_error(nix::libc::EBADF),
        io::Error::from_raw_os_error(nix::libc::EFAULT),
        io::Error::from_raw_os_error(nix::libc::EINVAL),
        io::Error::from_raw_os_error(nix::libc::ENOTSOCK),
    ] {
        assert_eq!(
            classify_accept_error(&error),
            AcceptErrorAction::Fatal,
            "{error:?}"
        );
    }
}
