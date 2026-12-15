use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FaultStubSpec {
    #[serde(default = "default_fault_status")]
    pub(crate) status: u16,
    #[serde(default)]
    pub(crate) retry_after_secs: Option<u64>,
    #[serde(default = "default_fail_count")]
    pub(crate) fail_count: usize,
    #[serde(default = "default_error_body")]
    pub(crate) error_body: String,
    #[serde(default = "default_response_text")]
    pub(crate) response_text: String,
    #[serde(default)]
    pub(crate) skip_body_contains: Vec<String>,
}

fn default_fault_status() -> u16 {
    503
}

fn default_fail_count() -> usize {
    1
}

fn default_error_body() -> String {
    r#"{"error":{"message":"Service temporarily overloaded","type":"server_error","code":"server_overloaded"}}"#
        .to_owned()
}

fn default_response_text() -> String {
    "OK".to_owned()
}

pub(crate) struct FaultStubServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    #[cfg(test)]
    faults_sent: Arc<AtomicUsize>,
    #[cfg(test)]
    successes_sent: Arc<AtomicUsize>,
    handle: Option<JoinHandle<()>>,
}

impl FaultStubServer {
    pub(crate) fn start(spec: FaultStubSpec) -> Result<Self> {
        let listener =
            TcpListener::bind(("127.0.0.1", 0)).context("binding capture fault stub listener")?;
        let addr = listener.local_addr().context("reading fault stub addr")?;
        let stop = Arc::new(AtomicBool::new(false));
        let faults_sent = Arc::new(AtomicUsize::new(0));
        let successes_sent = Arc::new(AtomicUsize::new(0));

        let thread_stop = Arc::clone(&stop);
        let thread_faults = Arc::clone(&faults_sent);
        let thread_successes = Arc::clone(&successes_sent);
        let shared_spec = Arc::new(spec);

        let handle = thread::Builder::new()
            .name("capture-fault-stub".to_owned())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if thread_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        continue;
                    };
                    let conn_spec = Arc::clone(&shared_spec);
                    let conn_faults = Arc::clone(&thread_faults);
                    let conn_successes = Arc::clone(&thread_successes);
                    let _ = thread::spawn(move || {
                        handle_connection(stream, &conn_spec, &conn_faults, &conn_successes);
                    });
                }
            })
            .context("spawning capture fault stub thread")?;

        Ok(Self {
            addr,
            stop,
            #[cfg(test)]
            faults_sent,
            #[cfg(test)]
            successes_sent,
            handle: Some(handle),
        })
    }

    pub(crate) fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    #[cfg(test)]
    pub(crate) fn faults_sent(&self) -> usize {
        self.faults_sent.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn successes_sent(&self) -> usize {
        self.successes_sent.load(Ordering::SeqCst)
    }
}

impl Drop for FaultStubServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(
    stream: TcpStream,
    spec: &FaultStubSpec,
    faults_sent: &AtomicUsize,
    successes_sent: &AtomicUsize,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let Some((method, body)) = read_http_request(stream) else {
        return;
    };
    if method != "POST" {
        let _ = writer.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        let _ = writer.flush();
        return;
    }
    let skipped = spec
        .skip_body_contains
        .iter()
        .any(|needle| !needle.is_empty() && body.contains(needle.as_str()));
    let should_fail = !skipped && try_claim_fault(faults_sent, spec.fail_count);
    if should_fail {
        let _ = write_fault_response(&mut writer, spec);
    } else {
        let seq = successes_sent.fetch_add(1, Ordering::SeqCst) + 1;
        let model = extract_model(&body).unwrap_or_else(|| "gpt-5.4-mini".to_owned());
        let _ = write_responses_sse(&mut writer, &model, &spec.response_text, seq);
    }
    let _ = writer.flush();
}

fn try_claim_fault(counter: &AtomicUsize, limit: usize) -> bool {
    let mut current = counter.load(Ordering::SeqCst);
    while current < limit {
        match counter.compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(observed) => current = observed,
        }
    }
    false
}

fn read_http_request(stream: TcpStream) -> Option<(String, String)> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).ok()? == 0 {
        return None;
    }
    let method = request_line
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).ok()?;
        if read == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let lower = name.trim().to_ascii_lowercase();
            let val = value.trim();
            if lower == "content-length" {
                content_length = val.parse::<usize>().ok();
            } else if lower == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }

    if chunked {
        let mut decoded = Vec::new();
        loop {
            let mut size_line = String::new();
            if reader.read_line(&mut size_line).ok()? == 0 {
                break;
            }
            let size_hex = size_line.split(';').next().unwrap_or("").trim();
            let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
                break;
            };
            if chunk_len == 0 {
                let mut trailer = String::new();
                let _ = reader.read_line(&mut trailer);
                break;
            }
            let mut buf = vec![0u8; chunk_len];
            reader.read_exact(&mut buf).ok()?;
            decoded.extend_from_slice(&buf);
            let mut crlf = [0u8; 2];
            let _ = reader.read_exact(&mut crlf);
        }
        return Some((method, String::from_utf8_lossy(&decoded).into_owned()));
    }

    if let Some(len) = content_length {
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).ok()?;
        return Some((method, String::from_utf8_lossy(&buf).into_owned()));
    }

    Some((method, String::new()))
}

fn extract_model(body: &str) -> Option<String> {
    serde_json::from_str::<Value>(body)
        .ok()?
        .get("model")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn status_reason(status: u16) -> &'static str {
    match status {
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        529 => "Overloaded",
        _ => "Error",
    }
}

fn write_fault_response(writer: &mut impl Write, spec: &FaultStubSpec) -> std::io::Result<()> {
    let body = spec.error_body.as_bytes();
    let reason = status_reason(spec.status);
    let mut header = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        spec.status,
        body.len()
    );
    if let Some(secs) = spec.retry_after_secs {
        header.push_str(&format!("Retry-After: {secs}\r\n"));
    }
    header.push_str("\r\n");
    writer.write_all(header.as_bytes())?;
    writer.write_all(body)
}

fn write_responses_sse(
    writer: &mut impl Write,
    model: &str,
    response_text: &str,
    seq: usize,
) -> std::io::Result<()> {
    let resp_id = format!("resp_stub_{seq}");
    let msg_id = format!("msg_stub_{seq}");
    let output_item = json!({
        "id": msg_id,
        "type": "message",
        "status": "completed",
        "role": "assistant",
        "content": [{ "type": "output_text", "text": response_text, "annotations": [] }]
    });
    let events = [
        (
            "response.created",
            json!({
                "type": "response.created",
                "response": {
                    "id": resp_id,
                    "object": "response",
                    "created_at": 1_700_000_000,
                    "status": "in_progress",
                    "model": model,
                    "output": []
                }
            }),
        ),
        (
            "response.output_item.added",
            json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "item": {
                    "id": msg_id,
                    "type": "message",
                    "status": "in_progress",
                    "role": "assistant",
                    "content": []
                }
            }),
        ),
        (
            "response.content_part.added",
            json!({
                "type": "response.content_part.added",
                "item_id": msg_id,
                "output_index": 0,
                "content_index": 0,
                "part": { "type": "output_text", "text": "", "annotations": [] }
            }),
        ),
        (
            "response.output_text.delta",
            json!({
                "type": "response.output_text.delta",
                "item_id": msg_id,
                "output_index": 0,
                "content_index": 0,
                "delta": response_text
            }),
        ),
        (
            "response.output_text.done",
            json!({
                "type": "response.output_text.done",
                "item_id": msg_id,
                "output_index": 0,
                "content_index": 0,
                "text": response_text
            }),
        ),
        (
            "response.content_part.done",
            json!({
                "type": "response.content_part.done",
                "item_id": msg_id,
                "output_index": 0,
                "content_index": 0,
                "part": { "type": "output_text", "text": response_text, "annotations": [] }
            }),
        ),
        (
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": output_item
            }),
        ),
        (
            "response.completed",
            json!({
                "type": "response.completed",
                "response": {
                    "id": resp_id,
                    "object": "response",
                    "created_at": 1_700_000_000,
                    "status": "completed",
                    "model": model,
                    "output": [output_item],
                    "usage": {
                        "input_tokens": 120,
                        "input_tokens_details": { "cached_tokens": 0 },
                        "output_tokens": 4,
                        "output_tokens_details": { "reasoning_tokens": 0 },
                        "total_tokens": 124
                    }
                }
            }),
        ),
    ];

    let mut body = String::new();
    for (name, data) in events {
        body.push_str("event: ");
        body.push_str(name);
        body.push_str("\ndata: ");
        body.push_str(&data.to_string());
        body.push_str("\n\n");
    }
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    writer.write_all(header.as_bytes())?;
    writer.write_all(body.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_post(addr: SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn fault_stub_skips_matching_requests_fails_first_primary_and_then_succeeds() {
        let server = FaultStubServer::start(FaultStubSpec {
            status: 503,
            retry_after_secs: Some(1),
            fail_count: 1,
            error_body: default_error_body(),
            response_text: "OK".to_owned(),
            skip_body_contains: vec!["You name conversations".to_owned()],
        })
        .unwrap();

        let title_body = r#"{"model":"gpt-6-luna","input":"You name conversations"}"#;
        let title_req = format!(
            "POST /v1/responses HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{title_body}",
            title_body.len()
        );
        let title_resp = raw_post(server.addr, &title_req);
        assert!(title_resp.starts_with("HTTP/1.1 200 OK"), "{title_resp}");
        assert_eq!(server.faults_sent(), 0);
        assert_eq!(server.successes_sent(), 1);

        let ws_probe_resp = raw_post(
            server.addr,
            "GET /v1/responses HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\n\r\n",
        );
        assert!(
            ws_probe_resp.starts_with("HTTP/1.1 200 OK"),
            "{ws_probe_resp}"
        );
        assert_eq!(server.faults_sent(), 0);
        assert_eq!(server.successes_sent(), 1);

        let primary_body = r#"{"model":"gpt-5.4-mini","input":"Reply OK"}"#;
        let chunked_req = format!(
            "POST /v1/responses HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{primary_body}\r\n0\r\n\r\n",
            primary_body.len()
        );
        let first_resp = raw_post(server.addr, &chunked_req);
        assert!(
            first_resp.starts_with("HTTP/1.1 503 Service Unavailable"),
            "{first_resp}"
        );
        assert!(first_resp.contains("Retry-After: 1\r\n"), "{first_resp}");
        assert!(first_resp.contains("server_overloaded"), "{first_resp}");
        assert_eq!(server.faults_sent(), 1);

        let second_resp = raw_post(server.addr, &chunked_req);
        assert!(second_resp.starts_with("HTTP/1.1 200 OK"), "{second_resp}");
        assert!(
            second_resp.contains("event: response.completed"),
            "{second_resp}"
        );
        assert!(second_resp.contains("\"delta\":\"OK\""), "{second_resp}");
        assert_eq!(server.faults_sent(), 1);
        assert_eq!(server.successes_sent(), 2);
    }
}
