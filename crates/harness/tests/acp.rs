//! Drives the harness over stdio against a local, canned OpenAI-compatible endpoint. No paid model is called.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};

fn read_request(stream: &mut std::net::TcpStream) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read_exact(&mut byte).is_err() {
            return;
        }
        head.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&head);
    let length = text
        .lines()
        .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().to_string()))
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    let _ = stream.read_exact(&mut body);
}

fn serve(listener: TcpListener) {
    if let Ok((mut stream, _)) = listener.accept() {
        read_request(&mut stream);
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"world.\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"total_tokens\":12}}\n\n",
            "data: [DONE]\n\n",
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
    }
}

fn send(stdin: &mut impl Write, value: Value) {
    writeln!(stdin, "{value}").unwrap();
    stdin.flush().unwrap();
}

#[test]
fn answers_a_prompt_over_acp() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || serve(listener));
    let mut child = Command::new(std::env::var("CARGO_BIN_EXE_threadrun-harness").expect("the harness binary"))
        .env("THREADRUN_HARNESS_BASE_URL", format!("http://{addr}/v1"))
        .env("THREADRUN_HARNESS_MODEL", "test-model")
        .env_remove("OPENCODE_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn harness");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    fn next_id(lines: &mut impl Iterator<Item = std::io::Result<String>>, id: u64) -> Value {
        loop {
            let line = lines.next().expect("a line").expect("read");
            let v: Value = serde_json::from_str(&line).expect("json");
            if v["id"].as_u64() == Some(id) {
                return v;
            }
        }
    }
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}));
    let init = next_id(&mut lines, 1);
    assert_eq!(init["result"]["agentCapabilities"]["loadSession"], true);
    send(
        &mut stdin,
        json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": ".", "mcpServers": []}}),
    );
    let new = next_id(&mut lines, 2);
    assert!(new["result"]["sessionId"].as_str().unwrap_or_default().starts_with("thr-"));
    assert_eq!(new["result"]["configOptions"][0]["id"], "model");
    send(
        &mut stdin,
        json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt",
            "params": {"sessionId": new["result"]["sessionId"], "prompt": [{"type": "text", "text": "hi"}]}}),
    );
    let mut text = String::new();
    loop {
        let line = lines.next().expect("a line").expect("read");
        let v: Value = serde_json::from_str(&line).expect("json");
        if v["method"] == "session/update" {
            if let Some(chunk) = v["params"]["update"]["content"]["text"].as_str() {
                text.push_str(chunk);
            }
            continue;
        }
        if v["id"] == 3 {
            assert_eq!(v["result"]["stopReason"], "end_turn");
            assert_eq!(v["result"]["usage"]["inputTokens"], 12);
            break;
        }
    }
    assert_eq!(text, "Hello world.");
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn session_new_is_followed_by_a_catalog_update_even_when_nothing_changed() {
    let mut child = Command::new(std::env::var("CARGO_BIN_EXE_threadrun-harness").expect("the harness binary"))
        .env("THREADRUN_HARNESS_OFFLINE", "1")
        .env_remove("OPENCODE_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn harness");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}));
    let mut answered = false;
    while let Some(line) = lines.next() {
        let v: Value = serde_json::from_str(&line.expect("read")).expect("json");
        if v["id"] == 1 {
            answered = true;
            break;
        }
    }
    assert!(answered);
    send(
        &mut stdin,
        json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": ".", "mcpServers": []}}),
    );
    let mut update = None;
    for line in lines.by_ref() {
        let v: Value = serde_json::from_str(&line.expect("read")).expect("json");
        if v["method"] == "session/update" && v["params"]["update"]["sessionUpdate"] == "config_option_update" {
            update = Some(v);
            break;
        }
    }
    let update = update.expect("a catalog update after session/new");
    assert_eq!(update["params"]["update"]["configOptions"][0]["id"], "model");
    let _ = child.kill();
    let _ = child.wait();
}

fn read_body(stream: &mut std::net::TcpStream) -> Vec<u8> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read_exact(&mut byte).is_err() {
            return Vec::new();
        }
        head.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&head);
    let length = text
        .lines()
        .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().to_string()))
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    let _ = stream.read_exact(&mut body);
    body
}

fn write_sse(stream: &mut std::net::TcpStream, body: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(response.as_bytes());
}

fn sse_text(text: &str, total: u64) -> String {
    let delta = json!({"choices": [{"delta": {"content": text}}]}).to_string();
    format!("data: {delta}\n\ndata: {{\"choices\":[],\"usage\":{{\"total_tokens\":{total}}}}}\n\ndata: [DONE]\n\n")
}

fn sse_tool(id: &str, name: &str, args: &Value) -> String {
    let delta = json!({"choices": [{"delta": {"tool_calls": [{
        "index": 0, "id": id, "type": "function",
        "function": {"name": name, "arguments": args.to_string()}
    }]}}]})
    .to_string();
    format!("data: {delta}\n\ndata: {{\"choices\":[],\"usage\":{{\"total_tokens\":10}}}}\n\ndata: [DONE]\n\n")
}

#[test]
fn records_evidence_memory_and_task_state_over_acp() {
    use std::sync::{Arc, Mutex};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen = requests.clone();
    let server = std::thread::spawn(move || {
        for step in 0..4 {
            let Ok((mut stream, _)) = listener.accept() else { break };
            let body = read_body(&mut stream);
            if let Ok(value) = serde_json::from_slice::<Value>(&body) {
                seen.lock().unwrap().push(value);
            }
            let response = match step {
                0 => sse_tool(
                    "call_1",
                    "task_state",
                    &json!({"goal": "ship the fix", "requirements": ["tests pass"], "next_steps": ["verify"]}),
                ),
                1 => sse_tool("call_2", "check", &json!({"requirement": "tests pass", "command": "true"})),
                2 => sse_tool("call_3", "remember", &json!({"kind": "build", "text": "Use the locked build"})),
                _ => sse_text("All checks passed.", 20),
            };
            write_sse(&mut stream, &response);
        }
    });
    let dir = std::env::temp_dir().join(format!(
        "threadrun-harness-acp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut child = Command::new(std::env::var("CARGO_BIN_EXE_threadrun-harness").expect("the harness binary"))
        .current_dir(&dir)
        .env("THREADRUN_HARNESS_BASE_URL", format!("http://{addr}/v1"))
        .env("THREADRUN_HARNESS_MODEL", "test-model")
        .env_remove("OPENCODE_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn harness");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}));
    loop {
        let line = lines.next().expect("a line").expect("read");
        let v: Value = serde_json::from_str(&line).expect("json");
        if v["id"] == 1 {
            break;
        }
    }
    send(
        &mut stdin,
        json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": ".", "mcpServers": []}}),
    );
    let session_id = loop {
        let line = lines.next().expect("a line").expect("read");
        let v: Value = serde_json::from_str(&line).expect("json");
        if v["id"] == 2 {
            break v["result"]["sessionId"].as_str().unwrap_or_default().to_string();
        }
    };
    send(
        &mut stdin,
        json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt",
            "params": {"sessionId": session_id, "prompt": [{"type": "text", "text": "fix it"}]}}),
    );
    let mut text = String::new();
    loop {
        let line = lines.next().expect("a line").expect("read");
        let v: Value = serde_json::from_str(&line).expect("json");
        if v["method"] == "session/request_permission" {
            send(
                &mut stdin,
                json!({"jsonrpc": "2.0", "id": v["id"],
                    "result": {"outcome": {"outcome": "selected", "optionId": "allow"}}}),
            );
            continue;
        }
        if v["method"] == "session/update" {
            if let Some(chunk) = v["params"]["update"]["content"]["text"].as_str() {
                text.push_str(chunk);
            }
            continue;
        }
        if v["id"] == 3 {
            assert_eq!(v["result"]["stopReason"], "end_turn");
            break;
        }
    }
    assert!(text.starts_with("All checks passed."), "{text}");
    assert!(text.contains("Evidence: verified — 1 passing check."), "{text}");
    let episode_path = dir.join(".threadrun/harness/episodes").join(format!("{session_id}.json"));
    let mut episode = None;
    for _ in 0..100 {
        if let Ok(bytes) = std::fs::read(&episode_path) {
            episode = serde_json::from_slice::<Value>(&bytes).ok();
            if episode.is_some() {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let episode = episode.expect("the episode trace is saved");
    assert_eq!(episode["turns"][0]["status"], "end_turn");
    assert_eq!(episode["turns"][0]["evidence"], "verified");
    assert_eq!(episode["tools"]["task_state"], 1);
    assert_eq!(episode["tools"]["check"], 1);
    assert_eq!(episode["tools"]["remember"], 1);
    assert!(dir.join(".threadrun/harness/memory.json").exists(), "memory is persisted");
    let state_path = dir.join(".threadrun/harness/sessions").join(format!("{session_id}.json"));
    let state: Value = serde_json::from_slice(&std::fs::read(state_path).unwrap()).unwrap();
    assert_eq!(state["task"]["goal"], "ship the fix");
    assert_eq!(state["task"]["checks"][0]["passed"], true);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let tools: Vec<&str> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    for expected in ["task_state", "check", "remember", "repo_map", "review_changes", "compact_context"] {
        assert!(tools.contains(&expected), "missing tool {expected}: {tools:?}");
    }
    let system = requests[3]["messages"][0]["content"].as_str().unwrap_or_default();
    assert!(system.contains("Current task state:"), "{system}");
    assert!(system.contains("ship the fix"), "{system}");
    assert!(system.contains("Use the locked build"), "{system}");
    let _ = child.kill();
    let _ = child.wait();
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

fn write_json(stream: &mut std::net::TcpStream, value: &Value) {
    let body = value.to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(response.as_bytes());
}

#[test]
fn review_changes_returns_findings_and_keeps_a_per_turn_budget() {
    use std::sync::{Arc, Mutex};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<(bool, Value)>::new()));
    let seen = requests.clone();
    let server = std::thread::spawn(move || {
        let mut streaming = 0;
        let mut reviews = 0;
        for _ in 0..6 {
            let Ok((mut stream, _)) = listener.accept() else { break };
            let body = read_body(&mut stream);
            let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let is_stream = value["stream"].as_bool().unwrap_or(false);
            seen.lock().unwrap().push((is_stream, value));
            if is_stream {
                streaming += 1;
                let response = match streaming {
                    1 => sse_tool("call_1", "review_changes", &json!({"focus": "tests"})),
                    2 => sse_tool("call_2", "review_changes", &json!({})),
                    3 => sse_tool("call_3", "review_changes", &json!({})),
                    _ => sse_text("Reviewed.", 30),
                };
                write_sse(&mut stream, &response);
            } else {
                reviews += 1;
                write_json(
                    &mut stream,
                    &json!({"choices": [{"message": {
                        "content": format!("Finding {reviews}: add a regression test")
                    }}]}),
                );
            }
        }
    });
    let dir = std::env::temp_dir().join(format!(
        "threadrun-harness-review-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut child = Command::new(std::env::var("CARGO_BIN_EXE_threadrun-harness").expect("the harness binary"))
        .current_dir(&dir)
        .env("THREADRUN_HARNESS_BASE_URL", format!("http://{addr}/v1"))
        .env("THREADRUN_HARNESS_MODEL", "test-model")
        .env_remove("OPENCODE_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn harness");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}));
    loop {
        let line = lines.next().expect("a line").expect("read");
        let v: Value = serde_json::from_str(&line).expect("json");
        if v["id"] == 1 {
            break;
        }
    }
    send(
        &mut stdin,
        json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": ".", "mcpServers": []}}),
    );
    let session_id = loop {
        let line = lines.next().expect("a line").expect("read");
        let v: Value = serde_json::from_str(&line).expect("json");
        if v["id"] == 2 {
            break v["result"]["sessionId"].as_str().unwrap_or_default().to_string();
        }
    };
    send(
        &mut stdin,
        json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt",
            "params": {"sessionId": session_id, "prompt": [{"type": "text", "text": "fix it"}]}}),
    );
    let mut text = String::new();
    loop {
        let line = lines.next().expect("a line").expect("read");
        let v: Value = serde_json::from_str(&line).expect("json");
        if v["method"] == "session/request_permission" {
            send(
                &mut stdin,
                json!({"jsonrpc": "2.0", "id": v["id"],
                    "result": {"outcome": {"outcome": "selected", "optionId": "allow"}}}),
            );
            continue;
        }
        if v["method"] == "session/update" {
            if let Some(chunk) = v["params"]["update"]["content"]["text"].as_str() {
                text.push_str(chunk);
            }
            continue;
        }
        if v["id"] == 3 {
            assert_eq!(v["result"]["stopReason"], "end_turn");
            break;
        }
    }
    assert_eq!(text, "Reviewed.");
    let episode_path = dir.join(".threadrun/harness/episodes").join(format!("{session_id}.json"));
    let mut episode = None;
    for _ in 0..100 {
        if let Ok(bytes) = std::fs::read(&episode_path) {
            episode = serde_json::from_slice::<Value>(&bytes).ok();
            if episode.is_some() {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let episode = episode.expect("the episode trace is saved");
    assert_eq!(episode["reviews"], 2);
    assert_eq!(episode["tools"]["review_changes"], 3);
    assert_eq!(episode["tool_failures"], 1);
    assert_eq!(episode["turns"][0]["evidence"], "unverified");
    let requests = requests.lock().unwrap();
    let reviews: Vec<&Value> = requests.iter().filter(|(stream, _)| !stream).map(|(_, value)| value).collect();
    assert_eq!(reviews.len(), 2);
    let first_user = reviews[0]["messages"][1]["content"].as_str().unwrap_or_default();
    assert!(first_user.contains("Reviewer focus: tests"), "{first_user}");
    assert!(first_user.contains("Task state:"), "{first_user}");
    let last_streaming = requests.iter().rev().find(|(stream, _)| *stream).map(|(_, value)| value).unwrap();
    let tool_texts: String = last_streaming["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .filter_map(|message| message["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(tool_texts.contains("per-turn review budget"), "{tool_texts}");
    assert!(tool_texts.contains("Finding 2: add a regression test"), "{tool_texts}");
    let _ = child.kill();
    let _ = child.wait();
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compact_slash_command_reports_completion_over_acp() {
    let dir = std::env::temp_dir().join(format!(
        "threadrun-harness-compact-acp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut child = Command::new(std::env::var("CARGO_BIN_EXE_threadrun-harness").expect("the harness binary"))
        .current_dir(&dir)
        .env("THREADRUN_HARNESS_OFFLINE", "1")
        .env_remove("OPENCODE_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn harness");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}));
    loop {
        let line = lines.next().expect("a line").expect("read");
        let v: Value = serde_json::from_str(&line).expect("json");
        if v["id"] == 1 {
            break;
        }
    }
    send(
        &mut stdin,
        json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": ".", "mcpServers": []}}),
    );
    let session_id = loop {
        let line = lines.next().expect("a line").expect("read");
        let v: Value = serde_json::from_str(&line).expect("json");
        if v["id"] == 2 {
            break v["result"]["sessionId"].as_str().unwrap_or_default().to_string();
        }
    };
    send(
        &mut stdin,
        json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt",
            "params": {"sessionId": session_id, "prompt": [{"type": "text", "text": "/compact"}]}}),
    );
    let mut statuses = Vec::new();
    loop {
        let line = lines.next().expect("a line").expect("read");
        let v: Value = serde_json::from_str(&line).expect("json");
        let update = &v["params"]["update"];
        if v["method"] == "session/update" && update["sessionUpdate"] == "compaction_update" {
            statuses.push(update["status"].as_str().unwrap_or_default().to_string());
        }
        if v["id"] == 3 {
            assert_eq!(v["result"]["stopReason"], "end_turn");
            break;
        }
    }
    assert_eq!(statuses, ["in_progress", "completed"]);
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
