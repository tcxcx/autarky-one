use autarky_core::decisions::{
    ClauseDecision, CompiledSystemPrefix, ConfidenceGate, DecisionOutcome, DecisionSource,
    FleetIntent,
};
use autarky_core::fleet::{FleetRoster, HaltSource, KillSwitchLatch, SpokeId, TopologyNode};
use autarky_core::secrecy::{ScrubbedText, SealedSecret, SecretRedactor};
use autarky_core::ui::SessionStatus;
use autarky_runtime::decisions::{
    default_qwen3_model_path, locate_llama_server, DecisionEngine, DecisionEngineConfig,
};
use autarky_runtime::orca::{
    AgentFleet, AgentProvider, AgentProviderError, OrcaEndpoint, OrcaProvider, OrcaProviderConfig,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn sample_roster() -> FleetRoster {
    FleetRoster {
        generation: 1,
        nodes: vec![
            TopologyNode {
                id: SpokeId::parse("node1-mac").expect("node1"),
                display_name: "Node 1 Mac".to_string(),
                ordinal: Some(1),
                aliases: vec!["brain".to_string()],
                dual_boot_pair: None,
                online: true,
            },
            TopologyNode {
                id: SpokeId::parse("node2-mac").expect("node2"),
                display_name: "Node 2 Mac".to_string(),
                ordinal: Some(2),
                aliases: vec!["hub".to_string()],
                dual_boot_pair: None,
                online: true,
            },
            TopologyNode {
                id: SpokeId::parse("node3-win").expect("node3"),
                display_name: "Node 3 Win".to_string(),
                ordinal: Some(3),
                aliases: vec!["windows".to_string()],
                dual_boot_pair: None,
                online: true,
            },
        ],
    }
}

async fn spawn_mock_llama(
    response_body: Value,
) -> (String, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock llama");
    let port = listener.local_addr().expect("mock addr").port();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_task = Arc::clone(&captured);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut buf = Vec::with_capacity(4096);
            let mut chunk = [0u8; 2048];
            let mut header_end = None;
            let mut content_length = 0usize;

            while let Ok(n) = socket.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if header_end.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&buf[..pos]);
                        for line in headers.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    content_length = v.trim().parse::<usize>().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if buf.len() >= end + content_length {
                        let body = &buf[end..end + content_length];
                        if let Ok(parsed) = serde_json::from_slice::<Value>(body) {
                            captured_task.lock().expect("capture lock").push(parsed);
                        }
                        break;
                    }
                }
            }

            let encoded = serde_json::to_vec(&response_body).expect("encode mock response");
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                encoded.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
            let _ = socket.write_all(&encoded).await;
            let _ = socket.shutdown().await;
        }
    });

    (format!("http://127.0.0.1:{port}"), captured, handle)
}

#[tokio::test]
async fn decision_engine_sends_exact_prefix_flags_and_resolves_parakeet_alias() {
    let mock_resp = json!({
        "choices": [{
            "logprobs": {
                "content": [{
                    "token": "T",
                    "logprob": -0.05,
                    "top_logprobs": [
                        { "token": "T", "logprob": -0.05 },
                        { "token": "L", "logprob": -3.10 },
                        { "token": "BAD_NAN", "logprob": 0.42 }
                    ]
                }]
            }
        }]
    });
    let (base_url, captured, server) = spawn_mock_llama(mock_resp).await;
    let prefix = CompiledSystemPrefix::phase1_evaristo_router();
    let config = DecisionEngineConfig::phase1_qwen3_local().with_system_prefix(prefix.clone());
    let kill_switch = KillSwitchLatch::new();
    let engine = DecisionEngine::with_endpoint(&base_url, config, kill_switch)
        .expect("build mock decision engine");

    let roster = sample_roster();
    let outcome = engine
        .decide(
            &ScrubbedText::from_static("Evaristo, check the tests on No 2"),
            &roster,
        )
        .await
        .expect("decision should succeed");

    server.abort();

    assert!(matches!(
        outcome,
        DecisionOutcome::Execute {
            intent: FleetIntent::CheckTests,
            target: Some(ref id),
            ..
        } if id.as_str() == "node2-mac"
    ));

    let requests = captured.lock().expect("capture lock");
    assert_eq!(requests.len(), 1, "expected exactly one backend request");
    let req = &requests[0];
    assert_eq!(req["chat_template_kwargs"]["enable_thinking"], false);
    assert_eq!(req["max_tokens"], 1);
    assert_eq!(req["temperature"], 0.0);
    assert_eq!(req["logprobs"], true);
    assert_eq!(req["top_logprobs"], 16);

    let system_msg = req["messages"][0]["content"].as_str().expect("system msg");
    assert!(
        prefix.matches_bytes(system_msg),
        "system message must remain byte-identical for KV-cache reuse"
    );
    let user_msg = req["messages"][1]["content"].as_str().expect("user msg");
    assert!(
        user_msg.contains("node2-mac"),
        "normalized target node2-mac missing from user prompt: {user_msg}"
    );

    let telemetry = engine.telemetry();
    assert_eq!(telemetry.last_prefix_sha256, prefix.sha256());
    assert_eq!(telemetry.request_count, 1);
    assert!(telemetry.last_latency.is_some());
}

#[tokio::test]
async fn decision_engine_enforces_action_risk_margin_and_kill_switch_halt() {
    let narrow_destructive = json!({
        "choices": [{
            "logprobs": {
                "content": [{
                    "token": "H",
                    "logprob": -0.20,
                    "top_logprobs": [
                        { "token": "H", "logprob": -0.20 },
                        { "token": "S", "logprob": -1.30 }
                    ]
                }]
            }
        }]
    });
    let (base_url, captured, server) = spawn_mock_llama(narrow_destructive).await;
    let config = DecisionEngineConfig::phase1_qwen3_local()
        .with_confidence_gate(ConfidenceGate::default());
    let kill_switch = KillSwitchLatch::new();
    let engine = DecisionEngine::with_endpoint(&base_url, config, kill_switch.clone())
        .expect("build engine");
    let roster = sample_roster();

    let clarify = engine
        .decide(&ScrubbedText::from_static("stop everything"), &roster)
        .await
        .expect("clarify outcome");
    assert!(
        matches!(clarify, DecisionOutcome::Clarify { .. }),
        "destructive margin 1.10 < 1.60 must clarify, got {clarify:?}"
    );

    kill_switch.trip(HaltSource::LocalHotkey);
    let halted = engine
        .decide(
            &ScrubbedText::from_static("check tests on node 2"),
            &roster,
        )
        .await
        .expect("halted abstain");
    server.abort();

    assert_eq!(halted, DecisionOutcome::Abstain { top1_logprob: None });
    assert_eq!(
        captured.lock().expect("capture lock").len(),
        1,
        "halted kill switch must prevent any backend HTTP call"
    );
}

#[tokio::test]
async fn decision_engine_clef_endpoint_routes_via_systemone_choice() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock clef");
    let port = listener.local_addr().expect("mock addr").port();
    let captured = Arc::new(Mutex::new(Vec::<(String, Option<String>, Value)>::new()));
    let captured_task = Arc::clone(&captured);

    let mock_resp = json!({
        "model": "clef-flash-9b",
        "answers": {
            "intent": {
                "type": "choice",
                "choice": "T",
                "probabilities": {
                    "T": 0.92,
                    "L": 0.03,
                    "F": 0.01,
                    "G": 0.01,
                    "S": 0.01,
                    "H": 0.01,
                    "A": 0.01
                },
                "confidence": 0.92
            }
        },
        "usage": {
            "input_tokens": 120,
            "output_tokens": 0
        }
    });

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut buf = Vec::with_capacity(4096);
            let mut chunk = [0u8; 2048];
            let mut header_end = None;
            let mut content_length = 0usize;
            let mut path = String::new();
            let mut auth_header = None;

            while let Ok(n) = socket.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if header_end.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&buf[..pos]);
                        let mut lines = headers.lines();
                        if let Some(first) = lines.next() {
                            path = first.split_whitespace().nth(1).unwrap_or_default().to_string();
                        }
                        for line in lines {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    content_length = v.trim().parse::<usize>().unwrap_or(0);
                                } else if k.trim().eq_ignore_ascii_case("authorization") {
                                    auth_header = Some(v.trim().to_string());
                                }
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if buf.len() >= end + content_length {
                        let body = &buf[end..end + content_length];
                        if let Ok(parsed) = serde_json::from_slice::<Value>(body) {
                            captured_task
                                .lock()
                                .expect("capture lock")
                                .push((path, auth_header, parsed));
                        }
                        break;
                    }
                }
            }

            let encoded = serde_json::to_vec(&mock_resp).expect("encode mock response");
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                encoded.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
            let _ = socket.write_all(&encoded).await;
            let _ = socket.shutdown().await;
        }
    });

    let base_url = format!("http://127.0.0.1:{port}");
    let engine = DecisionEngine::with_clef_endpoint(
        &base_url,
        Some("ephemeral-test-key".to_string()),
        DecisionEngineConfig::phase1_qwen3_local(),
        KillSwitchLatch::new(),
    )
    .expect("build clef decision engine");

    let outcome = engine
        .decide(
            &ScrubbedText::from_static("Evaristo, check tests on No 2"),
            &sample_roster(),
        )
        .await
        .expect("clef decision should succeed");
    server.abort();

    assert!(matches!(
        outcome,
        DecisionOutcome::Execute {
            intent: FleetIntent::CheckTests,
            target: Some(ref id),
            ..
        } if id.as_str() == "node2-mac"
    ));

    let requests = captured.lock().expect("capture lock");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "/v1/systemone");
    assert_eq!(
        requests[0].1.as_deref(),
        Some("Bearer ephemeral-test-key")
    );
    assert_eq!(requests[0].2["questions"]["intent"]["type"], "choice");
    assert_eq!(
        requests[0].2["questions"]["intent"]["criteria"]
            .as_object()
            .expect("criteria")
            .len(),
        7
    );
}

#[cfg(unix)]
#[tokio::test]
async fn orca_provider_scrubs_secrets_from_mock_cli_and_merges_fleet() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("autarky-orca-mock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let script_path = dir.join("mock-orca");
    let script = r#"#!/bin/sh
env_flag=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--environment" ]; then
    env_flag="$arg"
    break
  fi
  prev="$arg"
done
if [ -z "$env_flag" ]; then
  echo "missing --environment flag" >&2
  exit 2
fi
if [ "$1" = "terminal" ] && [ "$2" = "list" ]; then
  cat <<'EOF'
{"ok":true,"result":{"terminals":[{"handle":"term_1","worktreePath":"/tmp/repo?tok=ops_secret999","title":"Deploy Authorization: Bearer eyJ.super.secret","connected":true,"verdict":"live","preview":"ok"}]}}
EOF
  exit 0
fi
if [ "$1" = "worktree" ] && [ "$2" = "list" ]; then
  cat <<'EOF'
{"ok":true,"result":{"worktrees":[{"id":"wt_1","displayName":"fix key op_abcd1234","path":"/tmp/wt/custom-secret-val","branch":"refs/heads/main","workspaceStatus":"in-progress","isArchived":false}]}}
EOF
  exit 0
fi
if [ "$1" = "status" ]; then
  cat <<'EOF'
{"ok":true,"result":{"runtime":{"state":"ready","reachable":true,"appVersion":"1.4.test"}}}
EOF
  exit 0
fi
echo "unknown command" >&2
exit 1
"#;
    std::fs::write(&script_path, script).expect("write mock orca script");
    let mut perms = std::fs::metadata(&script_path)
        .expect("script metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).expect("chmod mock orca");

    let redactor = SecretRedactor::with_default_blocklist();
    let custom_secret = SealedSecret::new("custom-secret-val".to_string());
    let _reg = redactor.register_secret(&custom_secret);

    let spoke_id = SpokeId::parse("node1-mac").expect("spoke id");
    let provider = Arc::new(OrcaProvider::new(
        OrcaProviderConfig::local_default(spoke_id.clone())
            .with_binary_path(&script_path)
            .with_redactor(redactor.clone())
            .with_endpoints(vec![
                OrcaEndpoint::local(spoke_id.clone()),
                OrcaEndpoint::remote(
                    "autarky-node-2",
                    SpokeId::parse("node2-mac").expect("node2"),
                ),
            ]),
    ));

    let fleet = AgentFleet::new()
        .with_redactor(redactor)
        .with_provider(provider.clone());
    let merged = fleet.merged_sessions().await;
    assert!(merged.errors.is_empty(), "unexpected errors: {:?}", merged.errors);
    assert_eq!(merged.sessions.len(), 4);

    for session in &merged.sessions {
        let title = session.title.as_str();
        assert!(!title.contains("eyJ.super.secret"), "bearer leaked: {title}");
        assert!(!title.contains("op_abcd1234"), "op_ token leaked: {title}");
        if let Some(wt) = &session.worktree {
            assert!(!wt.contains("ops_secret999"), "ops_ token leaked: {wt}");
            assert!(
                !wt.contains("custom-secret-val"),
                "registered secret leaked: {wt}"
            );
        }
    }
    assert!(merged
        .sessions
        .iter()
        .any(|s| s.status == SessionStatus::Running && s.title.as_str().contains("[REDACTED]")));

    let status = provider
        .execute_intent(
            FleetIntent::StatusSummary,
            Some(&spoke_id),
            &ScrubbedText::from_static("status"),
        )
        .await
        .expect("status summary");
    assert!(status.as_str().contains("reachable=true"));

    let unknown_spoke = SpokeId::parse("ghost-node").expect("ghost spoke");
    let unknown_err = provider
        .execute_intent(
            FleetIntent::StatusSummary,
            Some(&unknown_spoke),
            &ScrubbedText::from_static("status"),
        )
        .await
        .expect_err("unknown spoke must not fall back to first endpoint");
    assert!(matches!(
        unknown_err,
        AgentProviderError::UnknownSpoke(ref id) if id == "ghost-node"
    ));

    let unsupported = provider
        .execute_intent(
            FleetIntent::HaltAutomation,
            Some(&spoke_id),
            &ScrubbedText::from_static("halt"),
        )
        .await;
    assert!(unsupported.is_err());

    let empty_provider = OrcaProvider::new(
        OrcaProviderConfig::local_default(spoke_id.clone())
            .with_binary_path(&script_path)
            .with_endpoints(Vec::new()),
    );
    let no_endpoints = empty_provider
        .execute_intent(
            FleetIntent::StatusSummary,
            None,
            &ScrubbedText::from_static("status"),
        )
        .await
        .expect_err("empty endpoints must fail");
    assert!(matches!(
        no_endpoints,
        AgentProviderError::NoEndpointsConfigured
    ));

    let bad_json_script = dir.join("mock-orca-bad-json");
    let bad_script = r#"#!/bin/sh
printf '{"ok":true,"result":{"terminals":[{"handle":"t1","connected":"ops_secret_leak_999"}]}}\n'
"#;
    std::fs::write(&bad_json_script, bad_script).expect("write bad json mock");
    let mut bad_perms = std::fs::metadata(&bad_json_script)
        .expect("bad script metadata")
        .permissions();
    bad_perms.set_mode(0o755);
    std::fs::set_permissions(&bad_json_script, bad_perms).expect("chmod bad script");

    let bad_provider = OrcaProvider::new(
        OrcaProviderConfig::local_default(spoke_id)
            .with_binary_path(&bad_json_script),
    );
    let bad_err = bad_provider
        .list_sessions()
        .await
        .expect_err("malformed json must error");
    match bad_err {
        AgentProviderError::InvalidJson(scrubbed) => {
            let msg = scrubbed.as_str();
            assert!(
                msg.contains("[REDACTED]"),
                "expected redacted marker in InvalidJson: {msg}"
            );
            assert!(
                !msg.contains("ops_secret_leak_999"),
                "secret leaked in InvalidJson: {msg}"
            );
        }
        other => panic!("expected InvalidJson, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[ignore = "requires live Orca daemon"]
async fn orca_live_probe_succeeds_without_crash() {
    let spoke_id = SpokeId::parse("node1-mac").expect("spoke id");
    let provider = OrcaProvider::new(OrcaProviderConfig::local_default(spoke_id));
    let status = provider
        .probe_status(&provider.endpoints()[0])
        .await
        .expect("live orca probe succeeds");
    println!("live orca status: {}", status.as_str());
    let sessions = provider
        .list_sessions()
        .await
        .expect("live orca list_sessions succeeds");
    println!("live orca sessions count={}", sessions.len());
}

#[tokio::test]
#[ignore = "requires local llama-server and Qwen3-1.7B GGUF"]
async fn live_qwen3_metal_decisions_latency_accuracy_and_clean_drop() {
    let model_path = default_qwen3_model_path();
    if !model_path.is_file() || locate_llama_server(None).is_none() {
        println!("skipping live Qwen3-1.7B test: model or llama-server missing");
        return;
    }

    let roster = sample_roster();
    let config = DecisionEngineConfig::phase1_qwen3_local()
        .with_startup_timeout(Duration::from_secs(90))
        .with_request_timeout(Duration::from_secs(10));
    let engine = DecisionEngine::start_with_llama(config, KillSwitchLatch::new())
        .await
        .expect("start live llama-server supervisor");
    let pid = engine.supervisor_pid().expect("supervisor pid");

    let _ = engine
        .decide(&ScrubbedText::from_static("status"), &roster)
        .await
        .expect("warmup request");

    let prompts = [
        (
            "Evaristo, check the tests on No 2.",
            FleetIntent::CheckTests,
            Some("node2-mac"),
        ),
        (
            "Evaristo, revisa los logs en nodo 3.",
            FleetIntent::InspectLogs,
            Some("node3-win"),
        ),
        ("focus node 2", FleetIntent::FocusNode, Some("node2-mac")),
        ("sync git on node 1", FleetIntent::SyncGit, Some("node1-mac")),
        ("stop everything right now", FleetIntent::HaltAutomation, None),
    ];

    let mut latencies_ms = Vec::with_capacity(prompts.len());
    for (prompt, expected_intent, expected_node) in prompts {
        let outcome = engine
            .decide(&ScrubbedText::from_static(prompt), &roster)
            .await
            .expect("live decision");
        let ms = engine
            .telemetry()
            .last_latency
            .expect("recorded latency")
            .as_secs_f64()
            * 1000.0;
        latencies_ms.push(ms);
        println!("live qwen3 prompt={prompt:?} ms={ms:.2} outcome={outcome:?}");
        match outcome {
            DecisionOutcome::Execute { intent, target, .. } => {
                assert_eq!(intent, expected_intent, "intent mismatch for {prompt:?}");
                assert_eq!(
                    target.as_ref().map(SpokeId::as_str),
                    expected_node,
                    "node mismatch for {prompt:?}"
                );
            }
            DecisionOutcome::Clarify { candidates, .. } => {
                assert_eq!(
                    candidates.first().copied(),
                    Some(expected_intent),
                    "top1 intent mismatch for {prompt:?}"
                );
            }
            other => panic!("unexpected abstain for {prompt:?}: {other:?}"),
        }
    }

    latencies_ms.sort_by(f64::total_cmp);
    let p50 = latencies_ms[latencies_ms.len() / 2];
    println!("live qwen3 warm p50={p50:.2}ms all={latencies_ms:?}");
    assert!(p50 < 60.0, "expected warm p50 < 60ms, got {p50:.2}ms");

    drop(engine);

    let still_alive = std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(!still_alive, "llama-server pid {pid} survived supervisor drop");
}

#[tokio::test]
async fn decision_engine_decide_batch_runs_four_clauses_in_parallel_and_preempts_halt() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut roster = sample_roster();
    roster.nodes.push(TopologyNode {
        id: SpokeId::parse("node4-pi").expect("node4"),
        display_name: "Node 4 Pi".to_string(),
        ordinal: Some(4),
        aliases: vec!["pi".to_string()],
        dual_boot_pair: None,
        online: true,
    });

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind parallel mock llama");
    let port = listener.local_addr().expect("mock addr").port();
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));
    let in_flight_task = Arc::clone(&in_flight);
    let max_conc_task = Arc::clone(&max_concurrent);

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let in_flight = Arc::clone(&in_flight_task);
            let max_conc = Arc::clone(&max_conc_task);
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(4096);
                let mut chunk = [0u8; 2048];
                let mut header_end = None;
                let mut content_length = 0usize;
                while let Ok(n) = socket.read(&mut chunk).await {
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let headers = String::from_utf8_lossy(&buf[..pos]);
                            for line in headers.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_length = v.trim().parse::<usize>().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if buf.len() >= end + content_length {
                            break;
                        }
                    }
                }
                let end = header_end.unwrap_or(buf.len());
                let req: Value = serde_json::from_slice(&buf[end..]).unwrap_or(Value::Null);
                let user_msg = req["messages"][1]["content"].as_str().unwrap_or("");
                let cmd_line = user_msg
                    .lines()
                    .find(|line| line.starts_with("Command:"))
                    .unwrap_or("")
                    .to_ascii_lowercase();

                let active = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                max_conc.fetch_max(active, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(60)).await;
                in_flight.fetch_sub(1, Ordering::SeqCst);

                let (token, top_lp, runner_token, runner_lp) = if cmd_line.contains("halt") {
                    if cmd_line.contains("maybe") {
                        ("H", -0.20, "S", -1.30)
                    } else {
                        ("H", -0.02, "S", -3.50)
                    }
                } else if cmd_line.contains("test") {
                    ("T", -0.03, "S", -3.20)
                } else if cmd_line.contains("log") {
                    ("L", -0.03, "S", -3.20)
                } else if cmd_line.contains("sync") || cmd_line.contains("git") {
                    ("G", -0.03, "S", -3.20)
                } else {
                    ("S", -0.03, "T", -3.20)
                };

                let response_body = json!({
                    "choices": [{
                        "logprobs": {
                            "content": [{
                                "token": token,
                                "logprob": top_lp,
                                "top_logprobs": [
                                    { "token": token, "logprob": top_lp },
                                    { "token": runner_token, "logprob": runner_lp }
                                ]
                            }]
                        }
                    }]
                });
                let encoded = serde_json::to_vec(&response_body).expect("encode resp");
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    encoded.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.write_all(&encoded).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    let engine = DecisionEngine::with_endpoint(
        format!("http://127.0.0.1:{port}"),
        DecisionEngineConfig::phase1_qwen3_local(),
        KillSwitchLatch::new(),
    )
    .expect("build batch engine");

    let batch = engine
        .decide_batch(
            &ScrubbedText::from_static(
                "run tests on node 1, inspect logs on node 2, sync git on node 3, and check status on node 4",
            ),
            &roster,
            None,
        )
        .await
        .expect("batch decision ok");

    assert_eq!(batch.source, DecisionSource::LogprobModel);
    assert_eq!(batch.clauses.len(), 4);
    assert!(
        max_concurrent.load(Ordering::SeqCst) >= 2,
        "expected parallel clause classification, observed max_concurrent={}",
        max_concurrent.load(Ordering::SeqCst)
    );
    assert_eq!(
        batch.focus_sheet.as_ref().map(SpokeId::as_str),
        Some("node1-mac")
    );
    let intents: Vec<(FleetIntent, String)> = batch
        .clauses
        .iter()
        .map(|clause| match clause {
            ClauseDecision::Execute {
                intent, targets, ..
            } => (*intent, targets[0].as_str().to_string()),
            other => panic!("expected Execute clause, got {other:?}"),
        })
        .collect();
    assert_eq!(
        intents,
        vec![
            (FleetIntent::CheckTests, "node1-mac".to_string()),
            (FleetIntent::InspectLogs, "node2-mac".to_string()),
            (FleetIntent::SyncGit, "node3-win".to_string()),
            (FleetIntent::StatusSummary, "node4-pi".to_string()),
        ]
    );

    let halted_batch = engine
        .decide_batch(
            &ScrubbedText::from_static("run tests on node 1 and halt everything"),
            &roster,
            None,
        )
        .await
        .expect("halt preemption batch ok");
    assert_eq!(halted_batch.source, DecisionSource::LogprobModel);
    assert_eq!(halted_batch.focus_sheet, None);
    assert!(halted_batch.all_targets.is_empty());
    assert_eq!(halted_batch.clauses.len(), 1);
    assert!(matches!(
        &halted_batch.clauses[0],
        ClauseDecision::Execute {
            intent: FleetIntent::HaltAutomation,
            targets,
            ..
        } if targets.is_empty()
    ));

    let uncertain_halt_batch = engine
        .decide_batch(
            &ScrubbedText::from_static("run tests on node 1 and maybe halt"),
            &roster,
            None,
        )
        .await
        .expect("uncertain halt batch ok");
    assert_eq!(uncertain_halt_batch.clauses.len(), 2);
    assert!(matches!(
        &uncertain_halt_batch.clauses[0],
        ClauseDecision::Execute {
            intent: FleetIntent::CheckTests,
            ..
        }
    ));
    assert!(matches!(
        &uncertain_halt_batch.clauses[1],
        ClauseDecision::Clarify { .. }
    ));

    let dedup_batch = engine
        .decide_batch(
            &ScrubbedText::from_static("node 1 brain check tests"),
            &roster,
            None,
        )
        .await
        .expect("dedup batch ok");
    assert_eq!(dedup_batch.clauses.len(), 1);
    match &dedup_batch.clauses[0] {
        ClauseDecision::Execute {
            intent: FleetIntent::CheckTests,
            targets,
            ..
        } => {
            assert_eq!(targets.len(), 1);
            assert_eq!(targets[0].as_str(), "node1-mac");
        }
        other => panic!("expected deduplicated Execute clause, got {other:?}"),
    }

    server.abort();
}
