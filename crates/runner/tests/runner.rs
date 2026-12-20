use std::time::Duration;
use threadrun_core::{Event, Id, Kind, State, Status};
use threadrun_runner::{Launch, Runner, agent_command};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

async fn start(start_seq: u64) -> (Runner, UnboundedReceiver<Event>) {
    let (tx, rx) = unbounded_channel();
    let cmd = vec![std::env::var("CARGO_BIN_EXE_fake-agent").expect("the fake agent binary")];
    let options = vec![("model".to_string(), "smart".to_string())];
    let launch = Launch { cmd, cwd: ".".into(), options, ..Default::default() };
    let runner = Runner::spawn(Id::new("t1").unwrap(), launch, start_seq, tx).await.unwrap();
    (runner, rx)
}

/// Collects events until the turn returns to Idle.
async fn turn(rx: &mut UnboundedReceiver<Event>) -> Vec<Event> {
    let mut out = vec![];
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        let idle = ev.kind == Kind::State(State::Idle);
        out.push(ev);
        if idle {
            return out;
        }
    }
}

#[tokio::test]
async fn models_and_modes_work_as_config_options() {
    let (tx, mut rx) = unbounded_channel();
    let cmd = vec![std::env::var("CARGO_BIN_EXE_fake-agent").expect("the fake agent binary")];
    let options = vec![("model".to_string(), "smart".to_string())];
    let env = vec![("FAKE_ACP_LEGACY".to_string(), "1".to_string())];
    let launch = Launch { cmd, cwd: ".".into(), options, env, ..Default::default() };
    let runner = Runner::spawn(Id::new("t1").unwrap(), launch, 0, tx).await.unwrap();
    let boot = turn(&mut rx).await;
    let Kind::Config(opts) = &boot[1].kind else { panic!("{boot:?}") };
    let current: Vec<(&str, &str)> = opts.iter().map(|o| (o.id.as_str(), o.value.as_str())).collect();
    assert_eq!(current, [("model", "smart"), ("mode", "default")]);
    assert_eq!(opts[1].choices, [("default".to_string(), "Default".to_string()), ("plan".into(), "Plan".into())]);

    runner.configure("mode".into(), "plan".into()).await.unwrap();
    rx.recv().await.unwrap();
    let Kind::Config(opts) = rx.recv().await.unwrap().kind else { panic!("no config") };
    assert_eq!((opts[0].value.as_str(), opts[1].value.as_str()), ("smart", "plan"));
    assert!(runner.configure("effort".into(), "high".into()).await.is_err(), "nothing else to set");
}

#[tokio::test]
async fn a_model_missing_from_the_first_catalog_is_retried() {
    let (tx, mut rx) = unbounded_channel();
    let cmd = vec![std::env::var("CARGO_BIN_EXE_fake-agent").expect("the fake agent binary")];
    let options = vec![("model".to_string(), "smart".to_string())];
    let env = vec![("FAKE_ACP_SLOW_MODEL".to_string(), "2".to_string())];
    let launch = Launch { cmd, cwd: ".".into(), options, env, ..Default::default() };
    let _runner = Runner::spawn(Id::new("t1").unwrap(), launch, 0, tx).await.unwrap();
    let boot = turn(&mut rx).await;
    assert!(!boot.iter().any(|e| matches!(e.kind, Kind::Error(_))), "{boot:?}");
    let current = boot.iter().find_map(|e| match &e.kind {
        Kind::Config(opts) => opts.iter().find(|o| o.id == "model").map(|o| o.value.clone()),
        _ => None,
    });
    assert_eq!(current.as_deref(), Some("smart"), "the retried model is applied before the first turn");
}

#[tokio::test]
async fn prompt_permission_and_cancel() {
    let (runner, mut rx) = start(10).await;
    let boot = turn(&mut rx).await;
    assert_eq!(boot.iter().map(|e| e.seq).collect::<Vec<_>>(), [11, 12, 13]);
    let value = |ev: &Event, id: &str| match &ev.kind {
        Kind::Config(opts) => opts.iter().find(|o| o.id == id).map(|o| o.value.clone()),
        _ => None,
    };
    assert_eq!(value(&boot[1], "model").as_deref(), Some("smart"), "initial options are applied");

    runner.configure("effort".into(), "high".into()).await.unwrap();
    assert_eq!(rx.recv().await.unwrap().kind, Kind::Note("Set effort to high".into()), "changes are audited");
    let ev = rx.recv().await.unwrap();
    assert_eq!(value(&ev, "effort").as_deref(), Some("high"));
    assert_eq!(value(&ev, "model").as_deref(), Some("smart"));

    runner.prompt("hi".into()).await.unwrap();
    let events = turn(&mut rx).await;
    assert!(events.iter().any(|e| e.kind == Kind::Log("fake-agent: prompt received".into())), "stderr is captured");
    // stderr arrives on its own pipe, so its position relative to stdout events varies.
    let kinds: Vec<Kind> = events.into_iter().map(|e| e.kind).filter(|k| !matches!(k, Kind::Log(_))).collect();
    assert_eq!(
        kinds[..4],
        [
            Kind::User("hi".into()),
            Kind::State(State::Running),
            Kind::Plan(vec![("echo".into(), Status::Running)]),
            Kind::Text("echo: hi".into()),
        ]
    );
    let Kind::Tool { kind, input, parent: None, .. } = &kinds[4] else { panic!("{:?}", kinds[4]) };
    assert_eq!((kind.as_str(), input.as_deref()), ("execute", Some("{\n  \"command\": \"echo ok\"\n}")));
    // The context fill is shown during the turn (moves under 1% are skipped); tokens and cost come with its end.
    let live = |k: &Kind| match k {
        Kind::Usage(u) if u.input == 0 && u.cost.is_none() => Some((u.context_used, u.context_size)),
        _ => None,
    };
    assert_eq!(live(&kinds[5]), Some((30000, 200000)), "{:?}", kinds[5]);
    assert!(
        matches!(&kinds[6], Kind::Tool { call, parent: Some(p), .. } if call == "t2" && p == "t1"),
        "subagent link"
    );
    let Kind::Tool { status: Status::Done, output: Some(out), .. } = &kinds[7] else { panic!("{:?}", kinds[7]) };
    assert!(out.starts_with("ok\n--- f.txt") && out.contains("-a\n+b"), "{out}");
    assert_eq!(live(&kinds[8]), Some((50000, 200000)), "{:?}", kinds[8]);
    let Kind::Usage(u) = &kinds[9] else { panic!("{:?}", kinds[9]) };
    assert_eq!((u.input, u.output, u.cache_read, u.cost, u.context_size), (10, 5, 100, Some(0.5), 200000));
    assert_eq!(kinds[10..], [Kind::TurnEnd("end_turn".into()), Kind::State(State::Idle)]);

    runner.prompt("permission".into()).await.unwrap();
    let id = loop {
        let ev = rx.recv().await.unwrap();
        if let Kind::Permission { id, options, .. } = ev.kind {
            assert_eq!(options[1], ("reject".into(), "Reject".into()));
            break id;
        }
    };
    runner.permit(id, Some("reject".into()), "admin".into()).await.unwrap();
    let events = turn(&mut rx).await;
    assert!(events.iter().any(|e| e.kind == Kind::Text(" chose reject".into())));
    assert!(
        events.iter().any(|e| matches!(&e.kind, Kind::Decision { approve: false, by, .. } if by == "admin")),
        "decision is audited"
    );
    let cost = events.iter().find_map(|e| if let Kind::Usage(u) = &e.kind { u.cost } else { None });
    assert_eq!(cost, Some(0.5), "cost is per turn, not the cumulative 1.0");

    runner.prompt("slow".into()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    runner.cancel().await.unwrap();
    assert!(turn(&mut rx).await.iter().any(|e| e.kind == Kind::TurnEnd("cancelled".into())));

    runner.close().await.unwrap();
    assert_eq!(rx.recv().await.unwrap().kind, Kind::State(State::Closed));
}

#[tokio::test]
async fn startup_failure_and_agent_command() {
    let (tx, _rx) = unbounded_channel();
    let launch = Launch { cmd: vec!["/nonexistent".into()], ..Default::default() };
    let bad = Runner::spawn(Id::new("t").unwrap(), launch, 0, tx).await;
    assert!(bad.is_err());

    assert_eq!(agent_command("codex").unwrap(), ["codex-acp"]);
    assert_eq!(agent_command("opencode").unwrap(), ["opencode", "acp"]);
    assert_eq!(agent_command("threadrun").unwrap(), ["threadrun-harness"]);
    assert_eq!(agent_command("gemini").unwrap(), ["gemini", "--acp"]);
    assert_eq!(agent_command("vibe").unwrap(), ["vibe-acp"]);
    assert_eq!(agent_command("pi").unwrap(), ["pi-acp"]);
    assert_eq!(agent_command("omp").unwrap(), ["omp", "acp", "--config", "/etc/threadrun/omp.yml"]);
    assert_eq!(agent_command("claude-code").unwrap(), ["claude-agent-acp"]);
    assert!(agent_command("nope").is_none());
}

#[tokio::test]
async fn context_fill_survives_missing_reports_until_compaction() {
    let (runner, mut rx) = start(0).await;
    turn(&mut rx).await;
    let mut fills = async |prompt: &str| {
        runner.prompt(prompt.into()).await.unwrap();
        let kinds: Vec<Kind> = turn(&mut rx).await.into_iter().map(|e| e.kind).collect();
        let fills = kinds.iter().filter_map(|k| match k {
            Kind::Usage(u) => Some(u.context_used),
            _ => None,
        });
        (fills.collect::<Vec<_>>(), kinds)
    };
    assert_eq!(fills("hi").await.0, [30000, 50000, 50000]);
    assert_eq!(fills("nousage").await.0, [50000], "a report of 0 used tokens keeps the last fill");
    let (after, kinds) = fills("/compact").await;
    assert!(
        kinds.contains(&Kind::Compacting { id: "c1".into(), progress: Some(0) }),
        "the harness's progress reaches the UI: {kinds:?}"
    );
    assert!(
        kinds.contains(&Kind::Compacted("Context compacted: the conversation so far was summarized".into())),
        "{kinds:?}"
    );
    assert_eq!(after, [0, 0], "compaction drops the old fill, then the agent reports zero");
    assert_eq!(fills("hi").await.0, [30000, 50000, 50000], "and the next reports show again");
}

#[tokio::test]
async fn options_the_model_does_not_offer_are_skipped_not_fatal() {
    let (tx, mut rx) = unbounded_channel();
    let cmd = vec![std::env::var("CARGO_BIN_EXE_fake-agent").expect("the fake agent binary")];
    // Effort listed before the model, with a value this model doesn't offer (as a stale "none" would be).
    let options = vec![("effort".to_string(), "none".to_string()), ("model".to_string(), "smart".to_string())];
    let launch = Launch { cmd, cwd: ".".into(), options, ..Default::default() };
    let _runner = Runner::spawn(Id::new("t1").unwrap(), launch, 0, tx).await.unwrap();
    let boot = turn(&mut rx).await;
    assert!(!boot.iter().any(|e| matches!(e.kind, Kind::Error(_))), "{boot:?}");
    assert!(boot.iter().any(|e| matches!(&e.kind, Kind::Log(l) if l.starts_with("effort \"none\" isn't offered"))));
    let config = boot.iter().find_map(|e| match &e.kind {
        Kind::Config(c) => Some(c.clone()),
        _ => None,
    });
    let model = config.unwrap().into_iter().find(|o| o.id == "model").unwrap().value;
    assert_eq!(model, "smart", "the model is applied first");
}

#[tokio::test]
async fn internal_errors_and_exits_mark_the_harness_broken() {
    let (runner, mut rx) = start(0).await;
    turn(&mut rx).await;
    runner.prompt("hi".into()).await.unwrap();
    turn(&mut rx).await;
    assert!(!runner.broken(), "a normal turn");

    runner.prompt("crash".into()).await.unwrap();
    let crash = turn(&mut rx).await;
    assert!(
        crash.iter().any(|e| e.kind == Kind::Error("agent error: Internal error: OpenCode service failure".into()))
    );
    assert!(crash.iter().any(|e| matches!(&e.kind, Kind::Note(n) if n.contains("restarts it"))));
    assert!(runner.broken());

    let (runner, mut rx) = start(0).await;
    turn(&mut rx).await;
    runner.prompt("die".into()).await.unwrap();
    turn(&mut rx).await;
    assert!(runner.broken());
}

#[tokio::test]
async fn a_restarted_agent_reloads_its_session_without_replaying_or_rebilling_it() {
    let launch = |resume| {
        let cmd = vec![std::env::var("CARGO_BIN_EXE_fake-agent").expect("the fake agent binary")];
        let env = vec![("FAKE_ACP_LOAD".to_string(), "1".to_string())];
        Launch { cmd, cwd: ".".into(), env, resume, ..Default::default() }
    };
    let (tx, mut rx) = unbounded_channel();
    let runner = Runner::spawn(Id::new("t1").unwrap(), launch(Some(("s1".into(), 1.0))), 0, tx).await.unwrap();
    let boot = turn(&mut rx).await;
    assert!(runner.reloaded() && runner.session_id() == "s1");
    assert!(!boot.iter().any(|e| e.kind == Kind::Text("old reply".into())), "the replayed history isn't logged again");
    runner.prompt("hi".into()).await.unwrap();
    let events = turn(&mut rx).await;
    let cost = events.iter().find_map(|e| match &e.kind {
        Kind::Usage(u) if u.cost.is_some() => u.cost,
        _ => None,
    });
    assert_eq!(cost, Some(0.5), "only this turn's cost, not the session's earlier $1");

    // Without a session to resume (or an agent that can't load), a new one starts.
    let (tx, mut rx) = unbounded_channel();
    let fresh = Runner::spawn(Id::new("t2").unwrap(), launch(None), 0, tx).await.unwrap();
    turn(&mut rx).await;
    assert!(!fresh.reloaded());
}

/// A running tool's output is forwarded on every update, not only when it finishes.
#[tokio::test]
async fn tool_output_is_forwarded_while_the_tool_runs() {
    let (runner, mut rx) = start(0).await;
    turn(&mut rx).await;
    runner.prompt("stream".into()).await.unwrap();
    let kinds: Vec<Kind> = turn(&mut rx).await.into_iter().map(|e| e.kind).collect();
    let live: Vec<&str> = kinds
        .iter()
        .filter_map(|k| match k {
            Kind::Tool { call, status: Status::Running, output: Some(o), .. } if call == "st1" => Some(o.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(live, ["line 1\n", "line 2\n", "line 3\n"], "{kinds:?}");
    let done = kinds.iter().find_map(|k| match k {
        Kind::Tool { call, status: Status::Done, output, .. } if call == "st1" => output.as_deref(),
        _ => None,
    });
    assert_eq!(done, Some("line 1\nline 2\nline 3\n"));
}

/// Images a tool returns are events too, so the apps can show them with the call.
#[tokio::test]
async fn tool_images_are_forwarded_for_the_apps() {
    let (runner, mut rx) = start(0).await;
    turn(&mut rx).await;
    runner.prompt("image".into()).await.unwrap();
    let kinds: Vec<Kind> = turn(&mut rx).await.into_iter().map(|e| e.kind).collect();
    let image = kinds.iter().find_map(|k| match k {
        Kind::ToolImage { call, mime, data } if call == "im1" => Some((mime.as_str(), data.len())),
        _ => None,
    });
    assert_eq!(image.map(|(m, _)| m), Some("image/png"), "{kinds:?}");
    assert!(image.is_some_and(|(_, n)| n > 50), "the PNG bytes, not the base64 text: {image:?}");
}

/// OpenCode's subagent: a `think` launch with a description, then a child session whose text and tool calls are shown
/// under that launch. The child speaks before the launch returns, so it is matched by its title.
#[tokio::test]
async fn opencode_subagents_link_their_steps_and_text_to_the_task_call() {
    let (runner, mut rx) = start(0).await;
    turn(&mut rx).await;
    runner.prompt("subagent".into()).await.unwrap();
    let kinds: Vec<Kind> = turn(&mut rx).await.into_iter().map(|e| e.kind).collect();
    assert!(
        kinds.iter().any(
            |k| matches!(k, Kind::ChildText { parent, text, thought: true } if parent == "s1" && text == "Planning")
        ),
        "{kinds:?}"
    );
    assert!(
        kinds.iter().any(
            |k| matches!(k, Kind::ChildText { parent, text, thought: false } if parent == "s1" && text == "Editing")
        ),
        "{kinds:?}"
    );
    assert!(
        kinds
            .iter()
            .any(|k| matches!(k, Kind::Tool { call, parent: Some(p), .. } if call == "child-1:c1" && p == "s1")),
        "the child's tool call is nested under the launch: {kinds:?}"
    );
    assert!(
        kinds.iter().any(|k| matches!(k, Kind::Tool { call, parent: None, .. } if call == "s1")),
        "the launch itself stays top level: {kinds:?}"
    );
}
