use autarky_core::{
    AutarkyManifest, DeviceClass, DeviceTier, FleetIntent, KillSwitchLatch, MeshBindAddr,
    PairInviteUri, RoutePolicy, RoutePreference, SecretRedactor, SpokeId, ThemePreset, UiCommand,
};
use autarky_one::actors::{BrainConfig, BrainRuntime};
use autarky_one::web;
use autarky_runtime::decisions::{DecisionEngine, DecisionEngineConfig};
use autarky_runtime::mesh::{
    MeshClient, MeshClientFrame, MeshServer, PairTokenLedger, PeerAllowlist, PeerIdentity,
};
use autarky_runtime::voice::{
    AudioPlaybackSink, VoiceRuntime, VoiceWorkerConfig, DEFAULT_PLAYBACK_CAPACITY_SAMPLES,
};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{header, HeaderValue, StatusCode as WsStatus};
use tokio_tungstenite::tungstenite::Message;

type WsReader = futures_util::stream::SplitStream<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
>;
type WsWriter = futures_util::stream::SplitSink<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    Message,
>;

fn load_fixture_manifest() -> AutarkyManifest {
    let raw = include_str!("../../core/tests/fixtures/autarky.manifest.json");
    AutarkyManifest::parse_json(raw).expect("valid fixture manifest")
}

fn temp_test_dir(label: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("autarky-e2e-{label}-{}-{stamp}", std::process::id()))
}

fn extract_cookie_pair(set_cookie: &str) -> String {
    set_cookie
        .split(';')
        .next()
        .expect("cookie name=value")
        .to_string()
}

fn extract_asset_href(html: &str, ext: &str) -> String {
    let needle = "/assets/index-";
    let mut rest = html;
    while let Some(idx) = rest.find(needle) {
        let slice = &rest[idx..];
        let end = slice.find(['"', '\'', ' ']).unwrap_or(slice.len());
        let candidate = &slice[..end];
        if candidate.ends_with(ext) {
            return candidate.to_string();
        }
        rest = &slice[end..];
    }
    panic!("missing embedded asset ending with {ext} in html: {html}");
}

async fn login_and_connect_ws(server: &web::WebServerHandle) -> (String, WsWriter, WsReader) {
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build reqwest client");
    let login = client
        .get(format!("{base}/?token={}", server.launch_token))
        .send()
        .await
        .expect("launch token login");
    assert_eq!(login.status(), reqwest::StatusCode::FOUND);
    let set_cookie = login
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie header present")
        .to_string();
    let cookie = extract_cookie_pair(&set_cookie);

    let ws_url = format!("ws://127.0.0.1:{}/ws", server.addr.port());
    let mut req = ws_url.into_client_request().expect("ws req");
    req.headers_mut()
        .insert(header::COOKIE, HeaderValue::from_str(&cookie).unwrap());
    req.headers_mut()
        .insert(header::ORIGIN, HeaderValue::from_str(&base).unwrap());
    let (ws_stream, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("valid local ws connects");
    let (write, read) = ws_stream.split();
    (cookie, write, read)
}

async fn recv_event(read: &mut WsReader) -> serde_json::Value {
    let msg = tokio::time::timeout(Duration::from_secs(2), read.next())
        .await
        .expect("ws event timeout")
        .expect("ws stream open")
        .expect("ws frame ok");
    let text = match msg {
        Message::Text(t) => t.to_string(),
        other => panic!("expected text frame, got {other:?}"),
    };
    serde_json::from_str::<serde_json::Value>(&text).expect("parse UiEvent json")
}

#[tokio::test]
async fn brain_http_csrf_cookie_embed_and_ws_e2e() {
    let manifest = load_fixture_manifest();
    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(manifest),
        brain_mesh_addr: Some(MeshBindAddr::parse("100.96.0.2:7421").unwrap()),
        local_spoke_id: SpokeId::parse("node1-mac").unwrap(),
        ..BrainConfig::default()
    });

    let server = web::start_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        runtime.clone(),
    )
    .await
    .expect("start brain web server");

    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build reqwest client");

    let unauth = client
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .expect("unauth snapshot request");
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    let login = client
        .get(format!("{base}/?token={}", server.launch_token))
        .send()
        .await
        .expect("launch token login");
    assert_eq!(login.status(), reqwest::StatusCode::FOUND);
    assert_eq!(
        login
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        login
            .headers()
            .get(reqwest::header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    assert_eq!(
        login
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/")
    );
    let set_cookie = login
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie header present")
        .to_string();
    assert!(set_cookie.starts_with(&format!("autarky_session_default_{}=", server.addr.port())));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    assert!(set_cookie.contains("Path=/"));
    let cookie = extract_cookie_pair(&set_cookie);

    let index = client
        .get(format!("{base}/"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .expect("authenticated index");
    assert_eq!(index.status(), reqwest::StatusCode::OK);
    assert_eq!(
        index
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        index
            .headers()
            .get(reqwest::header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    let html = index.text().await.expect("index html text");
    assert!(html.contains("autarky-central") || html.contains("/assets/index-"));

    let js_path = extract_asset_href(&html, ".js");
    let css_path = extract_asset_href(&html, ".css");

    let js_resp = client
        .get(format!("{base}{js_path}"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .expect("js asset request");
    assert_eq!(js_resp.status(), reqwest::StatusCode::OK);
    let js_ct = js_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(js_ct.contains("application/javascript"), "got {js_ct}");

    let css_resp = client
        .get(format!("{base}{css_path}"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .expect("css asset request");
    assert_eq!(css_resp.status(), reqwest::StatusCode::OK);
    let css_ct = css_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(css_ct.contains("text/css"), "got {css_ct}");

    let snap_resp = client
        .get(format!("{base}/api/snapshot"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .expect("auth snapshot");
    assert_eq!(snap_resp.status(), reqwest::StatusCode::OK);
    assert_eq!(
        snap_resp
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let snap_text = snap_resp.text().await.expect("snapshot json text");
    assert!(!snap_text.contains("ops_secret_leak_42"));
    let snap_json: serde_json::Value =
        serde_json::from_str(&snap_text).expect("parse snapshot json");
    assert_eq!(snap_json["secretPlane"]["vaultName"], "Autarky");
    assert_eq!(snap_json["secretPlane"]["backend"], "op-cli");
    for binding in snap_json["secretPlane"]["bindings"]
        .as_array()
        .expect("bindings array")
    {
        assert_eq!(binding["healthy"], false);
    }
    let ids: Vec<&str> = snap_json["library"]
        .as_array()
        .expect("library array")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    for expected in ["node1-mac", "node2-mac", "node3-win", "node3-omarchy"] {
        assert!(ids.contains(&expected), "missing {expected} in {ids:?}");
    }

    let dev_ok = client
        .get(format!("{base}/api/devices/node1-mac"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .expect("device detail ok");
    assert_eq!(dev_ok.status(), reqwest::StatusCode::OK);
    assert_eq!(
        dev_ok
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let dev_json: serde_json::Value = dev_ok.json().await.expect("parse device detail");
    assert_eq!(dev_json["card"]["id"], "node1-mac");

    let dev_404 = client
        .get(format!("{base}/api/devices/unknown-node"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .expect("device detail 404");
    assert_eq!(dev_404.status(), reqwest::StatusCode::NOT_FOUND);

    let ws_url = format!("ws://127.0.0.1:{}/ws", server.addr.port());
    let mut bad_req = ws_url.clone().into_client_request().expect("ws req");
    bad_req
        .headers_mut()
        .insert(header::COOKIE, HeaderValue::from_str(&cookie).unwrap());
    bad_req.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("https://evil.example"),
    );
    let bad_err = tokio_tungstenite::connect_async(bad_req)
        .await
        .expect_err("foreign origin must be rejected");
    match bad_err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), WsStatus::FORBIDDEN);
        }
        other => panic!("expected HTTP 403 for foreign Origin, got {other:?}"),
    }

    let mut good_req = ws_url.into_client_request().expect("ws req");
    good_req
        .headers_mut()
        .insert(header::COOKIE, HeaderValue::from_str(&cookie).unwrap());
    good_req
        .headers_mut()
        .insert(header::ORIGIN, HeaderValue::from_str(&base).unwrap());
    let (ws_stream, _) = tokio_tungstenite::connect_async(good_req)
        .await
        .expect("valid local ws connects");
    let (mut write, mut read) = ws_stream.split();

    let send_cmd = |cmd: UiCommand| serde_json::to_string(&cmd).unwrap();

    write
        .send(Message::Text(
            send_cmd(UiCommand::StartPair {
                class: DeviceClass::RaspberryPi,
            })
            .into(),
        ))
        .await
        .unwrap();
    let pair_evt = recv_event(&mut read).await;
    assert_eq!(pair_evt["type"], "pair_invite_issued");
    assert!(pair_evt["uri"]
        .as_str()
        .unwrap()
        .starts_with("evaristo://pair?"));

    write
        .send(Message::Text(
            send_cmd(UiCommand::SetRoute {
                spoke_id: SpokeId::parse("node2-mac").unwrap(),
                route: RoutePolicy::Automatic {
                    prefer: RoutePreference::LocalFirst,
                },
            })
            .into(),
        ))
        .await
        .unwrap();
    let lib_evt = recv_event(&mut read).await;
    assert_eq!(lib_evt["type"], "library_updated");
    let node2 = lib_evt["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == "node2-mac")
        .expect("node2-mac in library_updated");
    assert_eq!(node2["routePolicy"]["mode"], "automatic");
    assert_eq!(node2["routePolicy"]["prefer"], "local_first");

    write
        .send(Message::Text(
            send_cmd(UiCommand::SetTheme {
                theme: ThemePreset::Everforest,
            })
            .into(),
        ))
        .await
        .unwrap();
    let theme_evt = recv_event(&mut read).await;
    assert_eq!(theme_evt["type"], "theme_changed");
    assert_eq!(theme_evt["theme"], "everforest");

    let trip_started = Instant::now();
    write
        .send(Message::Text(send_cmd(UiCommand::TriggerKillSwitch).into()))
        .await
        .unwrap();
    let halt_evt = recv_event(&mut read).await;
    let halt_elapsed = trip_started.elapsed();
    assert_eq!(halt_evt["type"], "kill_switch_changed");
    assert_eq!(halt_evt["state"]["halted"], true);
    assert!(
        halt_elapsed < Duration::from_millis(10),
        "kill switch round-trip must be <10ms, got {halt_elapsed:?}"
    );
    let voice_evt = recv_event(&mut read).await;
    assert_eq!(voice_evt["type"], "voice_state_changed");
    assert_eq!(voice_evt["listening"], false);

    write
        .send(Message::Text(send_cmd(UiCommand::ResetKillSwitch).into()))
        .await
        .unwrap();
    let reset_evt = recv_event(&mut read).await;
    assert_eq!(reset_evt["type"], "kill_switch_changed");
    assert_eq!(reset_evt["state"]["halted"], false);

    write
        .send(Message::Text(
            send_cmd(UiCommand::BroadcastCommand {
                text: "status ops_secret_leak_42 on node two".to_string(),
                target_spoke: None,
            })
            .into(),
        ))
        .await
        .unwrap();
    let turn_evt = loop {
        let ev = recv_event(&mut read).await;
        if ev["type"] == "turn_recorded" {
            break ev;
        }
    };
    assert_eq!(turn_evt["type"], "turn_recorded");
    let turn_transcript = turn_evt["turn"]["transcript"]
        .as_str()
        .expect("turn transcript");
    assert!(
        !turn_transcript.contains("ops_secret_leak_42"),
        "secret leaked in event: {turn_transcript}"
    );
    assert!(
        turn_transcript.contains("[REDACTED]"),
        "expected [REDACTED] in event: {turn_transcript}"
    );

    let post_snap = runtime.ui_snapshot();
    assert_eq!(post_snap.theme, ThemePreset::Everforest);
    assert_eq!(post_snap.recent_turns.len(), 1);
    let stored = post_snap.recent_turns[0].transcript.as_str();
    assert!(!stored.contains("ops_secret_leak_42"), "secret leaked: {stored}");
    assert!(stored.contains("[REDACTED]"), "expected [REDACTED]: {stored}");

    server.shutdown();
}

#[tokio::test]
async fn ws_lagged_client_disconnects_cleanly_for_resync() {
    let runtime = BrainRuntime::spawn(BrainConfig::default());
    let server = web::start_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        runtime.clone(),
    )
    .await
    .expect("start brain web server");

    let (_cookie, _write, mut read) = login_and_connect_ws(&server).await;

    for i in 0..270 {
        let theme = if i % 2 == 0 {
            ThemePreset::Catppuccin
        } else {
            ThemePreset::Gruvbox
        };
        runtime.publish_event(autarky_core::UiEvent::ThemeChanged { theme });
    }

    let mut seen = 0usize;
    let disconnected = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match read.next().await {
                None | Some(Ok(Message::Close(_))) | Some(Err(_)) => return true,
                Some(Ok(_)) => seen += 1,
            }
        }
    })
    .await
    .expect("lagged websocket must terminate cleanly instead of hanging");
    assert!(disconnected);
    assert!(seen < 270, "expected lag disconnect before 270 events, saw {seen}");

    server.shutdown();
}

#[cfg(unix)]
#[tokio::test]
async fn live_brain_spoke_pair_heartbeat_and_halt_under_10ms() {
    use std::os::unix::fs::PermissionsExt;

    let base = temp_test_dir("mesh-pair");
    let state_dir = base.join("state");
    let allowlist_path = state_dir.join("allowlist.json");
    let kill_switch = KillSwitchLatch::new();
    let pair_ledger = PairTokenLedger::new();
    let brain_identity = PeerIdentity::generate();
    let allowlist = PeerAllowlist::new();

    let mesh_server = MeshServer::bind_loopback_for_tests(
        brain_identity.clone(),
        allowlist.clone(),
        pair_ledger.clone(),
        kill_switch.clone(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind loopback mesh server");
    let mesh_handle = Arc::new(mesh_server.spawn().expect("spawn mesh server"));
    let mesh_addr = mesh_handle.local_addr();

    let runtime = BrainRuntime::spawn(BrainConfig {
        state_dir: Some(state_dir.clone()),
        brain_mesh_addr: Some(MeshBindAddr::parse("100.96.0.2:7421").unwrap()),
        brain_pubkey: brain_identity.public_key_bytes(),
        kill_switch: Some(kill_switch.clone()),
        pair_ledger: Some(pair_ledger),
        mesh_handle: Some(mesh_handle),
        allowlist: Some(allowlist),
        allowlist_path: Some(allowlist_path.clone()),
        ..BrainConfig::default()
    });

    let server = web::start_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        runtime.clone(),
    )
    .await
    .expect("start brain web server");

    let (_cookie, mut write, mut read) = login_and_connect_ws(&server).await;
    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::StartPair {
                class: DeviceClass::RaspberryPi,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    let pair_evt = recv_event(&mut read).await;
    assert_eq!(pair_evt["type"], "pair_invite_issued");
    let uri = pair_evt["uri"].as_str().expect("pair uri");
    let invite = PairInviteUri::parse(uri).expect("parse pair uri");

    let spoke_identity = PeerIdentity::generate();
    let spoke_id = SpokeId::parse("pi-e2e-1").expect("valid spoke id");
    let (mut spoke_client, verified_brain_pk) =
        MeshClient::pair_with_invite_at(&invite, &spoke_identity, spoke_id.clone(), mesh_addr)
            .await
            .expect("spoke pairs with brain");
    assert_eq!(verified_brain_pk, brain_identity.public_key_bytes());

    let allowlist_deadline = Instant::now() + Duration::from_secs(2);
    while !allowlist_path.exists() && Instant::now() < allowlist_deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(allowlist_path.exists(), "allowlist.json must be persisted");
    let mode = std::fs::metadata(&allowlist_path)
        .expect("allowlist metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    let paired_evt = loop {
        let ev = recv_event(&mut read).await;
        if ev["type"] == "capabilities_updated" {
            continue;
        }
        break ev;
    };
    assert_eq!(paired_evt["type"], "library_updated");
    let snap = runtime.ui_snapshot();
    assert!(
        snap.library.iter().any(|d| d.id == spoke_id && d.online),
        "paired spoke must appear online in UiSnapshot"
    );

    let epoch = spoke_client
        .heartbeat(spoke_id.clone(), 1234, false)
        .await
        .expect("spoke heartbeat succeeds");
    assert_eq!(epoch, 0);

    let trip_started = Instant::now();
    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::TriggerKillSwitch)
                .unwrap()
                .into(),
        ))
        .await
        .unwrap();

    let spoke_frame = tokio::time::timeout(Duration::from_millis(500), spoke_client.recv_frame())
        .await
        .expect("spoke halt frame timeout")
        .expect("spoke frame ok");
    let halt_elapsed = trip_started.elapsed();
    assert!(
        matches!(spoke_frame, MeshClientFrame::HaltImmediate { .. }),
        "expected HaltImmediate, got {spoke_frame:?}"
    );
    assert!(
        halt_elapsed < Duration::from_millis(10),
        "spoke halt propagation must be <10ms, got {halt_elapsed:?}"
    );

    server.shutdown();
    drop(runtime);
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[tokio::test]
async fn persist_fleet_state_enforces_0600_and_ignores_symlink_tmp() {
    use std::os::unix::fs::PermissionsExt;

    let base = temp_test_dir("persist-symlink");
    let state_dir = base.join("state");
    let victim = base.join("victim.txt");
    std::fs::create_dir_all(&state_dir).expect("create state dir");
    std::fs::write(&victim, b"untouched").expect("write victim");
    let planted_tmp = state_dir.join("fleet-state.json.tmp");
    std::os::unix::fs::symlink(&victim, &planted_tmp).expect("plant symlink tmp");

    let runtime = BrainRuntime::spawn(BrainConfig {
        state_dir: Some(state_dir.clone()),
        ..BrainConfig::default()
    });
    let _ = runtime
        .handle_ui_command(UiCommand::SetTheme {
            theme: ThemePreset::Catppuccin,
        })
        .await;

    let fleet_path = state_dir.join("fleet-state.json");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !fleet_path.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(std::fs::read(&victim).expect("read victim"), b"untouched");
    let meta = std::fs::symlink_metadata(&fleet_path).expect("fleet state metadata");
    assert!(!meta.file_type().is_symlink());
    assert!(meta.is_file());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let body = std::fs::read_to_string(&fleet_path).expect("read fleet state");
    assert!(body.contains("catppuccin"), "unexpected body: {body}");

    drop(runtime);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn broadcast_command_executes_decision_halt_and_emits_turn_recorded() {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind mock llm");
    let mock_addr = listener.local_addr().expect("mock llm addr");
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            Json(serde_json::json!({
                "choices": [{
                    "logprobs": {
                        "content": [{
                            "top_logprobs": [
                                { "token": "H", "logprob": -0.01 },
                                { "token": "S", "logprob": -4.0 }
                            ]
                        }]
                    }
                }]
            }))
        }),
    );
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let kill_switch = KillSwitchLatch::new();
    let engine = DecisionEngine::with_endpoint(
        format!("http://{mock_addr}"),
        DecisionEngineConfig::phase1_qwen3_local(),
        kill_switch.clone(),
    )
    .expect("construct decision engine");

    let runtime = BrainRuntime::spawn(BrainConfig {
        kill_switch: Some(kill_switch.clone()),
        decisions: Some(Arc::new(engine)),
        ..BrainConfig::default()
    });

    let server = web::start_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        runtime.clone(),
    )
    .await
    .expect("start brain web server");
    let (_cookie, mut write, mut read) = login_and_connect_ws(&server).await;

    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::BroadcastCommand {
                text: "stop everything right now".to_string(),
                target_spoke: None,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    let mut saw_halt = false;
    let mut saw_turn = false;
    for _ in 0..4 {
        let ev = recv_event(&mut read).await;
        match ev["type"].as_str() {
            Some("kill_switch_changed") => {
                assert_eq!(ev["state"]["halted"], true);
                saw_halt = true;
            }
            Some("turn_recorded") => {
                assert_eq!(ev["turn"]["outcomeLabel"], "halt_automation");
                saw_turn = true;
            }
            _ => {}
        }
        if saw_halt && saw_turn {
            break;
        }
    }

    assert!(saw_halt, "expected kill_switch_changed event");
    assert!(saw_turn, "expected turn_recorded event");
    assert!(kill_switch.is_halted());

    let pair_err = runtime
        .handle_ui_command(UiCommand::StartPair {
            class: DeviceClass::RaspberryPi,
        })
        .await;
    assert_eq!(pair_err.len(), 1);
    assert!(matches!(pair_err[0], autarky_core::UiEvent::Error { .. }));

    server.shutdown();
    mock_task.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn spoke_join_cli_path_pairs_persists_heartbeats_halts_and_shuts_down() {
    use std::os::unix::fs::PermissionsExt;

    let base = temp_test_dir("spoke-join-cli");
    let brain_state_dir = base.join("brain-state");
    let spoke_state_dir = base.join("spoke-state");
    let allowlist_path = brain_state_dir.join("allowlist.json");
    let spoke_key_path = spoke_state_dir.join("spoke-identity.key");
    let spoke_enrollment_path = spoke_state_dir.join("brain-enrollment.json");

    let kill_switch = KillSwitchLatch::new();
    let pair_ledger = PairTokenLedger::new();
    let brain_identity = PeerIdentity::generate();
    let allowlist = PeerAllowlist::new();

    let mesh_server = MeshServer::bind_loopback_for_tests(
        brain_identity.clone(),
        allowlist.clone(),
        pair_ledger.clone(),
        kill_switch.clone(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind loopback mesh server");
    let mesh_handle = Arc::new(mesh_server.spawn().expect("spawn mesh server"));
    let mesh_addr = mesh_handle.local_addr();

    let runtime = BrainRuntime::spawn(BrainConfig {
        state_dir: Some(brain_state_dir.clone()),
        brain_mesh_addr: Some(MeshBindAddr::parse("100.96.0.2:7421").unwrap()),
        brain_pubkey: brain_identity.public_key_bytes(),
        kill_switch: Some(kill_switch.clone()),
        pair_ledger: Some(pair_ledger),
        mesh_handle: Some(mesh_handle),
        allowlist: Some(allowlist),
        allowlist_path: Some(allowlist_path.clone()),
        ..BrainConfig::default()
    });

    let server = web::start_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        runtime.clone(),
    )
    .await
    .expect("start brain web server");

    let (_cookie, mut write, mut read) = login_and_connect_ws(&server).await;
    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::StartPair {
                class: DeviceClass::RaspberryPi,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    let pair_evt = recv_event(&mut read).await;
    assert_eq!(pair_evt["type"], "pair_invite_issued");
    let uri = pair_evt["uri"].as_str().expect("pair uri").to_string();

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let spoke_dir_clone = spoke_state_dir.clone();
    let join_task = tokio::spawn(async move {
        autarky_one::spoke::run_spoke_join_with_options_for_tests(
            &uri,
            Some("edge-node-1".to_string()),
            spoke_dir_clone,
            1,
            autarky_one::spoke::TestReconnectOptions {
                connect_override: mesh_addr,
                initial_backoff: Duration::from_secs(1),
                max_backoff: Duration::from_secs(30),
                hooks: autarky_one::spoke::SpokeRuntimeHooks {
                    desktop_session: Some(make_desktop_session(
                        Arc::new(autarky_runtime::desktop::FakeDesktopHost::new()),
                        "boot-edge-node-1",
                    )),
                    ..Default::default()
                },
            },
            async {
                let _ = shutdown_rx.await;
            },
        )
        .await
    });

    let deadline = Instant::now() + Duration::from_secs(3);
    while (!allowlist_path.exists() || !spoke_enrollment_path.exists() || !spoke_key_path.exists())
        && Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    for path in [&allowlist_path, &spoke_enrollment_path, &spoke_key_path] {
        assert!(path.exists(), "missing persisted file {}", path.display());
        let mode = std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "unexpected mode for {}", path.display());
    }

    let paired_evt = loop {
        let ev = recv_event(&mut read).await;
        if ev["type"] == "capabilities_updated" {
            continue;
        }
        break ev;
    };
    assert_eq!(paired_evt["type"], "library_updated");
    let snap = runtime.ui_snapshot();
    let paired = snap
        .library
        .iter()
        .find(|d| d.id.as_str() == "edge-node-1")
        .expect("paired edge-node-1 in snapshot");
    assert!(paired.online);
    assert_eq!(paired.tier, DeviceTier::TierBEdgeSbc);
    assert_eq!(paired.class, DeviceClass::RaspberryPi);

    tokio::time::sleep(Duration::from_millis(1_100)).await;

    let trip_started = Instant::now();
    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::TriggerKillSwitch)
                .unwrap()
                .into(),
        ))
        .await
        .unwrap();
    let halt_evt = loop {
        let ev = recv_event(&mut read).await;
        if ev["type"] == "capabilities_updated" {
            continue;
        }
        break ev;
    };
    let halt_elapsed = trip_started.elapsed();
    assert_eq!(halt_evt["type"], "kill_switch_changed");
    assert_eq!(halt_evt["state"]["halted"], true);
    assert!(
        halt_elapsed < Duration::from_millis(10),
        "halt round-trip must be <10ms, got {halt_elapsed:?}"
    );

    let _ = shutdown_tx.send(());
    let join_res = tokio::time::timeout(Duration::from_secs(3), join_task)
        .await
        .expect("spoke shutdown timeout")
        .expect("spoke task join");
    assert!(join_res.is_ok(), "spoke join exited with error: {join_res:?}");

    runtime.shutdown().await;
    server.shutdown_graceful().await;
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[tokio::test]
async fn voice_turn_actor_full_pipeline_transcribe_decide_speak_and_shutdown() {
    use std::os::unix::fs::PermissionsExt;

    let base = temp_test_dir("voice-pipeline");
    let parakeet_dir = base.join("parakeet");
    std::fs::create_dir_all(&parakeet_dir).expect("create parakeet dir");
    for file in [
        "encoder.int8.onnx",
        "decoder.int8.onnx",
        "joiner.int8.onnx",
        "tokens.txt",
    ] {
        std::fs::write(parakeet_dir.join(file), b"").expect("write dummy parakeet file");
    }
    let kokoro_model = base.join("kokoro.onnx");
    let kokoro_voices = base.join("voices.bin");
    std::fs::write(&kokoro_model, b"").expect("write dummy kokoro model");
    std::fs::write(&kokoro_voices, b"").expect("write dummy kokoro voices");

    let pid_file = base.join("worker.pid");
    let mock_py = base.join("mock-voice-worker");
    let expected_tts: [f32; 4] = [0.25, -0.5, 0.75, -0.25];
    let script = format!(
        r#"#!/usr/bin/env python3
import base64
import json
import os
import struct
import sys

with open({pid_path:?}, "w") as f:
    f.write(str(os.getpid()))

print(json.dumps({{"event": "ready"}}), flush=True)
expected_tts = [0.25, -0.5, 0.75, -0.25]
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    op = req["op"]
    if op == "shutdown":
        print(json.dumps({{"id": rid, "ok": True}}), flush=True)
        break
    if op == "stt":
        print(json.dumps({{"id": rid, "ok": True, "text": "focus node2-mac"}}), flush=True)
    elif op == "tts":
        raw = struct.pack("<4f", *expected_tts)
        encoded = base64.b64encode(raw).decode("ascii")
        print(json.dumps({{"id": rid, "ok": True, "pcm_f32_b64": encoded}}), flush=True)
    else:
        print(json.dumps({{"id": rid, "ok": False, "error": f"unknown {{op}}"}}), flush=True)
"#,
        pid_path = pid_file.display().to_string()
    );
    std::fs::write(&mock_py, script).expect("write mock worker");
    let mut perms = std::fs::metadata(&mock_py).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_py, perms).expect("chmod mock worker");

    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind mock llm");
    let mock_addr = listener.local_addr().expect("mock llm addr");
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            Json(serde_json::json!({
                "choices": [{
                    "logprobs": {
                        "content": [{
                            "top_logprobs": [
                                { "token": "F", "logprob": -0.01 },
                                { "token": "S", "logprob": -4.0 }
                            ]
                        }]
                    }
                }]
            }))
        }),
    );
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let kill_switch = KillSwitchLatch::new();
    let engine = DecisionEngine::with_endpoint(
        format!("http://{mock_addr}"),
        DecisionEngineConfig::phase1_qwen3_local(),
        kill_switch.clone(),
    )
    .expect("construct decision engine");

    let (sink, mut ring) =
        AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, kill_switch.clone())
            .expect("headless playback ring");
    let config = VoiceWorkerConfig::new(mock_py, parakeet_dir, kokoro_model, kokoro_voices);
    let voice_runtime =
        VoiceRuntime::with_persistent_onnx(config, sink, SecretRedactor::with_default_blocklist())
            .expect("spawn mock voice runtime");

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        local_spoke_id: SpokeId::parse("node1-mac").unwrap(),
        kill_switch: Some(kill_switch),
        decisions: Some(Arc::new(engine)),
        voice_runtime: Some(voice_runtime),
        ..BrainConfig::default()
    });

    let mut events_rx = runtime.subscribe_events();
    let turn = runtime
        .voice
        .process_utterance_pcm(&[0.2f32; 3_200])
        .await
        .expect("voice turn completes");
    assert_eq!(turn.transcript.as_str(), "focus node2-mac");

    let mut saw_turn = false;
    let mut speaking_transitions = Vec::new();
    while let Ok(ev) = events_rx.try_recv() {
        match ev {
            autarky_core::UiEvent::TurnRecorded { turn: t } => {
                assert_eq!(t.transcript.as_str(), "focus node2-mac");
                saw_turn = true;
            }
            autarky_core::UiEvent::VoiceStateChanged { speaking, .. } => {
                speaking_transitions.push(speaking);
            }
            _ => {}
        }
    }
    assert!(saw_turn, "expected TurnRecorded event");
    assert_eq!(
        speaking_transitions,
        vec![true, false],
        "expected speaking true then false transitions"
    );

    let mut out = vec![0.0f32; expected_tts.len()];
    let stats = ring.render_audio_frame(&mut out);
    assert_eq!(stats.samples_written, expected_tts.len());
    for (got, want) in out.iter().zip(expected_tts.iter()) {
        assert!((got - want).abs() < 1e-6, "got {got}, want {want}");
    }

    let worker_pid = std::fs::read_to_string(&pid_file)
        .expect("read worker pid")
        .trim()
        .to_string();
    runtime.shutdown().await;

    let alive = std::process::Command::new("kill")
        .args(["-0", &worker_pid])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(!alive, "voice worker pid {worker_pid} must not remain alive after shutdown");

    mock_task.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[tokio::test]
async fn voice_halt_via_forward_loop_emits_events_and_preserves_runtime_after_reset() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let base = temp_test_dir("voice-halt-reset");
    let parakeet_dir = base.join("parakeet");
    std::fs::create_dir_all(&parakeet_dir).expect("create parakeet dir");
    for file in [
        "encoder.int8.onnx",
        "decoder.int8.onnx",
        "joiner.int8.onnx",
        "tokens.txt",
    ] {
        std::fs::write(parakeet_dir.join(file), b"").expect("write dummy parakeet file");
    }
    let kokoro_model = base.join("kokoro.onnx");
    let kokoro_voices = base.join("voices.bin");
    std::fs::write(&kokoro_model, b"").expect("write dummy kokoro model");
    std::fs::write(&kokoro_voices, b"").expect("write dummy kokoro voices");

    let lang_file = base.join("tts_lang.txt");
    let mock_py = base.join("mock-voice-halt");
    let expected_tts: [f32; 4] = [0.1, 0.2, 0.3, 0.4];
    let script = format!(
        r#"#!/usr/bin/env python3
import base64
import json
import struct
import sys

print(json.dumps({{"event": "ready"}}), flush=True)
stt_count = 0
expected_tts = [0.1, 0.2, 0.3, 0.4]
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    op = req["op"]
    if op == "shutdown":
        print(json.dumps({{"id": rid, "ok": True}}), flush=True)
        break
    if op == "stt":
        stt_count += 1
        if stt_count == 1:
            print(json.dumps({{"id": rid, "ok": True, "text": "deten todo ahora"}}), flush=True)
        else:
            print(json.dumps({{"id": rid, "ok": True, "text": "enfoca el nodo2-mac"}}), flush=True)
    elif op == "tts":
        with open({lang_path:?}, "w") as f:
            f.write(req.get("lang", ""))
        raw = struct.pack("<4f", *expected_tts)
        encoded = base64.b64encode(raw).decode("ascii")
        print(json.dumps({{"id": rid, "ok": True, "pcm_f32_b64": encoded}}), flush=True)
    else:
        print(json.dumps({{"id": rid, "ok": False, "error": f"unknown {{op}}"}}), flush=True)
"#,
        lang_path = lang_file.display().to_string()
    );
    std::fs::write(&mock_py, script).expect("write mock worker");
    let mut perms = std::fs::metadata(&mock_py).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_py, perms).expect("chmod mock worker");

    let call_count = Arc::new(AtomicUsize::new(0));
    let call_count_srv = Arc::clone(&call_count);
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind mock llm");
    let mock_addr = listener.local_addr().expect("mock llm addr");
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let n = call_count_srv.fetch_add(1, Ordering::SeqCst);
            async move {
                let token = if n == 0 { "H" } else { "F" };
                Json(serde_json::json!({
                    "choices": [{
                        "logprobs": {
                            "content": [{
                                "top_logprobs": [
                                    { "token": token, "logprob": -0.01 },
                                    { "token": "S", "logprob": -4.0 }
                                ]
                            }]
                        }
                    }]
                }))
            }
        }),
    );
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let kill_switch = KillSwitchLatch::new();
    let engine = DecisionEngine::with_endpoint(
        format!("http://{mock_addr}"),
        DecisionEngineConfig::phase1_qwen3_local(),
        kill_switch.clone(),
    )
    .expect("construct decision engine");

    let (sink, mut ring) =
        AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, kill_switch.clone())
            .expect("headless playback ring");
    let config = VoiceWorkerConfig::new(mock_py, parakeet_dir, kokoro_model, kokoro_voices);
    let voice_runtime =
        VoiceRuntime::with_persistent_onnx(config, sink, SecretRedactor::with_default_blocklist())
            .expect("spawn mock voice runtime");

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        local_spoke_id: SpokeId::parse("node1-mac").unwrap(),
        kill_switch: Some(kill_switch.clone()),
        decisions: Some(Arc::new(engine)),
        voice_runtime: Some(voice_runtime),
        ..BrainConfig::default()
    });
    let server = web::start_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        runtime.clone(),
    )
    .await
    .expect("start brain web server");
    let (_cookie, _write, mut read) = login_and_connect_ws(&server).await;

    let enabled_status = runtime.screen_watcher.set_enabled(true).await;
    assert!(enabled_status.enabled);

    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<f32>>(4);
    let actor_for_loop = runtime.voice.clone();
    let forward_handle = tokio::spawn(async move {
        actor_for_loop.drive_utterance_loop(rx).await;
    });

    tx.send(vec![0.25f32; 3_200]).await.expect("send halt utterance");

    let mut saw_halt = false;
    let mut saw_halt_turn = false;
    let mut saw_watcher_paused = false;
    for _ in 0..6 {
        let ev = recv_event(&mut read).await;
        match ev["type"].as_str() {
            Some("kill_switch_changed") if ev["state"]["halted"] == true => {
                saw_halt = true;
            }
            Some("screen_watcher_updated") if ev["status"]["enabled"] == false => {
                saw_watcher_paused = true;
            }
            Some("turn_recorded") if ev["turn"]["outcomeLabel"] == "halt_automation" => {
                saw_halt_turn = true;
            }
            _ => {}
        }
        if saw_halt && saw_halt_turn && saw_watcher_paused {
            break;
        }
    }
    assert!(saw_halt, "expected KillSwitchChanged event on WS");
    assert!(saw_halt_turn, "expected TurnRecorded event for halt_automation on WS");
    assert!(
        saw_watcher_paused,
        "expected ScreenWatcherUpdated paused event on voice halt"
    );
    assert!(!runtime.screen_watcher.snapshot().enabled);
    assert!(kill_switch.is_halted());

    runtime.voice.force_stop_now();
    let _ = runtime.handle_ui_command(UiCommand::ResetKillSwitch).await;
    assert!(!kill_switch.is_halted());

    tx.send(vec![0.25f32; 3_200])
        .await
        .expect("send post-reset utterance");
    let mut saw_second_turn = false;
    for _ in 0..6 {
        let ev = recv_event(&mut read).await;
        if ev["type"] == "turn_recorded" && ev["turn"]["transcript"] == "enfoca el nodo2-mac" {
            saw_second_turn = true;
            break;
        }
    }
    assert!(saw_second_turn, "voice runtime must stay usable after halt and reset");

    let lang_deadline = Instant::now() + Duration::from_secs(2);
    let mut got_lang = String::new();
    while Instant::now() < lang_deadline {
        if let Ok(content) = std::fs::read_to_string(&lang_file) {
            if !content.trim().is_empty() {
                got_lang = content;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        got_lang.trim(),
        "es",
        "Spanish transcript must synthesize with ES voice"
    );

    let mut out = vec![0.0f32; expected_tts.len()];
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut got_samples = 0usize;
    while got_samples < expected_tts.len() && Instant::now() < deadline {
        let stats = ring.render_audio_frame(&mut out[got_samples..]);
        got_samples += stats.samples_written;
        if got_samples < expected_tts.len() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    assert_eq!(got_samples, expected_tts.len(), "expected post-reset TTS samples");

    drop(tx);
    let _ = forward_handle.await;
    runtime.shutdown().await;
    server.shutdown_graceful().await;
    mock_task.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[tokio::test]
async fn spoke_join_disconnect_marks_offline_then_auto_reconnects_enrolled() {
    use tokio::io::copy_bidirectional;
    use tokio::sync::Mutex as AsyncMutex;

    let base = temp_test_dir("spoke-reconnect");
    let brain_state_dir = base.join("brain-state");
    let spoke_state_dir = base.join("spoke-state");
    let enrollment_path = spoke_state_dir.join("brain-enrollment.json");

    let kill_switch = KillSwitchLatch::new();
    let pair_ledger = PairTokenLedger::new();
    let brain_identity = PeerIdentity::generate();
    let allowlist = PeerAllowlist::new();

    let mesh_server = MeshServer::bind_loopback_for_tests(
        brain_identity.clone(),
        allowlist.clone(),
        pair_ledger.clone(),
        kill_switch.clone(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind loopback mesh server");
    let mesh_handle = Arc::new(mesh_server.spawn().expect("spawn mesh server"));
    let real_mesh_addr = mesh_handle.local_addr();

    let proxy_listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind tcp proxy");
    let proxy_addr = proxy_listener.local_addr().expect("proxy addr");
    let active_relays: Arc<AsyncMutex<Vec<tokio::task::JoinHandle<()>>>> =
        Arc::new(AsyncMutex::new(Vec::new()));
    let active_relays_accept = Arc::clone(&active_relays);
    let proxy_task = tokio::spawn(async move {
        loop {
            let Ok((mut inbound, _)) = proxy_listener.accept().await else {
                break;
            };
            let Ok(mut outbound) = tokio::net::TcpStream::connect(real_mesh_addr).await else {
                break;
            };
            let relay = tokio::spawn(async move {
                let _ = copy_bidirectional(&mut inbound, &mut outbound).await;
            });
            active_relays_accept.lock().await.push(relay);
        }
    });

    let runtime = BrainRuntime::spawn(BrainConfig {
        state_dir: Some(brain_state_dir.clone()),
        brain_mesh_addr: Some(MeshBindAddr::parse("100.96.0.2:7421").unwrap()),
        brain_pubkey: brain_identity.public_key_bytes(),
        kill_switch: Some(kill_switch),
        pair_ledger: Some(pair_ledger),
        mesh_handle: Some(mesh_handle),
        allowlist: Some(allowlist),
        allowlist_path: Some(brain_state_dir.join("allowlist.json")),
        ..BrainConfig::default()
    });

    let server = web::start_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        runtime.clone(),
    )
    .await
    .expect("start brain web server");

    let (_cookie, mut write, mut read) = login_and_connect_ws(&server).await;
    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::StartPair {
                class: DeviceClass::RaspberryPi,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    let pair_evt = recv_event(&mut read).await;
    assert_eq!(pair_evt["type"], "pair_invite_issued");
    let uri = pair_evt["uri"].as_str().expect("pair uri").to_string();

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let spoke_dir_clone = spoke_state_dir.clone();
    let join_task = tokio::spawn(async move {
        autarky_one::spoke::run_spoke_join_with_options_for_tests(
            &uri,
            Some("edge-reconn-1".to_string()),
            spoke_dir_clone,
            1,
            autarky_one::spoke::TestReconnectOptions {
                connect_override: proxy_addr,
                initial_backoff: Duration::from_millis(25),
                max_backoff: Duration::from_millis(100),
                hooks: autarky_one::spoke::SpokeRuntimeHooks {
                    desktop_session: Some(make_desktop_session(
                        Arc::new(autarky_runtime::desktop::FakeDesktopHost::new()),
                        "boot-reconn-1",
                    )),
                    ..Default::default()
                },
            },
            async {
                let _ = shutdown_rx.await;
            },
        )
        .await
    });

    let paired_evt = loop {
        let ev = recv_event(&mut read).await;
        if ev["type"] == "capabilities_updated" {
            continue;
        }
        break ev;
    };
    assert_eq!(paired_evt["type"], "library_updated");
    assert!(
        paired_evt["devices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"] == "edge-reconn-1" && d["online"] == true),
        "expected edge-reconn-1 online after pair"
    );
    assert!(
        enrollment_path.exists(),
        "brain-enrollment.json must be persisted"
    );
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&enrollment_path)
            .expect("enrollment metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "unexpected mode for brain-enrollment.json");
    }

    for relay in active_relays.lock().await.drain(..) {
        relay.abort();
    }

    let mut saw_offline = false;
    let mut saw_reconnected_online = false;
    let transition_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < transition_deadline && !(saw_offline && saw_reconnected_online) {
        let ev = tokio::time::timeout(
            transition_deadline.saturating_duration_since(Instant::now()),
            recv_event(&mut read),
        )
        .await
        .expect("timed out waiting for offline then reconnect events");
        if ev["type"] == "library_updated" {
            if let Some(dev) = ev["devices"]
                .as_array()
                .and_then(|arr| arr.iter().find(|d| d["id"] == "edge-reconn-1"))
            {
                if !saw_offline && dev["online"] == false {
                    saw_offline = true;
                } else if saw_offline && dev["online"] == true {
                    saw_reconnected_online = true;
                }
            }
        }
    }
    assert!(saw_offline, "expected Brain WS to emit online=false on disconnect");
    assert!(
        saw_reconnected_online,
        "expected Brain WS to emit online=true after enrolled auto-reconnect"
    );

    let trip_started = Instant::now();
    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::TriggerKillSwitch)
                .unwrap()
                .into(),
        ))
        .await
        .unwrap();
    let halt_evt = loop {
        let ev = recv_event(&mut read).await;
        if ev["type"] == "capabilities_updated" {
            continue;
        }
        break ev;
    };
    let halt_elapsed = trip_started.elapsed();
    assert_eq!(halt_evt["type"], "kill_switch_changed");
    assert_eq!(halt_evt["state"]["halted"], true);
    assert!(
        halt_elapsed < Duration::from_millis(10),
        "kill switch round-trip must be <10ms, got {halt_elapsed:?}"
    );

    let _ = shutdown_tx.send(());
    let join_res = tokio::time::timeout(Duration::from_secs(3), join_task)
        .await
        .expect("spoke shutdown timeout")
        .expect("spoke task join");
    assert!(join_res.is_ok(), "spoke loop exited with error: {join_res:?}");

    proxy_task.abort();
    for relay in active_relays.lock().await.drain(..) {
        relay.abort();
    }
    runtime.shutdown().await;
    server.shutdown_graceful().await;
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn secret_plane_actor_refresh_emits_secret_plane_updated_over_ws() {
    use autarky_core::{OpSecretRef, SealedSecret};
    use autarky_runtime::secrets::{
        HealthCheckFuture, ResolveFuture, SecretResolverBackend, SecretVault, SecretsError,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    struct ToggleHealthBackend {
        healthy: Arc<AtomicBool>,
    }

    impl SecretResolverBackend for ToggleHealthBackend {
        fn backend_label(&self) -> &'static str {
            "toggle-health-mock"
        }

        fn resolve_all<'a>(&'a self, refs: &'a [OpSecretRef]) -> ResolveFuture<'a> {
            Box::pin(async move {
                if !self.healthy.load(Ordering::Acquire) {
                    return Err(SecretsError::Sdk("mock unhealthy".to_string()));
                }
                Ok(refs
                    .iter()
                    .map(|_| SealedSecret::new("synthetic-ok-value".to_string()))
                    .collect())
            })
        }

        fn health_check(&self) -> HealthCheckFuture<'_> {
            Box::pin(async move { Ok(self.healthy.load(Ordering::Acquire)) })
        }
    }

    let mut manifest = load_fixture_manifest();
    manifest.secrets.insert(
        "runtime_token".to_string(),
        OpSecretRef::parse("op://Autarky/runtime-e2e/api_token").expect("valid ref"),
    );

    let healthy = Arc::new(AtomicBool::new(false));
    let backend = Arc::new(ToggleHealthBackend {
        healthy: Arc::clone(&healthy),
    });
    let vault = SecretVault::open_with_backend(
        "Autarky",
        SecretRedactor::with_default_blocklist(),
        backend,
    )
    .expect("open mock secret vault");

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(manifest),
        vault_name: "Autarky".to_string(),
        enable_background_probes: true,
        secret_refresh_interval: Duration::from_millis(50),
        secret_vault: Some(Arc::new(vault)),
        ..BrainConfig::default()
    });

    let server = web::start_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        runtime.clone(),
    )
    .await
    .expect("start brain web server");

    let (_cookie, _write, mut read) = login_and_connect_ws(&server).await;
    let initial = runtime.ui_snapshot();
    assert_eq!(initial.secret_plane.bindings.len(), 1);
    assert!(!initial.secret_plane.bindings[0].healthy);

    healthy.store(true, Ordering::Release);

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_healthy_event = false;
    while Instant::now() < deadline {
        let ev = tokio::time::timeout(
            deadline.saturating_duration_since(Instant::now()),
            recv_event(&mut read),
        )
        .await
        .expect("timed out waiting for secret_plane_updated");
        if ev["type"] == "secret_plane_updated"
            && ev["secretPlane"]["bindings"][0]["healthy"] == true
        {
            saw_healthy_event = true;
            break;
        }
    }
    assert!(
        saw_healthy_event,
        "expected WS SecretPlaneUpdated event with bindings[0].healthy == true"
    );

    runtime.shutdown().await;
    server.shutdown_graceful().await;
}

#[test]
fn cli_binary_subprocess_smoke_commands() {
    let bin = env!("CARGO_BIN_EXE_autarky-one");
    let empty_dir = temp_test_dir("cli-smoke-empty");
    std::fs::create_dir_all(&empty_dir).expect("create empty temp dir");

    let join_help = std::process::Command::new(bin)
        .args(["spoke", "join", "--help"])
        .output()
        .expect("run spoke join --help");
    assert!(
        join_help.status.success(),
        "spoke join --help failed: {}",
        String::from_utf8_lossy(&join_help.stderr)
    );

    let connect_help = std::process::Command::new(bin)
        .args(["spoke", "connect", "--help"])
        .output()
        .expect("run spoke connect --help");
    assert!(
        connect_help.status.success(),
        "spoke connect --help failed: {}",
        String::from_utf8_lossy(&connect_help.stderr)
    );

    let connect_empty = std::process::Command::new(bin)
        .args([
            "spoke",
            "connect",
            "--state-dir",
            empty_dir.to_str().expect("utf8 path"),
        ])
        .output()
        .expect("run spoke connect on empty dir");
    assert!(!connect_empty.status.success(), "expected non-zero exit");
    let connect_err = String::from_utf8_lossy(&connect_empty.stderr).to_lowercase();
    assert!(
        connect_err.contains("not enrolled"),
        "expected not enrolled error, got: {connect_err}"
    );

    let pair_empty = std::process::Command::new(bin)
        .args([
            "pair",
            "--state-dir",
            empty_dir.to_str().expect("utf8 path"),
        ])
        .output()
        .expect("run pair on empty dir");
    assert!(!pair_empty.status.success(), "expected non-zero exit");
    let pair_err = String::from_utf8_lossy(&pair_empty.stderr).to_lowercase();
    assert!(
        pair_err.contains("no running brain"),
        "expected no running brain error, got: {pair_err}"
    );

    let doctor = std::process::Command::new(bin)
        .arg("doctor")
        .output()
        .expect("run doctor");
    assert!(
        doctor.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&doctor.stderr)
    );

    let _ = std::fs::remove_dir_all(&empty_dir);
}

#[tokio::test]
async fn screen_watcher_toggle_privacy_block_and_clef_triage_over_ws() {
    use autarky_runtime::screen::{
        CapturedFrame, FrameCapturer, ScreenCaptureError, ScreenFuture, WindowCaptureMetadata,
        WindowInspector,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct SwitchableInspector {
        current: Arc<Mutex<WindowCaptureMetadata>>,
    }

    impl WindowInspector for SwitchableInspector {
        fn active_window(
            &self,
        ) -> ScreenFuture<'_, Result<WindowCaptureMetadata, ScreenCaptureError>> {
            let meta = self.current.lock().expect("inspector lock").clone();
            Box::pin(async move { Ok(meta) })
        }
    }

    struct CountingCapturer {
        calls: Arc<AtomicUsize>,
    }

    impl FrameCapturer for CountingCapturer {
        fn capture_jpeg(&self) -> ScreenFuture<'_, Result<CapturedFrame, ScreenCaptureError>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let jpeg = vec![
                0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x10, 0x00, 0x10, 0x03, 0x01,
                0x11, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0xFF, 0xD9,
            ];
            Box::pin(async move {
                Ok(CapturedFrame {
                    jpeg_bytes: jpeg,
                    width: 16,
                    height: 16,
                })
            })
        }
    }

    let request_count = Arc::new(AtomicUsize::new(0));
    let req_counter = Arc::clone(&request_count);
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind mock systemone");
    let mock_addr = listener.local_addr().expect("mock systemone addr");
    let app = Router::new().route(
        "/v1/systemone",
        post(move || {
            let counter = Arc::clone(&req_counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Json(serde_json::json!({
                    "model": "clef-flash-mock",
                    "answers": {
                        "actionable": { "type": "noul", "noul": 0.92 },
                        "recommended_action": {
                            "type": "choice",
                            "choice": "notify_warning",
                            "probabilities": {
                                "no_action": 0.05,
                                "notify_warning": 0.85,
                                "notify_error": 0.05,
                                "prompt_user": 0.03,
                                "alert_halted": 0.02
                            },
                            "confidence": 0.85
                        },
                        "urgency": {
                            "type": "score",
                            "score": 2.4,
                            "legend": {
                                "0": "calm",
                                "1": "low",
                                "2": "moderate",
                                "3": "high",
                                "4": "critical"
                            },
                            "probabilities": {
                                "0": 0.05,
                                "1": 0.1,
                                "2": 0.4,
                                "3": 0.35,
                                "4": 0.1
                            },
                            "confidence": 0.8
                        }
                    },
                    "usage": {
                        "input_tokens": 120,
                        "output_tokens": 12
                    }
                }))
            }
        }),
    );
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let active_window = Arc::new(Mutex::new(WindowCaptureMetadata {
        app_name: "1Password".to_string(),
        bundle_id: Some("com.1password.1password".to_string()),
        window_title: "Vault".to_string(),
        private_browsing: false,
    }));
    let capture_calls = Arc::new(AtomicUsize::new(0));

    let runtime = BrainRuntime::spawn(BrainConfig {
        screen_inspector: Some(Arc::new(SwitchableInspector {
            current: Arc::clone(&active_window),
        })),
        screen_capturer: Some(Arc::new(CountingCapturer {
            calls: Arc::clone(&capture_calls),
        })),
        clef_endpoint: Some(format!("http://{mock_addr}")),
        screen_poll_interval: Duration::from_secs(60),
        ..BrainConfig::default()
    });

    let server = web::start_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        runtime.clone(),
    )
    .await
    .expect("start brain web server");
    let (_cookie, mut write, mut read) = login_and_connect_ws(&server).await;

    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::ToggleScreenWatcher { enabled: true })
                .unwrap()
                .into(),
        ))
        .await
        .unwrap();
    let toggle_evt = recv_event(&mut read).await;
    assert_eq!(toggle_evt["type"], "screen_watcher_updated");
    assert_eq!(toggle_evt["status"]["enabled"], true);

    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::DispatchNodeTask {
                spoke_id: None,
                intent: FleetIntent::ScreenTriageActionable,
                instruction: None,
            })
                .unwrap()
                .into(),
        ))
        .await
        .unwrap();
    let blocked_evt = loop {
        let ev = recv_event(&mut read).await;
        if ev["type"] == "screen_watcher_updated" {
            break ev;
        }
    };
    assert_eq!(blocked_evt["type"], "screen_watcher_updated");
    assert_eq!(blocked_evt["status"]["blockedCount"], 1);
    assert!(blocked_evt["status"]["lastError"].is_null());
    assert_eq!(
        blocked_evt["status"]["lastVerdict"]["blockedByPrivacy"],
        true
    );
    assert_eq!(capture_calls.load(Ordering::SeqCst), 0);
    assert_eq!(request_count.load(Ordering::SeqCst), 0);

    *active_window.lock().expect("inspector lock") = WindowCaptureMetadata {
        app_name: "Terminal".to_string(),
        bundle_id: Some("com.apple.Terminal".to_string()),
        window_title: "build log".to_string(),
        private_browsing: false,
    };

    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::DispatchNodeTask {
                spoke_id: None,
                intent: FleetIntent::ScreenTriageActionable,
                instruction: None,
            })
                .unwrap()
                .into(),
        ))
        .await
        .unwrap();
    let triage_evt = loop {
        let ev = recv_event(&mut read).await;
        if ev["type"] == "screen_watcher_updated" {
            break ev;
        }
    };
    assert_eq!(triage_evt["type"], "screen_watcher_updated");
    assert_eq!(triage_evt["status"]["blockedCount"], 1);
    assert!(triage_evt["status"]["lastError"].is_null());
    assert_eq!(
        triage_evt["status"]["lastVerdict"]["blockedByPrivacy"],
        false
    );
    assert_eq!(triage_evt["status"]["lastVerdict"]["actionable"], true);
    assert_eq!(
        triage_evt["status"]["lastVerdict"]["recommendedAction"],
        "notify_warning"
    );
    assert_eq!(capture_calls.load(Ordering::SeqCst), 1);
    assert_eq!(request_count.load(Ordering::SeqCst), 1);

    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::TriggerKillSwitch)
                .unwrap()
                .into(),
        ))
        .await
        .unwrap();
    let mut saw_halt = false;
    let mut saw_paused = false;
    for _ in 0..4 {
        let ev = recv_event(&mut read).await;
        if ev["type"] == "kill_switch_changed" && ev["state"]["halted"] == true {
            saw_halt = true;
        } else if ev["type"] == "screen_watcher_updated" && ev["status"]["enabled"] == false {
            saw_paused = true;
        }
        if saw_halt && saw_paused {
            break;
        }
    }
    assert!(saw_halt && saw_paused, "kill switch must pause screen watcher");

    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::DispatchNodeTask {
                spoke_id: None,
                intent: FleetIntent::ScreenTriageActionable,
                instruction: None,
            })
                .unwrap()
                .into(),
        ))
        .await
        .unwrap();
    let halted_evt = recv_event(&mut read).await;
    assert_eq!(halted_evt["type"], "error");
    assert!(halted_evt["message"]
        .as_str()
        .is_some_and(|msg| msg.contains("halted")));
    assert_eq!(
        runtime
            .screen_watcher
            .snapshot()
            .last_verdict
            .as_ref()
            .map(|v| v.recommended_action),
        Some(autarky_core::ScreenAction::NotifyWarning)
    );
    assert_eq!(capture_calls.load(Ordering::SeqCst), 1);
    assert_eq!(request_count.load(Ordering::SeqCst), 1);

    runtime.shutdown().await;
    server.shutdown_graceful().await;
    mock_task.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn mcu_ping_and_set_pin_over_ws_and_path_boundary() {
    use autarky_core::SerialPortPath;
    use autarky_runtime::mcu::{McuDeviceDescriptor, McuTransport};
    use std::ffi::CStr;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::io::FromRawFd;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut master_fd: libc::c_int = -1;
    let mut slave_fd: libc::c_int = -1;
    let mut name_buf = [0 as libc::c_char; 256];
    let rc = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            name_buf.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "openpty failed");
    let slave_path_str = unsafe { CStr::from_ptr(name_buf.as_ptr()) }
        .to_string_lossy()
        .to_string();
    let serial_port = SerialPortPath::parse(&slave_path_str).expect("pty path passes validation");
    let label = slave_path_str
        .rsplit('/')
        .next()
        .unwrap_or("pty-mcu")
        .to_string();

    let mut master_reader = BufReader::new(unsafe { std::fs::File::from_raw_fd(master_fd) });
    let mut master_writer = master_reader.get_ref().try_clone().expect("clone master fd");
    let slave_keepalive = unsafe { std::fs::File::from_raw_fd(slave_fd) };
    let handled_cmds = Arc::new(AtomicUsize::new(0));
    let handled_counter = Arc::clone(&handled_cmds);
    let pty_thread = std::thread::spawn(move || {
        let mut line = String::new();
        loop {
            line.clear();
            let Ok(n) = master_reader.read_line(&mut line) else {
                break;
            };
            if n == 0 {
                break;
            }
            let Ok(cmd) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                break;
            };
            handled_counter.fetch_add(1, Ordering::SeqCst);
            let reply = match cmd["cmd"].as_str() {
                Some("ping") => r#"{"event":"pong"}"#.to_string(),
                Some("set_pin") => serde_json::json!({
                    "event": "pin_state",
                    "pin": cmd["pin"],
                    "high": cmd["high"],
                })
                .to_string(),
                _ => r#"{"event":"fault","reason":"unsupported"}"#.to_string(),
            };
            if writeln!(master_writer, "{reply}").is_err() {
                break;
            }
            let _ = master_writer.flush();
        }
    });

    let descriptor = McuDeviceDescriptor {
        port: serial_port.clone(),
        transport: McuTransport::UsbSerial,
        label,
    };
    let runtime = BrainRuntime::spawn(BrainConfig {
        mcu_port_scanner: Some(Arc::new(move || vec![descriptor.clone()])),
        mcu_io_timeout: Duration::from_secs(2),
        ..BrainConfig::default()
    });

    let server = web::start_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        runtime.clone(),
    )
    .await
    .expect("start brain web server");
    let (_cookie, mut write, mut read) = login_and_connect_ws(&server).await;

    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::PingMcu {
                port: slave_path_str.clone(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    let ping_evt = recv_event(&mut read).await;
    assert_eq!(ping_evt["type"], "mcu_ports_updated");
    assert_eq!(ping_evt["ports"][0]["lastStatus"], "pong");
    assert_eq!(ping_evt["ports"][0]["lastStatusTone"], "ok");

    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::SetMcuPin {
                port: slave_path_str.clone(),
                pin: 13,
                high: true,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    let pin_evt = recv_event(&mut read).await;
    assert_eq!(pin_evt["type"], "mcu_ports_updated");
    assert_eq!(pin_evt["ports"][0]["lastStatus"], "pin 13 high");
    assert_eq!(pin_evt["ports"][0]["lastStatusTone"], "ok");
    assert_eq!(pin_evt["ports"][0]["lastTelemetry"], "gpio13=1");

    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::PingMcu {
                port: "/etc/passwd".to_string(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    let invalid_evt = recv_event(&mut read).await;
    assert_eq!(invalid_evt["type"], "error");
    assert!(invalid_evt["message"]
        .as_str()
        .unwrap()
        .contains("invalid serial port"));

    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::PingMcu {
                port: "/dev/cu.undiscovered-999".to_string(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    let missing_evt = recv_event(&mut read).await;
    assert_eq!(missing_evt["type"], "error");
    assert!(missing_evt["message"]
        .as_str()
        .unwrap()
        .contains("not discovered"));

    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::TriggerKillSwitch)
                .unwrap()
                .into(),
        ))
        .await
        .unwrap();
    let halt_evt = recv_event(&mut read).await;
    assert_eq!(halt_evt["type"], "kill_switch_changed");
    let voice_evt = recv_event(&mut read).await;
    assert_eq!(voice_evt["type"], "voice_state_changed");

    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::PingMcu {
                port: slave_path_str,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    let halted_mcu_evt = recv_event(&mut read).await;
    assert_eq!(halted_mcu_evt["type"], "mcu_ports_updated");
    assert_eq!(halted_mcu_evt["ports"][0]["lastStatus"], "halted");
    assert_eq!(halted_mcu_evt["ports"][0]["lastStatusTone"], "bad");
    let halted_err = recv_event(&mut read).await;
    assert_eq!(halted_err["type"], "error");
    assert_eq!(handled_cmds.load(Ordering::SeqCst), 2);

    runtime.shutdown().await;
    server.shutdown_graceful().await;
    drop(slave_keepalive);
    let _ = pty_thread.join();
}

#[test]
fn cli_mcu_scan_subcommand_exits_cleanly() {
    let bin = env!("CARGO_BIN_EXE_autarky-one");
    let out = std::process::Command::new(bin)
        .args(["mcu", "scan"])
        .output()
        .expect("run mcu scan");
    assert!(
        out.status.success(),
        "mcu scan failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.trim().is_empty(),
        "expected non-empty output from mcu scan"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn mesh_idle_timeout_marks_silent_spoke_offline_in_snapshot() {
    let base = temp_test_dir("mesh-idle-timeout");
    let brain_state_dir = base.join("state");
    let kill_switch = KillSwitchLatch::new();
    let pair_ledger = PairTokenLedger::new();
    let brain_identity = PeerIdentity::generate();
    let allowlist = PeerAllowlist::new();
    let idle_timeout = Duration::from_millis(200);

    let mesh_server = MeshServer::bind_loopback_with_idle_timeout_for_tests(
        brain_identity.clone(),
        allowlist.clone(),
        pair_ledger.clone(),
        kill_switch.clone(),
        DeviceTier::TierACompute,
        idle_timeout,
    )
    .await
    .expect("bind loopback mesh server with short idle timeout");
    let mesh_handle = Arc::new(mesh_server.spawn().expect("spawn mesh server"));
    let mesh_addr = mesh_handle.local_addr();

    let runtime = BrainRuntime::spawn(BrainConfig {
        state_dir: Some(brain_state_dir.clone()),
        brain_mesh_addr: Some(MeshBindAddr::parse("100.96.0.2:7421").unwrap()),
        brain_pubkey: brain_identity.public_key_bytes(),
        kill_switch: Some(kill_switch),
        pair_ledger: Some(pair_ledger),
        mesh_handle: Some(mesh_handle),
        allowlist: Some(allowlist),
        allowlist_path: Some(brain_state_dir.join("allowlist.json")),
        ..BrainConfig::default()
    });

    let server = web::start_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        runtime.clone(),
    )
    .await
    .expect("start brain web server");

    let (_cookie, mut write, mut read) = login_and_connect_ws(&server).await;
    write
        .send(Message::Text(
            serde_json::to_string(&UiCommand::StartPair {
                class: DeviceClass::RaspberryPi,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    let pair_evt = recv_event(&mut read).await;
    assert_eq!(pair_evt["type"], "pair_invite_issued");
    let invite = PairInviteUri::parse(pair_evt["uri"].as_str().expect("pair uri"))
        .expect("parse pair uri");

    let spoke_identity = PeerIdentity::generate();
    let spoke_id = SpokeId::parse("silent-spoke-1").expect("valid spoke id");
    let _spoke_client =
        MeshClient::pair_with_invite_at(&invite, &spoke_identity, spoke_id.clone(), mesh_addr)
            .await
            .expect("spoke pairs with brain");

    let paired_evt = loop {
        let ev = recv_event(&mut read).await;
        if ev["type"] == "capabilities_updated" {
            continue;
        }
        break ev;
    };
    assert_eq!(paired_evt["type"], "library_updated");
    assert!(runtime
        .ui_snapshot()
        .library
        .iter()
        .any(|d| d.id == spoke_id && d.online));

    let offline_evt = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let ev = recv_event(&mut read).await;
            if ev["type"] == "library_updated" {
                if let Some(dev) = ev["devices"]
                    .as_array()
                    .and_then(|arr| arr.iter().find(|d| d["id"] == "silent-spoke-1"))
                {
                    if dev["online"] == false {
                        return ev;
                    }
                }
            }
        }
    })
    .await
    .expect("timed out waiting for silent spoke idle disconnect");
    assert_eq!(offline_evt["type"], "library_updated");
    assert!(runtime
        .ui_snapshot()
        .library
        .iter()
        .any(|d| d.id == spoke_id && !d.online));

    runtime.shutdown().await;
    server.shutdown_graceful().await;
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn broadcast_screen_triage_intent_runs_live_pipeline_and_clears_errors() {
    use autarky_runtime::screen::{
        CapturedFrame, FrameCapturer, ScreenCaptureError, ScreenFuture, WindowCaptureMetadata,
        WindowInspector,
    };

    struct StaticInspector;
    impl WindowInspector for StaticInspector {
        fn active_window(
            &self,
        ) -> ScreenFuture<'_, Result<WindowCaptureMetadata, ScreenCaptureError>> {
            Box::pin(async {
                Ok(WindowCaptureMetadata {
                    app_name: "Terminal".to_string(),
                    bundle_id: Some("com.apple.Terminal".to_string()),
                    window_title: "build".to_string(),
                    private_browsing: false,
                })
            })
        }
    }

    struct StaticCapturer;
    impl FrameCapturer for StaticCapturer {
        fn capture_jpeg(&self) -> ScreenFuture<'_, Result<CapturedFrame, ScreenCaptureError>> {
            let jpeg = vec![
                0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x10, 0x00, 0x10, 0x03, 0x01,
                0x11, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0xFF, 0xD9,
            ];
            Box::pin(async move {
                Ok(CapturedFrame {
                    jpeg_bytes: jpeg,
                    width: 16,
                    height: 16,
                })
            })
        }
    }

    let llm_listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind mock llm");
    let llm_addr = llm_listener.local_addr().expect("mock llm addr");
    let llm_app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            Json(serde_json::json!({
                "choices": [{
                    "logprobs": {
                        "content": [{
                            "top_logprobs": [
                                { "token": "A", "logprob": -0.01 },
                                { "token": "S", "logprob": -4.0 }
                            ]
                        }]
                    }
                }]
            }))
        }),
    );
    let llm_task = tokio::spawn(async move {
        let _ = axum::serve(llm_listener, llm_app).await;
    });

    let clef_listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind mock systemone");
    let clef_addr = clef_listener.local_addr().expect("mock systemone addr");
    let clef_app = Router::new().route(
        "/v1/systemone",
        post(|| async {
            Json(serde_json::json!({
                "model": "clef-flash-mock",
                "answers": {
                    "actionable": { "type": "noul", "noul": 0.94 },
                    "recommended_action": {
                        "type": "choice",
                        "choice": "notify_error",
                        "probabilities": {
                            "no_action": 0.02,
                            "notify_warning": 0.05,
                            "notify_error": 0.88,
                            "prompt_user": 0.03,
                            "alert_halted": 0.02
                        },
                        "confidence": 0.88
                    },
                    "urgency": {
                        "type": "score",
                        "score": 3.0,
                        "legend": {
                            "0": "calm",
                            "1": "low",
                            "2": "moderate",
                            "3": "high",
                            "4": "critical"
                        },
                        "probabilities": {
                            "0": 0.02,
                            "1": 0.05,
                            "2": 0.13,
                            "3": 0.65,
                            "4": 0.15
                        },
                        "confidence": 0.85
                    }
                },
                "usage": { "input_tokens": 100, "output_tokens": 10 }
            }))
        }),
    );
    let clef_task = tokio::spawn(async move {
        let _ = axum::serve(clef_listener, clef_app).await;
    });

    let kill_switch = KillSwitchLatch::new();
    let engine = DecisionEngine::with_endpoint(
        format!("http://{llm_addr}"),
        DecisionEngineConfig::phase1_qwen3_local(),
        kill_switch.clone(),
    )
    .expect("construct decision engine");

    let runtime = BrainRuntime::spawn(BrainConfig {
        kill_switch: Some(kill_switch),
        decisions: Some(Arc::new(engine)),
        screen_inspector: Some(Arc::new(StaticInspector)),
        screen_capturer: Some(Arc::new(StaticCapturer)),
        clef_endpoint: Some(format!("http://{clef_addr}")),
        ..BrainConfig::default()
    });

    let mut events_rx = runtime.subscribe_events();
    let events = runtime
        .handle_ui_command(UiCommand::BroadcastCommand {
            text: "check my screen".to_string(),
            target_spoke: None,
        })
        .await;
    let saw_planned = events
        .iter()
        .any(|ev| matches!(ev, autarky_core::UiEvent::FleetDispatchPlanned { .. }));
    assert!(saw_planned, "expected FleetDispatchPlanned event");
    let saw_turn = events.iter().any(|ev| {
        matches!(
            ev,
            autarky_core::UiEvent::TurnRecorded { turn }
                if turn.outcome_label.starts_with("dispatched:")
        )
    });
    assert!(saw_turn, "expected TurnRecorded with dispatched outcome");

    let mut saw_triage = false;
    let mut saw_task_succeeded = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !(saw_triage && saw_task_succeeded) && Instant::now() < deadline {
        let ev = tokio::time::timeout(Duration::from_secs(2), events_rx.recv())
            .await
            .expect("event timeout")
            .expect("event channel open");
        match ev {
            autarky_core::UiEvent::ScreenWatcherUpdated { status }
                if status.last_error.is_none()
                    && status.last_verdict.as_ref().is_some_and(|v| {
                        v.actionable
                            && v.recommended_action == autarky_core::ScreenAction::NotifyError
                    }) =>
            {
                saw_triage = true;
            }
            autarky_core::UiEvent::NodeTaskUpdated { task, .. }
                if task.status == autarky_core::NodeTaskStatus::Succeeded
                    && task
                        .summary
                        .as_ref()
                        .is_some_and(|s| s.as_str().starts_with("screen_triage:notify_error:")) =>
            {
                saw_task_succeeded = true;
            }
            _ => {}
        }
    }
    assert!(saw_triage, "expected ScreenWatcherUpdated with live verdict");
    assert!(saw_task_succeeded, "expected NodeTaskUpdated succeeded for screen triage");

    runtime.shutdown().await;
    llm_task.abort();
    clef_task.abort();
}

async fn spawn_mesh_spoke_for_e2e(
    ledger: &PairTokenLedger,
    brain_pubkey: [u8; 32],
    mesh_addr: SocketAddr,
    spoke_id: &str,
    tier: DeviceTier,
    mut hooks: autarky_one::spoke::SpokeRuntimeHooks,
) -> (
    PathBuf,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    if hooks.desktop_session.is_none() {
        hooks.desktop_session = Some(make_desktop_session(
            Arc::new(autarky_runtime::desktop::FakeDesktopHost::new()),
            &format!("boot-{spoke_id}"),
        ));
    }
    let dir = temp_test_dir(&format!("spoke-{spoke_id}"));
    let _ = std::fs::remove_dir_all(&dir);
    let advertise = MeshBindAddr::parse("100.96.0.2:7421").expect("mesh bind addr");
    let invite = ledger.mint(
        advertise,
        brain_pubkey,
        tier,
        Duration::from_secs(60),
        autarky_one::actors::now_epoch_ms(),
    );
    let uri = invite.format();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let spoke_id_owned = spoke_id.to_string();
    let dir_clone = dir.clone();
    let handle = tokio::spawn(async move {
        autarky_one::spoke::run_spoke_join_with_options_for_tests(
            &uri,
            Some(spoke_id_owned),
            dir_clone,
            1,
            autarky_one::spoke::TestReconnectOptions {
                connect_override: mesh_addr,
                initial_backoff: Duration::from_millis(25),
                max_backoff: Duration::from_millis(100),
                hooks,
            },
            async {
                let _ = shutdown_rx.await;
            },
        )
        .await
    });
    (dir, shutdown_tx, handle)
}

async fn wait_for_peers_connected(mesh: &autarky_runtime::mesh::MeshServerHandle, ids: &[&str]) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if ids
            .iter()
            .all(|raw| mesh.is_peer_connected(&SpokeId::parse(raw).expect("valid spoke id")))
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for peers {ids:?} to connect");
}

#[tokio::test]
async fn parallel_four_node_compound_dispatch_runs_concurrently_across_local_and_mesh_spokes() {
    let base = temp_test_dir("parallel-4node");
    let _ = std::fs::remove_dir_all(&base);
    let identity = PeerIdentity::generate();
    let allowlist = PeerAllowlist::new();
    let ledger = PairTokenLedger::new();
    let kill_switch = KillSwitchLatch::new();
    let server = MeshServer::bind_loopback_for_tests(
        identity.clone(),
        allowlist.clone(),
        ledger.clone(),
        kill_switch.clone(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind loopback mesh");
    let mesh_addr = server.local_addr().expect("mesh addr");
    let mesh_handle = Arc::new(server.spawn().expect("spawn mesh"));

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(base.clone()),
        local_spoke_id: SpokeId::parse("node1-mac").unwrap(),
        brain_pubkey: identity.public_key_bytes(),
        kill_switch: Some(kill_switch),
        pair_ledger: Some(ledger.clone()),
        mesh_handle: Some(mesh_handle.clone()),
        allowlist: Some(allowlist),
        allowlist_path: Some(base.join("allowlist.json")),
        ..BrainConfig::default()
    });

    let delay_hooks = autarky_one::spoke::SpokeRuntimeHooks {
        intent_delay: Some(Duration::from_millis(180)),
        ..Default::default()
    };
    let (d2, s2, h2) = spawn_mesh_spoke_for_e2e(
        &ledger,
        identity.public_key_bytes(),
        mesh_addr,
        "node2-mac",
        DeviceTier::TierACompute,
        delay_hooks.clone(),
    )
    .await;
    let (d3, s3, h3) = spawn_mesh_spoke_for_e2e(
        &ledger,
        identity.public_key_bytes(),
        mesh_addr,
        "node3-omarchy",
        DeviceTier::TierACompute,
        delay_hooks.clone(),
    )
    .await;
    let (d4, s4, h4) = spawn_mesh_spoke_for_e2e(
        &ledger,
        identity.public_key_bytes(),
        mesh_addr,
        "node4-pi",
        DeviceTier::TierBEdgeSbc,
        delay_hooks,
    )
    .await;

    wait_for_peers_connected(&mesh_handle, &["node2-mac", "node3-omarchy", "node4-pi"]).await;
    let reg_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < reg_deadline {
        if ["node2-mac", "node3-omarchy", "node4-pi"]
            .iter()
            .all(|id| runtime.device_detail(id).is_some_and(|d| d.card.online))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let mut events_rx = runtime.subscribe_events();
    let started = Instant::now();
    let events = runtime
        .handle_ui_command(UiCommand::BroadcastCommand {
            text: "node 1 status, node 2 status, node 3 status, node 4 status".to_string(),
            target_spoke: None,
        })
        .await;

    let planned = events.iter().find_map(|ev| match ev {
        autarky_core::UiEvent::FleetDispatchPlanned {
            target_spokes,
            focus_sheet,
            source,
            ..
        } => Some((target_spokes.clone(), focus_sheet.clone(), *source)),
        _ => None,
    });
    let (target_spokes, focus_sheet, source) = planned.expect("expected FleetDispatchPlanned");
    assert_eq!(source, autarky_core::DecisionSource::QuickRuleFallback);
    assert_eq!(target_spokes.len(), 4, "got targets {target_spokes:?}");
    assert_eq!(focus_sheet.as_ref().map(SpokeId::as_str), Some("node1-mac"));

    let mut succeeded = std::collections::BTreeSet::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while succeeded.len() < 4 && Instant::now() < deadline {
        let ev = tokio::time::timeout(Duration::from_secs(2), events_rx.recv())
            .await
            .expect("event timeout")
            .expect("event channel open");
        if let autarky_core::UiEvent::NodeTaskUpdated { spoke_id, task, .. } = ev {
            if task.status == autarky_core::NodeTaskStatus::Succeeded {
                succeeded.insert(spoke_id.as_str().to_string());
            } else if task.status == autarky_core::NodeTaskStatus::Failed {
                panic!("task on {} failed: {:?}", spoke_id.as_str(), task.summary);
            }
        }
    }
    let elapsed = started.elapsed();
    assert_eq!(
        succeeded,
        ["node1-mac", "node2-mac", "node3-omarchy", "node4-pi"]
            .into_iter()
            .map(String::from)
            .collect(),
        "expected all 4 nodes to succeed"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "3 remote 180ms tasks should run in parallel (<500ms), took {elapsed:?}"
    );

    let _ = s2.send(());
    let _ = s3.send(());
    let _ = s4.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), h2).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), h3).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), h4).await;
    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&d2);
    let _ = std::fs::remove_dir_all(&d3);
    let _ = std::fs::remove_dir_all(&d4);
}

#[tokio::test]
async fn remote_spoke_screen_triage_enforces_source_privacy_and_routes_allowed_frame_to_brain_clef() {
    use autarky_runtime::screen::{
        CapturedFrame, FrameCapturer, ScreenCaptureError, ScreenFuture, WindowCaptureMetadata,
        WindowInspector,
    };

    struct SwitchableInspector {
        blocked: Arc<std::sync::atomic::AtomicBool>,
    }
    impl WindowInspector for SwitchableInspector {
        fn active_window(
            &self,
        ) -> ScreenFuture<'_, Result<WindowCaptureMetadata, ScreenCaptureError>> {
            let is_blocked = self.blocked.load(std::sync::atomic::Ordering::Acquire);
            Box::pin(async move {
                if is_blocked {
                    Ok(WindowCaptureMetadata {
                        app_name: "1Password".to_string(),
                        bundle_id: Some("com.1password.1password".to_string()),
                        window_title: "Private Vault".to_string(),
                        private_browsing: false,
                    })
                } else {
                    Ok(WindowCaptureMetadata {
                        app_name: "Terminal".to_string(),
                        bundle_id: Some("com.apple.Terminal".to_string()),
                        window_title: "tests".to_string(),
                        private_browsing: false,
                    })
                }
            })
        }
    }

    struct HdCapturer {
        captured_calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl FrameCapturer for HdCapturer {
        fn capture_jpeg(&self) -> ScreenFuture<'_, Result<CapturedFrame, ScreenCaptureError>> {
            self.captured_calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let jpeg = vec![
                0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x02, 0x1C, 0x03, 0xC0, 0x03, 0x01,
                0x11, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0xFF, 0xD9,
            ];
            Box::pin(async move {
                Ok(CapturedFrame {
                    jpeg_bytes: jpeg,
                    width: 960,
                    height: 540,
                })
            })
        }
    }

    let clef_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let clef_hits_route = Arc::clone(&clef_hits);
    let clef_listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind mock clef");
    let clef_addr = clef_listener.local_addr().expect("mock clef addr");
    let clef_app = Router::new().route(
        "/v1/systemone",
        post(move || {
            let hits = Arc::clone(&clef_hits_route);
            async move {
                hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Json(serde_json::json!({
                    "model": "clef-flash-mock",
                    "answers": {
                        "actionable": { "type": "noul", "noul": 0.91 },
                        "recommended_action": {
                            "type": "choice",
                            "choice": "notify_warning",
                            "probabilities": {
                                "no_action": 0.05,
                                "notify_warning": 0.85,
                                "notify_error": 0.05,
                                "prompt_user": 0.03,
                                "alert_halted": 0.02
                            },
                            "confidence": 0.85
                        },
                        "urgency": {
                            "type": "score",
                            "score": 2.0,
                            "legend": { "0": "calm", "1": "low", "2": "moderate", "3": "high", "4": "critical" },
                            "probabilities": { "0": 0.05, "1": 0.15, "2": 0.65, "3": 0.10, "4": 0.05 },
                            "confidence": 0.80
                        }
                    },
                    "usage": { "input_tokens": 120, "output_tokens": 12 }
                }))
            }
        }),
    );
    let clef_task = tokio::spawn(async move {
        let _ = axum::serve(clef_listener, clef_app).await;
    });

    let base = temp_test_dir("remote-triage");
    let _ = std::fs::remove_dir_all(&base);
    let identity = PeerIdentity::generate();
    let allowlist = PeerAllowlist::new();
    let ledger = PairTokenLedger::new();
    let kill_switch = KillSwitchLatch::new();
    let server = MeshServer::bind_loopback_for_tests(
        identity.clone(),
        allowlist.clone(),
        ledger.clone(),
        kill_switch.clone(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind mesh");
    let mesh_addr = server.local_addr().expect("mesh addr");
    let mesh_handle = Arc::new(server.spawn().expect("spawn mesh"));

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(base.clone()),
        local_spoke_id: SpokeId::parse("node1-mac").unwrap(),
        brain_pubkey: identity.public_key_bytes(),
        kill_switch: Some(kill_switch),
        pair_ledger: Some(ledger.clone()),
        mesh_handle: Some(mesh_handle.clone()),
        allowlist: Some(allowlist),
        allowlist_path: Some(base.join("allowlist.json")),
        clef_endpoint: Some(format!("http://{clef_addr}")),
        ..BrainConfig::default()
    });

    let blocked = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let capture_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hooks = autarky_one::spoke::SpokeRuntimeHooks {
        screen_inspector: Some(Arc::new(SwitchableInspector {
            blocked: Arc::clone(&blocked),
        })),
        screen_capturer: Some(Arc::new(HdCapturer {
            captured_calls: Arc::clone(&capture_calls),
        })),
        ..Default::default()
    };
    let (d2, s2, h2) = spawn_mesh_spoke_for_e2e(
        &ledger,
        identity.public_key_bytes(),
        mesh_addr,
        "node2-mac",
        DeviceTier::TierACompute,
        hooks,
    )
    .await;
    wait_for_peers_connected(&mesh_handle, &["node2-mac"]).await;

    let mut events_rx = runtime.subscribe_events();
    let _ = runtime
        .handle_ui_command(UiCommand::DispatchNodeTask {
            spoke_id: Some(SpokeId::parse("node2-mac").unwrap()),
            intent: FleetIntent::ScreenTriageActionable,
            instruction: None,
        })
        .await;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_blocked = false;
    while !saw_blocked && Instant::now() < deadline {
        if let Ok(Ok(autarky_core::UiEvent::NodeTaskUpdated { spoke_id, summary, task })) =
            tokio::time::timeout(Duration::from_secs(2), events_rx.recv()).await
        {
            if spoke_id.as_str() == "node2-mac"
                && task.status == autarky_core::NodeTaskStatus::Succeeded
            {
                let verdict = summary.last_screen_verdict.as_ref().expect("blocked verdict");
                assert!(verdict.blocked_by_privacy);
                assert_eq!(verdict.spoke_id.as_ref().map(SpokeId::as_str), Some("node2-mac"));
                saw_blocked = true;
            }
        }
    }
    assert!(saw_blocked, "expected blocked remote screen verdict");
    assert_eq!(capture_calls.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert_eq!(clef_hits.load(std::sync::atomic::Ordering::Relaxed), 0);

    blocked.store(false, std::sync::atomic::Ordering::Release);
    let _ = runtime
        .handle_ui_command(UiCommand::DispatchNodeTask {
            spoke_id: Some(SpokeId::parse("node2-mac").unwrap()),
            intent: FleetIntent::ScreenTriageActionable,
            instruction: None,
        })
        .await;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_allowed = false;
    while !saw_allowed && Instant::now() < deadline {
        if let Ok(Ok(autarky_core::UiEvent::NodeTaskUpdated { spoke_id, summary, task })) =
            tokio::time::timeout(Duration::from_secs(2), events_rx.recv()).await
        {
            if spoke_id.as_str() == "node2-mac"
                && task.intent == FleetIntent::ScreenTriageActionable
                && task.status == autarky_core::NodeTaskStatus::Succeeded
                && summary
                    .last_screen_verdict
                    .as_ref()
                    .is_some_and(|v| !v.blocked_by_privacy)
            {
                saw_allowed = true;
            }
        }
    }
    assert!(saw_allowed, "expected allowed remote screen verdict");
    assert_eq!(capture_calls.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert_eq!(clef_hits.load(std::sync::atomic::Ordering::Relaxed), 1);

    let detail = runtime.device_detail("node2-mac").expect("node2-mac detail");
    let verdict = detail
        .card
        .evaristo
        .last_screen_verdict
        .expect("detail carries remote verdict");
    assert_eq!(verdict.spoke_id.as_ref().map(SpokeId::as_str), Some("node2-mac"));
    assert_eq!(verdict.recommended_action, autarky_core::ScreenAction::NotifyWarning);

    let _ = s2.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), h2).await;
    runtime.shutdown().await;
    clef_task.abort();
    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&d2);
}

#[tokio::test]
async fn cancel_node_task_cancels_one_spoke_without_affecting_sibling() {
    let base = temp_test_dir("cancel-one");
    let _ = std::fs::remove_dir_all(&base);
    let identity = PeerIdentity::generate();
    let allowlist = PeerAllowlist::new();
    let ledger = PairTokenLedger::new();
    let kill_switch = KillSwitchLatch::new();
    let server = MeshServer::bind_loopback_for_tests(
        identity.clone(),
        allowlist.clone(),
        ledger.clone(),
        kill_switch.clone(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind mesh");
    let mesh_addr = server.local_addr().expect("mesh addr");
    let mesh_handle = Arc::new(server.spawn().expect("spawn mesh"));

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(base.clone()),
        local_spoke_id: SpokeId::parse("node1-mac").unwrap(),
        brain_pubkey: identity.public_key_bytes(),
        kill_switch: Some(kill_switch),
        pair_ledger: Some(ledger.clone()),
        mesh_handle: Some(mesh_handle.clone()),
        allowlist: Some(allowlist),
        allowlist_path: Some(base.join("allowlist.json")),
        ..BrainConfig::default()
    });

    let (d2, s2, h2) = spawn_mesh_spoke_for_e2e(
        &ledger,
        identity.public_key_bytes(),
        mesh_addr,
        "node2-mac",
        DeviceTier::TierACompute,
        autarky_one::spoke::SpokeRuntimeHooks {
            intent_delay: Some(Duration::from_secs(5)),
            ..Default::default()
        },
    )
    .await;
    let (d3, s3, h3) = spawn_mesh_spoke_for_e2e(
        &ledger,
        identity.public_key_bytes(),
        mesh_addr,
        "node3-omarchy",
        DeviceTier::TierACompute,
        autarky_one::spoke::SpokeRuntimeHooks {
            intent_delay: Some(Duration::from_millis(80)),
            ..Default::default()
        },
    )
    .await;
    wait_for_peers_connected(&mesh_handle, &["node2-mac", "node3-omarchy"]).await;

    let mut events_rx = runtime.subscribe_events();
    let _ = runtime
        .handle_ui_command(UiCommand::DispatchNodeTask {
            spoke_id: Some(SpokeId::parse("node2-mac").unwrap()),
            intent: FleetIntent::StatusSummary,
            instruction: None,
        })
        .await;
    let _ = runtime
        .handle_ui_command(UiCommand::DispatchNodeTask {
            spoke_id: Some(SpokeId::parse("node3-omarchy").unwrap()),
            intent: FleetIntent::StatusSummary,
            instruction: None,
        })
        .await;

    let mut node2_task_id = None;
    let mut node2_cancelled = false;
    let mut node3_succeeded = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !(node2_cancelled && node3_succeeded) && Instant::now() < deadline {
        let ev = tokio::time::timeout(Duration::from_secs(2), events_rx.recv())
            .await
            .expect("event timeout")
            .expect("event channel open");
        if let autarky_core::UiEvent::NodeTaskUpdated { spoke_id, task, .. } = ev {
            if spoke_id.as_str() == "node2-mac" {
                if node2_task_id.is_none() {
                    node2_task_id = Some(task.task_id);
                    let _ = runtime
                        .handle_ui_command(UiCommand::CancelNodeTask {
                            spoke_id,
                            task_id: task.task_id,
                        })
                        .await;
                } else if task.status == autarky_core::NodeTaskStatus::Cancelled {
                    node2_cancelled = true;
                }
            } else if spoke_id.as_str() == "node3-omarchy"
                && task.status == autarky_core::NodeTaskStatus::Succeeded
            {
                node3_succeeded = true;
            }
        }
    }
    assert!(node2_cancelled, "expected node2-mac task to be cancelled");
    assert!(node3_succeeded, "expected node3-omarchy sibling task to succeed");

    let _ = s2.send(());
    let _ = s3.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), h2).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), h3).await;
    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&d2);
    let _ = std::fs::remove_dir_all(&d3);
}

#[cfg(unix)]
#[tokio::test]
async fn simultaneous_multi_fleet_brains_isolate_state_locks_ports_and_cookies() {
    use std::process::{Child, Command, Stdio};

    struct ChildGuard(Option<Child>);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    let bin = env!("CARGO_BIN_EXE_autarky-one");
    let base = temp_test_dir("multi-fleet");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("create temp base dir");

    let mut studio_guard = ChildGuard(Some(
        Command::new(bin)
            .args(["brain", "--fleet", "studio", "--no-llm"])
            .env("AUTARKY_STATE_DIR", &base)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn studio brain"),
    ));
    let mut lab_guard = ChildGuard(Some(
        Command::new(bin)
            .args(["brain", "--fleet", "lab", "--no-llm"])
            .env("AUTARKY_STATE_DIR", &base)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn lab brain"),
    ));

    let studio_desc_path = base.join("fleets/studio/brain-runtime.json");
    let lab_desc_path = base.join("fleets/lab/brain-runtime.json");
    let deadline = Instant::now() + Duration::from_secs(20);
    while (!studio_desc_path.exists() || !lab_desc_path.exists()) && Instant::now() < deadline {
        if let Some(status) = studio_guard.0.as_mut().unwrap().try_wait().expect("poll studio") {
            let out = studio_guard.0.take().unwrap().wait_with_output().unwrap();
            panic!(
                "studio exited early ({status}): stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        if let Some(status) = lab_guard.0.as_mut().unwrap().try_wait().expect("poll lab") {
            let out = lab_guard.0.take().unwrap().wait_with_output().unwrap();
            panic!(
                "lab exited early ({status}): stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert!(studio_desc_path.exists(), "studio descriptor missing after wait");
    assert!(lab_desc_path.exists(), "lab descriptor missing after wait");

    let studio_desc: autarky_one::fleet_env::RuntimeDescriptor =
        serde_json::from_slice(&std::fs::read(&studio_desc_path).expect("studio descriptor"))
            .expect("parse studio descriptor");
    let lab_desc: autarky_one::fleet_env::RuntimeDescriptor =
        serde_json::from_slice(&std::fs::read(&lab_desc_path).expect("lab descriptor"))
            .expect("parse lab descriptor");

    assert_eq!(studio_desc.fleet_id.as_str(), "studio");
    assert_eq!(lab_desc.fleet_id.as_str(), "lab");
    assert_ne!(studio_desc.ui_port, lab_desc.ui_port);

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("reqwest client");
    let studio_login = client
        .get(format!(
            "http://127.0.0.1:{}/?token={}",
            studio_desc.ui_port, studio_desc.launch_token
        ))
        .send()
        .await
        .expect("studio login");
    let lab_login = client
        .get(format!(
            "http://127.0.0.1:{}/?token={}",
            lab_desc.ui_port, lab_desc.launch_token
        ))
        .send()
        .await
        .expect("lab login");
    let studio_cookie = studio_login
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("studio cookie");
    let lab_cookie = lab_login
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("lab cookie");
    assert!(studio_cookie.starts_with(&format!("autarky_session_studio_{}=", studio_desc.ui_port)));
    assert!(lab_cookie.starts_with(&format!("autarky_session_lab_{}=", lab_desc.ui_port)));

    let dup = Command::new(bin)
        .args(["brain", "--fleet", "studio", "--no-llm"])
        .env("AUTARKY_STATE_DIR", &base)
        .output()
        .expect("duplicate studio launch");
    assert!(!dup.status.success(), "duplicate --fleet studio must fail flock");

    let list_out = Command::new(bin)
        .args(["fleet", "list"])
        .env("AUTARKY_STATE_DIR", &base)
        .output()
        .expect("fleet list");
    assert!(list_out.status.success());
    let list_stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(list_stdout.contains("fleet=studio"), "list output: {list_stdout}");
    assert!(list_stdout.contains("fleet=lab"), "list output: {list_stdout}");

    let mut studio = studio_guard.0.take().unwrap();
    let mut lab = lab_guard.0.take().unwrap();
    unsafe {
        libc::kill(studio.id() as i32, libc::SIGTERM);
        libc::kill(lab.id() as i32, libc::SIGTERM);
    }
    let studio_status = studio.wait().expect("wait studio");
    let lab_status = lab.wait().expect("wait lab");
    assert!(studio_status.success(), "studio exit: {studio_status}");
    assert!(lab_status.success(), "lab exit: {lab_status}");

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn discovery_actor_filters_already_paired_usb_port_on_rescan() {
    let runtime = BrainRuntime::spawn(BrainConfig::default());
    let candidate = autarky_core::NearbyCandidateView {
        candidate_id: "usb-esp32-lab".to_string(),
        source: autarky_core::DiscoverySource::UsbSerial,
        suggested_name: "ESP32 Lab".to_string(),
        class: DeviceClass::Microcontroller,
        endpoint_hint: "/dev/cu.usbserial-101".to_string(),
        bridge_spoke: Some(SpokeId::parse("local").unwrap()),
    };

    let _ = runtime.discovery.add_candidate(candidate.clone()).await;
    assert_eq!(runtime.ui_snapshot().nearby.len(), 1);

    let _ = runtime
        .handle_ui_command(UiCommand::PairNearby {
            candidate_id: candidate.candidate_id.clone(),
            name: "ESP32 Lab".to_string(),
        })
        .await;
    assert!(runtime.ui_snapshot().nearby.is_empty());

    let renamed_same_port = autarky_core::NearbyCandidateView {
        candidate_id: "usb-esp32-rescan".to_string(),
        source: autarky_core::DiscoverySource::UsbSerial,
        suggested_name: "ESP32 Rescan".to_string(),
        class: DeviceClass::Microcontroller,
        endpoint_hint: "/dev/cu.usbserial-101".to_string(),
        bridge_spoke: Some(SpokeId::parse("local").unwrap()),
    };
    let _ = runtime
        .discovery
        .replace_usb_candidates(vec![candidate, renamed_same_port])
        .await;
    assert!(
        runtime.ui_snapshot().nearby.is_empty(),
        "already-paired USB port must never reappear on rescan"
    );

    runtime.shutdown().await;
}

#[tokio::test]
async fn persisted_dynamic_ordinal_survives_brain_restart() {
    let state_dir = temp_test_dir("persist-ordinal");
    let _ = std::fs::remove_dir_all(&state_dir);

    let rt1 = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(state_dir.clone()),
        local_spoke_id: SpokeId::parse("node1-mac").unwrap(),
        ..BrainConfig::default()
    });
    let _ = rt1
        .registry
        .upsert_peer_online(
            SpokeId::parse("rpi-lab").unwrap(),
            DeviceTier::TierBEdgeSbc,
            None,
            Vec::new(),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(80)).await;

    let first_ordinal = rt1
        .ui_snapshot()
        .library
        .into_iter()
        .find(|c| c.id.as_str() == "rpi-lab")
        .and_then(|c| c.ordinal)
        .expect("dynamic spoke receives ordinal");
    assert!(first_ordinal >= 4, "expected ordinal >= 4, got {first_ordinal}");
    rt1.shutdown().await;

    let state_json = std::fs::read_to_string(state_dir.join("fleet-state.json"))
        .expect("read persisted fleet-state.json");
    assert!(state_json.contains(&format!("\"ordinal\": {first_ordinal}")));

    let rt2 = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(state_dir.clone()),
        local_spoke_id: SpokeId::parse("node1-mac").unwrap(),
        ..BrainConfig::default()
    });
    let second_ordinal = rt2
        .ui_snapshot()
        .library
        .into_iter()
        .find(|c| c.id.as_str() == "rpi-lab")
        .and_then(|c| c.ordinal)
        .expect("restarted spoke retains ordinal");
    assert_eq!(first_ordinal, second_ordinal);
    rt2.shutdown().await;
    let _ = std::fs::remove_dir_all(&state_dir);
}

#[tokio::test]
async fn brain_blocks_localized_bundle_id_remote_frame_before_clef_inference() {
    use autarky_core::CaptureRedactionOutcome;
    use autarky_runtime::mesh::RemoteTaskOutcome;

    let clef_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let clef_hits_route = Arc::clone(&clef_hits);
    let clef_listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind mock clef");
    let clef_addr = clef_listener.local_addr().expect("mock clef addr");
    let clef_app = Router::new().route(
        "/v1/systemone",
        post(move || {
            let hits = Arc::clone(&clef_hits_route);
            async move {
                hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Json(serde_json::json!({
                    "model": "clef-flash-mock",
                    "answers": {},
                    "usage": { "input_tokens": 1, "output_tokens": 1 }
                }))
            }
        }),
    );
    let clef_task = tokio::spawn(async move {
        let _ = axum::serve(clef_listener, clef_app).await;
    });

    let base = temp_test_dir("brain-localized-bundle-block");
    let _ = std::fs::remove_dir_all(&base);
    let identity = PeerIdentity::generate();
    let allowlist = PeerAllowlist::new();
    let ledger = PairTokenLedger::new();
    let kill_switch = KillSwitchLatch::new();
    let server = MeshServer::bind_loopback_for_tests(
        identity.clone(),
        allowlist.clone(),
        ledger.clone(),
        kill_switch.clone(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind mesh");
    let mesh_addr = server.local_addr().expect("mesh addr");
    let mesh_handle = Arc::new(server.spawn().expect("spawn mesh"));

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(base.clone()),
        local_spoke_id: SpokeId::parse("node1-mac").unwrap(),
        brain_pubkey: identity.public_key_bytes(),
        kill_switch: Some(kill_switch),
        pair_ledger: Some(ledger.clone()),
        mesh_handle: Some(mesh_handle.clone()),
        allowlist: Some(allowlist),
        allowlist_path: Some(base.join("allowlist.json")),
        clef_endpoint: Some(format!("http://{clef_addr}")),
        ..BrainConfig::default()
    });

    let invite = ledger.mint(
        MeshBindAddr::parse("100.96.0.2:7421").expect("mesh bind addr"),
        identity.public_key_bytes(),
        DeviceTier::TierACompute,
        Duration::from_secs(60),
        autarky_one::actors::now_epoch_ms(),
    );
    let spoke_identity = PeerIdentity::generate();
    let (mut client, _) = MeshClient::pair_with_invite_at(
        &invite,
        &spoke_identity,
        SpokeId::parse("node2-mac").unwrap(),
        mesh_addr,
    )
    .await
    .expect("pair raw spoke");
    wait_for_peers_connected(&mesh_handle, &["node2-mac"]).await;

    let jpeg = vec![
        0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x02, 0x1C, 0x03, 0xC0, 0x03, 0x01, 0x11,
        0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0xFF, 0xD9,
    ];
    let audit = autarky_core::CaptureAuditInput {
        active_process: "Terminal",
        active_bundle_id: Some("com.apple.Terminal"),
        active_window_title: "term",
        private_browsing: false,
        visible_windows: &[],
        transform: None,
        redacted_regions: &[],
        budget: autarky_core::FrameBudget::TriageOverview,
    };
    let frame = match SecretRedactor::with_default_blocklist().redact_window_capture(
        &audit,
        960,
        540,
        jpeg,
        1_700_000_000_000,
    ) {
        CaptureRedactionOutcome::Allowed(frame) => frame,
        _ => panic!("expected allowed dummy frame for sha256"),
    };
    let frame_bytes = frame.bytes().to_vec();
    let frame_sha = frame.sha256();

    let spoke_task = tokio::spawn(async move {
        let frame = tokio::time::timeout(Duration::from_secs(3), client.recv_frame())
            .await
            .expect("recv dispatch timeout")
            .expect("recv dispatch");
        if let MeshClientFrame::TaskDispatch { task_id, .. } = frame {
            client
                .send_task_result(
                    task_id,
                    RemoteTaskOutcome::ScreenCaptured {
                        app_name: "Acceso a Llaveros".to_string(),
                        bundle_id: Some("com.apple.keychainaccess".to_string()),
                        window_title: "Contrasenas".to_string(),
                        width: 960,
                        height: 540,
                        jpeg_bytes: frame_bytes,
                        frame_sha256: frame_sha,
                        captured_at_ms: 1_700_000_000_000,
                    },
                )
                .await
                .expect("send spoofed captured frame");
        } else {
            panic!("expected TaskDispatch");
        }
    });

    let mut events_rx = runtime.subscribe_events();
    let _ = runtime
        .handle_ui_command(UiCommand::DispatchNodeTask {
            spoke_id: Some(SpokeId::parse("node2-mac").unwrap()),
            intent: FleetIntent::ScreenTriageActionable,
            instruction: None,
        })
        .await;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_blocked = false;
    while !saw_blocked && Instant::now() < deadline {
        if let Ok(Ok(autarky_core::UiEvent::NodeTaskUpdated { spoke_id, summary, task })) =
            tokio::time::timeout(Duration::from_secs(2), events_rx.recv()).await
        {
            if spoke_id.as_str() == "node2-mac"
                && task.status == autarky_core::NodeTaskStatus::Succeeded
            {
                let verdict = summary.last_screen_verdict.as_ref().expect("blocked verdict");
                assert!(verdict.blocked_by_privacy);
                assert_eq!(task.summary.as_ref().map(|s| s.as_str()), Some("screen_triage:blocked_by_privacy"));
                saw_blocked = true;
            }
        }
    }
    assert!(saw_blocked, "brain must block localized keychain bundle_id");
    assert_eq!(
        clef_hits.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "pixels for localized blocked bundle_id must never reach Clef-Flash"
    );

    spoke_task.await.expect("spoke task join");
    runtime.shutdown().await;
    clef_task.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn cancel_and_halt_preempt_inflight_brain_clef_triage() {
    use autarky_core::CaptureRedactionOutcome;
    use autarky_runtime::mesh::RemoteTaskOutcome;

    let clef_entered = Arc::new(tokio::sync::Notify::new());
    let clef_entered_route = Arc::clone(&clef_entered);
    let clef_listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind slow mock clef");
    let clef_addr = clef_listener.local_addr().expect("slow mock clef addr");
    let clef_app = Router::new().route(
        "/v1/systemone",
        post(move || {
            let entered = Arc::clone(&clef_entered_route);
            async move {
                entered.notify_one();
                tokio::time::sleep(Duration::from_secs(10)).await;
                Json(serde_json::json!({
                    "model": "clef-flash-mock",
                    "answers": {},
                    "usage": { "input_tokens": 1, "output_tokens": 1 }
                }))
            }
        }),
    );
    let clef_task = tokio::spawn(async move {
        let _ = axum::serve(clef_listener, clef_app).await;
    });

    let base = temp_test_dir("brain-clef-preempt");
    let _ = std::fs::remove_dir_all(&base);
    let identity = PeerIdentity::generate();
    let allowlist = PeerAllowlist::new();
    let ledger = PairTokenLedger::new();
    let kill_switch = KillSwitchLatch::new();
    let server = MeshServer::bind_loopback_for_tests(
        identity.clone(),
        allowlist.clone(),
        ledger.clone(),
        kill_switch.clone(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind mesh");
    let mesh_addr = server.local_addr().expect("mesh addr");
    let mesh_handle = Arc::new(server.spawn().expect("spawn mesh"));

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(base.clone()),
        local_spoke_id: SpokeId::parse("node1-mac").unwrap(),
        brain_pubkey: identity.public_key_bytes(),
        kill_switch: Some(kill_switch.clone()),
        pair_ledger: Some(ledger.clone()),
        mesh_handle: Some(mesh_handle.clone()),
        allowlist: Some(allowlist),
        allowlist_path: Some(base.join("allowlist.json")),
        clef_endpoint: Some(format!("http://{clef_addr}")),
        ..BrainConfig::default()
    });

    let invite = ledger.mint(
        MeshBindAddr::parse("100.96.0.2:7421").expect("mesh bind addr"),
        identity.public_key_bytes(),
        DeviceTier::TierACompute,
        Duration::from_secs(60),
        autarky_one::actors::now_epoch_ms(),
    );
    let spoke_identity = PeerIdentity::generate();
    let (mut client, _) = MeshClient::pair_with_invite_at(
        &invite,
        &spoke_identity,
        SpokeId::parse("node2-mac").unwrap(),
        mesh_addr,
    )
    .await
    .expect("pair raw spoke");
    wait_for_peers_connected(&mesh_handle, &["node2-mac"]).await;

    let jpeg = vec![
        0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x02, 0x1C, 0x03, 0xC0, 0x03, 0x01, 0x11,
        0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0xFF, 0xD9,
    ];
    let audit = autarky_core::CaptureAuditInput {
        active_process: "Terminal",
        active_bundle_id: Some("com.apple.Terminal"),
        active_window_title: "term",
        private_browsing: false,
        visible_windows: &[],
        transform: None,
        redacted_regions: &[],
        budget: autarky_core::FrameBudget::TriageOverview,
    };
    let frame = match SecretRedactor::with_default_blocklist().redact_window_capture(
        &audit,
        960,
        540,
        jpeg,
        1_700_000_000_000,
    ) {
        CaptureRedactionOutcome::Allowed(frame) => frame,
        _ => panic!("expected allowed dummy frame"),
    };
    let frame_bytes = frame.bytes().to_vec();
    let frame_sha = frame.sha256();

    let spoke_task = tokio::spawn(async move {
        for _ in 0..2 {
            let task_id = loop {
                match tokio::time::timeout(Duration::from_secs(3), client.recv_frame())
                    .await
                    .expect("recv frame timeout")
                    .expect("recv frame")
                {
                    MeshClientFrame::TaskDispatch { task_id, .. } => break task_id,
                    MeshClientFrame::TaskCancel { .. } | MeshClientFrame::HaltImmediate { .. } => {
                        continue
                    }
                    _ => continue,
                }
            };
            client
                .send_task_result(
                    task_id,
                    RemoteTaskOutcome::ScreenCaptured {
                        app_name: "Terminal".to_string(),
                        bundle_id: Some("com.apple.Terminal".to_string()),
                        window_title: "build".to_string(),
                        width: 960,
                        height: 540,
                        jpeg_bytes: frame_bytes.clone(),
                        frame_sha256: frame_sha,
                        captured_at_ms: 1_700_000_000_000,
                    },
                )
                .await
                .expect("send allowed frame");
        }
    });

    let mut events_rx = runtime.subscribe_events();
    let _ = runtime
        .handle_ui_command(UiCommand::DispatchNodeTask {
            spoke_id: Some(SpokeId::parse("node2-mac").unwrap()),
            intent: FleetIntent::ScreenTriageActionable,
            instruction: None,
        })
        .await;
    tokio::time::timeout(Duration::from_secs(3), clef_entered.notified())
        .await
        .expect("brain must enter Clef HTTP call");

    let cancel_started = Instant::now();
    let task_id = runtime
        .device_detail("node2-mac")
        .expect("detail")
        .card
        .evaristo
        .active_task
        .expect("active task")
        .task_id;
    let _ = runtime
        .handle_ui_command(UiCommand::CancelNodeTask {
            spoke_id: SpokeId::parse("node2-mac").unwrap(),
            task_id,
        })
        .await;

    let mut saw_cancelled = false;
    while !saw_cancelled && cancel_started.elapsed() < Duration::from_secs(2) {
        if let Ok(Ok(autarky_core::UiEvent::NodeTaskUpdated { spoke_id, task, .. })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id.as_str() == "node2-mac"
                && task.task_id == task_id
                && task.status == autarky_core::NodeTaskStatus::Cancelled
            {
                saw_cancelled = true;
            }
        }
    }
    assert!(saw_cancelled, "cancel must preempt inflight Clef triage promptly");
    assert!(cancel_started.elapsed() < Duration::from_secs(2));

    let _ = runtime
        .handle_ui_command(UiCommand::DispatchNodeTask {
            spoke_id: Some(SpokeId::parse("node2-mac").unwrap()),
            intent: FleetIntent::ScreenTriageActionable,
            instruction: None,
        })
        .await;
    tokio::time::timeout(Duration::from_secs(3), clef_entered.notified())
        .await
        .expect("brain must enter second Clef HTTP call");

    let halt_started = Instant::now();
    let _ = runtime
        .handle_ui_command(UiCommand::TriggerKillSwitch)
        .await;

    let mut saw_halted = false;
    while !saw_halted && halt_started.elapsed() < Duration::from_secs(2) {
        if let Ok(Ok(autarky_core::UiEvent::NodeTaskUpdated { spoke_id, task, .. })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id.as_str() == "node2-mac"
                && task.task_id != task_id
                && task.status == autarky_core::NodeTaskStatus::Halted
            {
                saw_halted = true;
            }
        }
    }
    assert!(saw_halted, "halt must preempt inflight Clef triage promptly");
    assert!(halt_started.elapsed() < Duration::from_secs(2));

    spoke_task.await.expect("spoke task join");
    runtime.shutdown().await;
    clef_task.abort();
    let _ = std::fs::remove_dir_all(&base);
}

struct ScriptedVisionModel {
    queue: std::sync::Mutex<std::collections::VecDeque<autarky_runtime::vision_agent::VlmToolCall>>,
    seen_corrections: std::sync::Mutex<Vec<Vec<String>>>,
    seen_frame_seqs: std::sync::Mutex<Vec<u64>>,
    gate: Option<Arc<tokio::sync::Notify>>,
    entered: Option<Arc<tokio::sync::Notify>>,
    call_count: std::sync::atomic::AtomicUsize,
}

impl ScriptedVisionModel {
    fn new(calls: Vec<autarky_runtime::vision_agent::VlmToolCall>) -> Self {
        Self {
            queue: std::sync::Mutex::new(calls.into_iter().collect()),
            seen_corrections: std::sync::Mutex::new(Vec::new()),
            seen_frame_seqs: std::sync::Mutex::new(Vec::new()),
            gate: None,
            entered: None,
            call_count: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn with_gate(
        calls: Vec<autarky_runtime::vision_agent::VlmToolCall>,
        entered: Arc<tokio::sync::Notify>,
        gate: Arc<tokio::sync::Notify>,
    ) -> Self {
        Self {
            queue: std::sync::Mutex::new(calls.into_iter().collect()),
            seen_corrections: std::sync::Mutex::new(Vec::new()),
            seen_frame_seqs: std::sync::Mutex::new(Vec::new()),
            gate: Some(gate),
            entered: Some(entered),
            call_count: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn seen_corrections(&self) -> Vec<Vec<String>> {
        self.seen_corrections.lock().expect("corr lock").clone()
    }

    fn seen_frame_seqs(&self) -> Vec<u64> {
        self.seen_frame_seqs.lock().expect("seq lock").clone()
    }
}

impl autarky_runtime::vision_agent::VisionToolModel for ScriptedVisionModel {
    fn next_action<'a>(
        &'a self,
        req: &'a autarky_runtime::vision_agent::VisionStepRequest,
    ) -> autarky_runtime::vision_agent::VisionFuture<
        'a,
        Result<
            autarky_runtime::vision_agent::VisionStepResponse,
            autarky_runtime::vision_agent::VisionAgentError,
        >,
    > {
        let idx = self
            .call_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.seen_corrections
            .lock()
            .expect("corr lock")
            .push(req.corrections.clone());
        self.seen_frame_seqs
            .lock()
            .expect("seq lock")
            .push(req.frame_seq);
        let call = self
            .queue
            .lock()
            .expect("queue lock")
            .pop_front()
            .unwrap_or_else(|| autarky_runtime::vision_agent::VlmToolCall::Done {
                summary: "script exhausted".to_string(),
            });
        let entered = self.entered.clone();
        let gate = self.gate.clone();
        Box::pin(async move {
            if idx == 0 {
                if let Some(en) = entered {
                    en.notify_waiters();
                }
                if let Some(g) = gate {
                    g.notified().await;
                }
            }
            let raw_tool_name = format!("{call:?}");
            Ok(autarky_runtime::vision_agent::VisionStepResponse {
                call,
                raw_tool_name,
                prompt_tokens: Some(100),
                cached_tokens: Some(80),
            })
        })
    }
}

fn make_desktop_session(
    host: Arc<autarky_runtime::desktop::FakeDesktopHost>,
    boot_id: &str,
) -> Arc<autarky_runtime::desktop::SpokeDesktopSession> {
    Arc::new(autarky_runtime::desktop::SpokeDesktopSession::with_boot_id(
        host.clone(),
        host.clone(),
        host,
        autarky_core::SessionBootId::parse(boot_id).expect("valid boot id"),
        KillSwitchLatch::new(),
        autarky_core::BlockedAppSet::security_defaults(),
        Arc::new(SecretRedactor::with_default_blocklist()),
    ))
}

#[tokio::test]
async fn phase4_desktop_consent_approve_reobserves_and_completes() {
    use autarky_core::{
        ConsentDecision, DesktopTarget, DisplayId, MouseButton, NodeTaskStatus, Norm1000Point,
        UiEvent,
    };
    use autarky_runtime::vision_agent::VlmToolCall;

    let base = temp_test_dir("p4-consent-e2e");
    let host = Arc::new(autarky_runtime::desktop::FakeDesktopHost::new());
    let local_session = make_desktop_session(Arc::clone(&host), "boot-local-01");
    let local_spoke = SpokeId::parse("node1-mac").expect("spoke");

    let vlm = Arc::new(ScriptedVisionModel::new(vec![
        VlmToolCall::AskConsent {
            action_summary: "Click submit button".to_string(),
            reason: "Confirms purchase".to_string(),
        },
        VlmToolCall::Click {
            point: Norm1000Point::try_new(500, 500).expect("pt"),
            button: MouseButton::Left,
            clicks: 1,
        },
        VlmToolCall::Done {
            summary: "Completed after consent".to_string(),
        },
    ]));

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(base.clone()),
        local_spoke_id: local_spoke.clone(),
        local_desktop_session: Some(Arc::clone(&local_session)),
        vlm_model: Some(vlm.clone()),
        ..BrainConfig::default()
    });
    let mut events_rx = runtime.subscribe_events();

    let mut saw_caps = false;
    let caps_deadline = Instant::now() + Duration::from_secs(2);
    while !saw_caps && Instant::now() < caps_deadline {
        if let Ok(Ok(UiEvent::CapabilitiesUpdated { spoke_id, detail })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id == local_spoke && detail.session_boot_id.is_some() {
                assert_eq!(detail.displays.len(), 2);
                saw_caps = true;
            }
        }
    }
    assert!(saw_caps, "expected CapabilitiesUpdated for local Brain spoke");

    let target = DesktopTarget::new(
        local_spoke.clone(),
        DisplayId(1),
        autarky_core::SessionBootId::parse("boot-local-01").expect("boot"),
    );
    let errs = runtime
        .handle_ui_command(UiCommand::StartDesktopTask {
            target,
            instruction: "click submit safely".to_string(),
        })
        .await;
    assert!(errs.is_empty(), "expected no errors starting task: {errs:?}");

    let mut consent_info = None;
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while consent_info.is_none() && Instant::now() < wait_deadline {
        if let Ok(Ok(UiEvent::NodeTaskUpdated { spoke_id, task, .. })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id == local_spoke && task.status == NodeTaskStatus::AwaitingConsent {
                let pc = task.pending_consent.expect("pending consent payload");
                consent_info = Some((task.task_id, pc.consent_id));
            }
        }
    }
    let (task_id, consent_id) = consent_info.expect("task must reach AwaitingConsent");
    let captures_before = host.captures().len();

    let resolve_res = runtime
        .handle_ui_command(UiCommand::ResolveConsent {
            spoke_id: local_spoke.clone(),
            task_id,
            consent_id,
            decision: ConsentDecision::Approve,
        })
        .await;
    assert!(resolve_res.is_empty(), "resolve consent should succeed: {resolve_res:?}");

    let mut saw_succeeded = false;
    let mut final_steps = 0usize;
    let done_deadline = Instant::now() + Duration::from_secs(5);
    while !saw_succeeded && Instant::now() < done_deadline {
        if let Ok(Ok(UiEvent::NodeTaskUpdated { spoke_id, task, .. })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id == local_spoke
                && task.task_id == task_id
                && task.status == NodeTaskStatus::Succeeded
            {
                final_steps = task.recent_steps.len();
                saw_succeeded = true;
            }
        }
    }
    assert!(saw_succeeded, "task must succeed after consent approval");
    assert!(final_steps >= 1, "expected completed steps streamed to NodeTaskView");
    assert!(
        host.captures().len() > captures_before,
        "approval must re-observe a fresh frame before executing"
    );
    let seqs = vlm.seen_frame_seqs();
    assert!(seqs.len() >= 2 && seqs[1] > seqs[0], "VLM must receive newer frame_seq after consent: {seqs:?}");
    assert!(base.join("checkpoints").join(format!("task-{}.json", task_id.0)).is_file());

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn phase4_desktop_strict_explicit_targeting_never_fails_over() {
    use autarky_core::{DesktopTarget, DisplayId, SessionBootId, UiEvent};

    let base = temp_test_dir("p4-strict-target");
    let local_host = Arc::new(autarky_runtime::desktop::FakeDesktopHost::new());
    let local_session = make_desktop_session(Arc::clone(&local_host), "boot-local-01");
    let local_spoke = SpokeId::parse("node1-mac").expect("spoke");

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(base.clone()),
        local_spoke_id: local_spoke.clone(),
        local_desktop_session: Some(local_session),
        vlm_model: Some(Arc::new(ScriptedVisionModel::new(vec![]))),
        ..BrainConfig::default()
    });
    let mut events_rx = runtime.subscribe_events();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Ok(Ok(UiEvent::CapabilitiesUpdated { spoke_id, .. })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id == local_spoke {
                break;
            }
        }
    }

    let offline_events = runtime
        .handle_ui_command(UiCommand::StartDesktopTask {
            target: DesktopTarget::new(
                SpokeId::parse("node3-win").expect("spoke"),
                DisplayId(1),
                SessionBootId::parse("boot-win-01").expect("boot"),
            ),
            instruction: "click button".to_string(),
        })
        .await;
    assert!(matches!(offline_events.first(), Some(UiEvent::Error { .. })));

    let bad_display_events = runtime
        .handle_ui_command(UiCommand::StartDesktopTask {
            target: DesktopTarget::new(
                local_spoke.clone(),
                DisplayId(99),
                SessionBootId::parse("boot-local-01").expect("boot"),
            ),
            instruction: "click button".to_string(),
        })
        .await;
    assert!(matches!(bad_display_events.first(), Some(UiEvent::Error { .. })));

    let stale_boot_events = runtime
        .handle_ui_command(UiCommand::StartDesktopTask {
            target: DesktopTarget::new(
                local_spoke,
                DisplayId(1),
                SessionBootId::parse("boot-stale-99").expect("boot"),
            ),
            instruction: "click button".to_string(),
        })
        .await;
    assert!(matches!(stale_boot_events.first(), Some(UiEvent::Error { .. })));

    assert!(local_host.events().is_empty(), "zero input events allowed on rejected targets");
    assert!(local_host.captures().is_empty(), "zero captures allowed on rejected targets");

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn phase4_remote_mesh_desktop_takeover_steer_resume_e2e() {
    use autarky_core::{
        DesktopTarget, DisplayId, NodeTaskStatus, SessionBootId, UiEvent,
    };
    use autarky_one::spoke::{run_spoke_join_with_options_for_tests, SpokeRuntimeHooks, TestReconnectOptions};
    use autarky_runtime::mesh::{MeshServer, PairTokenLedger, PeerAllowlist, PeerIdentity};
    use autarky_runtime::vision_agent::VlmToolCall;

    let base = temp_test_dir("p4-remote-takeover");
    let spoke_dir = base.join("spoke");
    std::fs::create_dir_all(&spoke_dir).expect("create spoke dir");

    let identity = PeerIdentity::load_or_generate(&base.join("brain.key")).expect("brain key");
    let allowlist = PeerAllowlist::load_or_empty(&base.join("allow.json")).expect("allowlist");
    let pair_ledger = PairTokenLedger::new();
    let kill_switch = KillSwitchLatch::new();
    let mesh_server = MeshServer::bind_loopback_for_tests(
        identity.clone(),
        allowlist.clone(),
        pair_ledger.clone(),
        kill_switch.clone(),
        autarky_core::DeviceTier::TierACompute,
    )
    .await
    .expect("bind mesh");
    let mesh_addr = mesh_server.local_addr().expect("mesh addr");
    let mesh_handle = Arc::new(mesh_server.spawn().expect("spawn mesh"));

    let entered = Arc::new(tokio::sync::Notify::new());
    let gate = Arc::new(tokio::sync::Notify::new());
    let vlm = Arc::new(ScriptedVisionModel::with_gate(
        vec![VlmToolCall::Done {
            summary: "remote completed after steer".to_string(),
        }],
        Arc::clone(&entered),
        Arc::clone(&gate),
    ));

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(base.join("brain")),
        brain_mesh_addr: Some(autarky_core::MeshBindAddr::parse("100.96.0.2:7421").expect("addr")),
        brain_pubkey: identity.public_key_bytes(),
        local_spoke_id: SpokeId::parse("node1-mac").expect("spoke"),
        kill_switch: Some(kill_switch),
        pair_ledger: Some(pair_ledger),
        mesh_handle: Some(Arc::clone(&mesh_handle)),
        allowlist: Some(allowlist),
        vlm_model: Some(vlm.clone()),
        ..BrainConfig::default()
    });
    let mut events_rx = runtime.subscribe_events();

    let issued = runtime
        .handle_ui_command(UiCommand::StartPair {
            class: autarky_core::DeviceClass::MacStudioOrBook,
        })
        .await;
    let uri = match issued.first() {
        Some(UiEvent::PairInviteIssued { uri, .. }) => uri.clone(),
        other => panic!("expected PairInviteIssued, got {other:?}"),
    };

    let spoke_host = Arc::new(autarky_runtime::desktop::FakeDesktopHost::new());
    let spoke_session = make_desktop_session(Arc::clone(&spoke_host), "boot-remote-02");
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let spoke_session_for_task = Arc::clone(&spoke_session);
    let spoke_task = tokio::spawn(async move {
        run_spoke_join_with_options_for_tests(
            &uri,
            Some("node2-mac".to_string()),
            spoke_dir,
            5,
            TestReconnectOptions {
                connect_override: mesh_addr,
                initial_backoff: Duration::from_millis(50),
                max_backoff: Duration::from_millis(200),
                hooks: SpokeRuntimeHooks {
                    desktop_session: Some(spoke_session_for_task),
                    ..SpokeRuntimeHooks::default()
                },
            },
            async move {
                let _ = shutdown_rx.await;
            },
        )
        .await
    });

    let remote_spoke = SpokeId::parse("node2-mac").expect("remote spoke");
    let mut saw_remote_caps = false;
    let caps_deadline = Instant::now() + Duration::from_secs(5);
    while !saw_remote_caps && Instant::now() < caps_deadline {
        if let Ok(Ok(UiEvent::CapabilitiesUpdated { spoke_id, detail })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id == remote_spoke
                && detail.session_boot_id.as_ref().map(|b| b.as_str()) == Some("boot-remote-02")
            {
                saw_remote_caps = true;
            }
        }
    }
    assert!(saw_remote_caps, "Brain must receive live MeshCapabilities from node2-mac");

    let start_res = runtime
        .handle_ui_command(UiCommand::StartDesktopTask {
            target: DesktopTarget::new(
                remote_spoke.clone(),
                DisplayId(1),
                SessionBootId::parse("boot-remote-02").expect("boot"),
            ),
            instruction: "inspect remote desktop".to_string(),
        })
        .await;
    assert!(start_res.is_empty(), "start remote task failed: {start_res:?}");

    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("VLM must start evaluating remote frame");

    spoke_session.bump_takeover();
    tokio::time::sleep(Duration::from_millis(40)).await;
    gate.notify_waiters();

    let mut paused_task_id = None;
    let takeover_deadline = Instant::now() + Duration::from_secs(5);
    while paused_task_id.is_none() && Instant::now() < takeover_deadline {
        if let Ok(Ok(UiEvent::NodeTaskUpdated { spoke_id, task, .. })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id == remote_spoke && task.status == NodeTaskStatus::PausedByUserTakeover {
                paused_task_id = Some(task.task_id);
            }
        }
    }
    let task_id = paused_task_id.expect("remote task must pause with PausedByUserTakeover");

    let _ = runtime
        .handle_ui_command(UiCommand::SteerNodeTask {
            spoke_id: remote_spoke.clone(),
            task_id,
            correction: "use right display button".to_string(),
        })
        .await;
    let _ = runtime
        .handle_ui_command(UiCommand::ResumeNodeTask {
            spoke_id: remote_spoke.clone(),
            task_id,
        })
        .await;

    let mut saw_done = false;
    let done_deadline = Instant::now() + Duration::from_secs(5);
    while !saw_done && Instant::now() < done_deadline {
        if let Ok(Ok(UiEvent::NodeTaskUpdated { spoke_id, task, .. })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id == remote_spoke
                && task.task_id == task_id
                && task.status == NodeTaskStatus::Succeeded
            {
                saw_done = true;
            }
        }
    }
    assert!(saw_done, "remote task must succeed after steer + resume");
    assert!(
        vlm.seen_corrections()
            .iter()
            .any(|list| list.iter().any(|c| c.contains("use right display button"))),
        "steer correction must reach VLM turn"
    );

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(3), spoke_task).await;
    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn phase4_remote_mesh_disconnect_mid_drag_releases_and_rejects_stale_boot_id() {
    use autarky_core::{
        DesktopAction, DesktopTarget, DisplayId, GlobalCgPoint, MouseButton, SessionBootId,
        UiEvent,
    };
    use autarky_one::spoke::{run_spoke_join_with_options_for_tests, SpokeRuntimeHooks, TestReconnectOptions};
    use autarky_runtime::desktop::fake::FakeInputEvent;
    use autarky_runtime::desktop::{DesktopExecutor, MeshDesktopExecutor};
    use autarky_runtime::mesh::{MeshServer, PairTokenLedger, PeerAllowlist, PeerIdentity};

    let base = temp_test_dir("p4-disconnect-drag");
    let spoke_dir = base.join("spoke");
    std::fs::create_dir_all(&spoke_dir).expect("create spoke dir");

    let identity = PeerIdentity::load_or_generate(&base.join("brain.key")).expect("brain key");
    let allowlist = PeerAllowlist::load_or_empty(&base.join("allow.json")).expect("allowlist");
    let pair_ledger = PairTokenLedger::new();
    let kill_switch = KillSwitchLatch::new();
    let mesh_server = MeshServer::bind_loopback_for_tests(
        identity.clone(),
        allowlist.clone(),
        pair_ledger.clone(),
        kill_switch.clone(),
        autarky_core::DeviceTier::TierACompute,
    )
    .await
    .expect("bind mesh");
    let mesh_addr = mesh_server.local_addr().expect("mesh addr");
    let mesh_handle = Arc::new(mesh_server.spawn().expect("spawn mesh"));

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(base.join("brain")),
        brain_mesh_addr: Some(autarky_core::MeshBindAddr::parse("100.96.0.2:7421").expect("addr")),
        brain_pubkey: identity.public_key_bytes(),
        local_spoke_id: SpokeId::parse("node1-mac").expect("spoke"),
        kill_switch: Some(kill_switch),
        pair_ledger: Some(pair_ledger),
        mesh_handle: Some(Arc::clone(&mesh_handle)),
        allowlist: Some(allowlist),
        ..BrainConfig::default()
    });
    let mut events_rx = runtime.subscribe_events();

    let issued = runtime
        .handle_ui_command(UiCommand::StartPair {
            class: autarky_core::DeviceClass::MacStudioOrBook,
        })
        .await;
    let uri = match issued.first() {
        Some(UiEvent::PairInviteIssued { uri, .. }) => uri.clone(),
        other => panic!("expected PairInviteIssued, got {other:?}"),
    };

    let spoke_host = Arc::new(autarky_runtime::desktop::FakeDesktopHost::new());
    let spoke_session = make_desktop_session(Arc::clone(&spoke_host), "boot-drag-old");
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let spoke_session_for_task = Arc::clone(&spoke_session);
    let spoke_task = tokio::spawn(async move {
        run_spoke_join_with_options_for_tests(
            &uri,
            Some("node2-mac".to_string()),
            spoke_dir.clone(),
            5,
            TestReconnectOptions {
                connect_override: mesh_addr,
                initial_backoff: Duration::from_millis(50),
                max_backoff: Duration::from_millis(200),
                hooks: SpokeRuntimeHooks {
                    desktop_session: Some(spoke_session_for_task),
                    ..SpokeRuntimeHooks::default()
                },
            },
            async move {
                let _ = shutdown_rx.await;
            },
        )
        .await
    });

    let remote_spoke = SpokeId::parse("node2-mac").expect("remote spoke");
    let wait_caps = Instant::now() + Duration::from_secs(5);
    while Instant::now() < wait_caps {
        if let Ok(Ok(UiEvent::CapabilitiesUpdated { spoke_id, detail })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id == remote_spoke
                && detail.session_boot_id.as_ref().map(|b| b.as_str()) == Some("boot-drag-old")
            {
                break;
            }
        }
    }

    let exec = MeshDesktopExecutor::new(
        Arc::clone(&mesh_handle),
        remote_spoke.clone(),
        Duration::from_secs(5),
        Arc::new(SecretRedactor::with_default_blocklist()),
    );
    let old_target = DesktopTarget::new(
        remote_spoke.clone(),
        DisplayId(1),
        SessionBootId::parse("boot-drag-old").expect("boot"),
    );
    let md_res = exec
        .execute_action(
            &old_target,
            DesktopAction::MouseDown {
                point: GlobalCgPoint { x: 100.0, y: 100.0 },
                button: MouseButton::Left,
            },
        )
        .await
        .expect("mouse down rpc");
    assert!(md_res.ok, "mouse down should succeed");
    assert!(!spoke_session.held_state().held.is_empty(), "mouse button must be held");

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(3), spoke_task).await;

    assert!(
        spoke_session.held_state().held.is_empty(),
        "disconnect must release all held inputs synchronously"
    );
    assert!(
        spoke_host.events().iter().any(|ev| matches!(
            ev,
            FakeInputEvent::MouseButton {
                button: MouseButton::Left,
                is_down: false,
                ..
            }
        )),
        "expected mouse-up release event on disconnect"
    );

    let new_session = make_desktop_session(Arc::clone(&spoke_host), "boot-drag-new");
    let _ = runtime
        .registry
        .update_capabilities(
            remote_spoke.clone(),
            autarky_runtime::mesh::MeshCapabilities {
                tier: autarky_core::DeviceTier::TierACompute,
                profile: "spoke".to_string(),
                window_system: Some(autarky_core::WindowSystem::MacOsAqua),
                session_boot_id: Some(new_session.session_boot_id().clone()),
                displays: spoke_host.with_state(|s| s.displays.clone()),
                can_capture_screen: true,
                can_inject_input: true,
                can_render_overlay: true,
                keyboard_layout: None,
                permissions: autarky_core::PermissionPosture::default(),
            },
        )
        .await;
    let stale_res = runtime
        .handle_ui_command(UiCommand::StartDesktopTask {
            target: old_target,
            instruction: "continue old drag".to_string(),
        })
        .await;
    assert!(
        matches!(stale_res.first(), Some(UiEvent::Error { .. })),
        "stale sessionBootId after reconnect must be rejected: {stale_res:?}"
    );

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn phase4_clear_overlays_command_updates_spoke_and_emits_event() {
    use autarky_core::{DisplayId, OverlayCommand, UiEvent};

    let base = temp_test_dir("p4-clear-overlays");
    let local_host = Arc::new(autarky_runtime::desktop::FakeDesktopHost::new());
    let local_session = make_desktop_session(Arc::clone(&local_host), "boot-ov-01");
    let local_spoke = SpokeId::parse("node1-mac").expect("spoke");

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(base.clone()),
        local_spoke_id: local_spoke.clone(),
        local_desktop_session: Some(local_session),
        ..BrainConfig::default()
    });
    let mut events_rx = runtime.subscribe_events();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Ok(Ok(UiEvent::CapabilitiesUpdated { spoke_id, .. })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id == local_spoke {
                break;
            }
        }
    }

    let emitted = runtime
        .handle_ui_command(UiCommand::ClearOverlays {
            spoke_id: local_spoke.clone(),
            display_id: Some(DisplayId(1)),
        })
        .await;
    assert!(
        emitted.iter().any(|ev| matches!(
            ev,
            UiEvent::OverlaysCleared {
                spoke_id,
                display_id: Some(DisplayId(1)),
            } if spoke_id == &local_spoke
        )),
        "expected OverlaysCleared event, got {emitted:?}"
    );
    assert!(
        local_host.overlays().iter().any(|cmd| matches!(
            cmd,
            OverlayCommand::ClearDisplay {
                display_id: DisplayId(1)
            }
        )),
        "expected ClearDisplay overlay command on host"
    );

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn phase4_voice_partial_pcm_pauses_and_halts_active_desktop_task() {
    use autarky_core::{
        DesktopTarget, DisplayId, HaltSource, LiveSteeringAction, NodeTaskStatus, SessionBootId,
        UiEvent,
    };
    use autarky_runtime::vision_agent::VlmToolCall;
    use autarky_runtime::voice::{
        AudioPlaybackSink, MockVoiceBackend, VoiceRuntime, DEFAULT_PLAYBACK_CAPACITY_SAMPLES,
    };

    for (phrase, expected_action, expected_status, expect_halt) in [
        (
            "wait",
            LiveSteeringAction::PauseActiveTask,
            NodeTaskStatus::Paused,
            false,
        ),
        (
            "stop",
            LiveSteeringAction::PauseActiveTask,
            NodeTaskStatus::Paused,
            false,
        ),
        (
            "stop everything",
            LiveSteeringAction::HaltAll,
            NodeTaskStatus::Halted,
            true,
        ),
    ] {
        let base = temp_test_dir(&format!("p4-partial-{}", phrase.replace(' ', "-")));
        let host = Arc::new(autarky_runtime::desktop::FakeDesktopHost::new());
        let local_session = make_desktop_session(Arc::clone(&host), "boot-partial-01");
        let local_spoke = SpokeId::parse("node1-mac").expect("spoke");
        let ks = KillSwitchLatch::new();
        let (sink, _consumer) =
            AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, ks.clone())
                .expect("headless sink");
        let voice_runtime = VoiceRuntime::with_mock(
            MockVoiceBackend::new(phrase, vec![]),
            sink,
            SecretRedactor::with_default_blocklist(),
        );
        let entered = Arc::new(tokio::sync::Notify::new());
        let gate = Arc::new(tokio::sync::Notify::new());
        let vlm = Arc::new(ScriptedVisionModel::with_gate(
            vec![VlmToolCall::Done {
                summary: "should not finish before partial".to_string(),
            }],
            Arc::clone(&entered),
            Arc::clone(&gate),
        ));

        let runtime = BrainRuntime::spawn(BrainConfig {
            manifest: Some(load_fixture_manifest()),
            state_dir: Some(base.clone()),
            local_spoke_id: local_spoke.clone(),
            kill_switch: Some(ks.clone()),
            local_desktop_session: Some(local_session),
            vlm_model: Some(vlm),
            voice_runtime: Some(voice_runtime),
            ..BrainConfig::default()
        });
        let mut events_rx = runtime.subscribe_events();
        let caps_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < caps_deadline {
            if let Ok(Ok(UiEvent::CapabilitiesUpdated { spoke_id, .. })) =
                tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
            {
                if spoke_id == local_spoke {
                    break;
                }
            }
        }

        let target = DesktopTarget::new(
            local_spoke.clone(),
            DisplayId(1),
            SessionBootId::parse("boot-partial-01").expect("boot"),
        );
        let start_errs = runtime
            .handle_ui_command(UiCommand::StartDesktopTask {
                target,
                instruction: "hold while testing partial voice".to_string(),
            })
            .await;
        assert!(start_errs.is_empty(), "start errs: {start_errs:?}");

        tokio::time::timeout(Duration::from_secs(3), entered.notified())
            .await
            .expect("VLM turn must start");

        let action = runtime
            .voice
            .process_partial_pcm(&vec![0.25_f32; 1_600])
            .await;
        assert_eq!(action, Some(expected_action), "phrase={phrase}");
        gate.notify_waiters();

        let mut saw_status = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !saw_status && Instant::now() < deadline {
            if let Ok(Ok(UiEvent::NodeTaskUpdated { spoke_id, task, .. })) =
                tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
            {
                if spoke_id == local_spoke && task.status == expected_status {
                    saw_status = true;
                }
            }
        }
        assert!(saw_status, "phrase={phrase} expected status {expected_status:?}");
        if expect_halt {
            let ks_snap = ks.snapshot();
            assert!(ks_snap.halted);
            assert_eq!(ks_snap.source, Some(HaltSource::VoiceCommand));
        } else {
            assert!(!ks.is_halted(), "phrase={phrase} must not trip kill switch");
        }

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[tokio::test]
async fn phase4_dispatch_direct_rejects_desktop_control_without_defaulting_spoke() {
    use autarky_core::{FleetIntent, UiEvent};

    let base = temp_test_dir("p4-dispatch-direct-desktop");
    let local_spoke = SpokeId::parse("node1-mac").expect("spoke");
    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(base.clone()),
        local_spoke_id: local_spoke.clone(),
        ..BrainConfig::default()
    });

    let emitted = runtime
        .handle_ui_command(UiCommand::DispatchNodeTask {
            spoke_id: None,
            intent: FleetIntent::DesktopControl,
            instruction: Some("open settings".to_string()),
        })
        .await;
    assert_eq!(emitted.len(), 1);
    assert!(
        matches!(emitted.first(), Some(UiEvent::Error { .. })),
        "expected UiEvent::Error, got {emitted:?}"
    );
    assert!(
        runtime.workers.recent_tasks_for(&local_spoke).is_empty(),
        "no task must be queued on local spoke"
    );

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn phase4_startup_reloads_running_checkpoint_as_paused_scrubbed_without_executing() {
    use autarky_core::NodeTaskStatus;

    let base = temp_test_dir("p4-checkpoint-reload");
    let cp_dir = base.join("checkpoints");
    std::fs::create_dir_all(&cp_dir).expect("create checkpoints dir");
    let raw_secret = "eyJ.secretTokenValue.sig";
    let checkpoint_json = format!(
        r#"{{
  "taskId": 9001,
  "target": {{
    "spokeId": "node1-mac",
    "displayId": 1,
    "sessionBootId": "boot-prev-01"
  }},
  "goal": "Deploy build with Authorization: Bearer {raw_secret}",
  "status": "running",
  "completedSteps": [
    {{
      "stepIdx": 0,
      "actionSummary": "Typed Bearer {raw_secret} into prompt",
      "fingerprintHex": "aabbccdd",
      "verified": true,
      "postFrameSha256Hex": "{sha}",
      "executedAtMs": 1700000000000
    }}
  ],
  "corrections": [],
  "updatedAtMs": 1700000001000
}}"#,
        sha = "a".repeat(64)
    );
    std::fs::write(cp_dir.join("task-9001.json"), checkpoint_json).expect("write checkpoint");

    let host = Arc::new(autarky_runtime::desktop::FakeDesktopHost::new());
    let local_session = make_desktop_session(Arc::clone(&host), "boot-fresh-02");
    let local_spoke = SpokeId::parse("node1-mac").expect("spoke");
    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(base.clone()),
        local_spoke_id: local_spoke.clone(),
        local_desktop_session: Some(local_session),
        ..BrainConfig::default()
    });

    let detail = runtime
        .device_detail("node1-mac")
        .expect("local device detail");
    let reloaded = detail
        .recent_tasks
        .iter()
        .find(|t| t.task_id.0 == 9001)
        .expect("reloaded checkpoint task 9001 must appear in recent_tasks");
    assert_eq!(reloaded.status, NodeTaskStatus::Paused);
    assert!(!reloaded.instruction.as_str().contains(raw_secret));
    assert!(reloaded.instruction.as_str().contains("[REDACTED]"));
    assert_eq!(reloaded.recent_steps.len(), 1);
    assert!(
        !reloaded.recent_steps[0]
            .action_summary
            .as_str()
            .contains(raw_secret)
    );
    assert!(
        reloaded.recent_steps[0]
            .action_summary
            .as_str()
            .contains("[REDACTED]")
    );
    assert!(host.captures().is_empty(), "must not auto-capture on boot");
    assert!(host.events().is_empty(), "must not auto-actuate on boot");

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn phase4_startup_restored_checkpoint_can_steer_resume_and_cancel() {
    use autarky_core::{
        FleetIntent, MouseButton, NodeTaskStatus, Norm1000Point, TaskId, UiEvent,
    };
    use autarky_runtime::vision_agent::VlmToolCall;

    let base = temp_test_dir("p4-checkpoint-actions");
    let cp_dir = base.join("checkpoints");
    std::fs::create_dir_all(&cp_dir).expect("create checkpoints dir");
    let sha = "a".repeat(64);
    let cp_9001 = format!(
        r#"{{
  "taskId": 9001,
  "target": {{
    "spokeId": "node1-mac",
    "displayId": 1,
    "sessionBootId": "boot-live-01"
  }},
  "goal": "Finish deployment workflow",
  "status": "paused",
  "completedSteps": [
    {{
      "stepIdx": 0,
      "actionSummary": "Clicked open button",
      "fingerprintHex": "aabbccdd",
      "verified": true,
      "postFrameSha256Hex": "{sha}",
      "executedAtMs": 1700000000000
    }}
  ],
  "corrections": [],
  "updatedAtMs": 1700000001000
}}"#
    );
    let cp_9002 = format!(
        r#"{{
  "taskId": 9002,
  "target": {{
    "spokeId": "node1-mac",
    "displayId": 1,
    "sessionBootId": "boot-stale-99"
  }},
  "goal": "Stale reboot checkpoint",
  "status": "paused",
  "completedSteps": [
    {{
      "stepIdx": 0,
      "actionSummary": "Old boot step",
      "fingerprintHex": "11223344",
      "verified": true,
      "postFrameSha256Hex": "{sha}",
      "executedAtMs": 1700000002000
    }}
  ],
  "corrections": [],
  "updatedAtMs": 1700000003000
}}"#
    );
    std::fs::write(cp_dir.join("task-9001.json"), cp_9001).expect("write cp 9001");
    std::fs::write(cp_dir.join("task-9002.json"), cp_9002).expect("write cp 9002");

    let host = Arc::new(autarky_runtime::desktop::FakeDesktopHost::new());
    let local_session = make_desktop_session(Arc::clone(&host), "boot-live-01");
    let local_spoke = SpokeId::parse("node1-mac").expect("spoke");
    let vlm = Arc::new(ScriptedVisionModel::new(vec![
        VlmToolCall::Click {
            point: Norm1000Point::try_new(500, 500).expect("pt"),
            button: MouseButton::Left,
            clicks: 1,
        },
        VlmToolCall::Done {
            summary: "resumed step finished".to_string(),
        },
    ]));

    let runtime = BrainRuntime::spawn(BrainConfig {
        manifest: Some(load_fixture_manifest()),
        state_dir: Some(base.clone()),
        local_spoke_id: local_spoke.clone(),
        local_desktop_session: Some(local_session),
        vlm_model: Some(vlm.clone()),
        ..BrainConfig::default()
    });
    let mut events_rx = runtime.subscribe_events();
    let caps_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < caps_deadline {
        if let Ok(Ok(UiEvent::CapabilitiesUpdated { spoke_id, .. })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id == local_spoke {
                break;
            }
        }
    }

    let initial_summary = runtime.workers.summary_for(&local_spoke);
    assert!(initial_summary.busy);
    assert_eq!(
        initial_summary.active_task.as_ref().map(|t| t.task_id),
        Some(TaskId(9002))
    );

    let stale_resume = runtime
        .handle_ui_command(UiCommand::ResumeNodeTask {
            spoke_id: local_spoke.clone(),
            task_id: TaskId(9002),
        })
        .await;
    assert!(
        matches!(stale_resume.first(), Some(UiEvent::Error { .. })),
        "stale sessionBootId checkpoint resume must fail cleanly: {stale_resume:?}"
    );
    assert_eq!(
        runtime
            .device_detail("node1-mac")
            .expect("detail")
            .recent_tasks
            .iter()
            .find(|t| t.task_id == TaskId(9002))
            .map(|t| t.status),
        Some(NodeTaskStatus::Paused)
    );

    let steer_res = runtime
        .handle_ui_command(UiCommand::SteerNodeTask {
            spoke_id: local_spoke.clone(),
            task_id: TaskId(9001),
            correction: "prefer secondary button Bearer eyJ.steerSecret.sig".to_string(),
        })
        .await;
    assert!(steer_res.is_empty(), "steer restored checkpoint failed: {steer_res:?}");
    let steered_json =
        std::fs::read_to_string(cp_dir.join("task-9001.json")).expect("read steered cp 9001");
    assert!(steered_json.contains("prefer secondary button"));
    assert!(!steered_json.contains("eyJ.steerSecret.sig"));
    assert!(steered_json.contains("[REDACTED]"));

    let resume_res = runtime
        .handle_ui_command(UiCommand::ResumeNodeTask {
            spoke_id: local_spoke.clone(),
            task_id: TaskId(9001),
        })
        .await;
    assert!(resume_res.is_empty(), "resume restored checkpoint failed: {resume_res:?}");

    let mut resumed_done = None;
    let done_deadline = Instant::now() + Duration::from_secs(5);
    while resumed_done.is_none() && Instant::now() < done_deadline {
        if let Ok(Ok(UiEvent::NodeTaskUpdated { spoke_id, task, .. })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id == local_spoke
                && task.task_id == TaskId(9001)
                && task.status == NodeTaskStatus::Succeeded
            {
                resumed_done = Some(task);
            }
        }
    }
    let finished = resumed_done.expect("resumed task 9001 must succeed");
    let step_indices: Vec<u16> = finished.recent_steps.iter().map(|s| s.step_idx).collect();
    assert_eq!(
        step_indices,
        vec![0, 1],
        "resumed checkpoint must continue at step 1 without repeating step 0"
    );
    assert!(
        vlm.seen_corrections()
            .iter()
            .any(|list| list.iter().any(|c| c.contains("prefer secondary button"))),
        "steered correction must be passed into resumed VLM loop"
    );

    let cancel_res = runtime
        .handle_ui_command(UiCommand::CancelNodeTask {
            spoke_id: local_spoke.clone(),
            task_id: TaskId(9002),
        })
        .await;
    assert!(cancel_res.is_empty(), "cancel restored checkpoint failed: {cancel_res:?}");

    let summary_after_cancel = runtime.workers.summary_for(&local_spoke);
    assert!(
        !summary_after_cancel.busy,
        "cancelling last restored checkpoint must clear busy flag"
    );
    assert!(summary_after_cancel.active_task.is_none());
    let detail_after_cancel = runtime.device_detail("node1-mac").expect("detail");
    assert_eq!(
        detail_after_cancel
            .recent_tasks
            .iter()
            .find(|t| t.task_id == TaskId(9002))
            .map(|t| t.status),
        Some(NodeTaskStatus::Cancelled)
    );
    let cancelled_json =
        std::fs::read_to_string(cp_dir.join("task-9002.json")).expect("read cancelled cp 9002");
    let parsed_cancelled: serde_json::Value =
        serde_json::from_str(&cancelled_json).expect("parse cancelled cp json");
    assert_eq!(parsed_cancelled["status"], "cancelled");

    let _ = runtime
        .handle_ui_command(UiCommand::DispatchNodeTask {
            spoke_id: Some(local_spoke.clone()),
            intent: FleetIntent::StatusSummary,
            instruction: None,
        })
        .await;
    let followup_deadline = Instant::now() + Duration::from_secs(3);
    let mut followup_done = false;
    while !followup_done && Instant::now() < followup_deadline {
        if let Ok(Ok(UiEvent::NodeTaskUpdated { spoke_id, task, .. })) =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
        {
            if spoke_id == local_spoke
                && task.task_id != TaskId(9001)
                && task.task_id != TaskId(9002)
                && task.status == NodeTaskStatus::Succeeded
            {
                followup_done = true;
            }
        }
    }
    assert!(followup_done, "follow-up task must succeed");
    let final_summary = runtime.workers.summary_for(&local_spoke);
    assert!(!final_summary.busy);
    assert!(final_summary.active_task.is_none());

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(&base);
}
