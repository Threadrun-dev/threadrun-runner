//! Deterministic ACP agent for tests: echoes prompts, runs one fake tool,
//! asks for permission if the prompt says "permission", and honours cancel on "slow" prompts.
//! Reports the context fill mid-turn (as Claude Code and Codex do) and at the end, where a "nousage" prompt
//! gets `used: 0` (as OpenCode sends when the provider returned no token counts).
//! A "crash" prompt fails with an internal error (as OpenCode's "service failure"); "die" exits the agent, and
//! "die mid-edit" exits half-way through an edit of `f.txt`.
//! With `FAKE_ACP_LEGACY` set, it offers `models` and `modes` instead of `configOptions` (as Gemini CLI does).
//! With `FAKE_ACP_LOAD` set, it offers `loadSession`: loading replays an old message and resumes the session's
//! cumulative cost at $1. With `FAKE_ACP_SLOW_MODEL=N`, the first N model selections fail with "model not found",
//! as OpenCode's first session does before its provider catalog loads.
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, mpsc};
use std::time::Duration;

fn send(v: Value) {
    println!("{v}");
}

fn update(u: Value) {
    send(json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s1", "update": u}}));
}

/// Mirrors the shape of real adapters' `configOptions` (e.g. Claude Code's model/effort selects).
fn config(model: &str, effort: &str) -> Value {
    let select = |id: &str, category: &str, current: &str, values: &[&str]| {
        let options: Vec<Value> = values.iter().map(|v| json!({"value": v, "name": v.to_uppercase()})).collect();
        json!({"id": id, "name": id, "category": category, "type": "select", "currentValue": current, "options": options})
    };
    json!([
        select("model", "model", model, &["fast", "smart"]),
        select("effort", "thought_level", effort, &["low", "high"])
    ])
}

fn main() {
    println!("fake-agent: non-JSON noise the client must ignore");
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Value>();
    let flag = cancel.clone();
    std::thread::spawn(move || {
        for v in std::io::stdin().lines().map_while(Result::ok).filter_map(|l| serde_json::from_str::<Value>(&l).ok()) {
            if v["method"] == "session/cancel" {
                flag.store(true, SeqCst);
            } else if tx.send(v).is_err() {
                break;
            }
        }
    });
    let (mut model, mut effort, mut spent) = ("fast".to_string(), "low".to_string(), 0.0);
    let mut slow_model = std::env::var("FAKE_ACP_SLOW_MODEL").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    for req in rx.iter() {
        let reply = |result: Value| send(json!({"jsonrpc": "2.0", "id": req["id"], "result": result}));
        match req["method"].as_str() {
            Some("initialize") => reply(json!({"protocolVersion": 1, "agentCapabilities": {"promptCapabilities":
                {"image": true}, "loadSession": std::env::var_os("FAKE_ACP_LOAD").is_some()}, "authMethods": []})),
            Some("session/load") => {
                update(
                    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "old reply"}}),
                );
                spent = 1.0;
                reply(json!({"configOptions": config(&model, &effort)}));
            }
            Some("session/new") if std::env::var_os("FAKE_ACP_LEGACY").is_some() => reply(json!({"sessionId": "s1",
                "models": {"currentModelId": "fast", "availableModels": [{"modelId": "fast", "name": "Fast"},
                    {"modelId": "smart", "name": "Smart"}]},
                "modes": {"currentModeId": "default", "availableModes": [{"id": "default", "name": "Default"},
                    {"id": "plan", "name": "Plan"}]}})),
            Some("session/new") => reply(json!({"sessionId": "s1", "configOptions": config(&model, &effort)})),
            Some("session/set_model" | "session/set_mode") => reply(json!({})),
            Some("session/set_config_option") => {
                let value = req["params"]["value"].as_str().unwrap_or_default().to_string();
                if req["params"]["configId"].as_str() == Some("model") && slow_model > 0 {
                    slow_model -= 1;
                    let error = json!({"code": -32602, "message": format!("Invalid params: model not found: {value}")});
                    send(json!({"jsonrpc": "2.0", "id": req["id"], "error": error}));
                    continue;
                }
                match req["params"]["configId"].as_str() {
                    Some("model") => model = value,
                    Some("effort") => effort = value,
                    _ => {}
                }
                reply(json!({"configOptions": config(&model, &effort)}));
            }
            Some("session/prompt") => {
                let images =
                    req["params"]["prompt"].as_array().map_or(0, |p| p.iter().filter(|b| b["type"] == "image").count());
                let text = req["params"]["prompt"][0]["text"].as_str().unwrap_or_default();
                let text = if images > 0 { format!("{text} [{images} image(s)]") } else { text.to_string() };
                cancel.store(false, SeqCst);
                eprintln!("fake-agent: prompt received");
                if text == "crash" {
                    let error = json!({"code": -32603, "message": "Internal error: OpenCode service failure"});
                    send(json!({"jsonrpc": "2.0", "id": req["id"], "error": error}));
                    continue;
                }
                if text == "die" {
                    std::process::exit(1);
                }
                if text == "die mid-edit" {
                    // Starts an edit, changes half of it, and dies before reporting it.
                    update(
                        json!({"sessionUpdate": "tool_call", "toolCallId": "e1", "title": "edit f.txt", "kind": "edit",
                        "status": "in_progress"}),
                    );
                    let _ = std::fs::write("f.txt", "half\n");
                    std::thread::sleep(Duration::from_millis(200));
                    std::process::exit(1);
                }
                if text == "/compact" {
                    for (status, progress) in [("in_progress", 0), ("completed", 100)] {
                        update(json!({"sessionUpdate": "compaction_update", "compactionId": "c1", "status": status,
                        "progress": progress}));
                    }
                    reply(json!({"stopReason": "end_turn"}));
                    continue;
                }
                if text == "image" {
                    update(json!({"sessionUpdate": "tool_call", "toolCallId": "im1", "title": "browser shot",
                        "kind": "other", "status": "in_progress"}));
                    update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "im1", "status": "completed",
                    "content": [
                        {"type": "content", "content": {"type": "text", "text": "shot"}},
                        {"type": "content", "content": {"type": "image", "mimeType": "image/png",
                            "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="}}
                    ]}));
                    reply(json!({"stopReason": "end_turn"}));
                    continue;
                }
                if text.contains("stream") {
                    // A command that reports output while it runs, then finishes with the whole output.
                    update(json!({"sessionUpdate": "tool_call", "toolCallId": "st1", "title": "long build",
                        "kind": "execute", "status": "in_progress", "rawInput": {"command": "make"}}));
                    for chunk in ["line 1\n", "line 2\n", "line 3\n"] {
                        update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "st1",
                            "status": "in_progress",
                            "content": [{"type": "content", "content": {"type": "text", "text": chunk}}]}));
                    }
                    update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "st1", "status": "completed",
                        "content": [{"type": "content", "content": {"type": "text", "text": "line 1\nline 2\nline 3\n"}}]}));
                    reply(json!({"stopReason": "end_turn"}));
                    continue;
                }
                if text == "subagent" {
                    // OpenCode's subagent: a `think` call with a description, then a child session whose updates carry
                    // `_meta["opencode/child-session"]` and submit tool calls named `<child-id>:<call-id>`.
                    let meta = json!({"opencode/child-session": {"id": "child-1", "title": "Implement the thing"}});
                    update(json!({"sessionUpdate": "tool_call", "toolCallId": "s1", "title": "Implement the thing",
                        "kind": "think", "status": "in_progress",
                        "rawInput": {"description": "Implement the thing", "prompt": "do it"}}));
                    // The child speaks before the launcher returns: the runner matches it by its title.
                    update(json!({"sessionUpdate": "agent_thought_chunk", "_meta": meta,
                        "content": {"type": "text", "text": "Planning"}}));
                    update(json!({"sessionUpdate": "agent_message_chunk", "_meta": meta,
                        "content": {"type": "text", "text": "Editing"}}));
                    update(json!({"sessionUpdate": "tool_call", "toolCallId": "child-1:c1", "title": "edit f.txt",
                        "kind": "edit", "status": "completed", "_meta": meta}));
                    // The launcher returns and names its child session.
                    update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "s1", "status": "completed",
                        "rawOutput": {"metadata": {"sessionID": "child-1", "status": "running"}}}));
                    reply(json!({"stopReason": "end_turn"}));
                    continue;
                }
                update(json!({"sessionUpdate": "plan", "entries": [{"content": "echo", "status": "in_progress"}]}));
                let answer =
                    if text.contains("SIMULATE_QUIET") { "[quiet]".to_string() } else { format!("echo: {text}") };
                update(
                    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": answer}}),
                );
                update(
                    json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "fake tool", "kind": "execute",
                    "status": "in_progress", "rawInput": {"command": "echo ok"}}),
                );
                if !text.contains("nousage") {
                    for used in [30000, 30500] {
                        update(json!({"sessionUpdate": "usage_update", "used": used, "size": 200000}));
                    }
                }
                update(json!({"sessionUpdate": "tool_call", "toolCallId": "t2", "title": "child tool", "kind": "read",
                    "status": "completed", "_meta": {"claudeCode": {"parentToolUseId": "t1"}}}));
                if text.contains("permission") {
                    let options = [
                        { json!({"optionId": "once", "name": "Allow once", "kind": "allow_once"}) },
                        json!({"optionId": "reject", "name": "Reject", "kind": "reject_once"}),
                    ];
                    send(json!({"jsonrpc": "2.0", "id": "p1", "method": "session/request_permission",
                        "params": {"sessionId": "s1", "toolCall": {"toolCallId": "t1"}, "options": options}}));
                    let answer = rx.recv().unwrap_or_default();
                    let chose = answer["result"]["outcome"]["optionId"].as_str().unwrap_or("none").to_string();
                    update(
                        json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": format!(" chose {chose}")}}),
                    );
                }
                if text.contains("slow") {
                    for _ in 0..100 {
                        if cancel.load(SeqCst) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
                let cancelled = cancel.load(SeqCst);
                update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
                    "content": [{"type": "content", "content": {"type": "text", "text": "ok"}},
                        {"type": "diff", "path": "f.txt", "oldText": "a\n", "newText": "b\n"}]}));
                spent += 0.5;
                let used = if text.contains("nousage") { 0 } else { 50000 };
                update(json!({"sessionUpdate": "usage_update", "used": used, "size": 200000,
                    "cost": {"amount": spent, "currency": "USD"}}));
                let usage = json!({"inputTokens": 10, "outputTokens": 5, "cachedReadTokens": 100});
                reply(json!({"stopReason": if cancelled { "cancelled" } else { "end_turn" }, "usage": usage}));
            }
            _ if !req["id"].is_null() => {
                send(json!({"jsonrpc": "2.0", "id": req["id"], "error": {"code": -32601, "message": "unknown"}}))
            }
            _ => {}
        }
    }
}
