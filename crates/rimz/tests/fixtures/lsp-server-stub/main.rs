//! Deterministic stdio language server for the shared broker integration tests.

use rimz::lsp::protocol::{read_frame, write_frame};
use serde_json::{Value, json};

/// The answer a test scripted for this request in `stub-answers.json` at the root: an object
/// keyed by method, then by the request's root-relative `path:line:character` (0-based; an
/// incoming-calls request is keyed by its item's selection start, an outline by its path). A
/// method the file names answers `null` for a key it lacks; a method it omits is not scripted.
/// An answer `{"error": {…}}` is sent as a JSON-RPC error reply.
fn scripted(root: &str, method: &str, params: &Value) -> Option<Value> {
    let root = root.trim_end_matches('/');
    let answers = std::fs::read_to_string(format!(
        "{}/stub-answers.json",
        root.strip_prefix("file://")?
    ))
    .ok()?;
    let answers: Value = serde_json::from_str(&answers).expect("scripted answers are JSON");
    let answers = answers.get(method)?;
    let (uri, position) = if method == "callHierarchy/incomingCalls" {
        (
            &params["item"]["uri"],
            &params["item"]["selectionRange"]["start"],
        )
    } else {
        (&params["textDocument"]["uri"], &params["position"])
    };
    let path = uri.as_str()?.strip_prefix(root)?.trim_start_matches('/');
    let key = if position.is_null() {
        path.to_owned()
    } else {
        format!("{path}:{}:{}", position["line"], position["character"])
    };
    Some(answers.get(&key).cloned().unwrap_or(Value::Null))
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut sections = Vec::<String>::new();
    let mut adaptable = false;
    let mut hold_index = false;
    let mut reload_configuration = false;
    let mut no_implementation = false;
    let mut many_implementations = false;
    let mut stall_stdin = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--configuration-section" => sections.push(args.next().expect("section argument")),
            "--adaptable-replies" => adaptable = true,
            "--hold-index-progress" => hold_index = true,
            "--reload-configuration" => reload_configuration = true,
            "--no-implementation" => no_implementation = true,
            "--many-implementations" => many_implementations = true,
            "--stall-stdin" => stall_stdin = true,
            _ => panic!("unknown stub argument: {arg}"),
        }
    }
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut indexed = false;
    let mut capabilities = Value::Null;
    let mut changes = Value::Null;
    let mut root = String::new();
    let mut initialized = false;
    let mut stopping = false;
    let mut documents: Vec<Value> = Vec::new();
    let mut duplicates = 0;
    let mut held = false;
    let mut diagnostics = Vec::new();
    let mut request_ids = Vec::new();
    let mut requests = Vec::new();
    let mut cancellations = Vec::new();
    let mut configuration_changes = 0;
    let mut retained_memory = Vec::new();
    let alias_location = |file| json!({"uri": format!("file:///fixture/{file}.rs"), "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 5}}});
    while let Ok(message) = read_frame(&mut input) {
        if let Some(id) = message.get("id") {
            assert!(
                !request_ids.contains(id),
                "server request IDs must be distinct: {id}"
            );
            request_ids.push(id.clone());
            requests.push(message.clone());
        }
        let method = message["method"].as_str().unwrap_or("");
        if method == "textDocument/implementation" && no_implementation {
            write_frame(&mut output, &json!({"jsonrpc":"2.0","id":message["id"],"error":{"code":-32601,"message":"Method not found"}})).unwrap();
            continue;
        }
        if method.is_empty() {
            continue;
        }
        if let Some(result) = scripted(&root, method, &message["params"]) {
            let reply = match result.get("error") {
                Some(error) => json!({"jsonrpc": "2.0", "id": message["id"], "error": error}),
                None => json!({"jsonrpc": "2.0", "id": message["id"], "result": result}),
            };
            write_frame(&mut output, &reply).unwrap();
            continue;
        }
        let result = match method {
            "workspace/didChangeConfiguration" if reload_configuration => {
                requests.push(message.clone());
                configuration_changes += 1;
                write_frame(&mut output, &json!({"jsonrpc":"2.0","id":format!("configuration-change:{configuration_changes}"),"method":"workspace/configuration","params":{"items":[{"section":"rust-analyzer"}]}})).unwrap();
                continue;
            }
            "$/cancelRequest" => {
                cancellations.push(message["params"]["id"].clone());
                continue;
            }
            "initialize" => {
                capabilities = message["params"]["capabilities"].clone();
                root = message["params"]["rootUri"].as_str().unwrap().to_owned();
                assert!(!initialized, "one initialize per lifetime");
                initialized = true;
                json!({"capabilities": {}})
            }
            "initialized" => {
                assert!(!indexed, "one initialized per lifetime");
                if !sections.is_empty() {
                    write_frame(&mut output, &json!({"jsonrpc":"2.0","id":"configuration","method":"workspace/configuration","params":{"items":sections.iter().map(|section| json!({"section":section})).collect::<Vec<_>>()}})).unwrap();
                }
                if hold_index {
                    write_frame(&mut output, &json!({"jsonrpc":"2.0","id":"index-create","method":"window/workDoneProgress/create","params":{"token":"index"}})).unwrap();
                }
                for kind in ["begin", if hold_index { "report" } else { "end" }] {
                    write_frame(&mut output, &json!({"jsonrpc": "2.0", "method": "$/progress", "params": {"token": "index", "value": {"kind": kind,"title":"Indexing","percentage":50}}})).unwrap();
                }
                indexed = true;
                write_frame(&mut output, &json!({"jsonrpc":"2.0", "method":"experimental/serverStatus", "params":{"health":"ok", "quiescent":true}})).unwrap();
                if stall_stdin {
                    std::thread::sleep(std::time::Duration::from_secs(60));
                    break;
                }
                continue;
            }
            "textDocument/didOpen" | "textDocument/didChange" => {
                let document = &message["params"]["textDocument"];
                let uri = &document["uri"];
                let index = documents.iter().position(|d| d["uri"] == *uri);
                if method == "textDocument/didOpen" {
                    duplicates += usize::from(index.is_some());
                    documents.push(
                        json!({"uri":uri,"version":document["version"],"text":document["text"]}),
                    );
                } else {
                    let index = index.expect("change of open document");
                    documents[index]["version"] = document["version"].clone();
                    documents[index]["text"] =
                        message["params"]["contentChanges"][0]["text"].clone();
                }
                let frame = json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":uri,"version":document["version"],"diagnostics":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":6}},"message":"fixture diagnostic"}]}});
                if held {
                    diagnostics.push(frame);
                } else {
                    write_frame(&mut output, &frame).unwrap();
                }
                continue;
            }
            "textDocument/didClose" => {
                documents.retain(|d| d["uri"] != message["params"]["textDocument"]["uri"]);
                continue;
            }
            "workspace/didChangeWatchedFiles" => {
                changes = message["params"].clone();
                continue;
            }
            "workspace/symbol" => {
                assert!(indexed, "queries must wait for initialized");
                if message["params"]["query"] == "release-index" {
                    write_frame(&mut output, &json!({"jsonrpc":"2.0","method":"$/progress","params":{"token":"index","value":{"kind":"end"}}})).unwrap();
                }
                if message["params"]["query"] == "slow" {
                    std::thread::sleep(std::time::Duration::from_secs(8));
                }
                if message["params"]["query"] == "grow-and-hold" {
                    retained_memory.push(vec![1_u8; 64 * 1024 * 1024]);
                    std::hint::black_box(&retained_memory);
                    // Keep the request outstanding across three housekeeping intervals.
                    std::thread::sleep(std::time::Duration::from_secs(16));
                    json!([{"name":"grown","kind":12,"location":{"uri":format!("{root}/lib.rs"),"range":alias_location("grown")["range"]}}])
                } else if message["params"]["query"] == "open" {
                    json!(documents)
                } else if message["params"]["query"] == "opened" {
                    json!(documents.iter().map(|d| json!({"name":"opened","kind":12,"location":{"uri":d["uri"],"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":6}}}})).collect::<Vec<_>>())
                } else if message["params"]["query"] == "duplicates" {
                    json!(duplicates)
                } else if message["params"]["query"] == "requests" {
                    json!({"requests":requests,"cancellations":cancellations})
                } else if message["params"]["query"] == "hold-diagnostics on" {
                    held = true;
                    Value::Null
                } else if message["params"]["query"] == "hold-diagnostics off" {
                    held = false;
                    for frame in diagnostics.drain(..) {
                        write_frame(&mut output, &frame).unwrap();
                    }
                    Value::Null
                } else if message["params"]["query"] == "changes" {
                    changes.clone()
                } else if message["params"]["query"] == "x" {
                    let mut symbols: Vec<_> = [(216, "Real"), (214, "Fake")].into_iter().map(|(line, container)| json!({"name":"x","kind":6,"containerName":container,"location":{"uri":format!("{root}/scope/show.rs"),"range":{"start":{"line":line,"character":3},"end":{"line":line,"character":4}}}})).collect();
                    symbols.extend((0..21).map(|n| json!({"name":"x","kind":6,"containerName":"Fake","location":{"uri":format!("{root}/other{n}.rs"),"range":{"start":{"line":214,"character":3},"end":{"line":214,"character":4}}}})));
                    json!(symbols)
                } else if let Some(name @ ("child" | "tests")) = message["params"]["query"].as_str()
                {
                    let lines = if name == "child" {
                        vec![207, 209]
                    } else {
                        vec![208]
                    };
                    json!(lines.into_iter().map(|line| json!({"name":name,"kind":if name == "tests" {2} else {12},"location":{"uri":format!("{root}/scope/show.rs"),"range":{"start":{"line":line,"character":3},"end":{"line":line,"character":8}}}})).collect::<Vec<_>>())
                } else if let Some(name @ ("Type" | "TwinType" | "UniqueMember" | "BroadType")) =
                    message["params"]["query"].as_str()
                {
                    let files = match name {
                        "TwinType" => vec!["a/lib.rs".to_owned(), "b/lib.rs".to_owned()],
                        "UniqueMember" => vec!["lib.rs".to_owned(), "empty.rs".to_owned()],
                        "BroadType" => (0..21).map(|n| format!("broad{n}.rs")).collect(),
                        _ => vec!["lib.rs".to_owned()],
                    };
                    let line = if name == "UniqueMember" { 8 } else { 0 };
                    json!(files.into_iter().map(|file| json!({"name":name,"kind":23,"location":{"uri":format!("{}/{file}", root.trim_end_matches('/')),"range":{"start":{"line":line,"character":0},"end":{"line":line,"character":5}}}})).collect::<Vec<_>>())
                } else if let Some(name @ ("remote" | "SplitType")) =
                    message["params"]["query"].as_str()
                {
                    let line = if name == "remote" { 12 } else { 13 };
                    json!([{
                        "name":name,"kind":if name == "remote" {2} else {23},
                        "location":{
                            "uri":format!("{}/lib.rs", root.trim_end_matches('/')),
                            "range":{
                                "start":{"line":line,"character":0},
                                "end":{"line":line,"character":5}
                            }
                        }
                    }])
                } else if let Some(name @ ("method" | "item" | "member")) =
                    message["params"]["query"].as_str()
                {
                    json!([{"name":format!("{name}_near_match"),"kind":12,"location":{"uri":format!("{}/lib.rs", root.trim_end_matches('/')),"range":alias_location("alias")["range"]}}])
                } else if message["params"]["query"] == "Many" {
                    json!((0..45).rev().map(|n| json!({"name":"Many","kind":12,"location":{"uri":format!("{root}/src/c{n:02}.rs"),"range":alias_location("alias")["range"]}})).collect::<Vec<_>>())
                } else if message["params"]["query"] == "alias" {
                    json!([{"name": "alias", "kind": 12, "location": alias_location("alias")}, {"name": "alias", "kind": 12, "location": alias_location("definition")}])
                } else if let Some(name @ ("pathed" | "twin" | "work")) =
                    message["params"]["query"].as_str()
                {
                    let entries = match name {
                        "pathed" => vec![("pathed", "deep/pathed")],
                        "twin" => vec![("twin", "b"), ("twin", "a")],
                        _ => vec![
                            ("unrelated", "u"),
                            ("rework", "r"),
                            ("worker", "w"),
                            ("work", "w"),
                        ],
                    };
                    json!(entries.into_iter().map(|(name, file)| json!({"name": name, "kind": 12, "location": {"uri": format!("{root}/src/{file}.rs"), "range": alias_location("alias")["range"]}})).collect::<Vec<_>>())
                } else {
                    json!([])
                }
            }
            "textDocument/hover" => {
                if message["params"]["hold"] == true {
                    continue;
                }
                json!({"contents": message["params"]["marker"].as_str().unwrap_or("fixture hover")})
            }
            "textDocument/documentSymbol"
                if message["params"]["textDocument"]["uri"]
                    .as_str()
                    .is_some_and(|uri| {
                        uri.ends_with("/remote.rs") || uri.ends_with("/split.rs")
                    }) =>
            {
                let node = |name, line, children| json!({"name":name,"kind":12,"range":{"start":{"line":line,"character":0},"end":{"line":line+2,"character":1}},"selectionRange":{"start":{"line":line,"character":7},"end":{"line":line,"character":11}},"children":children});
                if message["params"]["textDocument"]["uri"]
                    .as_str()
                    .unwrap()
                    .ends_with("/split.rs")
                {
                    json!([node(
                        "impl SplitType",
                        0,
                        json!([node("member", 1, json!([]))])
                    )])
                } else {
                    json!([
                        node("item", 1, json!([])),
                        node("nested", 4, json!([node("item", 5, json!([]))]))
                    ])
                }
            }
            "textDocument/documentSymbol"
                if message["params"]["textDocument"]["uri"]
                    .as_str()
                    .is_some_and(|uri| uri.ends_with("/show.rs")) =>
            {
                let symbol = |name, kind, start, end, selection, children| {
                    json!({"name":name,"kind":kind,
                        "range":{"start":{"line":start,"character":0},"end":{"line":end,"character":1}},
                        "selectionRange":{"start":{"line":selection,"character":3},"end":{"line":selection,"character":8}},
                        "children":children})
                };
                json!([
                    symbol(
                        "Parent",
                        5,
                        0,
                        204,
                        1,
                        json!([symbol("child", 6, 2, 4, 3, json!([]))])
                    ),
                    symbol("child", 12, 207, 208, 207, json!([])),
                    symbol("conflict", 12, 205, 205, 205, json!([])),
                    symbol("conflict", 12, 206, 206, 206, json!([])),
                    symbol(
                        "tests",
                        2,
                        208,
                        214,
                        208,
                        json!([
                            symbol("child", 12, 209, 209, 209, json!([])),
                            symbol(
                                "impl Fake",
                                5,
                                213,
                                214,
                                213,
                                json!([symbol("x", 6, 214, 214, 214, json!([]))])
                            )
                        ])
                    ),
                    symbol(
                        "impl Real",
                        5,
                        215,
                        216,
                        215,
                        json!([symbol("x", 6, 216, 216, 216, json!([]))])
                    )
                ])
            }
            "textDocument/documentSymbol"
                if message["params"]["textDocument"]["uri"]
                    .as_str()
                    .is_some_and(|uri| uri.ends_with("/one/dup.rs")) =>
            {
                let range =
                    json!({"start":{"line":0,"character":0},"end":{"line":1,"character":1}});
                json!([{"name":"defined","kind":12,"range":range,"selectionRange":range,"children":[]}])
            }
            "textDocument/documentSymbol"
                if message["params"]["textDocument"]["uri"]
                    .as_str()
                    .is_some_and(|uri| uri.ends_with("/lib.rs")) =>
            {
                let symbol = |name, kind, start, end, children| {
                    let range = json!({"start":{"line":start,"character":0},"end":{"line":end,"character":1}});
                    json!({"name":name,"kind":kind,"range":range,"selectionRange":range,"children":children})
                };
                let uri = message["params"]["textDocument"]["uri"].as_str().unwrap();
                let ty = if uri.ends_with("/a/lib.rs") || uri.ends_with("/b/lib.rs") {
                    "TwinType"
                } else {
                    "Type"
                };
                let mut method = symbol("method", 6, 2, 5, json!([]));
                method["selectionRange"] =
                    json!({"start":{"line":3,"character":7},"end":{"line":3,"character":13}});
                json!([
                    symbol(ty, 23, 0, 1, json!([symbol("field", 8, 1, 1, json!([]))])),
                    symbol(&format!("impl {ty}"), 19, 2, 5, json!([method])),
                    symbol("saved", 12, 6, 6, json!([])),
                    symbol(
                        "UniqueMember",
                        23,
                        8,
                        10,
                        json!([symbol("field", 8, 9, 9, json!([]))])
                    ),
                    symbol("remote", 2, 12, 12, json!([])),
                    symbol("SplitType", 23, 13, 13, json!([]))
                ])
            }
            "textDocument/definition"
                if message["params"]["textDocument"]["uri"]
                    == format!("{}/lib.rs", root.trim_end_matches('/'))
                    && message["params"]["position"]["line"] == 12 =>
            {
                json!([{"uri":format!("{}/remote.rs", root.trim_end_matches('/')),"range":alias_location("alias")["range"]}])
            }
            "textDocument/implementation" if many_implementations => {
                json!((0..25).map(|n| json!({"uri":format!("{}/impl{n}.rs", root.trim_end_matches('/')),"range":alias_location("alias")["range"]})).collect::<Vec<_>>())
            }
            "textDocument/implementation"
                if message["params"]["textDocument"]["uri"]
                    == format!("{}/lib.rs", root.trim_end_matches('/'))
                    && message["params"]["position"]["line"] == 13 =>
            {
                json!([{"targetUri":format!("{}/impls/split.rs", root.trim_end_matches('/')),"targetRange":alias_location("alias")["range"],"targetSelectionRange":alias_location("alias")["range"]}])
            }
            "textDocument/definition"
                if message["params"]["textDocument"]["uri"]
                    .as_str()
                    .is_some_and(|uri| {
                        uri.ends_with("/remote.rs") || uri.ends_with("/split.rs")
                    })
                    || (message["params"]["textDocument"]["uri"]
                        == format!("{}/lib.rs", root.trim_end_matches('/'))
                        && message["params"]["position"] == json!({"line":3,"character":7})) =>
            {
                let position = &message["params"]["position"];
                json!([{"uri":message["params"]["textDocument"]["uri"],"range":{"start":position,"end":position}}])
            }
            "textDocument/completion" if adaptable => {
                let snippets = capabilities["textDocument"]["completion"]["completionItem"]["snippetSupport"]
                    == true;
                json!([{"label":"foo", "insertTextFormat":if snippets {2} else {1},"insertText":if snippets {"foo(${1:x})$0"} else {"foo(x)"}}])
            }
            "textDocument/definition" if adaptable => {
                let uri = &message["params"]["textDocument"]["uri"];
                let range =
                    json!({"start":{"line":0,"character":0},"end":{"line":0,"character":3}});
                if capabilities["textDocument"]["definition"]["linkSupport"] == true {
                    json!([{"targetUri":uri,"targetRange":{"start":{"line":0,"character":0},"end":{"line":2,"character":1}},"targetSelectionRange":range}])
                } else {
                    json!([{"uri":uri,"range":range}])
                }
            }
            "textDocument/definition"
                if message["params"]["textDocument"]["uri"]
                    .as_str()
                    .is_some_and(|uri| uri.ends_with("/show.rs")) =>
            {
                let position = &message["params"]["position"];
                json!([{"uri":message["params"]["textDocument"]["uri"],"range":{"start":position,"end":position}}])
            }
            "textDocument/definition"
                if documents
                    .iter()
                    .any(|d| d["uri"] == message["params"]["textDocument"]["uri"]) =>
            {
                json!([{"uri":message["params"]["textDocument"]["uri"],"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":6}}}])
            }
            "textDocument/definition"
                if message["params"]["textDocument"]["uri"]
                    .as_str()
                    .is_some_and(|uri| uri.starts_with("file:///fixture/")) =>
            {
                json!([alias_location("definition")])
            }
            "textDocument/definition"
                if message["params"]["textDocument"]["uri"]
                    .as_str()
                    .is_some_and(|uri| uri.starts_with(&format!("{root}/src/"))) =>
            {
                json!([{"uri": message["params"]["textDocument"]["uri"], "range": alias_location("alias")["range"]}])
            }
            "shutdown" => {
                assert!(!stopping, "one shutdown per lifetime");
                stopping = true;
                Value::Null
            }
            "exit" => {
                assert!(stopping, "exit follows shutdown");
                break;
            }
            _ => json!([]),
        };
        if let Some(id) = message.get("id") {
            write_frame(
                &mut output,
                &json!({"jsonrpc": "2.0", "id": id, "result": result}),
            )
            .unwrap();
        }
    }
}
