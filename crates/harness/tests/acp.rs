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
    let mut child = Command::new(env!("CARGO_BIN_EXE_threadrun-harness"))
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
