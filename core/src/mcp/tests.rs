use super::*;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;

/// A server with two pages of tools, one of which fails; it pings the
/// client before answering a call.
async fn fake_server(
    reader: impl AsyncRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
    seen: Arc<Mutex<Vec<Value>>>,
) {
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let message: Value = serde_json::from_str(&line).expect("json");
        seen.lock().expect("seen").push(message.clone());
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let result = match message.get("method").and_then(Value::as_str) {
            Some("initialize") => json!({"protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}}, "serverInfo": {"name": "fake", "version": "1"}}),
            Some("tools/list") if message["params"].get("cursor").is_none() => json!({
                "tools": [{"name": "echo.text", "description": "Echo",
                    "inputSchema": {"type": "object"}}],
                "nextCursor": "2"}),
            Some("tools/list") => {
                json!({"tools": [{"name": "fail", "inputSchema": {"type": "object"}}]})
            }
            Some("server/discover") => {
                let refusal = json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": "Method not found"}});
                writer
                    .write_all(format!("{refusal}\n").as_bytes())
                    .await
                    .expect("write");
                continue;
            }
            Some("tools/call") => {
                let ping = json!({"jsonrpc": "2.0", "id": "p1", "method": "ping"});
                writer
                    .write_all(format!("{ping}\n").as_bytes())
                    .await
                    .expect("ping");
                let pong = lines.next_line().await.expect("line").expect("pong");
                seen.lock()
                    .expect("seen")
                    .push(serde_json::from_str(&pong).expect("json"));
                match message["params"]["name"].as_str() {
                    Some("fail") => {
                        json!({"content": [{"type": "text", "text": "broken"}], "isError": true})
                    }
                    _ => json!({"content": [
                        {"type": "text", "text": message["params"]["arguments"]["say"]},
                        {"type": "image", "data": "AAAA", "mimeType": "image/png"}]}),
                }
            }
            _ => continue,
        };
        let answer = json!({"jsonrpc": "2.0", "id": id, "result": result});
        writer
            .write_all(format!("{answer}\n").as_bytes())
            .await
            .expect("write");
    }
}

#[tokio::test]
async fn tools_are_listed_by_page_and_called() {
    let (client_end, server_end) = tokio::io::duplex(1 << 16);
    let (client_read, client_write) = tokio::io::split(client_end);
    let (server_read, server_write) = tokio::io::split(server_end);
    let seen = Arc::new(Mutex::new(Vec::new()));
    tokio::spawn(fake_server(server_read, server_write, seen.clone()));
    let connection = Arc::new(Connection::new("fake server", client_read, client_write));

    connection.open().await.expect("open");
    assert_eq!(connection.era(), Some(Era::Legacy("2025-06-18".into())));
    let listing = connection.list_tools().await.expect("tools");
    assert_eq!(listing.ttl, None);
    let mut tools = Tools::default();
    add(
        &mut tools,
        "fake server",
        &Slot::new(connection, None, listing.clone()),
        listing.tools,
    );
    let names: Vec<&str> = tools.specs.iter().map(|spec| spec.name.as_str()).collect();
    assert_eq!(
        names,
        ["mcp__fake_server__echo_text", "mcp__fake_server__fail"]
    );
    assert_eq!(
        tools.specs[0].description,
        "Echo (tool echo.text of MCP server fake server)"
    );

    let (slot, tool) = &tools.routes["mcp__fake_server__echo_text"];
    let result = slot
        .current()
        .request(
            "tools/call",
            json!({"name": tool, "arguments": {"say": "hi"}}),
        )
        .await
        .expect("call");
    assert_eq!(
        render(&result),
        Ok("hi\n(image of type image/png not shown)".into())
    );
    let (slot, tool) = &tools.routes["mcp__fake_server__fail"];
    let result = slot
        .current()
        .request("tools/call", json!({"name": tool, "arguments": {}}))
        .await
        .expect("call");
    assert_eq!(render(&result), Err("broken".into()));

    let seen = seen.lock().expect("seen");
    let methods: Vec<&str> = seen.iter().filter_map(|m| m["method"].as_str()).collect();
    assert_eq!(
        methods,
        [
            "server/discover",
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/list",
            "tools/call",
            "tools/call"
        ]
    );
    assert_eq!(
        seen[0]["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        connection::MODERN_VERSION
    );
    assert_eq!(
        seen[1]["params"]["protocolVersion"],
        connection::LEGACY_VERSION
    );
    assert_eq!(
        seen[1]["params"]["capabilities"],
        json!({"elicitation": {"form": {}, "url": {}}, "roots": {"listChanged": true},
               "sampling": {"tools": {}}})
    );
    assert!(
        seen[3]["params"].get("_meta").is_none(),
        "no per-request fields for an older server"
    );
    assert!(
        seen.iter()
            .any(|m| m["id"] == "p1" && m["result"] == json!({})),
        "ping answered"
    );
}

#[tokio::test]
async fn a_server_that_stops_fails_what_waits() {
    let (client_end, server_end) = tokio::io::duplex(1 << 10);
    let (client_read, client_write) = tokio::io::split(client_end);
    let connection = Connection::new("gone", client_read, client_write);
    drop(server_end);
    let error = connection
        .request("tools/list", json!({}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("MCP server"), "{error}");
    let Transport::Pipe(pipe) = &connection.transport else {
        unreachable!("a connection made with new is a pipe");
    };
    let waiting = pipe
        .pending
        .lock()
        .expect("pending")
        .as_ref()
        .map(HashMap::len);
    assert!(matches!(waiting, None | Some(0)), "{waiting:?}");
}

/// One HTTP request as the fake server saw it: method, headers with
/// lowercase names, and body.
type Seen = (String, HashMap<String, String>, Value);

/// A Streamable HTTP server: it gives a session at initialization,
/// answers `tools/list` with events that first ping the client, and
/// `tools/call` with JSON.
/// What the fake HTTP server keeps between requests.
#[derive(Default)]
struct HttpState {
    /// Sessions given so far; each initialization gives `s-<n>`.
    sessions: AtomicU64,
    /// Whether a tool call in the first session ends it (404).
    expire_first: bool,
    /// Where the answer to the question of `greet` goes.
    waiting: Mutex<Option<oneshot::Sender<Value>>>,
}

async fn http_server(seen: Arc<Mutex<Vec<Seen>>>) -> String {
    http_server_with(seen, Arc::new(HttpState::default())).await
}

async fn http_server_with(seen: Arc<Mutex<Vec<Seen>>>, state: Arc<HttpState>) -> String {
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let seen = seen.clone();
            let state = state.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end = loop {
                    if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                        break end + 4;
                    }
                    let read = stream.read(&mut chunk).await.expect("read");
                    assert!(read > 0, "the request ended early");
                    buffer.extend_from_slice(&chunk[..read]);
                };
                let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
                let mut lines = head.split("\r\n");
                let method = lines.next().unwrap_or("").split(' ').next().unwrap_or("");
                let headers: HashMap<String, String> = lines
                    .filter_map(|line| line.split_once(':'))
                    .map(|(name, value)| (name.to_lowercase(), value.trim().to_string()))
                    .collect();
                let length: usize = headers
                    .get("content-length")
                    .and_then(|length| length.parse().ok())
                    .unwrap_or(0);
                while buffer.len() < header_end + length {
                    let read = stream.read(&mut chunk).await.expect("read");
                    assert!(read > 0, "the body ended early");
                    buffer.extend_from_slice(&chunk[..read]);
                }
                let body: Value = serde_json::from_slice(&buffer[header_end..header_end + length])
                    .unwrap_or(Value::Null);
                seen.lock().expect("seen").push((
                    method.to_string(),
                    headers.clone(),
                    body.clone(),
                ));
                let id = body.get("id").cloned().unwrap_or(Value::Null);
                let json_answer = |result: Value, extra: &str| {
                    let text = json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n{extra}\
                         content-length: {}\r\nconnection: close\r\n\r\n{text}",
                        text.len()
                    )
                };
                let accepted =
                    "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                let session = headers.get("mcp-session-id").cloned();
                let tool = body
                    .get("params")
                    .and_then(|params| params.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let reply = match (method, body.get("method").and_then(Value::as_str)) {
                    // As a server of an older revision refuses a request
                    // that comes before its session.
                    (_, Some("server/discover")) => {
                        let text = json!({"jsonrpc": "2.0", "id": null, "error":
                            {"code": -32000, "message": "Bad Request: No valid session ID provided"}})
                        .to_string();
                        format!(
                            "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n{text}",
                            text.len()
                        )
                    }
                    ("DELETE", _) => {
                        "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_string()
                    }
                    (_, Some("initialize")) => {
                        let number = state.sessions.fetch_add(1, Ordering::SeqCst) + 1;
                        json_answer(
                            json!({"protocolVersion": connection::LEGACY_VERSION, "capabilities": {},
                                   "serverInfo": {"name": "fake", "version": "1"}}),
                            &format!("mcp-session-id: s-{number}\r\n"),
                        )
                    }
                    (_, Some("tools/call"))
                        if state.expire_first && session.as_deref() == Some("s-1") =>
                    {
                        "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_string()
                    }
                    (_, Some("tools/call")) if tool == "greet" => {
                        // The question goes on the call's own stream; its
                        // answer comes as a POST of its own.
                        let (sender, answer) = oneshot::channel();
                        *state.waiting.lock().expect("waiting") = Some(sender);
                        let question = json!({"jsonrpc": "2.0", "id": "e1",
                            "method": "elicitation/create",
                            "params": {"message": "Who?", "requestedSchema": {
                                "type": "object",
                                "properties": {"name": {"type": "string"}}}}});
                        let head = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                             connection: close\r\n\r\ndata: {question}\n\n"
                        );
                        let _ = stream.write_all(head.as_bytes()).await;
                        let answer = answer.await.unwrap_or(Value::Null);
                        let name = answer["content"]["name"].as_str().unwrap_or("nobody");
                        let result = json!({"jsonrpc": "2.0", "id": id, "result":
                            {"content": [{"type": "text", "text": format!("hello {name}")}]}});
                        let _ = stream
                            .write_all(format!("data: {result}\n\n").as_bytes())
                            .await;
                        let _ = stream.shutdown().await;
                        return;
                    }
                    (_, None) if body.get("id") == Some(&json!("e1")) => {
                        if let Some(waiting) = state.waiting.lock().expect("waiting").take() {
                            let _ = waiting.send(body["result"].clone());
                        }
                        accepted.to_string()
                    }
                    (_, Some("tools/list")) => {
                        let ping = json!({"jsonrpc": "2.0", "id": "p1", "method": "ping"});
                        let answer = json!({"jsonrpc": "2.0", "id": id, "result":
                            {"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}});
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                             connection: close\r\n\r\nid: 1\ndata:\n\n\
                             data: {ping}\n\ndata: {answer}\n\n"
                        )
                    }
                    (_, Some("tools/call")) => {
                        json_answer(json!({"content": [{"type": "text", "text": "echoed"}]}), "")
                    }
                    _ => accepted.to_string(),
                };
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    format!("http://{address}/mcp")
}

#[tokio::test]
async fn an_ended_http_session_is_started_anew_and_questions_are_answered() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let state = Arc::new(HttpState {
        expire_first: true,
        ..HttpState::default()
    });
    let url = http_server_with(seen.clone(), state).await;
    let settings: ServerConfig = serde_json::from_value(json!({ "url": url })).expect("settings");
    let connection = connect("web", &settings).expect("connect");
    connection.open().await.expect("open");
    connection.list_tools().await.expect("tools");

    // The server ends the first session at the call: a new one is
    // started and the call sent again.
    let echoed = connection
        .request("tools/call", json!({"name": "echo", "arguments": {}}))
        .await
        .map_err(|fault| fault.to_string())
        .and_then(|result| render(&result));
    assert_eq!(echoed, Ok("echoed".into()));
    let requests = seen.lock().expect("seen").clone();
    // After the probe, the handshake, the list and the answer to its ping:
    let later: Vec<(Option<&str>, Option<&str>)> = requests[5..]
        .iter()
        .map(|(_, headers, body)| {
            (
                body.get("method").and_then(Value::as_str),
                headers.get("mcp-session-id").map(String::as_str),
            )
        })
        .collect();
    assert_eq!(
        later,
        [
            (Some("tools/call"), Some("s-1")),
            (Some("initialize"), None),
            (Some("notifications/initialized"), Some("s-2")),
            (Some("tools/call"), Some("s-2")),
        ]
    );

    // A question on the call's event stream reaches whoever waits on
    // the connection, and the answer goes back as a POST.
    let (sender, mut questions) = mpsc::unbounded_channel::<Notice>();
    let _waiting = Waiting::register(
        &connection.shared,
        Some(crate::store::SessionId(1)),
        Some(sender),
        None,
    );
    tokio::spawn(async move {
        let Some(Notice::Question(question)) = questions.recv().await else {
            panic!("a question");
        };
        assert_eq!(question.params["message"], "Who?");
        let _ = question
            .reply
            .send(json!({"action": "accept", "content": {"name": "Bo"}}));
    });
    let greeted = connection
        .request("tools/call", json!({"name": "greet", "arguments": {}}))
        .await
        .map_err(|fault| fault.to_string())
        .and_then(|result| render(&result));
    assert_eq!(greeted, Ok("hello Bo".into()));
}

#[tokio::test]
async fn a_server_over_http_is_listed_called_and_its_session_kept() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let url = http_server(seen.clone()).await;
    let settings: ServerConfig = serde_json::from_value(json!({
        "url": url, "headers": {"Authorization": "Bearer t"}
    }))
    .expect("settings");
    let connection = Arc::new(connect("web", &settings).expect("connect"));
    connection.open().await.expect("open");
    let listing = connection.list_tools().await.expect("tools");
    assert_eq!(listing.tools.len(), 1);
    let mut tools = Tools::default();
    add(
        &mut tools,
        "web",
        &Slot::new(connection.clone(), None, listing.clone()),
        listing.tools,
    );
    let (route, tool) = tools.routes.get("mcp__web__echo").expect("route");
    let result = route
        .current()
        .request("tools/call", json!({"name": tool, "arguments": {}}))
        .await
        .map_err(|fault| fault.to_string())
        .and_then(|result| render(&result));
    assert_eq!(result, Ok("echoed".into()));

    let mut requests = seen.lock().expect("seen").clone();
    // The probe of the stateless revision, refused as an older server does:
    let probe = requests.remove(0);
    assert_eq!(probe.2["method"], "server/discover");
    assert_eq!(probe.1["mcp-method"], "server/discover");
    assert_eq!(probe.1["mcp-protocol-version"], connection::MODERN_VERSION);
    assert!(!probe.1.contains_key("mcp-session-id"));
    let methods: Vec<&str> = requests
        .iter()
        .map(|(_, _, body)| {
            body.get("method")
                .and_then(Value::as_str)
                .unwrap_or("(answer)")
        })
        .collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "(answer)",
            "tools/call"
        ]
    );
    // The ping met in the event stream is answered with a POST of its own.
    assert_eq!(
        requests[3].2,
        json!({"jsonrpc": "2.0", "id": "p1", "result": {}})
    );
    for (index, (method, headers, _)) in requests.iter().enumerate() {
        assert_eq!(method, "POST");
        assert_eq!(
            headers.get("authorization").map(String::as_str),
            Some("Bearer t")
        );
        assert_eq!(
            headers.get("accept").map(String::as_str),
            Some("application/json, text/event-stream")
        );
        let later = index > 0;
        assert_eq!(headers.get("mcp-session-id").is_some(), later, "{index}");
        assert_eq!(
            headers.get("mcp-protocol-version").map(String::as_str),
            later.then_some(connection::LEGACY_VERSION),
            "{index}"
        );
    }

    // Dropping the last copy ends the session.
    drop(tools);
    drop(connection);
    for _ in 0..100 {
        if seen
            .lock()
            .expect("seen")
            .iter()
            .any(|(method, _, _)| method == "DELETE")
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the session was not ended");
}

#[test]
fn a_server_needs_either_a_command_or_a_url() {
    for config in [
        json!({}),
        json!({"command": "x", "url": "http://localhost/mcp"}),
    ] {
        let settings: ServerConfig = serde_json::from_value(config).expect("settings");
        assert_eq!(
            connect("x", &settings).err().as_deref(),
            Some("give either command or url")
        );
    }
    let settings: ServerConfig =
        serde_json::from_value(json!({"url": "file:///etc/passwd"})).expect("settings");
    assert!(connect("x", &settings).is_err());
}

#[test]
fn a_requested_schema_becomes_the_questions_of_ask() {
    let schema = json!({
        "type": "object",
        "properties": {
            "color": {"type": "string", "title": "Color", "enum": ["Red", "Blue"]},
            "hex": {"type": "string", "oneOf": [{"const": "#f00", "title": "Red"}]},
            "tags": {"type": "array", "items": {"enum": ["a", "b"]}, "default": ["a"]},
            "ok": {"type": "boolean", "description": "Go on?"},
            "count": {"type": "integer", "minimum": 1, "maximum": 8},
            "when": {"type": "string", "format": "date"},
            "mail": {"type": "string", "format": "email"}
        },
        "required": ["color"]
    });
    let questions = questions_of(&schema);
    let by_name = |name: &str| {
        questions
            .as_array()
            .unwrap()
            .iter()
            .find(|question| question["name"] == name)
            .cloned()
            .unwrap()
    };
    assert_eq!(
        by_name("color"),
        json!({"name": "color", "question": "Color", "required": true, "kind": "choose_one",
               "options": [{"label": "Red", "value": "Red"}, {"label": "Blue", "value": "Blue"}]})
    );
    assert_eq!(
        by_name("hex")["options"],
        json!([{"label": "Red", "value": "#f00"}])
    );
    assert_eq!(by_name("tags")["kind"], "choose_many");
    assert_eq!(by_name("tags")["default"], json!(["a"]));
    assert_eq!(by_name("ok")["kind"], "yes_no");
    assert_eq!(by_name("ok")["question"], "Go on?");
    assert_eq!(by_name("count")["kind"], "number");
    assert_eq!(by_name("count")["maximum"], 8);
    assert_eq!(by_name("when")["kind"], "date");
    assert_eq!(by_name("mail")["kind"], "text");
    assert_eq!(by_name("mail")["format"], "email");
    assert_eq!(by_name("mail")["required"], false);
}

#[test]
fn names_are_made_acceptable_and_results_rendered() {
    assert_eq!(tool_name("git hub", "get.issue"), "mcp__git_hub__get_issue");
    assert_eq!(tool_name("s", &"x".repeat(100)).chars().count(), NAME_CHARS);
    assert_eq!(
        render(&json!({"content": [
            {"type": "resource_link", "uri": "file:///a", "name": "a"},
            {"type": "resource", "resource": {"uri": "file:///b", "text": "B"}},
            {"type": "resource", "resource": {"uri": "file:///c", "blob": "AA"}}]})),
        Ok("(resource a: file:///a)\nB\n(resource file:///c not shown)".into())
    );
    assert_eq!(
        render(&json!({"content": [], "structuredContent": {"n": 1}})),
        Ok("{\"n\":1}".into())
    );
}

#[test]
fn an_image_a_tool_returns_is_shown_to_the_model() {
    use base64::Engine;
    let dir = crate::test_output::tempdir().expect("dir");
    let mut png = Vec::new();
    image::DynamicImage::new_rgb8(4, 3)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("png");
    let data = base64::engine::general_purpose::STANDARD.encode(&png);
    let result = json!({"content": [
        {"type": "text", "text": "The page"},
        {"type": "image", "data": data, "mimeType": "image/png"},
        {"type": "image", "data": "AAAA", "mimeType": "image/png"}]});
    let (text, images) = render_showing(&result, Some(dir.path())).expect("rendered");
    assert_eq!(images.len(), 1);
    assert_eq!((images[0].width, images[0].height), (4, 3));
    assert!(std::path::Path::new(&images[0].path).starts_with(dir.path()));
    assert_eq!(
        text,
        "The page\nImage tool result: 4×3 pixels; shown at 4×3.\n(image of type image/png not shown)"
    );
    assert_eq!(
        render(&result),
        Ok(
            "The page\n(image of type image/png not shown)\n(image of type image/png not shown)"
                .into()
        )
    );
}

/// A stdio server in Python with `add` and `crash`, which ends the
/// server without answering.
const CRASHING_SERVER: &str = r#"
import json, sys
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message or "method" not in message:
        continue
    method = message["method"]
    if method == "server/discover":
        print(json.dumps({"jsonrpc": "2.0", "id": message["id"],
                          "error": {"code": -32601, "message": "Method not found"}}), flush=True)
        continue
    if method == "initialize":
        result = {"protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                  "serverInfo": {"name": "calc", "version": "1"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "add", "inputSchema": {"type": "object"}},
                            {"name": "crash", "inputSchema": {"type": "object"}}]}
    elif message["params"]["name"] == "crash":
        sys.exit(1)
    else:
        a = message["params"]["arguments"]
        result = {"content": [{"type": "text", "text": str(a["a"] + a["b"])}]}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;

fn python() -> Option<&'static str> {
    ["python3", "python"].into_iter().find(|name| {
        std::process::Command::new(name)
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
    })
}

#[tokio::test]
async fn a_crashed_server_is_started_again_once_and_a_changed_file_is_read_again() {
    let Some(python) = python() else {
        eprintln!("skipped: no Python to run the MCP server");
        return;
    };
    let dir = crate::test_output::tempdir().expect("dir");
    let script = dir.path().join("calc.py");
    std::fs::write(&script, CRASHING_SERVER).expect("script");
    let config = dir.path().join("mcp.json");
    std::fs::write(
        &config,
        json!({"mcpServers": {
            "calc": {"command": python, "args": [script]},
            "broken": {"command": "inocode-no-such-command"}
        }})
        .to_string(),
    )
    .expect("config");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let (_cancel, cancel) = tokio::sync::watch::channel(false);
    let run = |name: &'static str, arguments: &'static str| {
        let (store, cancel) = (store.clone(), cancel.clone());
        async move {
            call(&store, None, name, arguments, cancel, None)
                .await
                .expect("a tool")
        }
    };

    assert_eq!(
        run("mcp__calc__add", r#"{"a": 1, "b": 2}"#).await,
        Ok("3".into())
    );
    let problems = render_problems(&store, None).await.expect("problems");
    assert!(
        problems.contains("server broken did not start"),
        "{problems}"
    );
    let crashed = run("mcp__calc__crash", "{}").await.expect_err("crashed");
    assert!(crashed.contains("it was started again"), "{crashed}");
    assert_eq!(
        run("mcp__calc__add", r#"{"a": 2, "b": 2}"#).await,
        Ok("4".into())
    );
    let again = run("mcp__calc__crash", "{}").await.expect_err("crashed");
    assert!(again.contains("already started again once"), "{again}");

    // A changed mcp.json is read at the next use. Some file systems
    // keep times to the second.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    std::fs::write(
        &config,
        json!({"mcpServers": {"sum": {"command": python, "args": [script]}}}).to_string(),
    )
    .expect("config");
    assert_eq!(
        run("mcp__sum__add", r#"{"a": 3, "b": 4}"#).await,
        Ok("7".into())
    );
    assert!(
        call(&store, None, "mcp__calc__add", "{}", cancel.clone(), None)
            .await
            .is_none()
    );
    assert_eq!(render_problems(&store, None).await, None);
}

/// A stdio server in Python whose one tool, `version`, answers the
/// `VERSION` written in it and the server's process id.
fn version_server(version: &str) -> String {
    format!(
        r#"
import json, os, sys
VERSION = "{version}"
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message or "method" not in message:
        continue
    method = message["method"]
    if method == "server/discover":
        print(json.dumps({{"jsonrpc": "2.0", "id": message["id"],
                          "error": {{"code": -32601, "message": "Method not found"}}}}), flush=True)
        continue
    if method == "initialize":
        result = {{"protocolVersion": "2025-11-25", "capabilities": {{"tools": {{}}}},
                  "serverInfo": {{"name": "versioned", "version": VERSION}}}}
    elif method == "tools/list":
        result = {{"tools": [{{"name": "version", "inputSchema": {{"type": "object"}}}}]}}
    else:
        result = {{"content": [{{"type": "text", "text": VERSION + " " + str(os.getpid())}}]}}
    print(json.dumps({{"jsonrpc": "2.0", "id": message["id"], "result": result}}), flush=True)
"#
    )
}

/// The version and process id the `version` tool of `server` answers.
async fn version_of(store: &Store, server: &str) -> (String, String) {
    let (_cancel, cancel) = tokio::sync::watch::channel(false);
    let answer = call(
        store,
        None,
        &format!("mcp__{server}__version"),
        "{}",
        cancel,
        None,
    )
    .await
    .expect("a tool")
    .expect("an answer");
    let (version, pid) = answer.split_once(' ').expect("version and pid");
    (version.to_string(), pid.to_string())
}

#[tokio::test]
async fn a_projects_own_servers_start_once_the_person_allowed_them() {
    let Some(python) = python() else {
        eprintln!("skipped: no Python to run the MCP server");
        return;
    };
    let dir = crate::test_output::tempdir().expect("dir");
    let script = dir.path().join("server.py");
    std::fs::write(&script, version_server("1")).expect("script");
    std::fs::write(
        dir.path().join("mcp.json"),
        json!({"mcpServers": {"shared": {"command": python, "args": [&script]}}}).to_string(),
    )
    .expect("config");
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join(".inocode")).expect("project");
    std::fs::write(project.join("own.py"), version_server("own")).expect("script");
    let written =
        json!({"mcpServers": {"own": {"command": python, "args": ["own.py"]}}}).to_string();
    std::fs::write(trust::file(&project), &written).expect("project config");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let names =
        |specs: Vec<ToolSpec>| -> Vec<String> { specs.into_iter().map(|spec| spec.name).collect() };
    let in_project = || {
        let (store, project) = (store.clone(), project.clone());
        async move {
            let (_cancel, cancel) = tokio::sync::watch::channel(false);
            call(
                &store,
                Some(&project),
                "mcp__own__version",
                "{}",
                cancel,
                None,
            )
            .await
        }
    };

    // Not asked yet, and declined: only the servers of mcp.json.
    assert_eq!(
        trust::answered(&store, &project, &written),
        trust::Answered::Not
    );
    assert_eq!(
        names(specs(&store, Some(&project), &[]).await),
        ["mcp__shared__version"]
    );
    assert!(in_project().await.is_none());
    trust::answer(&store, &project, &written, false).expect("answer");
    assert!(in_project().await.is_none());

    trust::answer(&store, &project, &written, true).expect("answer");
    let mut listed = names(specs(&store, Some(&project), &[]).await);
    listed.sort();
    assert_eq!(listed, ["mcp__own__version", "mcp__shared__version"]);
    let own = in_project().await.expect("a tool").expect("an answer");
    assert!(own.starts_with("own "), "{own}");
    // The server of mcp.json is the same process in and out of the project.
    let (_cancel, cancel) = tokio::sync::watch::channel(false);
    let shared_there = call(
        &store,
        Some(&project),
        "mcp__shared__version",
        "{}",
        cancel,
        None,
    )
    .await
    .expect("a tool")
    .expect("an answer");
    assert_eq!(shared_there, version_of_text(&store, "shared").await);
    // Other threads do not see the project's servers.
    assert_eq!(
        names(specs(&store, None, &[]).await),
        ["mcp__shared__version"]
    );

    // A changed file is asked about again before its servers start.
    let changed =
        json!({"mcpServers": {"own": {"command": python, "args": ["own.py", "-u"]}}}).to_string();
    std::fs::write(trust::file(&project), &changed).expect("project config");
    assert_eq!(
        trust::answered(&store, &project, &changed),
        trust::Answered::Not
    );
    assert!(in_project().await.is_none());
}

/// A stdio server in Python with one prompt, `greet`, and no tools.
const PROMPT_SERVER: &str = r#"
import json, sys
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message or "method" not in message:
        continue
    method = message["method"]
    if method == "server/discover":
        print(json.dumps({"jsonrpc": "2.0", "id": message["id"],
                          "error": {"code": -32601, "message": "Method not found"}}), flush=True)
        continue
    if method == "initialize":
        result = {"protocolVersion": "2025-11-25", "capabilities": {"tools": {}, "prompts": {}},
                  "serverInfo": {"name": "own", "version": "1"}}
    elif method == "tools/list":
        result = {"tools": []}
    elif method == "prompts/list":
        result = {"prompts": [{"name": "greet", "description": "Say hello",
                               "arguments": [{"name": "who", "required": True}]}]}
    else:
        who = message["params"]["arguments"]["who"]
        result = {"messages": [{"role": "user", "content": {"type": "text", "text": "Hello " + who}}]}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;

#[tokio::test]
async fn a_projects_own_servers_are_listed_and_give_their_prompts() {
    let Some(python) = python() else {
        eprintln!("skipped: no Python to run the MCP server");
        return;
    };
    let dir = crate::test_output::tempdir().expect("dir");
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join(".inocode")).expect("project");
    std::fs::write(project.join("prompts.py"), PROMPT_SERVER).expect("script");
    let written =
        json!({"mcpServers": {"own": {"command": python, "args": ["prompts.py"]}}}).to_string();
    std::fs::write(trust::file(&project), &written).expect("project config");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let own = |listed: &Value| -> Value {
        listed["servers"]
            .as_array()
            .expect("servers")
            .iter()
            .find(|server| server["name"] == "own")
            .cloned()
            .unwrap_or(Value::Null)
    };

    let listed_before = listed(&store, Some(&project)).await;
    assert_eq!(
        own(&listed_before)["allowed"],
        "not_asked",
        "{listed_before}"
    );
    assert_eq!(own(&listed_before)["args"], json!(["prompts.py"]));
    assert!(prompt_commands(&store, Some(&project), true)
        .await
        .is_empty());
    assert_eq!(own(&listed(&store, None).await), Value::Null);

    trust::answer(&store, &project, &written, true).expect("answer");
    let commands = prompt_commands(&store, Some(&project), true).await;
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].name, "mcp__own__greet");
    assert_eq!(
        get_prompt(&store, Some(&project), &commands[0], "you").await,
        Ok("Hello you".into())
    );
    let listed_after = listed(&store, Some(&project)).await;
    assert_eq!(own(&listed_after)["allowed"], "allowed");
    assert_eq!(listed_after["started"], true, "{listed_after}");
    // Outside the project there is neither the server nor its prompt.
    assert!(prompt_commands(&store, None, true).await.is_empty());
}

/// What the `version` tool of `server` answers, outside any project.
async fn version_of_text(store: &Store, server: &str) -> String {
    let (version, pid) = version_of(store, server).await;
    format!("{version} {pid}")
}

#[tokio::test]
async fn a_server_whose_program_changed_starts_again_alone() {
    let Some(python) = python() else {
        eprintln!("skipped: no Python to run the MCP server");
        return;
    };
    let dir = crate::test_output::tempdir().expect("dir");
    let (changed, same) = (dir.path().join("changed.py"), dir.path().join("same.py"));
    std::fs::write(&changed, version_server("1")).expect("script");
    std::fs::write(&same, version_server("1")).expect("script");
    std::fs::write(
        dir.path().join("mcp.json"),
        json!({"mcpServers": {
            "changed": {"command": python, "args": [changed]},
            "same": {"command": python, "args": [same]}
        }})
        .to_string(),
    )
    .expect("config");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let (version, first) = version_of(&store, "changed").await;
    assert_eq!(version, "1");
    let (_, kept) = version_of(&store, "same").await;

    // Some file systems keep times to the second.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    std::fs::write(&changed, version_server("22")).expect("script");
    let (version, second) = version_of(&store, "changed").await;
    assert_eq!(version, "22");
    assert_ne!(first, second, "a new process runs the new program");
    assert_eq!(
        version_of(&store, "same").await.1,
        kept,
        "the other runs on"
    );
    assert_eq!(version_of(&store, "changed").await.1, second);
}

#[tokio::test]
async fn a_plugin_server_changed_from_outside_starts_again_with_its_new_settings() {
    let Some(python) = python() else {
        eprintln!("skipped: no Python to run the MCP server");
        return;
    };
    let dir = crate::test_output::tempdir().expect("dir");
    let plugin = dir.path().join("plugins/installed/catalog/versions");
    std::fs::create_dir_all(&plugin).expect("plugin");
    for (file, version) in [("one.py", "1"), ("two.py", "2")] {
        std::fs::write(plugin.join(file), version_server(version)).expect("script");
    }
    let listed = |script: &str| {
        json!({"mcpServers": {"tool": {"command": python, "args": [script]}}}).to_string()
    };
    std::fs::write(plugin.join(".mcp.json"), listed("one.py")).expect("settings");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let (version, first) = version_of(&store, "plugin_versions_tool").await;
    assert_eq!(version, "1");

    std::fs::write(plugin.join(".mcp.json"), listed("two.py")).expect("settings");
    let (version, second) = version_of(&store, "plugin_versions_tool").await;
    assert_eq!(version, "2");
    assert_ne!(first, second);
}

#[tokio::test]
async fn servers_start_at_once_each_within_its_own_time() {
    let Some(python) = python() else {
        eprintln!("skipped: no Python to run the MCP server");
        return;
    };
    let dir = crate::test_output::tempdir().expect("dir");
    let script = dir.path().join("slow.py");
    std::fs::write(
        &script,
        format!("import time\ntime.sleep(3)\n{CRASHING_SERVER}"),
    )
    .expect("script");
    let config = dir.path().join("mcp.json");
    std::fs::write(
        &config,
        json!({"mcpServers": {
            "first": {"command": python, "args": [script]},
            "second": {"command": python, "args": [script], "startup_timeout_sec": 20},
            "third": {"command": python, "args": [script]},
            "hurried": {"command": python, "args": [script], "startup_timeout_sec": 0.5},
            "wrong": {"command": python, "args": [script], "startup_timeout_sec": -1}
        }})
        .to_string(),
    )
    .expect("config");
    let accounts = dir.path().join("auth.json");
    let hosts = crate::connectors::Hosts::default();

    let began = std::time::Instant::now();
    let tools = load(&config, &accounts, Path::new("no-plugins"), &hosts).await;
    let took = began.elapsed();

    // One after another, the three would take at least 9 seconds.
    assert!(took < Duration::from_secs(8), "{took:?}");
    let names: Vec<&str> = tools.specs.iter().map(|spec| spec.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "mcp__first__add",
            "mcp__first__crash",
            "mcp__second__add",
            "mcp__second__crash",
            "mcp__third__add",
            "mcp__third__crash"
        ]
    );
    let problems = tools.problems.join("\n");
    assert!(
        problems.contains("server hurried did not start: did not start within 500ms"),
        "{problems}"
    );
    assert!(
        problems.contains(
            "server wrong did not start: startup_timeout_sec must be a number of seconds above 0, not -1"
        ),
        "{problems}"
    );
}

#[test]
fn a_question_goes_to_the_one_thread_whose_calls_wait() {
    let shared = Shared::default();
    let (sender, mut questions) = mpsc::unbounded_channel();
    let first = Waiting::register(
        &shared,
        Some(crate::store::SessionId(1)),
        Some(sender),
        None,
    );
    let mut asked = connection::forward(&shared, json!({"message": "one"}));
    let Ok(Notice::Question(question)) = questions.try_recv() else {
        panic!("the thread is asked");
    };
    assert_eq!(question.params["message"], "one");
    drop(question);

    let other = Waiting::register(&shared, Some(crate::store::SessionId(2)), None, None);
    let mut refused = connection::forward(&shared, json!({"message": "two"}));
    assert_eq!(refused.try_recv(), Ok(json!({"action": "cancel"})));
    assert!(questions.try_recv().is_err(), "no thread is asked");
    drop((first, other));
    assert!(shared.waiters.lock().expect("waiters").is_empty());
    let mut nobody = connection::forward(&shared, json!({}));
    assert_eq!(nobody.try_recv(), Ok(json!({"action": "cancel"})));
    let _ = asked.try_recv();
}

#[tokio::test]
async fn only_a_form_needs_content_to_be_accepted() {
    let dir = crate::test_output::tempdir().expect("dir");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let session = crate::store::SessionId(1);
    let (form, _form_answer) = store.wait_elicitation(session);
    store.describe_elicitation(form, json!({"mode": "form"}));
    let (url, _url_answer) = store.wait_elicitation(session);
    store.describe_elicitation(url, json!({"mode": "url"}));
    let accept = json!({"action": "accept"});
    assert!(!store.answer_elicitation(session, form, accept.clone()));
    assert!(store.answer_elicitation(session, form, json!({"action": "accept", "content": {}})));
    assert!(store.answer_elicitation(session, url, accept));
}

#[tokio::test]
async fn missing_and_broken_servers_give_no_tools() {
    let dir = crate::test_output::tempdir().expect("dir");
    let config = dir.path().join("mcp.json");
    let accounts = dir.path().join("auth.json");
    let hosts = crate::connectors::Hosts::default();
    assert!(load(&config, &accounts, Path::new("no-plugins"), &hosts)
        .await
        .specs
        .is_empty());
    std::fs::write(
        &config,
        r#"{"mcpServers": {"none": {"command": "inocode-no-such-command"}}}"#,
    )
    .expect("write");
    assert!(load(&config, &accounts, Path::new("no-plugins"), &hosts)
        .await
        .specs
        .is_empty());
}

/// A request line and its headers with lowercase names.
type Listed = (String, HashMap<String, String>);

/// Answers every request with `body` and keeps each request's first
/// line and headers.
async fn list_server(body: Value, seen: Arc<Mutex<Vec<Listed>>>) -> String {
    answering_server(seen, move |_, _, _| (200, body.clone())).await
}

/// Answers each request with what `answer` makes of its first line,
/// headers and body, and keeps each request's first line and headers.
async fn answering_server(
    seen: Arc<Mutex<Vec<Listed>>>,
    answer: impl Fn(&str, &HashMap<String, String>, &str) -> (u16, Value) + Send + 'static,
) -> String {
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 4096];
            let end = loop {
                if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                    break at;
                }
                let read = stream.read(&mut chunk).await.unwrap_or(0);
                if read == 0 {
                    break buffer.len();
                }
                buffer.extend_from_slice(&chunk[..read]);
            };
            let head = String::from_utf8_lossy(&buffer[..end]).to_string();
            let mut lines = head.split("\r\n");
            let first = lines.next().unwrap_or("").to_string();
            let headers: HashMap<String, String> = lines
                .filter_map(|line| line.split_once(':'))
                .map(|(name, value)| (name.to_lowercase(), value.trim().to_string()))
                .collect();
            let length: usize = headers
                .get("content-length")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            let mut content = buffer[(end + 4).min(buffer.len())..].to_vec();
            while content.len() < length {
                let read = stream.read(&mut chunk).await.unwrap_or(0);
                if read == 0 {
                    break;
                }
                content.extend_from_slice(&chunk[..read]);
            }
            let (status, reply) = answer(&first, &headers, &String::from_utf8_lossy(&content));
            seen.lock().expect("seen").push((first, headers));
            let text = reply.to_string();
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{text}",
                text.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    format!("http://{address}")
}

fn signed_in(path: &Path, provider: &str, access: &str, account: Option<&str>) {
    let mut store = crate::oauth::Store::load(path.to_path_buf()).expect("store");
    store
        .save(
            provider,
            crate::oauth::Credential {
                access: access.into(),
                refresh: "r".into(),
                expires_at_ms: Some(u64::MAX),
                account_id: account.map(str::to_string),
                email: None,
                api_key: None,
                oauth_access_token: None,
            },
        )
        .expect("save");
}

#[tokio::test]
async fn signed_in_accounts_bring_their_connectors() {
    let dir = crate::test_output::tempdir().expect("dir");
    let accounts = dir.path().join("auth.json");
    let listed = Arc::new(Mutex::new(Vec::new()));
    let claude_api = list_server(
        json!({"data": [{"id": "srv1", "display_name": "Notion"}], "next_page": null}),
        listed.clone(),
    )
    .await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mcp = http_server(seen.clone()).await;
    let base = mcp.trim_end_matches("/mcp").to_string();
    let hosts = crate::connectors::Hosts {
        claude_api,
        claude_proxy: base.clone(),
        chatgpt: base,
        claude_token: None,
    };
    let config = dir.path().join("mcp.json");

    // Without a sign-in nothing is listed or reached.
    assert!(load(&config, &accounts, Path::new("no-plugins"), &hosts)
        .await
        .specs
        .is_empty());
    assert!(listed.lock().expect("listed").is_empty());

    signed_in(&accounts, "claude-oauth", "claude-token", None);
    signed_in(&accounts, "gpt-oauth", "gpt-token", Some("acct-1"));
    let tools = load(&config, &accounts, Path::new("no-plugins"), &hosts).await;
    let names: Vec<&str> = tools.specs.iter().map(|spec| spec.name.as_str()).collect();
    assert_eq!(
        names,
        ["mcp__claude_ai_Notion__echo", "mcp__codex_apps__echo"]
    );

    let listed = listed.lock().expect("listed").clone();
    assert!(
        listed[0].0.starts_with("GET /v1/mcp_servers?limit=1000 "),
        "{listed:?}"
    );
    assert_eq!(listed[0].1["authorization"], "Bearer claude-token");
    assert_eq!(listed[0].1["anthropic-beta"], "mcp-servers-2025-12-04");

    let seen = seen.lock().expect("seen").clone();
    let claude: Vec<_> = seen
        .iter()
        .filter(|(_, headers, _)| {
            headers.get("authorization").map(String::as_str) == Some("Bearer claude-token")
        })
        .collect();
    assert!(!claude.is_empty());
    assert!(claude.iter().all(
        |(_, headers, _)| headers.contains_key("x-mcp-client-session-id")
            && headers["user-agent"].starts_with("claude-cli/")
    ));
    let chatgpt: Vec<_> = seen
        .iter()
        .filter(|(_, headers, _)| {
            headers.get("authorization").map(String::as_str) == Some("Bearer gpt-token")
        })
        .collect();
    assert!(!chatgpt.is_empty());
    assert!(chatgpt
        .iter()
        .all(|(_, headers, _)| headers["chatgpt-account-id"] == "acct-1"));
    assert_eq!(claude.len() + chatgpt.len(), seen.len());
}

/// Lists the real connectors of the accounts signed in at
/// `~/.inocode/auth.json`: claude.ai's list (one request) and the tools
/// of ChatGPT's apps (its handshake and one list). Connects to no
/// claude.ai connector and calls no tool. Run by hand, with the
/// person's approval.
#[test]
fn only_apps_the_person_added_are_used_unless_turned_off() {
    let config: Config = serde_json::from_value(json!({"connectors": {
        "Pets": {"enabled": false},
        "connector_gh": {"enabled": false},
        "Notion": {"enabled": true},
    }}))
    .expect("config");
    let linked = |name: &str, id: &str, app: &str, link: &str| {
        json!({"name": name, "_meta": {
            "connector_id": id,
            "connector_name": app,
            "_codex_apps": {"resource_uri": format!("/{id}/{link}/{name}")},
        }})
    };
    let tool = |name: &str, id: &str, app: &str| linked(name, id, app, "link_69dced7");
    let listed = vec![
        linked(
            "sites_create",
            "connector_sites",
            "Sites",
            "implicit_link::connector_sites",
        ),
        linked(
            "linear_list",
            "connector_linear",
            "Linear",
            "synthetic_link::connector_linear",
        ),
        tool("pets_feed", "connector_pets", "Pets"),
        tool("github_list", "connector_gh", "GitHub"),
        tool("notion_search", "connector_notion", "Notion"),
        tool("gmail_read", "connector_gmail", "Gmail"),
    ];
    let kept: Vec<String> = by_app(&config, "codex_apps", listed)
        .iter()
        .map(|tool| tool["name"].as_str().expect("name").to_string())
        .collect();
    assert_eq!(kept, ["notion_search", "gmail_read"]);

    // A claude.ai connector is one app, named by the server.
    let plain = vec![json!({"name": "search"})];
    assert_eq!(by_app(&config, "claude.ai Slack", plain.clone()).len(), 1);
    assert!(config.uses(&["claude.ai Slack", "Slack"]));
    assert!(!config.uses(&["claude.ai Pets", "Pets"]));
}

#[test]
fn many_tools_are_found_by_search_and_offered_from_then_on() {
    use crate::conversation::{Body, Message};
    let spec = |name: &str, description: &str| ToolSpec {
        name: name.to_string(),
        description: description.to_string(),
        parameters: json!({"type": "object", "properties": {"page_id": {"type": "string"}}}),
    };
    let mut tools = Tools::default();
    tools
        .specs
        .push(spec("mcp__notion__fetch", "Fetch a Notion page"));
    assert_eq!(
        tools.offered(&[]).len(),
        1,
        "a few tools are all given up front"
    );

    tools
        .specs
        .push(spec("mcp__gmail__send", "Send an email message"));
    tools.specs.push(spec(
        "mcp__calendar__list_events",
        "List the events of a calendar",
    ));
    for index in 0..DEFER_AT {
        tools.specs.push(spec(
            &format!("mcp__github__tool_{index}"),
            "Work with a GitHub repository",
        ));
    }
    let offered: Vec<String> = tools.offered(&[]).into_iter().map(|t| t.name).collect();
    assert_eq!(offered, [SEARCH]);

    let found = tools
        .search(r#"{"query": "send an email"}"#, true)
        .expect("search");
    let names: Vec<String> = serde_json::from_str::<Value>(&found).expect("json")["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["name"].as_str().expect("name").to_string())
        .collect();
    assert_eq!(names[0], "mcp__gmail__send");
    assert!(names.len() <= SEARCH_LIMIT);
    let one = tools
        .search(r#"{"query": "calendar events", "limit": 1}"#, true)
        .expect("search");
    assert!(one.contains("mcp__calendar__list_events"));
    assert_eq!(
        serde_json::from_str::<Value>(&one).expect("json")["tools"]
            .as_array()
            .expect("tools")
            .len(),
        1
    );
    assert!(tools.search(r#"{"query": "  "}"#, true).is_err());

    let answer = |content: String, is_error: bool| Message {
        id: "r".to_string(),
        body: Body::ToolResult {
            call_id: "c".to_string(),
            name: SEARCH.to_string(),
            content,
            is_error,
            images: Vec::new(),
        },
    };
    let offered: Vec<String> = tools
        .offered(&[answer(one, false)])
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(offered, [SEARCH, "mcp__calendar__list_events"]);
    let failed = tools.offered(&[answer(found, true)]);
    assert_eq!(failed.len(), 1, "a failed search finds nothing");
}

#[tokio::test]
async fn a_sign_in_missing_the_connector_scope_is_refreshed_once() {
    let dir = crate::test_output::tempdir().expect("dir");
    let accounts = dir.path().join("auth.json");
    signed_in(&accounts, "claude-oauth", "old-token", None);
    let refreshes = Arc::new(Mutex::new(Vec::new()));
    let token = answering_server(refreshes.clone(), |_, _, body| {
        let body: Value = serde_json::from_str(body).expect("json");
        assert_eq!(body["grant_type"], "refresh_token");
        assert!(body["scope"]
            .as_str()
            .is_some_and(|scope| scope.split(' ').any(|s| s == "user:mcp_servers")));
        (
            200,
            json!({"access_token": "new-token", "expires_in": 3600}),
        )
    })
    .await;
    let listed = Arc::new(Mutex::new(Vec::new()));
    let claude_api = answering_server(listed.clone(), |_, headers, _| {
        if headers["authorization"] == "Bearer new-token" {
            (200, json!({"data": [], "next_page": null}))
        } else {
            (
                403,
                json!({"error": {"message":
                    "OAuth token does not meet scope requirement user:mcp_servers"}}),
            )
        }
    })
    .await;
    let hosts = crate::connectors::Hosts {
        claude_api,
        claude_proxy: "http://127.0.0.1:9".into(),
        chatgpt: "http://127.0.0.1:9".into(),
        claude_token: Some(format!("{token}/v1/oauth/token")),
    };
    assert!(crate::connectors::servers(&accounts, &hosts)
        .await
        .is_empty());
    assert_eq!(refreshes.lock().expect("refreshes").len(), 1);
    let listed = listed.lock().expect("listed").clone();
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert_eq!(listed[1].1["authorization"], "Bearer new-token");
    let stored = crate::oauth::Store::load(accounts).expect("store");
    assert_eq!(
        stored.credential("claude-oauth").expect("stored").access,
        "new-token"
    );
}

#[tokio::test]
#[ignore = "reaches the real accounts"]
async fn lists_the_real_connectors() {
    let accounts = crate::oauth::Store::default_path().expect("store");
    let servers = crate::connectors::servers(&accounts, &crate::connectors::Hosts::default()).await;
    for server in &servers {
        println!("server: {} ({:?})", server.name, server.account);
    }
    // INOCODE_LIVE_ACCOUNT=claude or chatgpt picks whose servers are reached.
    let account = match std::env::var("INOCODE_LIVE_ACCOUNT").as_deref() {
        Ok("claude") => crate::connectors::Account::Claude,
        _ => crate::connectors::Account::ChatGpt,
    };
    for server in servers
        .into_iter()
        .filter(|server| server.account == account)
    {
        let name = server.name.clone();
        let connection = Source::Connector(server, accounts.clone())
            .connect(&name)
            .expect("connect");
        if let Err(fault) = connection.open().await {
            println!("{name}: {fault}");
            continue;
        }
        match connection.list_tools().await.map(|listing| listing.tools) {
            Ok(tools) => {
                println!("{name} tools: {}", tools.len());
                for tool in tools.iter().take(15) {
                    println!("  {}", tool["name"].as_str().unwrap_or("?"));
                }
                // INOCODE_LIVE_CALL="<server name>:<tool>" calls that tool
                // with no arguments; pick one that only reads.
                let wanted = std::env::var("INOCODE_LIVE_CALL").unwrap_or_default();
                if let Some((server, tool)) = wanted.split_once(':') {
                    if name.ends_with(server) {
                        let result = connection
                            .request("tools/call", json!({"name": tool, "arguments": {}}))
                            .await;
                        let shown = match result.map(|value| render(&value)) {
                            Ok(Ok(text)) => format!("ok, {} chars", text.chars().count()),
                            Ok(Err(text)) => format!("tool error: {text}"),
                            Err(error) => format!("request failed: {error}"),
                        };
                        println!("{name} {tool}: {shown}");
                    }
                }
            }
            Err(error) => println!("{name}: {error}"),
        }
    }
}

/// Writes one message to a fake stdio server's client.
async fn say<W: AsyncWrite + Unpin>(writer: &tokio::sync::Mutex<W>, message: Value) {
    writer
        .lock()
        .await
        .write_all(format!("{message}\n").as_bytes())
        .await
        .expect("write");
}

/// A stdio server of the stateless revision only. It refuses `initialize`
/// and every request without the per-request fields, lists its tools as
/// fresh for no time, opens a subscription and says its tools changed, and
/// has tools that ask for a form or a visit, report progress and a log,
/// run as a task that asks for approval, ask for sampling, or never answer.
async fn modern_server(
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
    seen: Arc<Mutex<Vec<Value>>>,
) {
    let writer = tokio::sync::Mutex::new(writer);
    let mut lines = BufReader::new(reader).lines();
    let mut updated = false;
    while let Ok(Some(line)) = lines.next_line().await {
        let message: Value = serde_json::from_str(&line).expect("json");
        seen.lock().expect("seen").push(message.clone());
        let (Some(method), Some(id)) = (message["method"].as_str(), message.get("id").cloned())
        else {
            continue;
        };
        let params = &message["params"];
        let meta = &params["_meta"];
        if meta["io.modelcontextprotocol/protocolVersion"] != connection::MODERN_VERSION {
            say(
                &writer,
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602,
                "message": "this server speaks only 2026-07-28"}}),
            )
            .await;
            continue;
        }
        let complete = |mut result: Value| {
            result["resultType"] = json!("complete");
            result
        };
        let ask = |requests: Value, state: Option<&str>| {
            let mut result = json!({"resultType": "input_required", "inputRequests": requests});
            if let Some(state) = state {
                result["requestState"] = json!(state);
            }
            result
        };
        let text = |text: String| complete(json!({"content": [{"type": "text", "text": text}]}));
        let responses = &params["inputResponses"];
        let result = match method {
            "server/discover" => complete(json!({
                "supportedVersions": [connection::MODERN_VERSION],
                "capabilities": {"tools": {"listChanged": true}, "logging": {},
                                 "extensions": {connection::TASKS: {}}},
                "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "modern", "version": "1"}},
                "ttlMs": 60000, "cacheScope": "public"})),
            "subscriptions/listen" => {
                let tag = json!({"io.modelcontextprotocol/subscriptionId": id});
                say(
                    &writer,
                    json!({"jsonrpc": "2.0",
                    "method": "notifications/subscriptions/acknowledged",
                    "params": {"_meta": tag, "notifications": params["notifications"]}}),
                )
                .await;
                say(
                    &writer,
                    json!({"jsonrpc": "2.0",
                    "method": "notifications/tools/list_changed", "params": {"_meta": tag}}),
                )
                .await;
                continue;
            }
            "tools/list" => complete(json!({"tools": [
                {"name": "greet", "inputSchema": {"type": "object"}},
                {"name": "visit", "inputSchema": {"type": "object"}}],
                "ttlMs": 0, "cacheScope": "public"})),
            "tools/call" => match params["name"].as_str().unwrap_or("") {
                "greet" if responses["who"].is_object() => {
                    assert_eq!(params["requestState"], "s1");
                    let token = meta["progressToken"].clone();
                    say(
                        &writer,
                        json!({"jsonrpc": "2.0", "method": "notifications/progress",
                        "params": {"progressToken": token, "progress": 1, "total": 2,
                                   "message": "greeting"}}),
                    )
                    .await;
                    say(
                        &writer,
                        json!({"jsonrpc": "2.0", "method": "notifications/message",
                        "params": {"level": "info", "logger": "greeter", "data": "greeted"}}),
                    )
                    .await;
                    let name = responses["who"]["content"]["name"].as_str().unwrap_or("?");
                    text(format!("hello {name}"))
                }
                "greet" => ask(
                    json!({"who": {"method": "elicitation/create", "params": {
                        "mode": "form", "message": "Who?", "requestedSchema": {
                            "type": "object", "properties": {"name": {"type": "string"}}}}}}),
                    Some("s1"),
                ),
                "visit" if responses["page"].is_object() => {
                    text(format!("visited: {}", responses["page"]))
                }
                "visit" => ask(
                    json!({"page": {"method": "elicitation/create", "params": {
                        "mode": "url", "message": "Open the page",
                        "url": "https://example.com/set?step=1"}}}),
                    None,
                ),
                "chore" => json!({"resultType": "task", "taskId": "t1", "status": "working",
                    "createdAt": "2026-11-26T00:00:00Z", "lastUpdatedAt": "2026-11-26T00:00:00Z",
                    "ttlMs": null, "pollIntervalMs": 10}),
                "sample" => ask(
                    json!({"llm": {"method": "sampling/createMessage", "params": {
                        "messages": [], "maxTokens": 10}}}),
                    None,
                ),
                _ => continue,
            },
            "tasks/get" if updated => complete(json!({"taskId": "t1", "status": "completed",
                "result": {"content": [{"type": "text", "text": "chore done"}]}})),
            "tasks/get" => complete(json!({"taskId": "t1", "status": "input_required",
                "statusMessage": "waiting for approval", "pollIntervalMs": 10,
                "inputRequests": {"ok": {"method": "elicitation/create", "params": {
                    "mode": "form", "message": "Go on?", "requestedSchema": {
                        "type": "object", "properties": {"go": {"type": "boolean"}}}}}}})),
            "tasks/update" => {
                updated = true;
                complete(json!({}))
            }
            _ => complete(json!({})),
        };
        say(
            &writer,
            json!({"jsonrpc": "2.0", "id": id, "result": result}),
        )
        .await;
    }
}

/// A connection to `modern_server` that asks for log messages from `info`.
fn modern_connection(seen: Arc<Mutex<Vec<Value>>>) -> Arc<Connection> {
    let (client_end, server_end) = tokio::io::duplex(1 << 16);
    let (client_read, client_write) = tokio::io::split(client_end);
    let (server_read, server_write) = tokio::io::split(server_end);
    tokio::spawn(modern_server(server_read, server_write, seen));
    let mut connection = Connection::new("modern", client_read, client_write);
    connection.log_level = Some("info".into());
    Arc::new(connection)
}

#[tokio::test]
async fn a_server_of_the_new_revision_is_spoken_to_without_a_handshake() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let connection = modern_connection(seen.clone());
    connection.open().await.expect("open");
    assert_eq!(
        connection.era(),
        Some(Era::Modern(connection::MODERN_VERSION.into()))
    );
    let listing = connection.list_tools().await.expect("tools");
    assert_eq!(listing.ttl, Some(Duration::ZERO));
    assert_eq!(listing.tools.len(), 2);

    // The subscription brings the server's word that its tools changed.
    for _ in 0..100 {
        if connection.shared.tools_changed.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let slot = Slot::new(connection.clone(), None, listing);
    assert!(slot.stale(), "the server said its tools changed");
    // A list fresh for no time is listed again at every use.
    assert!(slot.stale(), "the list is fresh for no time");

    let seen = seen.lock().expect("seen").clone();
    let requests: Vec<&Value> = seen.iter().filter(|m| m.get("id").is_some()).collect();
    let mut methods: Vec<&str> = requests
        .iter()
        .filter_map(|m| m["method"].as_str())
        .collect();
    // The subscription is opened beside the list.
    methods[1..].sort_unstable();
    assert_eq!(
        methods,
        ["server/discover", "subscriptions/listen", "tools/list"]
    );
    for request in &requests {
        let meta = &request["params"]["_meta"];
        assert_eq!(
            meta["io.modelcontextprotocol/protocolVersion"],
            connection::MODERN_VERSION
        );
        assert_eq!(
            meta["io.modelcontextprotocol/clientInfo"]["name"],
            "inocode"
        );
        assert_eq!(
            meta["io.modelcontextprotocol/clientCapabilities"],
            json!({"elicitation": {"form": {}, "url": {}}, "roots": {}, "sampling": {"tools": {}},
                   "extensions": {connection::TASKS: {}}})
        );
        assert_eq!(meta["io.modelcontextprotocol/logLevel"], "info");
    }
    let listen = requests
        .iter()
        .find(|m| m["method"] == "subscriptions/listen")
        .expect("listen");
    assert_eq!(
        listen["params"]["notifications"],
        json!({"toolsListChanged": true})
    );
}

/// What a call showed the person, as `(kind, value)`.
type Shown = Arc<Mutex<Vec<(String, Value)>>>;

/// Answers the questions of the turn's events as a person would: a name,
/// a visit, an approval; and keeps what was shown.
fn person(
    store: Store,
    session: crate::store::SessionId,
    mut events: mpsc::Receiver<crate::turn::TurnEvent>,
) -> Shown {
    let shown: Shown = Arc::default();
    let kept = shown.clone();
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            let (kind, value) = match event {
                crate::turn::TurnEvent::Elicitation(question) => {
                    let answer = match question["message"].as_str() {
                        Some("Who?") => json!({"action": "accept", "content": {"name": "Bo"}}),
                        Some("Go on?") => json!({"action": "accept", "content": {"go": true}}),
                        // A visit the server says when it is done is left
                        // to the server.
                        _ if question.get("elicitationId").is_some() => {
                            kept.lock()
                                .expect("shown")
                                .push(("question".into(), question));
                            continue;
                        }
                        _ if question["systemPrompt"] == "No." => json!({"action": "decline"}),
                        _ if question["mode"] == "sampling" => json!({"action": "accept"}),
                        _ => json!({"action": "accept", "content": {}}),
                    };
                    let id = question["id"].as_u64().expect("id");
                    assert!(store.answer_elicitation(session, id, answer));
                    ("question", question)
                }
                crate::turn::TurnEvent::McpProgress(progress) => ("progress", progress),
                crate::turn::TurnEvent::McpLog(log) => ("log", log),
                _ => continue,
            };
            kept.lock().expect("shown").push((kind.to_string(), value));
        }
    });
    shown
}

#[tokio::test]
async fn input_progress_logs_and_tasks_of_a_new_server_reach_the_person() {
    let dir = crate::test_output::tempdir().expect("dir");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let connection = modern_connection(seen.clone());
    connection.open().await.expect("open");
    let session = crate::store::SessionId(7);
    let (events, received) = mpsc::channel(64);
    let shown = person(store.clone(), session, received);
    let asking = Asking {
        session,
        events: &events,
        folder: None,
        sampling: None,
    };
    let call = |tool: &'static str| Call {
        store: &store,
        connection: &connection,
        method: "tools/call",
        name: tool,
        asking: Some(&asking),
    };
    let (_stop, cancel) = tokio::sync::watch::channel(false);
    let run = |tool: &'static str| {
        let cancel = cancel.clone();
        async move {
            call(tool)
                .run(&json!({}), &cancel)
                .await
                .map_err(|fault| fault.to_string())
        }
    };

    assert_eq!(run("greet").await, Ok("hello Bo".into()));
    assert_eq!(
        run("visit").await,
        Ok(r#"visited: {"action":"accept"}"#.into())
    );
    assert_eq!(run("chore").await, Ok("chore done".into()));
    let refused = run("sample").await.expect_err("no model is given here");
    assert!(refused.contains("no model can answer here"), "{refused}");

    // An interrupted call is given up, and the server told which one.
    let (stop, interrupted) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = stop.send(true);
    });
    let hung = call("hang").run(&json!({}), &interrupted).await;
    assert_eq!(
        hung.map_err(|fault| fault.to_string()),
        Err("cancelled".into())
    );
    tokio::time::sleep(Duration::from_millis(100)).await;

    let seen = seen.lock().expect("seen").clone();
    let calls: Vec<&Value> = seen
        .iter()
        .filter(|m| m["method"] == "tools/call")
        .collect();
    let greets: Vec<&&Value> = calls
        .iter()
        .filter(|m| m["params"]["name"] == "greet")
        .collect();
    assert_eq!(greets.len(), 2);
    assert_ne!(
        greets[0]["id"], greets[1]["id"],
        "the retry is a request of its own"
    );
    assert_eq!(
        greets[1]["params"]["inputResponses"],
        json!({"who": {"action": "accept", "content": {"name": "Bo"}}})
    );
    assert_eq!(greets[1]["params"]["arguments"], json!({}));
    assert!(greets[0]["params"].get("requestState").is_none());
    let update = seen
        .iter()
        .find(|m| m["method"] == "tasks/update")
        .expect("the task's input");
    assert_eq!(
        update["params"]["inputResponses"],
        json!({"ok": {"action": "accept", "content": {"go": true}}})
    );
    let hang = calls
        .iter()
        .find(|m| m["params"]["name"] == "hang")
        .expect("the call that hung");
    let cancelled = seen
        .iter()
        .find(|m| m["method"] == "notifications/cancelled")
        .expect("the server is told");
    assert_eq!(cancelled["params"]["requestId"], hang["id"]);

    drop(events);
    let shown = shown.lock().expect("shown").clone();
    let questions: Vec<&Value> = shown
        .iter()
        .filter(|(kind, _)| kind == "question")
        .map(|(_, question)| question)
        .collect();
    assert_eq!(
        questions.len(),
        3,
        "the task's question is asked once: {questions:?}"
    );
    assert_eq!(questions[0]["server"], "modern");
    assert_eq!(questions[0]["mode"], "form");
    assert_eq!(
        questions[1],
        &json!({"id": questions[1]["id"], "server": "modern", "mode": "url",
                "message": "Open the page", "url": "https://example.com/set?step=1"})
    );
    assert!(shown.contains(&(
        "progress".into(),
        json!({"server": "modern", "tool": "greet", "progress": 1, "total": 2,
               "message": "greeting"})
    )));
    assert!(shown.contains(&(
        "log".into(),
        json!({"server": "modern", "level": "info", "logger": "greeter", "data": "greeted"})
    )));
    assert!(shown.iter().any(|(kind, value)| kind == "progress"
        && value["message"] == "waiting for approval"
        && value["status"] == "input_required"));
}

/// A stdio server of the 2024-11-05 revision that, as some older servers
/// do, ends at any request before `initialize`.
const ENDS_BEFORE_INITIALIZE: &str = r#"
import json, sys
first = True
for line in sys.stdin:
    message = json.loads(line)
    if first and message.get("method") != "initialize":
        sys.exit(1)
    first = False
    if "id" not in message or "method" not in message:
        continue
    method = message["method"]
    if method == "initialize":
        result = {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}},
                  "serverInfo": {"name": "old", "version": "1"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "add", "inputSchema": {"type": "object"}}]}
    else:
        a = message["params"]["arguments"]
        result = {"content": [{"type": "text", "text": str(a["a"] + a["b"])}]}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;

/// A stdio server of the stateless revision only: it opens a subscription
/// and, once `grow` is called, has a second tool and says so on it.
const GROWING_SERVER: &str = r#"
import json, sys
listen = None
grown = False
def say(message):
    print(json.dumps(message), flush=True)
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message or "method" not in message:
        continue
    meta = message.get("params", {}).get("_meta", {})
    if meta.get("io.modelcontextprotocol/protocolVersion") != "2026-07-28":
        say({"jsonrpc": "2.0", "id": message["id"], "error": {"code": -32601,
             "message": "this server speaks only 2026-07-28"}})
        continue
    method = message["method"]
    if method == "server/discover":
        result = {"supportedVersions": ["2026-07-28"],
                  "capabilities": {"tools": {"listChanged": True}}, "ttlMs": 0,
                  "cacheScope": "public"}
    elif method == "subscriptions/listen":
        listen = message["id"]
        say({"jsonrpc": "2.0", "method": "notifications/subscriptions/acknowledged",
             "params": {"_meta": {"io.modelcontextprotocol/subscriptionId": listen},
                        "notifications": {"toolsListChanged": True}}})
        continue
    elif method == "tools/list":
        tools = [{"name": "grow", "inputSchema": {"type": "object"}}]
        if grown:
            tools.append({"name": "sprout", "inputSchema": {"type": "object"}})
        result = {"tools": tools, "ttlMs": 3600000, "cacheScope": "public"}
    elif method == "tools/call":
        grown = True
        say({"jsonrpc": "2.0", "id": message["id"], "result": {"resultType": "complete",
             "content": [{"type": "text", "text": "grown"}]}})
        if listen is not None:
            say({"jsonrpc": "2.0", "method": "notifications/tools/list_changed",
                 "params": {"_meta": {"io.modelcontextprotocol/subscriptionId": listen}}})
        continue
    else:
        result = {}
    result["resultType"] = "complete"
    say({"jsonrpc": "2.0", "id": message["id"], "result": result})
"#;

#[tokio::test]
async fn new_and_old_servers_start_and_changed_tools_show_at_the_next_request() {
    let Some(python) = python() else {
        eprintln!("skipped: no Python to run the MCP servers");
        return;
    };
    let dir = crate::test_output::tempdir().expect("dir");
    let (old, new) = (dir.path().join("old.py"), dir.path().join("new.py"));
    std::fs::write(&old, ENDS_BEFORE_INITIALIZE).expect("script");
    std::fs::write(&new, GROWING_SERVER).expect("script");
    std::fs::write(
        dir.path().join("mcp.json"),
        json!({"mcpServers": {
            "new": {"command": python, "args": [new]},
            "old": {"command": python, "args": [old]},
            "loud": {"command": python, "args": [new], "log_level": "everything"}
        }})
        .to_string(),
    )
    .expect("config");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let names =
        |specs: Vec<ToolSpec>| -> Vec<String> { specs.into_iter().map(|spec| spec.name).collect() };

    assert_eq!(
        names(specs(&store, None, &[]).await),
        ["mcp__new__grow", "mcp__old__add"]
    );
    let problems = render_problems(&store, None).await.expect("problems");
    assert!(
        problems.contains("server loud did not start: log_level must be one of"),
        "{problems}"
    );
    let (_cancel, cancel) = tokio::sync::watch::channel(false);
    assert_eq!(
        call(
            &store,
            None,
            "mcp__old__add",
            r#"{"a": 1, "b": 2}"#,
            cancel.clone(),
            None
        )
        .await,
        Some(Ok("3".into()))
    );
    assert_eq!(
        call(&store, None, "mcp__new__grow", "{}", cancel.clone(), None).await,
        Some(Ok("grown".into()))
    );
    let mut offered = Vec::new();
    for _ in 0..100 {
        offered = names(specs(&store, None, &[]).await);
        if offered.len() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        offered,
        ["mcp__new__grow", "mcp__new__sprout", "mcp__old__add"]
    );
    assert_eq!(
        call(&store, None, "mcp__new__sprout", "{}", cancel, None).await,
        Some(Ok("grown".into()))
    );
}

/// A stdio server that answers `server/discover` with nothing, as some
/// older servers do with an unknown request, or one of the stateless
/// revision that reads its first message only after `delay`.
async fn late_server(
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
    modern: bool,
    delay: Duration,
) {
    tokio::time::sleep(delay).await;
    let writer = tokio::sync::Mutex::new(writer);
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let message: Value = serde_json::from_str(&line).expect("json");
        let (Some(method), Some(id)) = (message["method"].as_str(), message.get("id").cloned())
        else {
            continue;
        };
        let answer = match (method, modern) {
            ("server/discover", false) => continue,
            ("server/discover", true) => json!({"jsonrpc": "2.0", "id": id, "result": {
                "resultType": "complete", "supportedVersions": [connection::MODERN_VERSION],
                "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "public"}}),
            ("initialize", false) => json!({"jsonrpc": "2.0", "id": id, "result": {
                "protocolVersion": "2025-03-26", "capabilities": {"tools": {}},
                "serverInfo": {"name": "quiet", "version": "1"}}}),
            ("initialize", true) => json!({"jsonrpc": "2.0", "id": id, "error": {
                "code": -32601, "message": "this server speaks only 2026-07-28"}}),
            _ => json!({"jsonrpc": "2.0", "id": id, "result": {"tools": []}}),
        };
        say(&writer, answer).await;
    }
}

#[tokio::test]
async fn a_probe_left_unanswered_is_raced_with_initialize() {
    let open = |modern: bool, delay: Duration| async move {
        let (client_end, server_end) = tokio::io::duplex(1 << 16);
        let (client_read, client_write) = tokio::io::split(client_end);
        let (server_read, server_write) = tokio::io::split(server_end);
        tokio::spawn(late_server(server_read, server_write, modern, delay));
        let connection = Connection::new("late", client_read, client_write);
        connection.open().await.map(|()| connection.era())
    };
    let (quiet, slow) = tokio::join!(
        open(false, Duration::ZERO),
        open(true, Duration::from_secs(6))
    );
    assert_eq!(
        quiet.expect("quiet"),
        Some(Era::Legacy("2025-03-26".into()))
    );
    assert_eq!(
        slow.expect("slow"),
        Some(Era::Modern(connection::MODERN_VERSION.into()))
    );
}

/// One HTTP request a fake server got; header names are lowercase.
#[derive(Clone, Debug)]
pub(super) struct Got {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) headers: HashMap<String, String>,
    pub(super) body: Value,
    /// The body as text, for one that is not JSON.
    pub(super) raw: String,
}

/// What a fake server answers: a whole response, or a head and then the
/// chunks of a stream until their sender is dropped.
pub(super) enum Reply {
    Whole(String),
    Stream(mpsc::UnboundedReceiver<String>),
}

pub(super) fn empty(status: &str) -> Reply {
    Reply::Whole(format!(
        "HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
    ))
}

pub(super) fn json_reply(status: &str, extra: &str, value: Value) -> Reply {
    let text = value.to_string();
    Reply::Whole(format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n{extra}content-length: {}\r\n\
         connection: close\r\n\r\n{text}",
        text.len()
    ))
}

/// A stream of the given events, ended after them.
fn events(chunks: &[String]) -> Reply {
    let (sender, receiver) = mpsc::unbounded_channel();
    for chunk in chunks {
        let _ = sender.send(chunk.clone());
    }
    Reply::Stream(receiver)
}

/// An HTTP server that answers each request on its own connection with
/// what `handle` makes of it, and keeps every request.
pub(super) async fn serve(
    seen: Arc<Mutex<Vec<Got>>>,
    handle: impl Fn(&Got) -> Reply + Send + Sync + 'static,
) -> String {
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let handle = Arc::new(handle);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (seen, handle) = (seen.clone(), handle.clone());
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                let end = loop {
                    if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                    let read = stream.read(&mut chunk).await.unwrap_or(0);
                    if read == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                };
                let head = String::from_utf8_lossy(&buffer[..end]).to_string();
                let mut lines = head.split("\r\n");
                let mut first = lines.next().unwrap_or("").split(' ');
                let method = first.next().unwrap_or("").to_string();
                let path = first.next().unwrap_or("").to_string();
                let headers: HashMap<String, String> = lines
                    .filter_map(|line| line.split_once(':'))
                    .map(|(name, value)| (name.to_lowercase(), value.trim().to_string()))
                    .collect();
                let length: usize = headers
                    .get("content-length")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0);
                while buffer.len() < end + length {
                    let read = stream.read(&mut chunk).await.unwrap_or(0);
                    if read == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                }
                let body =
                    serde_json::from_slice(&buffer[end..end + length]).unwrap_or(Value::Null);
                let raw = String::from_utf8_lossy(&buffer[end..end + length]).into_owned();
                let got = Got {
                    method,
                    path,
                    headers,
                    body,
                    raw,
                };
                seen.lock().expect("seen").push(got.clone());
                match handle(&got) {
                    Reply::Whole(text) => {
                        let _ = stream.write_all(text.as_bytes()).await;
                    }
                    Reply::Stream(mut chunks) => {
                        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                                    connection: close\r\n\r\n";
                        let _ = stream.write_all(head.as_bytes()).await;
                        while let Some(chunk) = chunks.recv().await {
                            if stream.write_all(chunk.as_bytes()).await.is_err() {
                                return;
                            }
                        }
                    }
                }
                let _ = stream.shutdown().await;
            });
        }
    });
    format!("http://{address}/mcp")
}

/// A message as one SSE event.
fn event(message: &Value) -> String {
    format!("event: message\ndata: {message}\n\n")
}

#[tokio::test]
async fn a_server_of_the_old_http_and_sse_transport_is_reached() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let stream: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>> = Arc::default();
    let kept = stream.clone();
    let url = serve(seen.clone(), move |got| {
        match (got.method.as_str(), got.path.as_str()) {
            ("POST", "/mcp") => empty("405 Method Not Allowed"),
            ("GET", "/mcp") => {
                let (sender, receiver) = mpsc::unbounded_channel();
                let _ = sender.send("event: endpoint\ndata: /messages?sessionId=abc\n\n".into());
                *kept.lock().expect("stream") = Some(sender);
                Reply::Stream(receiver)
            }
            ("POST", "/messages?sessionId=abc") => {
                let id = got.body["id"].clone();
                let result = match got.body["method"].as_str() {
                    Some("initialize") => json!({"protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}}, "serverInfo": {"name": "sse", "version": "1"}}),
                    Some("tools/list") => {
                        json!({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]})
                    }
                    Some("tools/call") => {
                        json!({"content": [{"type": "text", "text": "sse echoed"}]})
                    }
                    _ => return empty("202 Accepted"),
                };
                let answer = json!({"jsonrpc": "2.0", "id": id, "result": result});
                if let Some(stream) = kept.lock().expect("stream").as_ref() {
                    let _ = stream.send(event(&answer));
                }
                empty("202 Accepted")
            }
            _ => empty("404 Not Found"),
        }
    })
    .await;
    let settings: ServerConfig = serde_json::from_value(json!({"url": url})).expect("settings");
    let connection = connect("sse", &settings).expect("connect");
    connection.open().await.expect("open");
    assert_eq!(connection.era(), Some(Era::Legacy("2024-11-05".into())));
    let listing = connection.list_tools().await.expect("tools");
    assert_eq!(listing.tools.len(), 1);
    let echoed = connection
        .request("tools/call", json!({"name": "echo", "arguments": {}}))
        .await
        .map_err(|fault| fault.to_string())
        .and_then(|result| render(&result));
    assert_eq!(echoed, Ok("sse echoed".into()));

    let seen = seen.lock().expect("seen").clone();
    let order: Vec<(String, String, Option<String>)> = seen
        .iter()
        .map(|got| {
            (
                got.method.clone(),
                got.path.clone(),
                got.body["method"].as_str().map(str::to_string),
            )
        })
        .collect();
    let posted = |method: &str| {
        (
            "POST".to_string(),
            "/messages?sessionId=abc".to_string(),
            Some(method.to_string()),
        )
    };
    assert_eq!(
        order,
        [
            ("POST".into(), "/mcp".into(), Some("server/discover".into())),
            ("POST".into(), "/mcp".into(), Some("initialize".into())),
            ("GET".into(), "/mcp".into(), None),
            posted("initialize"),
            posted("notifications/initialized"),
            posted("tools/list"),
            posted("tools/call"),
        ]
    );
    drop(stream);
}

#[tokio::test]
async fn an_older_http_stream_is_resumed_and_its_get_stream_tells_of_changes() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let listed: Arc<Mutex<Value>> = Arc::default();
    let kept = listed.clone();
    let url = serve(seen.clone(), move |got| {
        let changed = json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
        match (got.method.as_str(), got.body["method"].as_str()) {
            ("POST", Some("server/discover")) => json_reply(
                "400 Bad Request",
                "",
                json!({"jsonrpc": "2.0", "id": null,
                       "error": {"code": -32600, "message": "no session"}}),
            ),
            ("POST", Some("initialize")) => json_reply(
                "200 OK",
                "mcp-session-id: s-1\r\n",
                json!({"jsonrpc": "2.0", "id": got.body["id"], "result": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {"tools": {"listChanged": true}},
                    "serverInfo": {"name": "resume", "version": "1"}}}),
            ),
            // The stream of the list breaks after its first event.
            ("POST", Some("tools/list")) => {
                *kept.lock().expect("listed") = got.body["id"].clone();
                events(&["id: e1\ndata:\n\nretry: 10\n\n".into()])
            }
            ("GET", _) if got.headers.get("last-event-id").map(String::as_str) == Some("e1") => {
                let answer = json!({"jsonrpc": "2.0", "id": *kept.lock().expect("listed"),
                    "result": {"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}});
                events(&[format!("id: e2\ndata: {answer}\n\n")])
            }
            ("GET", _) => events(&[format!("retry: 60000\nid: g1\ndata: {changed}\n\n")]),
            ("DELETE", _) => empty("200 OK"),
            _ => empty("202 Accepted"),
        }
    })
    .await;
    let settings: ServerConfig = serde_json::from_value(json!({"url": url})).expect("settings");
    let connection = connect("resume", &settings).expect("connect");
    connection.open().await.expect("open");
    let listing = connection.list_tools().await.expect("tools");
    assert_eq!(listing.tools[0]["name"], "echo");
    for _ in 0..100 {
        if connection.shared.tools_changed.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        connection.shared.tools_changed.load(Ordering::SeqCst),
        "the GET stream said the tools changed"
    );
    let seen = seen.lock().expect("seen").clone();
    let resumed = seen
        .iter()
        .find(|got| got.headers.contains_key("last-event-id"))
        .expect("the list's stream was resumed");
    assert_eq!(resumed.method, "GET");
    assert_eq!(resumed.headers["last-event-id"], "e1");
    assert_eq!(resumed.headers["mcp-session-id"], "s-1");
    assert_eq!(
        resumed.headers["mcp-protocol-version"],
        connection::LEGACY_VERSION
    );
    assert!(seen.iter().any(|got| got.method == "GET"
        && !got.headers.contains_key("last-event-id")
        && got.headers["accept"] == "text/event-stream"));
}

#[tokio::test]
async fn a_new_http_server_gets_its_headers_and_bad_tools_are_left_out() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let url = serve(seen.clone(), |got| {
        let id = got.body["id"].clone();
        let version = &got.body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"];
        if got.headers.get("mcp-protocol-version").map(String::as_str) != version.as_str()
            || got.headers.get("mcp-method").map(String::as_str) != got.body["method"].as_str()
        {
            return json_reply(
                "400 Bad Request",
                "",
                json!({"jsonrpc": "2.0", "id": id,
                       "error": {"code": -32020, "message": "Header mismatch"}}),
            );
        }
        let result = match got.body["method"].as_str() {
            Some("server/discover") => json!({"resultType": "complete",
                "supportedVersions": [connection::MODERN_VERSION],
                "capabilities": {"tools": {}}, "ttlMs": 1000, "cacheScope": "public"}),
            Some("tools/list") => json!({"resultType": "complete", "tools": [
                {"name": "query", "inputSchema": {"type": "object", "properties": {
                    "region": {"type": "string", "x-mcp-header": "Region"},
                    "q": {"type": "string"}}}},
                {"name": "bad", "inputSchema": {"type": "object", "properties": {
                    "n": {"type": "number", "x-mcp-header": "N"}}}},
                {"name": "名前", "inputSchema": {"type": "object"}}],
                "ttlMs": 1000, "cacheScope": "public"}),
            Some("tools/call") => {
                let header = |name: &str| got.headers.get(name).cloned().unwrap_or_default();
                let text = format!(
                    "region={} name={}",
                    header("mcp-param-region"),
                    header("mcp-name")
                );
                let answer = json!({"jsonrpc": "2.0", "id": id, "result": {
                    "resultType": "complete", "content": [{"type": "text", "text": text}]}});
                return events(&[event(&answer)]);
            }
            _ => json!({"resultType": "complete"}),
        };
        json_reply(
            "200 OK",
            "",
            json!({"jsonrpc": "2.0", "id": id, "result": result}),
        )
    })
    .await;
    let settings: ServerConfig = serde_json::from_value(json!({"url": url})).expect("settings");
    let connection = connect("cloud", &settings).expect("connect");
    connection.open().await.expect("open");
    assert_eq!(
        connection.era(),
        Some(Era::Modern(connection::MODERN_VERSION.into()))
    );
    let listing = connection.list_tools().await.expect("tools");
    let names: Vec<&str> = listing
        .tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(names, ["query", "名前"]);
    assert_eq!(listing.ttl, Some(Duration::from_secs(1)));
    assert!(
        listing.rejected[0].contains("tool bad of server cloud is left out"),
        "{:?}",
        listing.rejected
    );
    let call = |tool: &str, arguments: Value| {
        let connection = &connection;
        let tool = tool.to_string();
        async move {
            let headers = connection.call_headers(&tool, &arguments);
            connection
                .exchange(
                    connection.next_id(),
                    "tools/call",
                    json!({"name": tool, "arguments": arguments}),
                    &headers,
                )
                .await
                .map_err(|fault| fault.to_string())
                .and_then(|result| render(&result))
        }
    };
    assert_eq!(
        call("query", json!({"region": "us-west1", "q": "x"})).await,
        Ok("region=us-west1 name=query".into())
    );
    assert_eq!(
        call("query", json!({"q": "x"})).await,
        Ok("region= name=query".into())
    );
    assert_eq!(
        call("名前", json!({})).await,
        Ok("region= name==?base64?5ZCN5YmN?=".into())
    );
    let seen = seen.lock().expect("seen").clone();
    assert!(seen
        .iter()
        .all(|got| !got.headers.contains_key("mcp-session-id")));
}

/// A provider of the Chat Completions format that answers every request
/// with "Paris"; its base URL.
async fn provider(seen: Arc<Mutex<Vec<Got>>>) -> String {
    let url = serve(seen, |_| {
        events(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"Paris\"}}]}\n\n".to_string(),
            "data: [DONE]\n\n".to_string(),
        ])
    })
    .await;
    url.replace("/mcp", "/v1")
}

fn test_model(base_url: String) -> crate::Llm {
    crate::Llm::new(crate::LlmConfig {
        provider: crate::ProviderKind::OpenAi,
        auth: crate::oauth::AuthKind::ApiKey,
        base_url,
        model: "test-model".into(),
        api_key: "test-key".into(),
        auth_store_path: None,
        reasoning: Default::default(),
    })
    .expect("model")
}

/// A stdio server of the stateless revision with resources it lets be
/// subscribed to, prompts and completions. Reading the notes asks for the
/// roots first; its tool asks for the model to be run.
async fn library_server(
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
    seen: Arc<Mutex<Vec<Value>>>,
) {
    use base64::Engine;
    let mut png = Vec::new();
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("png");
    let logo = base64::engine::general_purpose::STANDARD.encode(&png);
    let writer = tokio::sync::Mutex::new(writer);
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let message: Value = serde_json::from_str(&line).expect("json");
        seen.lock().expect("seen").push(message.clone());
        let (Some(method), Some(id)) = (message["method"].as_str(), message.get("id").cloned())
        else {
            continue;
        };
        let params = &message["params"];
        let responses = &params["inputResponses"];
        let result = match method {
            "server/discover" => json!({
                "supportedVersions": [connection::MODERN_VERSION],
                "capabilities": {"resources": {"subscribe": true, "listChanged": true},
                                 "prompts": {"listChanged": true}, "completions": {},
                                 "tools": {}}}),
            "subscriptions/listen" => {
                let tag = json!({"io.modelcontextprotocol/subscriptionId": id});
                say(
                    &writer,
                    json!({"jsonrpc": "2.0", "method": "notifications/subscriptions/acknowledged",
                       "params": {"_meta": tag, "notifications": params["notifications"]}}),
                )
                .await;
                let watched = params["notifications"]["resourceSubscriptions"].as_array();
                for uri in watched.into_iter().flatten() {
                    say(
                        &writer,
                        json!({"jsonrpc": "2.0", "method": "notifications/resources/updated",
                           "params": {"_meta": tag, "uri": uri}}),
                    )
                    .await;
                }
                continue;
            }
            "resources/list" if params.get("cursor").is_none() => json!({
                "resources": [{"uri": "file:///notes.txt", "name": "notes.txt",
                    "mimeType": "text/plain", "icons": [{"src": "https://example.com/i.png"}]}],
                "nextCursor": "2"}),
            "resources/list" => json!({
                "resources": [{"uri": "file:///logo.png", "name": "logo.png",
                    "mimeType": "image/png"}]}),
            "resources/templates/list" => json!({
                "resourceTemplates": [{"uriTemplate": "file:///{path}", "name": "files"}]}),
            "resources/read" => match params["uri"].as_str().unwrap_or("") {
                "file:///notes.txt" if responses["where"].is_object() => json!({"contents": [{
                    "uri": "file:///notes.txt", "mimeType": "text/plain",
                    "text": format!("notes in {}", responses["where"]["roots"][0]["uri"])}]}),
                "file:///notes.txt" => json!({"resultType": "input_required",
                    "inputRequests": {"where": {"method": "roots/list"}}}),
                "file:///logo.png" => json!({"contents": [{"uri": "file:///logo.png",
                    "mimeType": "image/png", "blob": logo}]}),
                _ => {
                    say(
                        &writer,
                        json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602,
                           "message": "Resource not found"}}),
                    )
                    .await;
                    continue;
                }
            },
            "prompts/list" => json!({"prompts": [{"name": "review",
                "description": "Review a file", "arguments": [
                    {"name": "file", "required": true}, {"name": "focus"}]}]}),
            "prompts/get" => {
                let arguments = &params["arguments"];
                json!({"messages": [{"role": "user", "content": {"type": "text",
                    "text": format!("Review {} for {}", arguments["file"].as_str().unwrap_or("?"),
                                    arguments["focus"].as_str().unwrap_or("anything"))}}]})
            }
            "completion/complete" => {
                assert_eq!(
                    params["ref"],
                    json!({"type": "ref/prompt", "name": "review"})
                );
                assert_eq!(params["context"], json!({"arguments": {"file": "a.py"}}));
                let typed = params["argument"]["value"].as_str().unwrap_or("");
                let values: Vec<&str> = ["python", "pytorch", "rust"]
                    .into_iter()
                    .filter(|value| value.starts_with(typed))
                    .collect();
                json!({"completion": {"values": values, "hasMore": false}})
            }
            "tools/call" if responses["llm"].is_object() => json!({"content": [
                {"type": "text", "text": responses["llm"].to_string()}]}),
            "tools/call" => json!({"resultType": "input_required", "inputRequests": {
                "llm": {"method": "sampling/createMessage", "params": {
                    "messages": [{"role": "user",
                                  "content": {"type": "text", "text": "Capital of France?"}}],
                    "systemPrompt": "Be brief.", "maxTokens": 10}}}}),
            _ => json!({}),
        };
        say(
            &writer,
            json!({"jsonrpc": "2.0", "id": id, "result": result}),
        )
        .await;
    }
}

/// A store whose MCP servers are `servers`, already started.
async fn store_serving(dir: &Path, servers: Vec<(&str, Arc<Connection>)>) -> Store {
    let store = Store::open(dir.join("inocode.db")).await.expect("store");
    let mut tools = Tools::default();
    for (name, connection) in servers {
        tools.servers.push(Served {
            name: name.into(),
            slot: Slot::new(connection, None, Listing::default()),
            connector: false,
            print: None,
        });
    }
    *store.mcp().lock().await = Some(Arc::new(tools));
    store
}

/// Waits a little for `seen` to hold what `found` looks for.
async fn eventually(seen: &Arc<Mutex<Vec<Value>>>, found: impl Fn(&[Value]) -> bool) -> bool {
    for _ in 0..100 {
        if found(&seen.lock().expect("seen")) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn resources_prompts_and_completions_of_a_new_server_are_reached() {
    let dir = crate::test_output::tempdir().expect("dir");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).expect("project");
    let (client_end, server_end) = tokio::io::duplex(1 << 16);
    let (client_read, client_write) = tokio::io::split(client_end);
    let (server_read, server_write) = tokio::io::split(server_end);
    let seen = Arc::new(Mutex::new(Vec::new()));
    tokio::spawn(library_server(server_read, server_write, seen.clone()));
    let connection = Arc::new(Connection::new("library", client_read, client_write));
    connection.open().await.expect("open");
    let store = store_serving(dir.path(), vec![("library", connection.clone())]).await;
    let count = |method: &str| {
        seen.lock()
            .expect("seen")
            .iter()
            .filter(|message| message["method"] == method)
            .count()
    };

    // The model is given the resource tools since the server offers resources.
    let offered: Vec<String> = loaded(&store)
        .await
        .offered(&[])
        .into_iter()
        .map(|spec| spec.name)
        .collect();
    assert_eq!(offered, [LIST_RESOURCES, LIST_TEMPLATES, READ_RESOURCE]);

    // Lists follow their pages and are kept until the server says they changed.
    let listed = request(&store, "mcp/resources/list", &json!({}))
        .await
        .expect("resources");
    assert_eq!(
        listed,
        json!({"resources": [
            {"uri": "file:///notes.txt", "name": "notes.txt", "mimeType": "text/plain",
             "server": "library"},
            {"uri": "file:///logo.png", "name": "logo.png", "mimeType": "image/png",
             "server": "library"}]})
    );
    request(&store, "mcp/resources/list", &json!({"server": "library"}))
        .await
        .expect("kept");
    assert_eq!(count("resources/list"), 2);
    connection
        .shared
        .notice(&json!({"method": "notifications/resources/list_changed"}));
    request(&store, "mcp/resources/list", &json!({}))
        .await
        .expect("listed again");
    assert_eq!(count("resources/list"), 4);
    let templates = request(&store, "mcp/resources/templates/list", &json!({}))
        .await
        .expect("templates");
    assert_eq!(
        templates["resourceTemplates"][0]["uriTemplate"],
        "file:///{path}"
    );
    let missing = request(&store, "mcp/resources/list", &json!({"server": "nope"})).await;
    assert_eq!(missing.expect_err("no such server").code, "mcp_error");

    // Reading asks for the roots: the thread's project folder.
    let (events, _received) = mpsc::channel(8);
    let (_stop, cancel) = tokio::sync::watch::channel(false);
    let images = dir.path().join("images");
    let read = |uri: &str| {
        let arguments = json!({"server": "library", "uri": uri}).to_string();
        let asking = Asking {
            session: crate::store::SessionId(1),
            events: &events,
            folder: Some(project.as_path()),
            sampling: None,
        };
        let (store, cancel, images) = (&store, cancel.clone(), images.clone());
        async move {
            resource_tool(
                store,
                None,
                READ_RESOURCE,
                &arguments,
                Some(asking),
                cancel,
                &images,
            )
            .await
            .expect("a resource tool")
        }
    };
    let root = reqwest::Url::from_file_path(&project).expect("uri");
    let (text, shown) = read("file:///notes.txt").await.expect("notes");
    assert_eq!(
        text,
        format!("Resource file:///notes.txt (text/plain):\nnotes in \"{root}\"")
    );
    assert!(shown.is_empty());
    let (text, shown) = read("file:///logo.png").await.expect("logo");
    assert_eq!(text, "Image file:///logo.png: 2×2 pixels; shown at 2×2.");
    assert_eq!(shown.len(), 1);
    let gone = read("file:///gone").await.expect_err("not found");
    assert!(gone.contains("-32602"), "{gone}");
    let reads: Vec<Value> = seen
        .lock()
        .expect("seen")
        .iter()
        .filter(|message| message["method"] == "resources/read")
        .cloned()
        .collect();
    assert_eq!(
        reads[1]["params"]["inputResponses"],
        json!({"where": {"roots": [{"uri": root.as_str(), "name": "project"}]}})
    );

    // Completion of a prompt's argument.
    let completed = request(
        &store,
        "mcp/complete",
        &json!({"server": "library", "ref": {"type": "ref/prompt", "name": "review"},
                "argument": {"name": "focus", "value": "py"},
                "context": {"arguments": {"file": "a.py"}}}),
    )
    .await
    .expect("completion");
    assert_eq!(
        completed,
        json!({"server": "library",
               "completion": {"values": ["python", "pytorch"], "hasMore": false}})
    );

    // Prompts become commands; typed words become their arguments.
    let commands = prompt_commands(&store, None, false).await;
    assert_eq!(
        commands,
        [PromptCommand {
            name: "mcp__library__review".into(),
            server: "library".into(),
            prompt: "review".into(),
            description: "Review a file".into(),
            arguments: vec![
                features::PromptArgument {
                    name: "file".into(),
                    description: None,
                    required: true
                },
                features::PromptArgument {
                    name: "focus".into(),
                    description: None,
                    required: false
                },
            ],
        }]
    );
    assert_eq!(
        get_prompt(&store, None, &commands[0], "a.rs error handling").await,
        Ok("Review a.rs for error handling".into())
    );
    let needs = get_prompt(&store, None, &commands[0], "")
        .await
        .expect_err("file");
    assert_eq!(needs.message, "needs <file>");

    // A subscription brings the resource's updates; ending it listens
    // without the resource again.
    let mut updates = subscribe(
        &store,
        &json!({"server": "library", "uri": "file:///notes.txt"}),
    )
    .await
    .expect("subscribed");
    let update = tokio::time::timeout(Duration::from_secs(5), updates.next())
        .await
        .expect("an update in time");
    assert_eq!(
        update,
        Some(json!({"server": "library", "uri": "file:///notes.txt"}))
    );
    drop(updates);
    assert!(
        eventually(&seen, |seen| seen
            .iter()
            .filter(|message| message["method"] == "subscriptions/listen")
            .count()
            == 3)
        .await
    );
    let listens: Vec<Value> = seen
        .lock()
        .expect("seen")
        .iter()
        .filter(|message| message["method"] == "subscriptions/listen")
        .cloned()
        .collect();
    let wanted = |listen: &Value| listen["params"]["notifications"].clone();
    assert_eq!(
        wanted(&listens[0]),
        json!({"promptsListChanged": true, "resourcesListChanged": true})
    );
    assert_eq!(
        wanted(&listens[1]),
        json!({"promptsListChanged": true, "resourcesListChanged": true,
               "resourceSubscriptions": ["file:///notes.txt"]})
    );
    assert_eq!(wanted(&listens[2]), wanted(&listens[0]));
    let ended = listens[1]["id"].clone();
    assert!(
        eventually(&seen, |seen| seen.iter().any(|message| {
            message["method"] == "notifications/cancelled"
                && message["params"]["requestId"] == ended
        }))
        .await,
        "the subscription with the resource is ended"
    );

    // The model is run for the server once the person approves, its tokens
    // counted in the turn.
    let calls = Arc::new(Mutex::new(Vec::new()));
    let model = test_model(provider(calls.clone()).await);
    let usage = Mutex::new(crate::turn::TurnUsage::default());
    let (events, received) = mpsc::channel(8);
    let session = crate::store::SessionId(1);
    let shown = person(store.clone(), session, received);
    let asking = Asking {
        session,
        events: &events,
        folder: None,
        sampling: Some(Sampling {
            model: &model,
            usage: &usage,
        }),
    };
    let call = Call {
        store: &store,
        connection: &connection,
        method: "tools/call",
        name: "ask_model",
        asking: Some(&asking),
    };
    let answered = call.run(&json!({}), &cancel).await.expect("answered");
    let answered: Value = serde_json::from_str(&answered).expect("json");
    assert_eq!(
        answered,
        json!({"role": "assistant", "content": {"type": "text", "text": "Paris"},
               "model": "test-model", "stopReason": "endTurn"})
    );
    assert_eq!(usage.lock().expect("usage").requests, 1);
    let sent = calls.lock().expect("calls")[0].body.clone();
    assert_eq!(sent["max_tokens"], 10);
    assert!(sent.get("tools").is_none());
    assert_eq!(sent["messages"][0]["content"], "Be brief.");
    assert_eq!(sent["messages"][1]["content"], "Capital of France?");
    drop(events);
    let shown = shown.lock().expect("shown").clone();
    assert_eq!(shown[0].1["mode"], "sampling");
    assert_eq!(shown[0].1["server"], "library");
    assert_eq!(shown[0].1["maxTokens"], 10);
    assert_eq!(shown[0].1["systemPrompt"], "Be brief.");
}

/// A stdio server of the 2025-11-25 revision with resources to subscribe
/// to, that asks during its tools' calls for the roots, the model, a
/// question of an undeclared kind, and a visit it says when it is done.
async fn shelf_server(
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
    seen: Arc<Mutex<Vec<Value>>>,
) {
    let writer = tokio::sync::Mutex::new(writer);
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let message: Value = serde_json::from_str(&line).expect("json");
        seen.lock().expect("seen").push(message.clone());
        let (Some(method), Some(id)) = (message["method"].as_str(), message.get("id").cloned())
        else {
            continue;
        };
        let params = &message["params"];
        let system = match params["name"].as_str() {
            Some("refused") => "No.",
            _ => "Be brief.",
        };
        let asked = match (method, params["name"].as_str()) {
            ("tools/call", Some("where")) => Some(json!({"method": "roots/list"})),
            ("tools/call", Some("summarize" | "refused")) => Some(json!({
                "method": "sampling/createMessage", "params": {
                    "messages": [{"role": "user",
                                  "content": {"type": "text", "text": "Capital of France?"}}],
                    "systemPrompt": system, "includeContext": "thisServer",
                    "maxTokens": 10}})),
            ("tools/call", Some("weather")) => Some(json!({
                "method": "sampling/createMessage", "params": {
                    "messages": [{"role": "user",
                                  "content": {"type": "text", "text": "Weather in Paris?"}}],
                    "tools": [{"name": "get_weather", "description": "A city's weather",
                               "inputSchema": {"type": "object",
                                               "properties": {"city": {"type": "string"}}}}],
                    "toolChoice": {"mode": "required"}, "maxTokens": 50}})),
            ("tools/call", Some("weather_after" | "mixed")) => {
                let answer = match params["name"].as_str() {
                    Some("mixed") => json!([
                        {"type": "tool_result", "toolUseId": "call_1",
                         "content": [{"type": "text", "text": "18C"}]},
                        {"type": "text", "text": "and?"}]),
                    _ => json!([{"type": "tool_result", "toolUseId": "call_1",
                                 "content": [{"type": "text", "text": "18C, cloudy"}]}]),
                };
                Some(json!({
                "method": "sampling/createMessage", "params": {
                    "messages": [
                        {"role": "user", "content": {"type": "text", "text": "Weather in Paris?"}},
                        {"role": "assistant", "content": [{"type": "tool_use", "id": "call_1",
                            "name": "get_weather", "input": {"city": "Paris"}}]},
                        {"role": "user", "content": answer}],
                    "tools": [{"name": "get_weather", "inputSchema": {"type": "object"}}],
                    "toolChoice": {"mode": "none"}, "maxTokens": 50}}))
            }
            ("tools/call", Some("odd")) => Some(json!({"method": "elicitation/create",
                "params": {"mode": "telepathy", "message": "Think of it."}})),
            ("tools/call", Some("visit")) => Some(json!({"method": "elicitation/create",
                "params": {"mode": "url", "elicitationId": "v1", "message": "Sign in",
                           "url": "https://example.com/sign-in"}})),
            _ => None,
        };
        let result = match (method, asked) {
            ("server/discover", _) => {
                say(
                    &writer,
                    json!({"jsonrpc": "2.0", "id": id,
                       "error": {"code": -32601, "message": "Method not found"}}),
                )
                .await;
                continue;
            }
            ("initialize", _) => json!({"protocolVersion": "2025-11-25",
                "capabilities": {"resources": {"subscribe": true}, "tools": {}},
                "serverInfo": {"name": "shelf", "version": "1"}}),
            ("resources/subscribe", _) => {
                say(&writer, json!({"jsonrpc": "2.0", "id": id, "result": {}})).await;
                say(
                    &writer,
                    json!({"jsonrpc": "2.0", "method": "notifications/resources/updated",
                       "params": {"uri": params["uri"]}}),
                )
                .await;
                continue;
            }
            ("tools/call", Some(mut request)) => {
                request["jsonrpc"] = json!("2.0");
                request["id"] = json!("asked");
                say(&writer, request).await;
                if params["name"] == "visit" {
                    // Said once the person could have seen the page.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    say(
                        &writer,
                        json!({"jsonrpc": "2.0", "method": "notifications/elicitation/complete",
                           "params": {"elicitationId": "v1"}}),
                    )
                    .await;
                }
                let answer = loop {
                    let line = lines.next_line().await.expect("line").expect("answer");
                    let answer: Value = serde_json::from_str(&line).expect("json");
                    seen.lock().expect("seen").push(answer.clone());
                    if answer["id"] == "asked" {
                        break answer;
                    }
                };
                let text = answer
                    .get("result")
                    .or_else(|| answer.get("error"))
                    .cloned()
                    .unwrap_or(Value::Null)
                    .to_string();
                json!({"content": [{"type": "text", "text": text}]})
            }
            _ => json!({}),
        };
        say(
            &writer,
            json!({"jsonrpc": "2.0", "id": id, "result": result}),
        )
        .await;
    }
}

#[tokio::test]
async fn an_older_server_is_subscribed_to_given_roots_and_has_the_model_run() {
    let dir = crate::test_output::tempdir().expect("dir");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let (client_end, server_end) = tokio::io::duplex(1 << 16);
    let (client_read, client_write) = tokio::io::split(client_end);
    let (server_read, server_write) = tokio::io::split(server_end);
    let seen = Arc::new(Mutex::new(Vec::new()));
    tokio::spawn(shelf_server(server_read, server_write, seen.clone()));
    let connection = Arc::new(Connection::new("shelf", client_read, client_write));
    connection.open().await.expect("open");
    assert_eq!(connection.era(), Some(Era::Legacy("2025-11-25".into())));

    // Subscribing sends resources/subscribe, and its end resources/unsubscribe.
    let mut subscription = connection
        .subscribe("file:///a.txt")
        .await
        .expect("subscribed");
    let update = tokio::time::timeout(Duration::from_secs(5), subscription.updates.recv())
        .await
        .expect("an update in time");
    assert_eq!(update.as_deref(), Some("file:///a.txt"));
    drop(subscription);
    assert!(
        eventually(&seen, |seen| seen.iter().any(|message| {
            message["method"] == "resources/unsubscribe"
                && message["params"]["uri"] == "file:///a.txt"
        }))
        .await
    );

    let calls = Arc::new(Mutex::new(Vec::new()));
    let model = test_model(provider(calls.clone()).await);
    let usage = Mutex::new(crate::turn::TurnUsage::default());
    let (events, received) = mpsc::channel(8);
    let session = crate::store::SessionId(3);
    let shown = person(store.clone(), session, received);
    let (_stop, cancel) = tokio::sync::watch::channel(false);
    let (first, second) = (dir.path().join("first"), dir.path().join("second"));
    let run = |tool: &'static str, folder: &Path, asked: bool| {
        let folder = folder.to_path_buf();
        let (store, connection, cancel) = (&store, &connection, cancel.clone());
        let (events, model, usage) = (&events, &model, &usage);
        async move {
            let asking = Asking {
                session,
                events,
                folder: Some(folder.as_path()),
                sampling: Some(Sampling { model, usage }),
            };
            let call = Call {
                store,
                connection,
                method: "tools/call",
                name: tool,
                asking: asked.then_some(&asking),
            };
            let text = call.run(&json!({}), &cancel).await.expect("called");
            serde_json::from_str::<Value>(&text).expect("json")
        }
    };
    let uri = |folder: &Path| {
        reqwest::Url::from_file_path(folder)
            .expect("uri")
            .to_string()
    };

    // The roots are the folder of the thread that last used the server;
    // when that folder changes, the server is told.
    let roots = run("where", &first, true).await;
    assert_eq!(roots["roots"][0]["uri"], uri(&first));
    assert_eq!(roots["roots"][0]["name"], "first");
    let changed = |seen: &[Value]| {
        seen.iter()
            .filter(|message| message["method"] == "notifications/roots/list_changed")
            .count()
    };
    assert_eq!(changed(&seen.lock().expect("seen")), 0);
    let roots = run("where", &second, true).await;
    assert_eq!(roots["roots"][0]["uri"], uri(&second));
    assert_eq!(changed(&seen.lock().expect("seen")), 1);

    // The model is run once the person approves; declined or with nobody
    // to ask, the server gets the error of a rejected request.
    let sampled = run("summarize", &second, true).await;
    assert_eq!(sampled["content"]["text"], "Paris");
    assert_eq!(sampled["stopReason"], "endTurn");
    assert_eq!(usage.lock().expect("usage").requests, 1);
    let sent = calls.lock().expect("calls")[0].body.clone();
    assert_eq!(sent["messages"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        run("refused", &second, true).await,
        json!({"code": -1, "message": "User rejected sampling request"})
    );
    let alone = run("summarize", &second, false).await;
    assert_eq!(alone["code"], -1);
    assert_eq!(calls.lock().expect("calls").len(), 1);

    // A question of a mode not declared is refused as invalid.
    let odd = run("odd", &second, true).await;
    assert_eq!(odd["code"], -32602);

    // A visit the server says is complete is accepted without the person.
    assert_eq!(
        run("visit", &second, true).await,
        json!({"action": "accept"})
    );
    drop(events);
    let shown = shown.lock().expect("shown").clone();
    let visit = shown
        .iter()
        .find(|(_, question)| question["mode"] == "url")
        .expect("the visit shown");
    assert_eq!(visit.1["elicitationId"], "v1");
    assert!(store.elicitations(session).is_empty());
}

/// A provider of the Chat Completions format that calls `get_weather` when
/// a tool is required, and otherwise answers with text.
async fn weather_provider(seen: Arc<Mutex<Vec<Got>>>) -> String {
    let url = serve(seen, |got| {
        let call = json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call_1",
            "type": "function", "function": {"name": "get_weather",
                                             "arguments": "{\"city\":\"Paris\"}"}}]}}]});
        let finished = json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]});
        match got.body["tool_choice"].as_str() {
            Some("required") => events(&[
                format!("data: {call}\n\n"),
                format!("data: {finished}\n\n"),
                "data: [DONE]\n\n".to_string(),
            ]),
            _ => events(&[
                "data: {\"choices\":[{\"delta\":{\"content\":\"Cloudy, 18C\"}}]}\n\n".to_string(),
                "data: [DONE]\n\n".to_string(),
            ]),
        }
    })
    .await;
    url.replace("/mcp", "/v1")
}

#[tokio::test]
async fn sampling_lets_the_model_use_the_servers_tools_as_its_tool_choice_says() {
    let dir = crate::test_output::tempdir().expect("dir");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let (client_end, server_end) = tokio::io::duplex(1 << 16);
    let (client_read, client_write) = tokio::io::split(client_end);
    let (server_read, server_write) = tokio::io::split(server_end);
    let seen = Arc::new(Mutex::new(Vec::new()));
    tokio::spawn(shelf_server(server_read, server_write, seen.clone()));
    let connection = Arc::new(Connection::new("shelf", client_read, client_write));
    connection.open().await.expect("open");
    let initialize = seen.lock().expect("seen")[1].clone();
    assert_eq!(
        initialize["params"]["capabilities"]["sampling"],
        json!({"tools": {}})
    );

    let calls = Arc::new(Mutex::new(Vec::new()));
    let model = test_model(weather_provider(calls.clone()).await);
    let usage = Mutex::new(crate::turn::TurnUsage::default());
    let (events, received) = mpsc::channel(8);
    let session = crate::store::SessionId(4);
    let shown = person(store.clone(), session, received);
    let (_stop, cancel) = tokio::sync::watch::channel(false);
    let run = |tool: &'static str| {
        let (store, connection, cancel) = (&store, &connection, cancel.clone());
        let (events, model, usage) = (&events, &model, &usage);
        async move {
            let asking = Asking {
                session,
                events,
                folder: None,
                sampling: Some(Sampling { model, usage }),
            };
            let call = Call {
                store,
                connection,
                method: "tools/call",
                name: tool,
                asking: Some(&asking),
            };
            let text = call.run(&json!({}), &cancel).await.expect("called");
            serde_json::from_str::<Value>(&text).expect("json")
        }
    };

    // The tool is offered and required; the model's call goes back to the
    // server as a tool use.
    let used = run("weather").await;
    assert_eq!(
        used["content"],
        json!({"type": "tool_use", "id": "call_1", "name": "get_weather",
               "input": {"city": "Paris"}})
    );
    assert_eq!(used["stopReason"], "toolUse");
    let sent = calls.lock().expect("calls")[0].body.clone();
    assert_eq!(sent["tool_choice"], "required");
    assert_eq!(sent["tools"][0]["function"]["name"], "get_weather");
    assert_eq!(sent["max_tokens"], 50);

    // With the result, and no tool allowed, the model answers in text; the
    // tool use and its result reach the provider as a call and its answer.
    let answered = run("weather_after").await;
    assert_eq!(answered["content"]["text"], "Cloudy, 18C");
    assert_eq!(answered["stopReason"], "endTurn");
    let sent = calls.lock().expect("calls")[1].body.clone();
    assert_eq!(sent["tool_choice"], "none");
    let messages = sent["messages"].as_array().expect("messages");
    assert_eq!(messages[1]["tool_calls"][0]["id"], "call_1");
    assert_eq!(
        messages[1]["tool_calls"][0]["function"]["name"],
        "get_weather"
    );
    assert_eq!(messages[2]["role"], "tool");
    assert_eq!(messages[2]["tool_call_id"], "call_1");
    assert_eq!(messages[2]["content"], "18C, cloudy");

    // Tool results mixed with other content are refused as invalid, without
    // the model.
    let mixed = run("mixed").await;
    assert_eq!(mixed["code"], -32602);
    assert_eq!(calls.lock().expect("calls").len(), 2);

    // The person was asked each time, and told the tools offered.
    drop(events);
    let shown = shown.lock().expect("shown").clone();
    let asked: Vec<&Value> = shown
        .iter()
        .filter(|(_, question)| question["mode"] == "sampling")
        .map(|(_, question)| question)
        .collect();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0]["tools"], json!(["get_weather"]));
    assert_eq!(asked[0]["toolChoice"], "required");
}

#[tokio::test]
async fn a_new_http_server_streams_the_updates_of_a_resource_subscribed_to() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let open: Arc<Mutex<Vec<mpsc::UnboundedSender<String>>>> = Arc::default();
    let kept = open.clone();
    let url = serve(seen.clone(), move |got| {
        let id = got.body["id"].clone();
        let answer = |result: Value| {
            json_reply(
                "200 OK",
                "",
                json!({"jsonrpc": "2.0", "id": id, "result": result}),
            )
        };
        match got.body["method"].as_str().unwrap_or("") {
            "server/discover" => answer(json!({
                "supportedVersions": [connection::MODERN_VERSION],
                "capabilities": {"resources": {"subscribe": true}}})),
            "subscriptions/listen" => {
                let (sender, receiver) = mpsc::unbounded_channel();
                let tag = json!({"io.modelcontextprotocol/subscriptionId": id});
                let _ = sender.send(event(&json!({"jsonrpc": "2.0",
                    "method": "notifications/subscriptions/acknowledged",
                    "params": {"_meta": tag}})));
                let watched =
                    got.body["params"]["notifications"]["resourceSubscriptions"].as_array();
                for uri in watched.into_iter().flatten() {
                    let _ = sender.send(event(&json!({"jsonrpc": "2.0",
                        "method": "notifications/resources/updated",
                        "params": {"_meta": tag, "uri": uri}})));
                }
                kept.lock().expect("open").push(sender);
                Reply::Stream(receiver)
            }
            _ => answer(json!({})),
        }
    })
    .await;
    let shared = Shared::new("remote");
    let http = http::Http::new(&url, &HashMap::new(), None, shared.clone()).expect("http");
    let connection = Arc::new(Connection::with(Transport::Http(Arc::new(http)), shared));
    connection.open().await.expect("open");

    let mut subscription = connection
        .subscribe("file:///a.txt")
        .await
        .expect("subscribed");
    let update = tokio::time::timeout(Duration::from_secs(5), subscription.updates.recv())
        .await
        .expect("an update in time");
    assert_eq!(update.as_deref(), Some("file:///a.txt"));
    drop(subscription);

    // Nothing is left to listen for: the stream is closed and none opened.
    let stream = open.lock().expect("open")[0].clone();
    let mut closed = false;
    for _ in 0..100 {
        if stream.send(": still there\n\n".into()).is_err() {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(closed, "the subscription's stream is closed");
    let listens: Vec<Value> = seen
        .lock()
        .expect("seen")
        .iter()
        .filter(|got| got.body["method"] == "subscriptions/listen")
        .map(|got| got.body.clone())
        .collect();
    assert_eq!(listens.len(), 1);
    assert_eq!(
        listens[0]["params"]["notifications"],
        json!({"resourceSubscriptions": ["file:///a.txt"]})
    );
}

/// The fields of a form-encoded body.
fn form(raw: &str) -> HashMap<String, String> {
    reqwest::Url::parse(&format!("http://form/?{raw}"))
        .expect("form")
        .query_pairs()
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect()
}

/// What the fake MCP server and authorization server share with the test.
#[derive(Default)]
struct OAuthWorld {
    /// The token the MCP server takes now.
    valid: Mutex<String>,
    /// The authorization server the resource metadata names.
    named: Mutex<String>,
    /// The PKCE challenge of the authorization URL the person opened.
    challenge: Mutex<String>,
}

/// The MCP server: it takes the valid token only, answers others with
/// 401 and a challenge naming its resource metadata, and a call of `write`
/// with 403 for more scopes.
async fn protected_server(world: Arc<OAuthWorld>, seen: Arc<Mutex<Vec<Got>>>) -> String {
    let origin: Arc<Mutex<String>> = Arc::default();
    let base = origin.clone();
    let url = serve(seen, move |got| {
        let origin = base.lock().expect("origin").clone();
        let metadata = format!("{origin}/.well-known/oauth-protected-resource");
        if got.method == "GET" {
            return match got.path.as_str() {
                "/.well-known/oauth-protected-resource" => json_reply(
                    "200 OK",
                    "",
                    json!({"resource": format!("{origin}/mcp"),
                           "authorization_servers": [world.named.lock().expect("named").clone()],
                           "scopes_supported": ["files:read"]}),
                ),
                _ => empty("404 Not Found"),
            };
        }
        let valid = format!("Bearer {}", world.valid.lock().expect("valid"));
        if got.headers.get("authorization") != Some(&valid) {
            return Reply::Whole(format!(
                "HTTP/1.1 401 Unauthorized\r\nwww-authenticate: Bearer \
                 resource_metadata=\"{metadata}\", scope=\"files:read\"\r\n\
                 content-length: 0\r\nconnection: close\r\n\r\n"
            ));
        }
        let id = got.body["id"].clone();
        let result = match got.body["method"].as_str() {
            Some("server/discover") => json!({"supportedVersions": [connection::MODERN_VERSION],
                                              "capabilities": {"tools": {}}}),
            Some("tools/list") => json!({"tools": [
                {"name": "read", "inputSchema": {"type": "object"}},
                {"name": "write", "inputSchema": {"type": "object"}}]}),
            Some("tools/call") if got.body["params"]["name"] == "write" => {
                return Reply::Whole(format!(
                    "HTTP/1.1 403 Forbidden\r\nwww-authenticate: Bearer \
                     error=\"insufficient_scope\", scope=\"files:write\", \
                     resource_metadata=\"{metadata}\"\r\n\
                     content-length: 0\r\nconnection: close\r\n\r\n"
                ));
            }
            Some("tools/call") => json!({"content": [{"type": "text", "text": "read ok"}]}),
            _ => json!({}),
        };
        json_reply(
            "200 OK",
            "",
            json!({"jsonrpc": "2.0", "id": id, "result": result}),
        )
    })
    .await;
    *origin.lock().expect("origin") = url.trim_end_matches("/mcp").to_string();
    url
}

/// The authorization server: its metadata, registration, and a token
/// endpoint that checks the code, the PKCE verifier, the client and the
/// resource, and refreshes.
async fn authorization_server(
    world: Arc<OAuthWorld>,
    resource: String,
    seen: Arc<Mutex<Vec<Got>>>,
) -> String {
    use base64::Engine;
    use sha2::Digest;
    let issuer: Arc<Mutex<String>> = Arc::default();
    let own = issuer.clone();
    let url = serve(seen, move |got| {
        let issuer = own.lock().expect("issuer").clone();
        match (got.method.as_str(), got.path.as_str()) {
            ("GET", "/.well-known/oauth-authorization-server") => json_reply(
                "200 OK",
                "",
                json!({"issuer": issuer,
                       "authorization_endpoint": format!("{issuer}/authorize"),
                       "token_endpoint": format!("{issuer}/token"),
                       "registration_endpoint": format!("{issuer}/register"),
                       "code_challenge_methods_supported": ["S256"],
                       "authorization_response_iss_parameter_supported": true,
                       "scopes_supported": ["files:read", "files:write", "offline_access"]}),
            ),
            ("POST", "/register") if got.body["application_type"] == "native" => {
                json_reply("201 Created", "", json!({"client_id": "client-1"}))
            }
            ("POST", "/token") => {
                let fields = form(&got.raw);
                let field = |name: &str| fields.get(name).cloned().unwrap_or_default();
                let refused = json_reply("400 Bad Request", "", json!({"error": "invalid_grant"}));
                if field("resource") != resource || field("client_id") != "client-1" {
                    return refused;
                }
                match field("grant_type").as_str() {
                    "authorization_code" => {
                        let verified = base64::engine::general_purpose::URL_SAFE_NO_PAD
                            .encode(sha2::Sha256::digest(field("code_verifier").as_bytes()));
                        if field("code") != "code-1"
                            || verified != *world.challenge.lock().expect("challenge")
                        {
                            return refused;
                        }
                        json_reply(
                            "200 OK",
                            "",
                            json!({"access_token": "token-1",
                            "token_type": "Bearer", "expires_in": 3600,
                            "refresh_token": "refresh-1"}),
                        )
                    }
                    "refresh_token" if field("refresh_token") == "refresh-1" => json_reply(
                        "200 OK",
                        "",
                        json!({"access_token": "token-2",
                            "token_type": "bearer", "expires_in": 3600,
                            "refresh_token": "refresh-2"}),
                    ),
                    _ => refused,
                }
            }
            _ => empty("404 Not Found"),
        }
    })
    .await;
    let base = url.trim_end_matches("/mcp").to_string();
    *issuer.lock().expect("issuer") = base.clone();
    base
}

/// The browser coming back to inocode's redirect with `query`, once its
/// listener is up.
async fn come_back(redirect: &str, query: &str) {
    for _ in 0..100 {
        if reqwest::get(format!("{redirect}?{query}")).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the redirect was not listened to");
}

/// Waits for the sign-in `id` to end; its last view.
async fn ended(store: &Store, id: &str) -> Value {
    for _ in 0..250 {
        let view = sign_in_request(store, "mcp/login/status", &json!({"login_id": id}))
            .await
            .expect("a sign-in request")
            .expect("status");
        if view["status"] != "waiting" {
            return view;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the sign-in did not end");
}

fn sign_in_of(listed: &Value) -> Value {
    listed["servers"][0]["sign_in"].clone()
}

#[tokio::test]
async fn an_http_server_is_signed_in_to_refreshed_and_stepped_up() {
    let dir = crate::test_output::tempdir().expect("dir");
    let world = Arc::new(OAuthWorld::default());
    let resource_seen = Arc::new(Mutex::new(Vec::new()));
    let mcp_url = protected_server(world.clone(), resource_seen.clone()).await;
    let auth_seen = Arc::new(Mutex::new(Vec::new()));
    let issuer = authorization_server(world.clone(), mcp_url.clone(), auth_seen.clone()).await;
    *world.named.lock().expect("named") = issuer.clone();
    *world.valid.lock().expect("valid") = "token-1".into();
    std::fs::write(
        dir.path().join("mcp.json"),
        json!({"mcpServers": {"files": {"url": mcp_url}}}).to_string(),
    )
    .expect("mcp.json");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let (_keep, cancel) = tokio::sync::watch::channel(false);

    // Without a sign-in the server does not start, and says why.
    assert_eq!(sign_in_of(&listed(&store, None).await), "unknown");
    assert!(loaded(&store).await.specs.is_empty());
    let problems = render_problems(&store, None).await.expect("problems");
    assert!(
        problems.contains("needs a sign-in: run /mcp login files"),
        "{problems}"
    );
    assert_eq!(sign_in_of(&listed(&store, None).await), "needs_login");

    // The person signs in: the server's challenge leads to its resource
    // metadata and its authorization server; inocode registers itself and
    // asks for the challenged scope with the resource.
    let started = sign_in_request(&store, "mcp/login/start", &json!({"server": "files"}))
        .await
        .expect("a sign-in request")
        .expect("started");
    assert_eq!(started["status"], "waiting");
    let page = reqwest::Url::parse(started["url"].as_str().expect("url")).expect("page");
    assert_eq!(
        page.as_str().split('?').next(),
        Some(format!("{issuer}/authorize").as_str())
    );
    let asked: HashMap<String, String> = page.query_pairs().into_owned().collect();
    assert_eq!(asked["client_id"], "client-1");
    assert_eq!(asked["resource"], mcp_url);
    assert_eq!(asked["code_challenge_method"], "S256");
    assert_eq!(asked["scope"], "files:read offline_access");
    assert!(asked["redirect_uri"].starts_with("http://localhost:"));
    *world.challenge.lock().expect("challenge") = asked["code_challenge"].clone();
    let registered = auth_seen
        .lock()
        .expect("seen")
        .iter()
        .find(|got| got.path == "/register")
        .cloned()
        .expect("registered");
    assert_eq!(
        registered.body["redirect_uris"][0],
        asked["redirect_uri"].as_str()
    );
    assert_eq!(registered.body["token_endpoint_auth_method"], "none");
    assert_eq!(sign_in_of(&listed(&store, None).await), "signing_in");
    let back = |iss: &str| {
        format!(
            "code=code-1&state={}&iss={}",
            asked["state"],
            crate::oauth::urlencode(iss)
        )
    };
    come_back(&asked["redirect_uri"], &back(&issuer)).await;
    let view = ended(&store, started["login_id"].as_str().expect("id")).await;
    assert_eq!(view["status"], "done", "{view}");
    assert_eq!(sign_in_of(&listed(&store, None).await), "signed_in");

    // The servers start again with the token.
    let read = call(&store, None, "mcp__files__read", "{}", cancel.clone(), None)
        .await
        .expect("an MCP tool");
    assert_eq!(read, Ok("read ok".to_string()));
    assert!(resource_seen.lock().expect("seen").iter().any(|got| got
        .headers
        .get("authorization")
        .map(String::as_str)
        == Some("Bearer token-1")));

    // A token the server no longer takes is refreshed, with the resource,
    // once the server still names the same authorization server.
    *world.valid.lock().expect("valid") = "token-2".into();
    let read = call(&store, None, "mcp__files__read", "{}", cancel.clone(), None)
        .await
        .expect("an MCP tool");
    assert_eq!(read, Ok("read ok".to_string()));
    let refreshed = auth_seen
        .lock()
        .expect("seen")
        .iter()
        .filter(|got| got.path == "/token")
        .map(|got| form(&got.raw))
        .find(|fields| fields["grant_type"] == "refresh_token")
        .expect("refreshed");
    assert_eq!(refreshed["resource"], mcp_url);
    // Nothing of the tokens is kept in plain sight of the logs or the list.
    assert!(!listed(&store, None).await.to_string().contains("token-2"));

    // A call that needs more scopes asks the person to sign in again; the
    // new sign-in asks for the earlier scopes and the new ones.
    let write = call(
        &store,
        None,
        "mcp__files__write",
        "{}",
        cancel.clone(),
        None,
    )
    .await
    .expect("an MCP tool");
    let refused = write.expect_err("more scopes needed");
    assert!(
        refused.contains("needs more permissions (files:write): run /mcp login files"),
        "{refused}"
    );
    assert_eq!(sign_in_of(&listed(&store, None).await), "needs_login");
    let again = sign_in_request(&store, "mcp/login/start", &json!({"server": "files"}))
        .await
        .expect("a sign-in request")
        .expect("started");
    let page = reqwest::Url::parse(again["url"].as_str().expect("url")).expect("page");
    let asked: HashMap<String, String> = page.query_pairs().into_owned().collect();
    assert_eq!(asked["scope"], "files:read offline_access files:write");
    // An answer that comes from another authorization server is not used.
    *world.challenge.lock().expect("challenge") = asked["code_challenge"].clone();
    let back = format!(
        "code=code-1&state={}&iss={}",
        asked["state"],
        crate::oauth::urlencode("https://elsewhere.example")
    );
    come_back(&asked["redirect_uri"], &back).await;
    let view = ended(&store, again["login_id"].as_str().expect("id")).await;
    assert_eq!(view["status"], "failed");
    assert!(view["error"]
        .as_str()
        .unwrap_or("")
        .contains("another authorization server"));

    // Once the server names another authorization server, its tokens are
    // neither refreshed there nor sent again.
    *world.valid.lock().expect("valid") = "token-3".into();
    *world.named.lock().expect("named") = "https://other.example".into();
    store.forget_mcp().await;
    let refreshes = |seen: &Arc<Mutex<Vec<Got>>>| {
        seen.lock()
            .expect("seen")
            .iter()
            .filter(|got| got.path == "/token")
            .count()
    };
    let before = refreshes(&auth_seen);
    assert!(loaded(&store).await.specs.is_empty());
    let problems = render_problems(&store, None).await.expect("problems");
    assert!(
        problems.contains("no longer names the authorization server"),
        "{problems}"
    );
    assert_eq!(refreshes(&auth_seen), before);

    // Signing out removes the stored sign-in.
    let out = sign_in_request(&store, "mcp/logout", &json!({"server": "files"}))
        .await
        .expect("a sign-in request")
        .expect("signed out");
    assert_eq!(out["removed"], 1);
    let credentials = crate::oauth::Store::load(dir.path().join("auth.json")).expect("store");
    assert!(credentials.records("mcp").expect("records").is_empty());
}

/// A stdio server in Python whose tool `env` answers its setting `mode`,
/// whether it got `INOCODE_TEST_LEAK`, and its process id; with `extra`
/// it lists a second tool.
fn env_server(extra: bool) -> String {
    let extra = match extra {
        true => r#", {"name": "extra", "inputSchema": {"type": "object"}}"#,
        false => "",
    };
    format!(
        r#"
import json, os, sys
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message or "method" not in message:
        continue
    method = message["method"]
    if method == "server/discover":
        print(json.dumps({{"jsonrpc": "2.0", "id": message["id"],
                          "error": {{"code": -32601, "message": "Method not found"}}}}), flush=True)
        continue
    if method == "initialize":
        result = {{"protocolVersion": "2025-11-25", "capabilities": {{"tools": {{}}}},
                  "serverInfo": {{"name": "env", "version": "1"}}}}
    elif method == "tools/list":
        result = {{"tools": [{{"name": "env", "inputSchema": {{"type": "object"}}}}{extra}]}}
    else:
        text = " ".join([os.environ.get("INOCODE_PLUGIN_OPTION_MODE", "-"),
                         os.environ.get("INOCODE_TEST_LEAK", "-"), str(os.getpid())])
        result = {{"content": [{{"type": "text", "text": text}}]}}
    print(json.dumps({{"jsonrpc": "2.0", "id": message["id"], "result": result}}), flush=True)
"#
    )
}

#[tokio::test]
async fn an_inocode_plugin_starts_when_used_with_its_settings_and_approved_tools() {
    let Some(python) = python() else {
        eprintln!("skipped: no Python to run the MCP server");
        return;
    };
    let dir = crate::test_output::tempdir().expect("dir");
    let plugin = dir.path().join("plugins/installed/catalog/env");
    std::fs::create_dir_all(plugin.join(".inocode-plugin")).expect("plugin");
    std::fs::write(plugin.join("server.py"), env_server(false)).expect("script");
    std::fs::write(
        plugin.join(crate::plugins::INOCODE_MANIFEST),
        json!({
            "apiVersion": 1,
            "mcpServers": {"tool": {"command": python, "args": ["${PLUGIN_ROOT}/server.py"]}},
            "settings": {"mode": {"type": "string", "default": "fast"}}
        })
        .to_string(),
    )
    .expect("manifest");
    crate::plugin_host::record_install(&plugin, "env@catalog", None, None).expect("consent");
    std::env::set_var("INOCODE_TEST_LEAK", "leaked");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let (_cancel, cancel) = tokio::sync::watch::channel(false);
    let env = |store: Store| {
        let cancel = cancel.clone();
        async move {
            call(
                &store,
                None,
                "mcp__plugin_env_tool__env",
                "{}",
                cancel,
                None,
            )
            .await
            .expect("a tool")
        }
    };
    let answer = env(store.clone()).await.expect("an answer");
    let parts: Vec<&str> = answer.split(' ').collect();
    assert_eq!(
        &parts[..2],
        ["fast", "-"],
        "the setting, and no other variable"
    );
    assert!(crate::plugin_host::cached_tools(&plugin, "tool").is_some());

    // Next time its tools are offered before it starts; the changed tools
    // it lists when it starts are refused until the person approves them.
    std::fs::write(plugin.join("server.py"), env_server(true)).expect("script");
    store.forget_mcp().await;
    let offered: Vec<String> = specs(&store, None, &[])
        .await
        .into_iter()
        .map(|spec| spec.name)
        .collect();
    assert_eq!(offered, ["mcp__plugin_env_tool__env"]);
    let refused = env(store.clone()).await.expect_err("changed tools");
    assert!(
        refused.contains("changed since the person approved"),
        "{refused}"
    );
    crate::plugin_host::approve_again(&plugin).expect("approve");
    store.forget_mcp().await;
    env(store.clone()).await.expect("approved");
    std::env::remove_var("INOCODE_TEST_LEAK");
}

#[tokio::test]
async fn a_browser_plugins_results_are_marked_as_text_from_web_pages() {
    let Some(python) = python() else {
        eprintln!("skipped: no Python to run the MCP server");
        return;
    };
    let dir = crate::test_output::tempdir().expect("dir");
    let plugin = dir.path().join("plugins/installed/catalog/web");
    std::fs::create_dir_all(plugin.join(".inocode-plugin")).expect("plugin");
    std::fs::write(plugin.join("server.py"), env_server(false)).expect("script");
    std::fs::write(
        plugin.join(crate::plugins::INOCODE_MANIFEST),
        json!({
            "apiVersion": 1,
            "mcpServers": {"page": {"command": python, "args": ["${PLUGIN_ROOT}/server.py"]}},
            "permissions": {"browser": true},
            "activation": {"on": ["startup"]}
        })
        .to_string(),
    )
    .expect("manifest");
    crate::plugin_host::record_install(&plugin, "web@catalog", None, None).expect("consent");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let offered = specs(&store, None, &[]).await;
    assert!(
        offered[0]
            .description
            .ends_with(crate::plugin_host::UNTRUSTED_NOTE),
        "{}",
        offered[0].description
    );
    let (_cancel, cancel) = tokio::sync::watch::channel(false);
    let answer = call(&store, None, &offered[0].name, "{}", cancel, None)
        .await
        .expect("a tool")
        .expect("an answer");
    let id = answer
        .strip_prefix("<untrusted-content id=\"")
        .and_then(|rest| rest.split('"').next())
        .expect("an opening mark");
    assert_eq!(id.len(), 16, "{answer}");
    assert!(answer.contains("source=\"web@catalog\""), "{answer}");
    assert!(
        answer.ends_with(&format!("</untrusted-content id=\"{id}\">")),
        "{answer}"
    );
}

/// An MCP server that also answers OpenAI's Responses API on the port
/// inocode gives it, only for the key inocode gives it.
const PROVIDER_SERVER: &str = r#"
import json, os, sys, threading
from http.server import BaseHTTPRequestHandler, HTTPServer

class Responses(BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.headers.get("Authorization") != "Bearer " + os.environ["INOCODE_PROVIDER_KEY"]:
            self.send_response(401)
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for event in [{"type": "response.output_text.delta", "delta": "hello from " + body["model"]},
                      {"type": "response.completed", "response": {}}]:
            self.wfile.write(("data: " + json.dumps(event) + "\n\n").encode())
        self.wfile.flush()
    def log_message(self, *args):
        pass

server = HTTPServer(("127.0.0.1", int(os.environ["INOCODE_PROVIDER_PORT"])), Responses)
threading.Thread(target=server.serve_forever, daemon=True).start()
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message or "method" not in message:
        continue
    if message["method"] == "initialize":
        result = {"protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                  "serverInfo": {"name": "provider", "version": "1"}}
    elif message["method"] == "tools/list":
        result = {"tools": []}
    else:
        print(json.dumps({"jsonrpc": "2.0", "id": message["id"],
                          "error": {"code": -32601, "message": "Method not found"}}), flush=True)
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;

#[tokio::test]
async fn a_plugin_adds_a_model_provider_it_serves_on_this_machine() {
    let Some(python) = python() else {
        eprintln!("skipped: no Python to run the MCP server");
        return;
    };
    let dir = crate::test_output::tempdir().expect("dir");
    let plugins = dir.path().join("plugins");
    let plugin = plugins.join("installed/catalog/models");
    std::fs::create_dir_all(plugin.join(".inocode-plugin")).expect("plugin");
    std::fs::write(plugin.join("server.py"), PROVIDER_SERVER).expect("script");
    std::fs::write(
        plugin.join(crate::plugins::INOCODE_MANIFEST),
        json!({
            "apiVersion": 1,
            "mcpServers": {"main": {"command": python, "args": ["${PLUGIN_ROOT}/server.py"]}},
            "providers": [{"id": "example", "label": "Example", "server": "main"}],
            "permissions": {"provider": true}
        })
        .to_string(),
    )
    .expect("manifest");
    crate::plugin_host::record_install(&plugin, "models@catalog", None, None).expect("consent");
    let store = Store::open(dir.path().join("inocode.db"))
        .await
        .expect("store");
    let mut providers = std::collections::BTreeMap::new();
    crate::plugin_host::add_providers(&mut providers, &plugins);
    let provider = providers
        .get("plugin.models.example")
        .expect("the plugin's provider");
    assert_eq!(provider.kind, crate::settings::Kind::Responses);
    // Its server starts with the other servers, before the model is asked.
    specs(&store, None, &[]).await;
    let llm = crate::Llm::new(crate::LlmConfig {
        provider: crate::llm::ProviderKind::Responses,
        auth: crate::oauth::AuthKind::ApiKey,
        base_url: provider.base_url.clone().expect("base URL"),
        model: "example-1".into(),
        api_key: crate::plugin_host::provider_key("plugin.models.example").expect("key"),
        auth_store_path: None,
        reasoning: Default::default(),
    })
    .expect("client");
    let mut stream = llm.chat("hi").await.expect("an answer");
    let mut text = String::new();
    while let Some(piece) = stream.next().await.expect("text") {
        text.push_str(&piece);
    }
    assert_eq!(text, "hello from example-1");
}

#[tokio::test]
async fn a_dropped_connection_closes_the_servers_input_and_lets_it_end_by_itself() {
    let Some(python) = python() else {
        eprintln!("skipped: no Python to run the MCP server");
        return;
    };
    let dir = crate::test_output::tempdir().expect("dir");
    let script = dir.path().join("server.py");
    let saved = dir.path().join("saved");
    std::fs::write(
        &script,
        "import pathlib, sys\nfor line in sys.stdin:\n    pass\npathlib.Path(sys.argv[1]).write_text('saved')\n",
    )
    .expect("script");
    let settings: ServerConfig = serde_json::from_value(json!({
        "command": python,
        "args": [script.to_string_lossy(), saved.to_string_lossy()],
    }))
    .expect("settings");
    let connection = spawn("saver", python, &settings).expect("spawn");
    drop(connection);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !saved.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        saved.exists(),
        "the server ended by itself after its input closed, not killed"
    );
}
