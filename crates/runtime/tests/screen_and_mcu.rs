use autarky_core::fleet::{HaltSource, KillSwitchLatch, SerialPortPath, SpokeId};
use autarky_core::screen::{
    build_screen_triage_request, ScreenAction, ACTIONABLE_QUESTION, RECOMMENDED_ACTION_QUESTION,
    URGENCY_QUESTION,
};
use autarky_core::secrecy::{
    BlockedAppSet, CaptureRedactionOutcome, SealedSecret, SecretRedactor,
};
use autarky_runtime::decisions::{
    resolve_clef_model_paths, ClefSystemOneClient, DecisionRuntimeError, LlamaServerSupervisor,
};
use autarky_runtime::mcu::{McuBridge, McuCommand, McuError, McuTelemetry, MAX_MCU_FRAME_BYTES};
use autarky_runtime::screen::{
    capture_redacted_local_frame, is_private_window_title, parse_jpeg_dimensions, CapturedFrame,
    FrameCapturer, LocalScreenCaptureOutcome, PrivacyGatedScreenPipeline, ScreenCaptureError,
    ScreenFuture, TriageOutcome, TriageTrigger, WindowCaptureMetadata, WindowInspector,
};
use autarky_runtime::secrets::{
    LeaseTarget, LeaseTtl, ResolveFuture, SecretResolverBackend, SecretVault, SecretsError,
    HealthCheckFuture,
};
use rand_core::OsRng;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use x25519_dalek::{PublicKey, StaticSecret};

fn synthetic_jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = Vec::from([
        0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08,
    ]);
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&[
        0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01, 0xFF, 0xD9,
    ]);
    bytes
}

struct CapturedHttpRequest {
    method: String,
    path: String,
    authorization: Option<String>,
    body: Value,
}

async fn spawn_mock_systemone(
    response_body: Value,
    delay: Duration,
    trip_latch: Option<KillSwitchLatch>,
) -> (
    String,
    Arc<Mutex<Vec<CapturedHttpRequest>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock systemone");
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
            let mut method = String::new();
            let mut path = String::new();
            let mut authorization = None;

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
                            let mut parts = first.split_whitespace();
                            method = parts.next().unwrap_or_default().to_string();
                            path = parts.next().unwrap_or_default().to_string();
                        }
                        for line in lines {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    content_length = v.trim().parse::<usize>().unwrap_or(0);
                                } else if k.trim().eq_ignore_ascii_case("authorization") {
                                    authorization = Some(v.trim().to_string());
                                }
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if buf.len() >= end + content_length {
                        let body_slice = &buf[end..end + content_length];
                        let body = serde_json::from_slice::<Value>(body_slice).unwrap_or(Value::Null);
                        captured_task.lock().expect("capture lock").push(CapturedHttpRequest {
                            method,
                            path,
                            authorization,
                            body,
                        });
                        break;
                    }
                }
            }

            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if let Some(latch) = &trip_latch {
                latch.trip(HaltSource::LocalHotkey);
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

fn sample_triage_response() -> Value {
    json!({
        "model": "clef-flash-9b",
        "answers": {
            ACTIONABLE_QUESTION: {
                "type": "noul",
                "noul": 0.94
            },
            RECOMMENDED_ACTION_QUESTION: {
                "type": "choice",
                "choice": "notify_error",
                "probabilities": {
                    "no_action": 0.01,
                    "notify_warning": 0.03,
                    "notify_error": 0.92,
                    "prompt_user": 0.03,
                    "alert_halted": 0.01
                },
                "confidence": 0.92
            },
            URGENCY_QUESTION: {
                "type": "score",
                "score": 3.2,
                "legend": {
                    "0": "Calm",
                    "1": "Low",
                    "2": "Moderate",
                    "3": "High",
                    "4": "Critical"
                },
                "probabilities": {
                    "0": 0.02,
                    "1": 0.03,
                    "2": 0.15,
                    "3": 0.50,
                    "4": 0.30
                },
                "confidence": 0.80
            }
        },
        "usage": {
            "input_tokens": 512,
            "output_tokens": 0
        }
    })
}

struct StubInspector {
    meta: WindowCaptureMetadata,
}

impl WindowInspector for StubInspector {
    fn active_window(&self) -> ScreenFuture<'_, Result<WindowCaptureMetadata, ScreenCaptureError>> {
        let meta = self.meta.clone();
        Box::pin(async move { Ok(meta) })
    }
}

struct CountingCapturer {
    calls: Arc<AtomicUsize>,
    frame: CapturedFrame,
}

impl FrameCapturer for CountingCapturer {
    fn capture_jpeg(&self) -> ScreenFuture<'_, Result<CapturedFrame, ScreenCaptureError>> {
        let calls = Arc::clone(&self.calls);
        let frame = self.frame.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(frame)
        })
    }
}

#[tokio::test]
async fn clef_client_sends_bearer_plural_images_and_blocks_on_kill_switch() {
    let kill_switch = KillSwitchLatch::new();
    let (base_url, captured, server) =
        spawn_mock_systemone(sample_triage_response(), Duration::ZERO, None).await;
    let client = ClefSystemOneClient::with_endpoint(
        &base_url,
        Some("clef-secret-token-abc".to_string()),
        Duration::from_secs(5),
        kill_switch.clone(),
    )
    .expect("build clef client");

    let req = build_screen_triage_request(
        "build failed on node1",
        "data:image/jpeg;base64,/9j/4AAQ",
    )
    .expect("build request");
    let resp = client.evaluate(&req).await.expect("evaluate succeeds");
    assert_eq!(resp.model, "clef-flash-9b");
    assert_eq!(resp.usage.input_tokens, 512);

    kill_switch.trip(HaltSource::UiButton);
    let halted_err = client
        .evaluate(&req)
        .await
        .expect_err("halted latch must block before HTTP");
    assert!(matches!(halted_err, DecisionRuntimeError::Halted));
    server.abort();

    {
        let reqs = captured.lock().expect("capture lock");
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].path, "/v1/systemone");
        assert_eq!(
            reqs[0].authorization.as_deref(),
            Some("Bearer clef-secret-token-abc")
        );
        assert!(reqs[0].body.get("images").is_some());
        assert!(reqs[0].body.get("image").is_none());
        assert_eq!(reqs[0].body["questions"][ACTIONABLE_QUESTION]["type"], "noul");
        assert_eq!(
            reqs[0].body["questions"][RECOMMENDED_ACTION_QUESTION]["type"],
            "choice"
        );
        assert_eq!(reqs[0].body["questions"][URGENCY_QUESTION]["type"], "score");
    }

    let late_halt = KillSwitchLatch::new();
    let (late_url, _late_cap, late_server) = spawn_mock_systemone(
        sample_triage_response(),
        Duration::from_millis(20),
        Some(late_halt.clone()),
    )
    .await;
    let late_client = ClefSystemOneClient::with_endpoint(
        &late_url,
        None,
        Duration::from_secs(5),
        late_halt,
    )
    .expect("build late client");
    let late_err = late_client
        .evaluate(&req)
        .await
        .expect_err("halt tripped mid-flight must reject response");
    late_server.abort();
    assert!(matches!(late_err, DecisionRuntimeError::Halted));
}

#[tokio::test]
async fn spawn_clef_rejects_missing_model_and_mmproj() {
    let err = LlamaServerSupervisor::spawn_clef(
        Some(Path::new("/usr/bin/true")),
        Path::new("/nonexistent/model.gguf"),
        Path::new("/nonexistent/mmproj.gguf"),
        Duration::from_secs(1),
    )
    .await
    .expect_err("missing model must fail");
    assert!(matches!(err, DecisionRuntimeError::ModelNotFound(_)));

    let dummy_model = std::env::temp_dir().join(format!(
        "autarky-dummy-model-{}.gguf",
        std::process::id()
    ));
    std::fs::write(&dummy_model, b"dummy").expect("write dummy model");
    let mmproj_err = LlamaServerSupervisor::spawn_clef(
        Some(Path::new("/usr/bin/true")),
        &dummy_model,
        Path::new("/nonexistent/mmproj.gguf"),
        Duration::from_secs(1),
    )
    .await
    .expect_err("missing mmproj must fail");
    let _ = std::fs::remove_file(&dummy_model);
    assert!(matches!(mmproj_err, DecisionRuntimeError::MmprojNotFound(_)));
}

#[tokio::test]
async fn privacy_pipeline_blocks_sensitive_windows_and_halt_before_capture() {
    let (base_url, captured, server) =
        spawn_mock_systemone(sample_triage_response(), Duration::ZERO, None).await;
    let blocked_cases = [
        WindowCaptureMetadata {
            app_name: "1Password".to_string(),
            bundle_id: Some("com.1password.1password".to_string()),
            window_title: "Primary Vault".to_string(),
            private_browsing: false,
        },
        WindowCaptureMetadata {
            app_name: "Keychain Access".to_string(),
            bundle_id: Some("com.apple.keychainaccess".to_string()),
            window_title: "login".to_string(),
            private_browsing: false,
        },
        WindowCaptureMetadata {
            app_name: "Safari".to_string(),
            bundle_id: Some("com.apple.Safari".to_string()),
            window_title: "Private Browsing — Docs".to_string(),
            private_browsing: true,
        },
        WindowCaptureMetadata {
            app_name: "Acceso a Llaveros".to_string(),
            bundle_id: Some("com.apple.keychainaccess".to_string()),
            window_title: "inicio de sesión".to_string(),
            private_browsing: false,
        },
    ];

    for meta in blocked_cases {
        let kill_switch = KillSwitchLatch::new();
        let client = Arc::new(
            ClefSystemOneClient::with_endpoint(
                &base_url,
                None,
                Duration::from_secs(5),
                kill_switch.clone(),
            )
            .expect("client"),
        );
        let capture_calls = Arc::new(AtomicUsize::new(0));
        let pipeline = PrivacyGatedScreenPipeline::new(
            Arc::new(StubInspector { meta }),
            Arc::new(CountingCapturer {
                calls: Arc::clone(&capture_calls),
                frame: CapturedFrame {
                    jpeg_bytes: synthetic_jpeg(640, 360),
                    width: 640,
                    height: 360,
                },
            }),
            client,
            BlockedAppSet::security_defaults(),
            kill_switch,
            Arc::new(SecretRedactor::with_default_blocklist()),
        );

        let verdict = pipeline
            .capture_and_triage_once("watcher")
            .await
            .expect("blocked verdict succeeds");
        assert!(verdict.blocked_by_privacy);
        assert!(!verdict.actionable);
        assert_eq!(pipeline.blocked_count(), 1);
        assert_eq!(capture_calls.load(Ordering::SeqCst), 0);
    }

    let halted_switch = KillSwitchLatch::new();
    halted_switch.trip(HaltSource::LocalHotkey);
    let halted_client = Arc::new(
        ClefSystemOneClient::with_endpoint(
            &base_url,
            None,
            Duration::from_secs(5),
            halted_switch.clone(),
        )
        .expect("halted client"),
    );
    let halted_captures = Arc::new(AtomicUsize::new(0));
    let halted_pipeline = PrivacyGatedScreenPipeline::new(
        Arc::new(StubInspector {
            meta: WindowCaptureMetadata {
                app_name: "Ghostty".to_string(),
                bundle_id: Some("com.mitchellh.ghostty".to_string()),
                window_title: "cargo test".to_string(),
                private_browsing: false,
            },
        }),
        Arc::new(CountingCapturer {
            calls: Arc::clone(&halted_captures),
            frame: CapturedFrame {
                jpeg_bytes: synthetic_jpeg(640, 360),
                width: 640,
                height: 360,
            },
        }),
        halted_client,
        BlockedAppSet::security_defaults(),
        halted_switch,
        Arc::new(SecretRedactor::with_default_blocklist()),
    );
    let err = halted_pipeline
        .capture_and_triage_once("watcher")
        .await
        .expect_err("halted pipeline must fail");
    assert!(matches!(err, ScreenCaptureError::Halted));
    assert_eq!(halted_captures.load(Ordering::SeqCst), 0);
    assert_eq!(captured.lock().expect("capture lock").len(), 0);
    server.abort();
}

#[tokio::test]
async fn privacy_pipeline_triages_allowed_window_scrubs_secrets_and_rejects_oversized() {
    let (base_url, captured, server) =
        spawn_mock_systemone(sample_triage_response(), Duration::ZERO, None).await;
    let redactor = Arc::new(SecretRedactor::with_default_blocklist());
    let registered = SealedSecret::new("runtime-app-secret-77".to_string());
    let _reg = redactor.register_secret(&registered);

    let kill_switch = KillSwitchLatch::new();
    let client = Arc::new(
        ClefSystemOneClient::with_endpoint(
            &base_url,
            Some("pipe-key".to_string()),
            Duration::from_secs(5),
            kill_switch.clone(),
        )
        .expect("client"),
    );

    let capture_calls = Arc::new(AtomicUsize::new(0));
    let pipeline = PrivacyGatedScreenPipeline::new(
        Arc::new(StubInspector {
            meta: WindowCaptureMetadata {
                app_name: "Ghostty runtime-app-secret-77".to_string(),
                bundle_id: Some("com.mitchellh.ghostty".to_string()),
                window_title: "cargo test --workspace".to_string(),
                private_browsing: false,
            },
        }),
        Arc::new(CountingCapturer {
            calls: Arc::clone(&capture_calls),
            frame: CapturedFrame {
                jpeg_bytes: synthetic_jpeg(640, 360),
                width: 640,
                height: 360,
            },
        }),
        client.clone(),
        BlockedAppSet::security_defaults(),
        kill_switch.clone(),
        redactor.clone(),
    );

    let verdict = pipeline
        .capture_and_triage_once("node1")
        .await
        .expect("allowed window triage succeeds");
    assert!(!verdict.blocked_by_privacy);
    assert!(verdict.actionable);
    assert_eq!(verdict.recommended_action, ScreenAction::NotifyError);
    assert!(!verdict.app_name.as_str().contains("runtime-app-secret-77"));
    assert!(verdict.app_name.as_str().contains("[REDACTED]"));
    assert!(!verdict.summary_label.as_str().contains("runtime-app-secret-77"));
    assert_eq!(capture_calls.load(Ordering::SeqCst), 1);

    {
        let reqs = captured.lock().expect("capture lock");
        assert_eq!(reqs.len(), 1);
        let image_url = reqs[0].body["images"][0].as_str().expect("image url");
        assert!(image_url.starts_with("data:image/jpeg;base64,"));
        assert!(!reqs[0].body["state"]
            .as_str()
            .expect("state string")
            .contains("runtime-app-secret-77"));
    }

    let oversized_pipeline = PrivacyGatedScreenPipeline::new(
        Arc::new(StubInspector {
            meta: WindowCaptureMetadata {
                app_name: "Ghostty".to_string(),
                bundle_id: None,
                window_title: "editor".to_string(),
                private_browsing: false,
            },
        }),
        Arc::new(CountingCapturer {
            calls: Arc::new(AtomicUsize::new(0)),
            frame: CapturedFrame {
                jpeg_bytes: synthetic_jpeg(1280, 720),
                width: 1280,
                height: 720,
            },
        }),
        client,
        BlockedAppSet::security_defaults(),
        kill_switch,
        redactor,
    );
    let oversized_err = oversized_pipeline
        .capture_and_triage_once("node1")
        .await
        .expect_err("oversized frame must fail closed");
    assert!(matches!(
        oversized_err,
        ScreenCaptureError::OversizedFrame {
            width: 1280,
            height: 720,
            ..
        }
    ));
    server.abort();
}

#[test]
fn jpeg_dimension_parser_reads_sof_and_rejects_garbage() {
    let valid = synthetic_jpeg(640, 360);
    assert_eq!(parse_jpeg_dimensions(&valid), Some((640, 360)));
    assert_eq!(parse_jpeg_dimensions(&synthetic_jpeg(0, 360)), None);
    assert_eq!(parse_jpeg_dimensions(b"not-a-jpeg"), None);
    assert_eq!(parse_jpeg_dimensions(&[0xFF, 0xD8, 0xFF, 0xC0]), None);
    assert_eq!(
        parse_jpeg_dimensions(&[0xFF, 0xD8, 0x00, 0xC0, 0x00, 0x07, 0x08, 0x01, 0x68, 0x02, 0x80]),
        None
    );
}

#[test]
fn private_window_title_matches_modes_without_blocking_private_repos() {
    assert!(!is_private_window_title("private-repo — Ghostty"));
    assert!(!is_private_window_title("feat/private-notes — Editor"));
    assert!(is_private_window_title("Private Browsing — Docs"));
    assert!(is_private_window_title("New Private Window"));
    assert!(is_private_window_title("InPrivate — Edge"));
    assert!(is_private_window_title("Incognito — Chrome"));
}

struct InMemoryLeaseBackend {
    values: HashMap<String, String>,
}

impl SecretResolverBackend for InMemoryLeaseBackend {
    fn backend_label(&self) -> &'static str {
        "in-memory-mcu-test"
    }

    fn resolve_all<'a>(&'a self, refs: &'a [autarky_core::secrecy::OpSecretRef]) -> ResolveFuture<'a> {
        Box::pin(async move {
            let mut out = Vec::with_capacity(refs.len());
            for r in refs {
                let uri = r.canonical_uri();
                let val = self
                    .values
                    .get(&uri)
                    .ok_or_else(|| SecretsError::Sdk(format!("missing {uri}")))?;
                out.push(SealedSecret::new(val.clone()));
            }
            Ok(out)
        })
    }

    fn health_check(&self) -> HealthCheckFuture<'_> {
        Box::pin(async move { Ok(true) })
    }
}

#[tokio::test]
async fn mcu_duplex_transport_round_trips_commands_lease_oversize_and_timeout() {
    let (mut host, device) = tokio::io::duplex(16 * 1024);
    let device_task = tokio::spawn(async move {
        let (read_half, mut write_half) = tokio::io::split(device);
        let mut reader = BufReader::new(read_half);
        let mut line = String::new();

        while reader.read_line(&mut line).await.expect("device read") > 0 {
            let parsed: Value = serde_json::from_str(line.trim()).expect("valid command json");
            let reply = match parsed["cmd"].as_str().expect("cmd field") {
                "ping" => r#"{"event":"pong"}"#.to_string(),
                "set_pin" => {
                    let pin = parsed["pin"].as_u64().expect("pin");
                    let high = parsed["high"].as_bool().expect("high");
                    format!(r#"{{"event":"pin_state","pin":{pin},"high":{high}}}"#)
                }
                "request_telemetry" => {
                    r#"{"event":"reading","sensor":"temp_c","value":42.5}"#.to_string()
                }
                "provision_lease" => {
                    assert_eq!(parsed["secret"].as_str(), Some("ephemeral-mcu-wifi-key"));
                    let target_id = parsed["target_id"].as_str().expect("target_id");
                    format!(r#"{{"event":"lease_applied","target_id":"{target_id}"}}"#)
                }
                other => panic!("unexpected cmd {other}"),
            };
            write_half
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .expect("device write");
            write_half.flush().await.expect("device flush");
            line.clear();
        }
    });

    let timeout = Duration::from_secs(2);
    assert_eq!(
        McuBridge::send_command_io(&mut host, &McuCommand::Ping, timeout)
            .await
            .expect("ping"),
        McuTelemetry::Pong
    );
    assert_eq!(
        McuBridge::send_command_io(
            &mut host,
            &McuCommand::SetPin { pin: 13, high: true },
            timeout
        )
        .await
        .expect("set pin"),
        McuTelemetry::PinState {
            pin: 13,
            high: true
        }
    );
    assert_eq!(
        McuBridge::send_command_io(&mut host, &McuCommand::RequestTelemetry, timeout)
            .await
            .expect("telemetry"),
        McuTelemetry::Reading {
            sensor: "temp_c".to_string(),
            value: 42.5,
        }
    );

    let secret_uri = "op://Autarky/esp32-bench/wifi_psk";
    let secret_ref = autarky_core::secrecy::OpSecretRef::parse(secret_uri).expect("ref");
    let mut values = HashMap::new();
    values.insert(secret_uri.to_string(), "ephemeral-mcu-wifi-key".to_string());
    let vault = SecretVault::open_with_backend(
        "Autarky",
        SecretRedactor::with_default_blocklist(),
        Arc::new(InMemoryLeaseBackend { values }),
    )
    .expect("vault");

    let device_secret = StaticSecret::random_from_rng(OsRng);
    let target = LeaseTarget::Microcontroller {
        bridge_spoke: SpokeId::parse("node1-mac").expect("spoke"),
        device_id: "esp32-bench".to_string(),
        x25519_pubkey: PublicKey::from(&device_secret).to_bytes(),
    };
    let minted_at = 1_750_000_000_000u64;
    let lease = vault
        .mint_mcu_lease_at(
            &target,
            &secret_ref,
            LeaseTtl::try_new(Duration::from_secs(60)).expect("ttl"),
            minted_at,
        )
        .await
        .expect("mint lease");
    let lease_reply = McuBridge::provision_lease_io(
        &mut host,
        &lease,
        &device_secret,
        &target,
        minted_at + 5_000,
        timeout,
    )
    .await
    .expect("provision lease");
    assert_eq!(
        lease_reply,
        McuTelemetry::LeaseApplied {
            target_id: target.target_id(),
        }
    );
    drop(host);
    device_task.await.expect("device task join");

    let (mut oversize_host, mut oversize_dev) = tokio::io::duplex(16 * 1024);
    let oversize_writer = tokio::spawn(async move {
        let mut buf = [0u8; 256];
        let _ = oversize_dev.read(&mut buf).await;
        let payload = format!(
            "{{\"event\":\"fault\",\"reason\":\"{}\"}}\n",
            "x".repeat(MAX_MCU_FRAME_BYTES + 128)
        );
        let _ = oversize_dev.write_all(payload.as_bytes()).await;
    });
    let oversize_err = McuBridge::send_command_io(&mut oversize_host, &McuCommand::Ping, timeout)
        .await
        .expect_err("oversized telemetry must fail closed");
    assert!(matches!(oversize_err, McuError::FrameTooLarge { .. }));
    oversize_writer.await.expect("oversize writer");

    let (mut slow_host, mut slow_dev) = tokio::io::duplex(1024);
    let slow_reader = tokio::spawn(async move {
        let mut buf = [0u8; 256];
        let _ = slow_dev.read(&mut buf).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    let timeout_err = McuBridge::send_command_io(
        &mut slow_host,
        &McuCommand::Ping,
        Duration::from_millis(60),
    )
    .await
    .expect_err("silent device must time out");
    assert!(matches!(timeout_err, McuError::Timeout(_)));
    slow_reader.await.expect("slow reader");

    let missing_port = SerialPortPath::parse("/dev/cu.usbserial-autarky-missing-test")
        .expect("valid serial path");
    let open_err = McuBridge::send_command_to_port(
        &missing_port,
        &McuCommand::Ping,
        Duration::from_millis(200),
    )
    .await
    .expect_err("missing serial port must error");
    assert!(matches!(open_err, McuError::Io(_)));
}

#[cfg(unix)]
fn open_pty_pair() -> (std::fs::File, std::fs::File, SerialPortPath) {
    use std::ffi::CStr;
    use std::os::unix::io::FromRawFd;

    let mut master_fd: libc::c_int = -1;
    let mut slave_fd: libc::c_int = -1;
    let mut name_buf = [0 as libc::c_char; 128];
    let rc = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            name_buf.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());
    let slave_path_str = unsafe { CStr::from_ptr(name_buf.as_ptr()) }
        .to_str()
        .expect("utf8 pty path")
        .to_string();
    let master_file = unsafe { std::fs::File::from_raw_fd(master_fd) };
    let slave_keepalive = unsafe { std::fs::File::from_raw_fd(slave_fd) };
    let port = SerialPortPath::parse(&slave_path_str).expect("valid pty SerialPortPath");
    (master_file, slave_keepalive, port)
}

#[cfg(unix)]
#[tokio::test]
async fn mcu_send_command_to_port_uses_raw_pty_without_crlf_or_echo() {
    use std::io::{Read, Write};

    let (mut master, _slave_keepalive, port) = open_pty_pair();
    let peer = tokio::task::spawn_blocking(move || {
        let mut received = Vec::new();
        let mut buf = [0u8; 256];
        loop {
            let n = master.read(&mut buf).expect("pty master read");
            assert!(n > 0, "unexpected EOF on pty master");
            received.extend_from_slice(&buf[..n]);
            if received.contains(&b'\n') {
                break;
            }
        }
        assert!(
            !received.contains(&b'\r'),
            "raw mode must not translate LF to CRLF: {received:?}"
        );
        let cmd: Value = serde_json::from_slice(&received).expect("valid command json");
        assert_eq!(cmd["cmd"], "ping");

        master
            .write_all(b"{\"event\":\"pong\"}\n")
            .expect("pty master write");
        master.flush().expect("pty master flush");

        let mut flags = unsafe { libc::fcntl(std::os::unix::io::AsRawFd::as_raw_fd(&master), libc::F_GETFL) };
        assert!(flags >= 0);
        flags |= libc::O_NONBLOCK;
        assert_eq!(
            unsafe { libc::fcntl(std::os::unix::io::AsRawFd::as_raw_fd(&master), libc::F_SETFL, flags) },
            0
        );
        std::thread::sleep(Duration::from_millis(50));
        let mut echo_buf = [0u8; 256];
        match master.read(&mut echo_buf) {
            Ok(0) => {}
            Ok(n) => panic!("expected zero echoed bytes, got {:?}", &echo_buf[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(err) => panic!("unexpected master read error: {err}"),
        }
    });

    let reply = McuBridge::send_command_to_port(&port, &McuCommand::Ping, Duration::from_secs(2))
        .await
        .expect("pty ping/pong succeeds");
    assert_eq!(reply, McuTelemetry::Pong);
    peer.await.expect("pty peer join");
}

#[cfg(unix)]
#[tokio::test]
async fn mcu_send_command_to_port_timeout_closes_cleanly_without_stealing_next_reply() {
    use std::io::{Read, Write};

    let (mut master, _slave_keepalive, port) = open_pty_pair();
    let timeout_start = std::time::Instant::now();
    let err = McuBridge::send_command_to_port(&port, &McuCommand::Ping, Duration::from_millis(80))
        .await
        .expect_err("quiet pty must time out");
    assert!(matches!(err, McuError::Timeout(_)));
    assert!(
        timeout_start.elapsed() < Duration::from_millis(500),
        "pty timeout exceeded budget: {:?}",
        timeout_start.elapsed()
    );

    let mut drain_buf = [0u8; 512];
    let n = master.read(&mut drain_buf).expect("drain first ping");
    assert!(n > 0);
    assert!(drain_buf[..n].contains(&b'\n'));

    let peer = tokio::task::spawn_blocking(move || {
        let mut received = Vec::new();
        let mut buf = [0u8; 256];
        loop {
            let read_n = master.read(&mut buf).expect("read second ping");
            assert!(read_n > 0);
            received.extend_from_slice(&buf[..read_n]);
            if received.contains(&b'\n') {
                break;
            }
        }
        master
            .write_all(b"{\"event\":\"pong\"}\n")
            .expect("write second pong");
        master.flush().expect("flush second pong");
        master
    });

    let second = McuBridge::send_command_to_port(&port, &McuCommand::Ping, Duration::from_secs(2))
        .await
        .expect("subsequent call after timeout must receive its reply without stolen bytes");
    assert_eq!(second, McuTelemetry::Pong);
    let _master = peer.await.expect("second pty peer join");
}

#[tokio::test]
#[ignore = "requires local Clef-Flash-Q4_K_M.gguf and mmproj"]
async fn live_clef_flash_metal_triage_and_clean_drop() {
    let Some((model_path, mmproj_path)) = resolve_clef_model_paths() else {
        println!("skipping live Clef-Flash test: model or mmproj missing");
        return;
    };

    let client = ClefSystemOneClient::start_with_llama(
        &model_path,
        &mmproj_path,
        Duration::from_secs(120),
        Duration::from_secs(30),
        KillSwitchLatch::new(),
    )
    .await
    .expect("start live Clef-Flash llama-server");
    let pid = client.supervisor_pid().expect("supervisor pid");

    let redactor = SecretRedactor::with_default_blocklist();
    let audit = autarky_core::CaptureAuditInput {
        active_process: "Ghostty",
        active_bundle_id: Some("com.mitchellh.ghostty"),
        active_window_title: "cargo test",
        private_browsing: false,
        visible_windows: &[],
        transform: None,
        redacted_regions: &[],
        budget: autarky_core::FrameBudget::TriageOverview,
    };
    let frame = match redactor.redact_window_capture(
        &audit,
        960,
        540,
        synthetic_jpeg(960, 540),
        1_750_000_000_000,
    ) {
        CaptureRedactionOutcome::Allowed(frame) => frame,
        other => panic!("expected allowed frame, got {other:?}"),
    };

    let verdict = client
        .triage_screen_for_app(
            "synthetic test frame",
            "Ghostty",
            &frame,
            1_750_000_000_000,
            &redactor,
        )
        .await
        .expect("live clef triage");
    println!(
        "live clef action={:?} actionable={} urgency={:.2} latency_ms={}",
        verdict.recommended_action, verdict.actionable, verdict.urgency_score, verdict.latency_ms
    );

    drop(client);
    let still_alive = std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(!still_alive, "Clef llama-server pid {pid} survived drop");
}

struct SwappableInspector {
    meta: Mutex<WindowCaptureMetadata>,
}

impl WindowInspector for SwappableInspector {
    fn active_window(&self) -> ScreenFuture<'_, Result<WindowCaptureMetadata, ScreenCaptureError>> {
        let meta = self.meta.lock().expect("meta lock").clone();
        Box::pin(async move { Ok(meta) })
    }
}

struct SwappableCapturer {
    frame: Mutex<CapturedFrame>,
    calls: AtomicUsize,
}

impl FrameCapturer for SwappableCapturer {
    fn capture_jpeg(&self) -> ScreenFuture<'_, Result<CapturedFrame, ScreenCaptureError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let frame = self.frame.lock().expect("frame lock").clone();
        Box::pin(async move { Ok(frame) })
    }
}

#[tokio::test]
async fn screen_pipeline_background_tick_skips_unchanged_hash_and_attaches_spoke_id() {
    let (base_url, captured, server) =
        spawn_mock_systemone(sample_triage_response(), Duration::ZERO, None).await;
    let kill_switch = KillSwitchLatch::new();
    let client = Arc::new(
        ClefSystemOneClient::with_endpoint(
            &base_url,
            None,
            Duration::from_secs(5),
            kill_switch.clone(),
        )
        .expect("client"),
    );
    let redactor = Arc::new(SecretRedactor::with_default_blocklist());
    let capturer = Arc::new(SwappableCapturer {
        frame: Mutex::new(CapturedFrame {
            jpeg_bytes: synthetic_jpeg(960, 540),
            width: 960,
            height: 540,
        }),
        calls: AtomicUsize::new(0),
    });
    let spoke_id = SpokeId::parse("node2-mac").expect("spoke id");

    let inspector = Arc::new(SwappableInspector {
        meta: Mutex::new(WindowCaptureMetadata {
            app_name: "Ghostty".to_string(),
            bundle_id: Some("com.mitchellh.ghostty".to_string()),
            window_title: "cargo test".to_string(),
            private_browsing: false,
        }),
    });
    let pipeline = PrivacyGatedScreenPipeline::new(
        inspector.clone(),
        capturer.clone(),
        client,
        BlockedAppSet::security_defaults(),
        kill_switch,
        redactor,
    );

    let first = pipeline
        .capture_and_triage_with_trigger("node2", TriageTrigger::BackgroundTick, Some(&spoke_id))
        .await
        .expect("first background tick evaluates");
    match first {
        TriageOutcome::Evaluated(ref view) => assert_eq!(view.spoke_id.as_ref(), Some(&spoke_id)),
        other => panic!("expected Evaluated, got {other:?}"),
    }
    assert_eq!(captured.lock().expect("cap lock").len(), 1);

    let skipped = pipeline
        .capture_and_triage_with_trigger("node2", TriageTrigger::BackgroundTick, Some(&spoke_id))
        .await
        .expect("second identical background tick skips");
    match skipped {
        TriageOutcome::UnchangedSkipped { ref cached } => {
            assert_eq!(cached.spoke_id.as_ref(), Some(&spoke_id));
        }
        other => panic!("expected UnchangedSkipped, got {other:?}"),
    }
    assert_eq!(captured.lock().expect("cap lock").len(), 1);

    let explicit = pipeline
        .capture_and_triage_with_trigger(
            "node2",
            TriageTrigger::ExplicitUserRequest,
            Some(&spoke_id),
        )
        .await
        .expect("explicit request always evaluates");
    assert!(matches!(explicit, TriageOutcome::Evaluated(_)));
    assert_eq!(captured.lock().expect("cap lock").len(), 2);

    let mut changed_bytes = synthetic_jpeg(960, 540);
    changed_bytes.push(0x42);
    *capturer.frame.lock().expect("frame lock") = CapturedFrame {
        jpeg_bytes: changed_bytes,
        width: 960,
        height: 540,
    };
    let changed = pipeline
        .capture_and_triage_with_trigger("node2", TriageTrigger::BackgroundTick, Some(&spoke_id))
        .await
        .expect("changed bytes re-evaluate");
    assert!(matches!(changed, TriageOutcome::Evaluated(_)));
    assert_eq!(captured.lock().expect("cap lock").len(), 3);

    *inspector.meta.lock().expect("meta lock") = WindowCaptureMetadata {
        app_name: "1Password".to_string(),
        bundle_id: Some("com.1password.1password".to_string()),
        window_title: "Vault".to_string(),
        private_browsing: false,
    };
    let blocked = pipeline
        .capture_and_triage_with_trigger("node2", TriageTrigger::BackgroundTick, Some(&spoke_id))
        .await
        .expect("blocked window succeeds");
    match blocked {
        TriageOutcome::Evaluated(ref view) => {
            assert!(view.blocked_by_privacy);
            assert_eq!(view.spoke_id.as_ref(), Some(&spoke_id));
        }
        other => panic!("expected privacy-blocked Evaluated, got {other:?}"),
    }
    assert_eq!(captured.lock().expect("cap lock").len(), 3);

    *inspector.meta.lock().expect("meta lock") = WindowCaptureMetadata {
        app_name: "Ghostty".to_string(),
        bundle_id: Some("com.mitchellh.ghostty".to_string()),
        window_title: "cargo test".to_string(),
        private_browsing: false,
    };
    let after_block = pipeline
        .capture_and_triage_with_trigger("node2", TriageTrigger::BackgroundTick, Some(&spoke_id))
        .await
        .expect("same frame after privacy block must re-evaluate");
    assert!(matches!(after_block, TriageOutcome::Evaluated(_)));
    assert_eq!(captured.lock().expect("cap lock").len(), 4);

    server.abort();
}

#[tokio::test]
async fn capture_redacted_local_frame_accepts_960x540_and_rejects_961x540() {
    let inspector = StubInspector {
        meta: WindowCaptureMetadata {
            app_name: "Ghostty".to_string(),
            bundle_id: Some("com.mitchellh.ghostty".to_string()),
            window_title: "editor".to_string(),
            private_browsing: false,
        },
    };
    let blocked = BlockedAppSet::security_defaults();
    let ks = KillSwitchLatch::new();
    let redactor = SecretRedactor::with_default_blocklist();

    let ok_capturer = CountingCapturer {
        calls: Arc::new(AtomicUsize::new(0)),
        frame: CapturedFrame {
            jpeg_bytes: synthetic_jpeg(960, 540),
            width: 960,
            height: 540,
        },
    };
    let ok = capture_redacted_local_frame(&inspector, &ok_capturer, &blocked, &ks, &redactor)
        .await
        .expect("960x540 must succeed");
    assert!(matches!(ok, LocalScreenCaptureOutcome::Allowed { .. }));

    let wide_capturer = CountingCapturer {
        calls: Arc::new(AtomicUsize::new(0)),
        frame: CapturedFrame {
            jpeg_bytes: synthetic_jpeg(961, 540),
            width: 961,
            height: 540,
        },
    };
    let err = capture_redacted_local_frame(&inspector, &wide_capturer, &blocked, &ks, &redactor)
        .await
        .expect_err("961x540 must fail closed");
    assert!(matches!(
        err,
        ScreenCaptureError::OversizedFrame {
            width: 961,
            height: 540,
            max_width: 960,
            max_height: 540,
        }
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn mcu_concurrent_calls_on_same_pty_serialize_cleanly() {
    use std::io::{Read, Write};

    let (mut master, _slave_keepalive, port) = open_pty_pair();
    let peer = tokio::task::spawn_blocking(move || {
        let mut buf = [0u8; 512];
        let mut pending = Vec::new();
        let mut served = 0usize;
        while served < 2 {
            let n = master.read(&mut buf).expect("pty master read");
            assert!(n > 0, "unexpected EOF after {served} commands");
            pending.extend_from_slice(&buf[..n]);
            while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = pending.drain(..=pos).collect();
                let cmd: Value = serde_json::from_slice(&line).expect("uncorrupted json command");
                assert_eq!(cmd["cmd"], "ping");
                std::thread::sleep(Duration::from_millis(25));
                master
                    .write_all(b"{\"event\":\"pong\"}\n")
                    .expect("write pong");
                master.flush().expect("flush pong");
                served += 1;
            }
        }
        master
    });

    let port_a = port.clone();
    let port_b = port;
    let (res_a, res_b) = tokio::join!(
        McuBridge::send_command_to_port(&port_a, &McuCommand::Ping, Duration::from_secs(2)),
        McuBridge::send_command_to_port(&port_b, &McuCommand::Ping, Duration::from_secs(2)),
    );
    assert_eq!(res_a.expect("first concurrent ping"), McuTelemetry::Pong);
    assert_eq!(res_b.expect("second concurrent ping"), McuTelemetry::Pong);
    let _master = peer.await.expect("pty peer join");
}
