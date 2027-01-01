use autarky_core::desktop::{
    ActionError, ConsentDecision, DesktopAction, DesktopActionResult, DesktopTarget, DisplayId,
    FocusEditability, FocusedElementInfo, GlobalCgRect, NamedKey, OverlayCommand, OverlayId,
    OverlayItem, PolicyConfig, SessionBootId, UntrustedObservationEnvelope,
};
use autarky_core::fleet::{HaltSource, KillSwitchLatch, SpokeId};
use autarky_core::secrecy::{
    BlockedAppSet, CaptureAuditInput, CaptureRedactionOutcome, FrameBudget, RedactedFrame,
    ScrubbedText, SecretRedactor,
};
use autarky_core::tasks::{NodeTaskStatus, TaskCheckpoint, TaskId};
use autarky_runtime::computer_use::{
    ComputerUseConfig, ComputerUseDeps, ComputerUseLoop, LoopExit, LoopProgressEvent,
    TaskCheckpointStore, TaskControlChannel, TaskControlCmd, CONTROL_INDICATOR_OVERLAY_ID,
    MAX_PERSISTED_CHECKPOINTS,
};
use autarky_runtime::decisions::{probe_unauthenticated_401, DecisionRuntimeError};
use autarky_runtime::desktop::fake::{minimal_sof0_jpeg, FakeDesktopHost, FakeInputEvent};
use autarky_runtime::desktop::{
    DesktopCapabilitiesSnapshot, DesktopExecutor, DesktopFuture, ObservedFramePayload,
    SpokeDesktopSession,
};
use autarky_runtime::secrets::EndpointAuth;
use autarky_runtime::vision_agent::{
    decode_single_tool_call, CompiledVlmPrefix, OpenAiVisionToolClient, OverlayAnnotateKind,
    RawToolCall, RawToolFunction, VisionAgentError, VisionFuture, VisionStepRequest,
    VisionStepResponse, VisionToolModel, VlmHostResources, VlmPlacementDecision,
    VlmPlacementPolicy, VlmResidencyMode, VlmToolCall, DEFAULT_VLM_PEAK_GIB_8B,
    MAX_OVERLAY_STROKE_POINTS, MAX_OVERLAY_TEXT_LEN,
};
use rand_core::{OsRng, RngCore};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

fn test_target() -> DesktopTarget {
    DesktopTarget::new(
        SpokeId::parse("node1-mac").expect("spoke"),
        DisplayId(1),
        SessionBootId::parse("boot-vlm-test-01").expect("boot"),
    )
}

fn temp_state_dir(label: &str) -> PathBuf {
    let mut n = [0u8; 4];
    OsRng.fill_bytes(&mut n);
    let id = u32::from_le_bytes(n);
    let dir = std::env::temp_dir().join(format!(
        "autarky-cu-{label}-{}-{id:08x}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp state dir");
    dir
}

struct MockVlm {
    responses: Mutex<VecDeque<VlmToolCall>>,
    seen_requests: Mutex<Vec<VisionStepRequest>>,
    on_call: Option<Arc<dyn Fn(usize) + Send + Sync>>,
}

impl MockVlm {
    fn new(calls: Vec<VlmToolCall>) -> Self {
        Self {
            responses: Mutex::new(calls.into()),
            seen_requests: Mutex::new(Vec::new()),
            on_call: None,
        }
    }

    fn with_hook(calls: Vec<VlmToolCall>, hook: impl Fn(usize) + Send + Sync + 'static) -> Self {
        Self {
            responses: Mutex::new(calls.into()),
            seen_requests: Mutex::new(Vec::new()),
            on_call: Some(Arc::new(hook)),
        }
    }

    fn seen(&self) -> Vec<VisionStepRequest> {
        self.seen_requests.lock().expect("seen lock").clone()
    }
}

impl VisionToolModel for MockVlm {
    fn next_action<'a>(
        &'a self,
        req: &'a VisionStepRequest,
    ) -> VisionFuture<'a, Result<VisionStepResponse, VisionAgentError>> {
        Box::pin(async move {
            let idx = {
                let mut seen = self.seen_requests.lock().expect("seen lock");
                let i = seen.len();
                seen.push(req.clone());
                i
            };
            if let Some(hook) = &self.on_call {
                hook(idx);
            }
            let call = self
                .responses
                .lock()
                .expect("resp lock")
                .pop_front()
                .ok_or_else(|| VisionAgentError::InvalidResponse("mock vlm exhausted".into()))?;
            Ok(VisionStepResponse {
                call,
                raw_tool_name: "mock".to_string(),
                prompt_tokens: Some(1200),
                cached_tokens: Some(800),
            })
        })
    }
}

type ActionHook = Arc<dyn Fn(&DesktopAction) + Send + Sync>;

struct ClockedExecutor {
    inner: Arc<SpokeDesktopSession>,
    clock: Arc<AtomicU64>,
    fixed_frame_seq: Option<u64>,
    fixed_captured_at_ms: Option<u64>,
    obs_count: AtomicU64,
    frame_variant_byte: Arc<Mutex<u8>>,
    action_hook: Option<ActionHook>,
}

impl ClockedExecutor {
    fn new(host: FakeDesktopHost, ks: KillSwitchLatch, target: &DesktopTarget, clock: Arc<AtomicU64>) -> Self {
        let session = Arc::new(SpokeDesktopSession::with_boot_id(
            Arc::new(host.clone()),
            Arc::new(host.clone()),
            Arc::new(host),
            target.session_boot_id.clone(),
            ks,
            BlockedAppSet::security_defaults(),
            Arc::new(SecretRedactor::with_default_blocklist()),
        ));
        Self {
            inner: session,
            clock,
            fixed_frame_seq: None,
            fixed_captured_at_ms: None,
            obs_count: AtomicU64::new(0),
            frame_variant_byte: Arc::new(Mutex::new(0)),
            action_hook: None,
        }
    }
}

fn make_redacted_frame(width: u32, height: u32, captured_at_ms: u64, variant: u8) -> RedactedFrame {
    let mut bytes = minimal_sof0_jpeg(width, height);
    bytes.push(variant);
    let redactor = SecretRedactor::with_default_blocklist();
    let audit = CaptureAuditInput {
        active_process: "Terminal",
        active_bundle_id: Some("com.apple.Terminal"),
        active_window_title: "workspace",
        private_browsing: false,
        visible_windows: &[],
        transform: None,
        redacted_regions: &[],
        budget: FrameBudget::DesktopObservation,
    };
    match redactor.redact_window_capture(&audit, width, height, bytes, captured_at_ms) {
        CaptureRedactionOutcome::Allowed(frame) => frame,
        other => panic!("unexpected redaction outcome: {other:?}"),
    }
}

impl DesktopExecutor for ClockedExecutor {
    fn probe_capabilities(
        &self,
    ) -> DesktopFuture<'_, Result<DesktopCapabilitiesSnapshot, ActionError>> {
        Box::pin(async move { Ok(self.inner.probe_capabilities()) })
    }

    fn observe_display<'a>(
        &'a self,
        target: &'a DesktopTarget,
        crop: Option<GlobalCgRect>,
        max_width: u32,
        max_height: u32,
    ) -> DesktopFuture<'a, Result<ObservedFramePayload, ActionError>> {
        Box::pin(async move {
            let mut obs = self
                .inner
                .observe_display(target, crop, max_width, max_height)
                .await?;
            let count = self.obs_count.fetch_add(1, Ordering::AcqRel) + 1;
            let captured_at = self
                .fixed_captured_at_ms
                .unwrap_or_else(|| self.clock.load(Ordering::Acquire));
            let seq = self.fixed_frame_seq.unwrap_or(count);
            let variant = *self.frame_variant_byte.lock().expect("variant lock");
            obs.meta.frame_seq = seq;
            obs.meta.captured_at_ms = captured_at;
            obs.frame = make_redacted_frame(
                obs.meta.transform.encoded_width,
                obs.meta.transform.encoded_height,
                captured_at,
                variant,
            );
            Ok(obs)
        })
    }

    fn inspect_focus<'a>(
        &'a self,
        target: &'a DesktopTarget,
    ) -> DesktopFuture<'a, Result<FocusedElementInfo, ActionError>> {
        Box::pin(async move { self.inner.inspect_focus(target) })
    }

    fn execute_action<'a>(
        &'a self,
        target: &'a DesktopTarget,
        action: DesktopAction,
    ) -> DesktopFuture<'a, Result<DesktopActionResult, ActionError>> {
        Box::pin(async move {
            if let Some(hook) = &self.action_hook {
                hook(&action);
            }
            if !matches!(action, DesktopAction::ReleaseAllHeld) {
                let mut v = self.frame_variant_byte.lock().expect("variant lock");
                *v = v.wrapping_add(1);
                self.clock.fetch_add(100, Ordering::AcqRel);
            }
            self.inner.execute_action(target, action).await
        })
    }

    fn update_overlay<'a>(
        &'a self,
        target: &'a DesktopTarget,
        command: OverlayCommand,
    ) -> DesktopFuture<'a, Result<(), ActionError>> {
        Box::pin(async move { self.inner.update_overlay(target, &command) })
    }
}

fn make_deps(
    exec: Arc<dyn DesktopExecutor>,
    vlm: Arc<dyn VisionToolModel>,
    ks: KillSwitchLatch,
    clock: Arc<AtomicU64>,
    store: Option<Arc<TaskCheckpointStore>>,
    control: TaskControlChannel,
    progress_tx: Option<mpsc::Sender<LoopProgressEvent>>,
) -> ComputerUseDeps {
    ComputerUseDeps {
        executor: exec,
        vlm,
        kill_switch: ks,
        redactor: SecretRedactor::with_default_blocklist(),
        blocked_apps: BlockedAppSet::security_defaults(),
        policy_config: PolicyConfig::default(),
        config: ComputerUseConfig {
            settle_delay: Duration::ZERO,
            ..ComputerUseConfig::default()
        },
        checkpoint_store: store,
        control,
        progress_tx,
        clock: Some(Arc::new(move || clock.load(Ordering::Acquire))),
    }
}

#[test]
fn compiled_vlm_prefix_is_byte_identical_and_contains_zero_pixel_wording() {
    let p1 = CompiledVlmPrefix::phase4_default();
    let p2 = CompiledVlmPrefix::phase4_default();
    assert_eq!(p1.sha256(), p2.sha256());
    assert_eq!(p1.system_prompt(), p2.system_prompt());
    assert_eq!(p1.tools_json_string(), p2.tools_json_string());
    assert!(!p1.system_prompt().to_ascii_lowercase().contains("pixel"));
    assert!(!p1.tools_json_string().to_ascii_lowercase().contains("pixel"));
    let tools = p1.tools_value().expect("valid tools json");
    assert_eq!(tools.as_array().expect("tools array").len(), 9);
}

#[test]
fn decode_single_tool_call_enforces_arity_deny_unknown_fields_and_norm1000_bounds() {
    assert!(matches!(
        decode_single_tool_call(&[]),
        Err(VisionAgentError::ToolCallCount(0))
    ));
    let click_ok = RawToolCall {
        function: RawToolFunction {
            name: "click".to_string(),
            arguments: serde_json::json!({ "point": [500, 250] }),
        },
    };
    assert!(matches!(
        decode_single_tool_call(&[click_ok.clone(), click_ok.clone()]),
        Err(VisionAgentError::ToolCallCount(2))
    ));
    let (_, decoded) = decode_single_tool_call(&[click_ok]).expect("valid click");
    assert!(matches!(decoded, VlmToolCall::Click { .. }));

    let unknown_field = RawToolCall {
        function: RawToolFunction {
            name: "click".to_string(),
            arguments: serde_json::json!({ "point": [100, 100], "extra": true }),
        },
    };
    assert!(decode_single_tool_call(&[unknown_field]).is_err());

    let oob_point = RawToolCall {
        function: RawToolFunction {
            name: "click".to_string(),
            arguments: serde_json::json!({ "point": [1001, 50] }),
        },
    };
    assert!(decode_single_tool_call(&[oob_point]).is_err());

    let degen_bbox = RawToolCall {
        function: RawToolFunction {
            name: "inspect_region".to_string(),
            arguments: serde_json::json!({ "bbox_2d": [500, 200, 500, 400], "reason": "bad" }),
        },
    };
    assert!(decode_single_tool_call(&[degen_bbox]).is_err());

    let valid_bbox = RawToolCall {
        function: RawToolFunction {
            name: "inspect_region".to_string(),
            arguments: serde_json::json!({ "bbox_2d": [100, 200, 300, 400], "reason": "zoom" }),
        },
    };
    assert!(matches!(
        decode_single_tool_call(&[valid_bbox]).expect("valid bbox").1,
        VlmToolCall::InspectRegion { .. }
    ));
}

#[test]
fn vlm_placement_policy_allows_node1_and_blocks_node3_coresidency() {
    let node1 = VlmHostResources::node1_m4_pro_48gib(true, DEFAULT_VLM_PEAK_GIB_8B);
    assert!(matches!(
        VlmPlacementPolicy::evaluate(VlmResidencyMode::Auto, node1),
        VlmPlacementDecision::CoResidentAllowed { .. }
    ));
    assert!(matches!(
        VlmPlacementPolicy::evaluate(VlmResidencyMode::CoResident, node1),
        VlmPlacementDecision::CoResidentAllowed { .. }
    ));

    let node3 = VlmHostResources::discrete_gpu(63.7, 8.0, true, DEFAULT_VLM_PEAK_GIB_8B);
    assert!(matches!(
        VlmPlacementPolicy::evaluate(VlmResidencyMode::Auto, node3),
        VlmPlacementDecision::ExclusiveSwapRequired { .. }
    ));
    assert!(matches!(
        VlmPlacementPolicy::evaluate(VlmResidencyMode::CoResident, node3),
        VlmPlacementDecision::InsufficientMemory { .. }
    ));
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).await.expect("read req");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&buf[..pos]);
            let content_len = headers
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if buf.len() >= pos + 4 + content_len {
                break;
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

#[tokio::test]
async fn openai_vision_client_attaches_bearer_auth_cache_prompt_and_401_probe() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let base_url = format!("http://{addr}");

    let server = tokio::spawn(async move {
        let (mut s1, _) = listener.accept().await.expect("accept 1");
        let _r1 = read_http_request(&mut s1).await;
        s1.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .expect("write 401");

        let (mut s2, _) = listener.accept().await.expect("accept 2");
        let _r2 = read_http_request(&mut s2).await;
        s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
            .await
            .expect("write 200");

        let mut captured = Vec::new();
        for _ in 0..2 {
            let (mut s, _) = listener.accept().await.expect("accept api");
            let req = read_http_request(&mut s).await;
            captured.push(req);
            let body = serde_json::json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{
                            "function": {
                                "name": "done",
                                "arguments": "{\"summary\":\"ok\"}"
                            }
                        }]
                    }
                }],
                "usage": {
                    "prompt_tokens": 1100,
                    "prompt_tokens_details": { "cached_tokens": 880 }
                }
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            s.write_all(resp.as_bytes()).await.expect("write json");
        }
        captured
    });

    probe_unauthenticated_401(&base_url, Duration::from_secs(2))
        .await
        .expect("401 probe accepts 401");
    let bad_probe = probe_unauthenticated_401(&base_url, Duration::from_secs(2))
        .await
        .expect_err("401 probe must reject 200");
    assert!(matches!(
        bad_probe,
        DecisionRuntimeError::AuthProbeFailed { status: 200 }
    ));

    let secret_token = "tok-ephemeral-test-secret-xyz";
    let auth = EndpointAuth::from_optional_ephemeral(Some(secret_token.to_string()));
    let client = OpenAiVisionToolClient::with_endpoint(
        &base_url,
        Some("qwen3-vl-8b".to_string()),
        auth,
        None,
        Duration::from_secs(5),
        true,
    )
    .expect("client init");
    let debug_str = format!("{client:?}");
    assert!(!debug_str.contains(secret_token));

    let prefix = CompiledVlmPrefix::phase4_default();
    let redactor = SecretRedactor::with_default_blocklist();
    let make_req = |seq: u64| VisionStepRequest {
        prefix: prefix.clone(),
        frame_jpeg_base64: "AA==".to_string(),
        encoded_width: 640,
        encoded_height: 360,
        is_crop: false,
        source_rect: GlobalCgRect {
            x: 0.0,
            y: 0.0,
            width: 640.0,
            height: 360.0,
        },
        frame_seq: seq,
        goal: "click button".to_string(),
        completed_steps: Vec::new(),
        corrections: Vec::new(),
        untrusted_envelope: UntrustedObservationEnvelope::wrap(
            "0123456789abcdef",
            &[("title", "hello")],
            &redactor,
        ),
        cache_prompt: true,
    };

    let resp1 = client.next_action(&make_req(1)).await.expect("resp 1");
    let resp2 = client.next_action(&make_req(2)).await.expect("resp 2");
    assert_eq!(resp1.cached_tokens, Some(880));
    assert!(matches!(resp2.call, VlmToolCall::Done { .. }));

    let captured = server.await.expect("server done");
    let mut system_prompts = Vec::new();
    let mut tools_payloads = Vec::new();
    for raw in &captured {
        let lower = raw.to_ascii_lowercase();
        assert!(lower.contains(&format!("authorization: bearer {secret_token}")));
        let body = raw.split("\r\n\r\n").nth(1).expect("http body");
        let json: serde_json::Value = serde_json::from_str(body).expect("json body");
        assert_eq!(json["cache_prompt"], true);
        system_prompts.push(json["messages"][0]["content"].clone());
        tools_payloads.push(json["tools"].clone());
    }
    assert_eq!(system_prompts[0], system_prompts[1]);
    assert_eq!(tools_payloads[0], tools_payloads[1]);
}

#[tokio::test]
async fn computer_use_happy_path_inspect_click_type_submit_done() {
    let target = test_target();
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let clock = Arc::new(AtomicU64::new(10_000));
    let exec = Arc::new(ClockedExecutor::new(host.clone(), ks.clone(), &target, Arc::clone(&clock)));
    let dir = temp_state_dir("happy");
    let store = Arc::new(TaskCheckpointStore::new(&dir));
    let (ctrl_tx, ctrl_rx) = TaskControlChannel::pair(16);
    let (prog_tx, mut prog_rx) = mpsc::channel(64);

    let vlm = Arc::new(MockVlm::new(vec![
        VlmToolCall::InspectRegion {
            bbox_2d: [200, 200, 600, 600].try_into().unwrap(),
            reason: "read field".into(),
        },
        VlmToolCall::Click {
            point: [500, 500].try_into().unwrap(),
            button: autarky_core::desktop::MouseButton::Left,
            clicks: 1,
        },
        VlmToolCall::TypeText {
            text: "ship-it".into(),
        },
        VlmToolCall::PressKey {
            key: NamedKey::Enter,
            modifiers: Default::default(),
        },
        VlmToolCall::Done {
            summary: "submitted".into(),
        },
    ]));

    let host_clone = host.clone();
    exec_set_value_on_type(&host_clone);
    let exec_trait: Arc<dyn DesktopExecutor> = exec;
    let host_for_approve = host.clone();
    let approver = tokio::spawn(async move {
        let mut saw_consent = false;
        while let Some(ev) = prog_rx.recv().await {
            if let LoopProgressEvent::AwaitingConsent(ref view) = ev {
                saw_consent = true;
                host_for_approve.with_state(|s| {
                    s.focused.value_preview = Some("ship-it".to_string());
                });
                ctrl_tx
                    .send(TaskControlCmd::ResolveConsent {
                        consent_id: view.consent_id,
                        decision: ConsentDecision::Approve,
                    })
                    .await
                    .expect("approve consent");
            }
            if matches!(ev, LoopProgressEvent::Completed { .. }) {
                break;
            }
        }
        saw_consent
    });

    let deps = make_deps(
        exec_trait,
        vlm.clone(),
        ks,
        Arc::clone(&clock),
        Some(Arc::clone(&store)),
        ctrl_rx,
        Some(prog_tx),
    );
    let exit = ComputerUseLoop::new(
        TaskId(1),
        target.clone(),
        ScrubbedText::from_static("type and submit"),
        deps,
    )
    .run()
    .await;

    assert!(approver.await.expect("approver done"));
    assert!(matches!(exit, LoopExit::Succeeded { .. }));

    let caps = host.captures();
    assert!(caps.iter().any(|c| c.source_rect.is_some()));
    let crop_rect = caps
        .iter()
        .find_map(|c| c.source_rect)
        .expect("crop capture expected");
    let raw_w = 1512.0 * 0.4;
    let expected_padded_w = raw_w * (1.0 + 2.0 * 0.125);
    assert!((crop_rect.width - expected_padded_w).abs() < 2.0);

    let overlays = host.overlays();
    assert!(matches!(
        overlays.first(),
        Some(OverlayCommand::Upsert { id, item: OverlayItem::ControlIndicator { paused: false, .. }, .. })
            if id == &OverlayId(CONTROL_INDICATOR_OVERLAY_ID.to_string())
    ));
    assert!(matches!(
        overlays.last(),
        Some(OverlayCommand::Clear { id, .. })
            if id == &OverlayId(CONTROL_INDICATOR_OVERLAY_ID.to_string())
    ));

    let seen = vlm.seen();
    let first_sha = seen[0].prefix.sha256();
    assert!(seen.iter().all(|r| r.prefix.sha256() == first_sha));

    let loaded = store
        .load(TaskId(1), &SecretRedactor::with_default_blocklist())
        .expect("checkpoint saved");
    assert_eq!(loaded.status, NodeTaskStatus::Succeeded);
    let _ = std::fs::remove_dir_all(&dir);
}

fn exec_set_value_on_type(host: &FakeDesktopHost) {
    host.with_state(|s| {
        s.focused.editability = FocusEditability::Editable;
        s.focused.secure_input_enabled = false;
    });
}

#[tokio::test]
async fn pre_type_focus_and_pre_submit_verification_abort_safely() {
    let target = test_target();
    let host = FakeDesktopHost::new();
    host.with_state(|s| s.focused.editability = FocusEditability::NonEditable);
    let ks = KillSwitchLatch::new();
    let clock = Arc::new(AtomicU64::new(10_000));
    let exec = Arc::new(ClockedExecutor::new(host.clone(), ks.clone(), &target, Arc::clone(&clock)));
    let (_tx, rx) = TaskControlChannel::pair(8);
    let vlm = Arc::new(MockVlm::new(vec![VlmToolCall::TypeText {
        text: "hello".into(),
    }]));
    let exit = ComputerUseLoop::new(
        TaskId(2),
        target.clone(),
        ScrubbedText::from_static("type"),
        make_deps(exec, vlm, ks, Arc::clone(&clock), None, rx, None),
    )
    .run()
    .await;
    assert!(matches!(
        exit,
        LoopExit::Failed {
            error: ActionError::FocusNotEditable,
            ..
        }
    ));

    let host_sec = FakeDesktopHost::new();
    host_sec.set_secure_input(true);
    let ks_sec = KillSwitchLatch::new();
    let exec_sec = Arc::new(ClockedExecutor::new(host_sec, ks_sec.clone(), &target, Arc::clone(&clock)));
    let (_tx2, rx2) = TaskControlChannel::pair(8);
    let vlm_sec = Arc::new(MockVlm::new(vec![VlmToolCall::TypeText {
        text: "hello".into(),
    }]));
    let exit_sec = ComputerUseLoop::new(
        TaskId(3),
        target.clone(),
        ScrubbedText::from_static("type"),
        make_deps(exec_sec, vlm_sec, ks_sec, Arc::clone(&clock), None, rx2, None),
    )
    .run()
    .await;
    assert!(matches!(
        exit_sec,
        LoopExit::Failed {
            error: ActionError::SecureInputActive,
            ..
        }
    ));

    let host_sub = FakeDesktopHost::new();
    host_sub.with_state(|s| s.focused.value_preview = Some("wrong-value".to_string()));
    let ks_sub = KillSwitchLatch::new();
    let exec_sub = Arc::new(ClockedExecutor::new(host_sub, ks_sub.clone(), &target, Arc::clone(&clock)));
    let (tx3, rx3) = TaskControlChannel::pair(8);
    let (prog_tx, mut prog_rx) = mpsc::channel(32);
    let vlm_sub = Arc::new(MockVlm::new(vec![
        VlmToolCall::TypeText {
            text: "expected-value".into(),
        },
        VlmToolCall::PressKey {
            key: NamedKey::Enter,
            modifiers: Default::default(),
        },
    ]));
    tokio::spawn(async move {
        while let Some(ev) = prog_rx.recv().await {
            if let LoopProgressEvent::AwaitingConsent(ref view) = ev {
                let _ = tx3
                    .send(TaskControlCmd::ResolveConsent {
                        consent_id: view.consent_id,
                        decision: ConsentDecision::Approve,
                    })
                    .await;
            }
            if matches!(ev, LoopProgressEvent::Completed { .. }) {
                break;
            }
        }
    });
    let exit_sub = ComputerUseLoop::new(
        TaskId(4),
        target,
        ScrubbedText::from_static("submit"),
        make_deps(exec_sub, vlm_sub, ks_sub, clock, None, rx3, Some(prog_tx)),
    )
    .run()
    .await;
    assert!(matches!(
        exit_sub,
        LoopExit::Failed {
            error: ActionError::PreSubmitMismatch,
            ..
        }
    ));
}

#[tokio::test]
async fn stale_frame_and_blind_replay_guards_reject() {
    let target = test_target();
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let clock = Arc::new(AtomicU64::new(50_000));
    let mut exec_stale = ClockedExecutor::new(host.clone(), ks.clone(), &target, Arc::clone(&clock));
    exec_stale.fixed_captured_at_ms = Some(10_000);
    let (_tx, rx) = TaskControlChannel::pair(8);
    let exit_stale = ComputerUseLoop::new(
        TaskId(5),
        target.clone(),
        ScrubbedText::from_static("stale"),
        make_deps(
            Arc::new(exec_stale),
            Arc::new(MockVlm::new(vec![])),
            ks.clone(),
            Arc::clone(&clock),
            None,
            rx,
            None,
        ),
    )
    .run()
    .await;
    assert!(matches!(
        exit_stale,
        LoopExit::Failed {
            error: ActionError::StaleFrame { .. },
            ..
        }
    ));

    let mut exec_seq = ClockedExecutor::new(host.clone(), ks.clone(), &target, Arc::clone(&clock));
    exec_seq.fixed_frame_seq = Some(1);
    let (_tx2, rx2) = TaskControlChannel::pair(8);
    let exit_seq = ComputerUseLoop::new(
        TaskId(6),
        target.clone(),
        ScrubbedText::from_static("seq"),
        make_deps(
            Arc::new(exec_seq),
            Arc::new(MockVlm::new(vec![VlmToolCall::Click {
                point: [500, 500].try_into().unwrap(),
                button: autarky_core::desktop::MouseButton::Left,
                clicks: 1,
            }])),
            ks.clone(),
            Arc::clone(&clock),
            None,
            rx2,
            None,
        ),
    )
    .run()
    .await;
    assert!(matches!(
        exit_seq,
        LoopExit::Failed {
            error: ActionError::StaleFrame { .. },
            ..
        }
    ));

    let host_rep = FakeDesktopHost::new();
    let clock_rep = Arc::new(AtomicU64::new(10_000));
    let exec_rep = StaticFrameExecutor {
        inner: Arc::new(SpokeDesktopSession::with_boot_id(
            Arc::new(host_rep.clone()),
            Arc::new(host_rep.clone()),
            Arc::new(host_rep),
            target.session_boot_id.clone(),
            ks.clone(),
            BlockedAppSet::security_defaults(),
            Arc::new(SecretRedactor::with_default_blocklist()),
        )),
        clock: Arc::clone(&clock_rep),
        seq: AtomicU64::new(0),
        static_frame: make_redacted_frame(960, 540, 10_000, 42),
    };
    let (_tx3, rx3) = TaskControlChannel::pair(8);
    let click = VlmToolCall::Click {
        point: [500, 500].try_into().unwrap(),
        button: autarky_core::desktop::MouseButton::Left,
        clicks: 1,
    };
    let mut rep_deps = make_deps(
        Arc::new(exec_rep),
        Arc::new(MockVlm::new(vec![click.clone(), click])),
        ks,
        clock_rep,
        None,
        rx3,
        None,
    );
    rep_deps.config.max_unchanged_repeats = 1;
    let exit_rep = ComputerUseLoop::new(
        TaskId(7),
        target,
        ScrubbedText::from_static("repeat"),
        rep_deps,
    )
    .run()
    .await;
    assert!(matches!(
        exit_rep,
        LoopExit::Failed {
            error: ActionError::Platform { ref message },
            ..
        } if message.contains("blind replay")
    ));
}

struct StaticFrameExecutor {
    inner: Arc<SpokeDesktopSession>,
    clock: Arc<AtomicU64>,
    seq: AtomicU64,
    static_frame: RedactedFrame,
}

impl DesktopExecutor for StaticFrameExecutor {
    fn probe_capabilities(
        &self,
    ) -> DesktopFuture<'_, Result<DesktopCapabilitiesSnapshot, ActionError>> {
        Box::pin(async move { Ok(self.inner.probe_capabilities()) })
    }

    fn observe_display<'a>(
        &'a self,
        target: &'a DesktopTarget,
        crop: Option<GlobalCgRect>,
        max_width: u32,
        max_height: u32,
    ) -> DesktopFuture<'a, Result<ObservedFramePayload, ActionError>> {
        Box::pin(async move {
            let mut obs = self
                .inner
                .observe_display(target, crop, max_width, max_height)
                .await?;
            obs.meta.frame_seq = self.seq.fetch_add(1, Ordering::AcqRel) + 1;
            obs.meta.captured_at_ms = self.clock.load(Ordering::Acquire);
            obs.frame = self.static_frame.clone();
            Ok(obs)
        })
    }

    fn inspect_focus<'a>(
        &'a self,
        target: &'a DesktopTarget,
    ) -> DesktopFuture<'a, Result<FocusedElementInfo, ActionError>> {
        Box::pin(async move { self.inner.inspect_focus(target) })
    }

    fn execute_action<'a>(
        &'a self,
        target: &'a DesktopTarget,
        action: DesktopAction,
    ) -> DesktopFuture<'a, Result<DesktopActionResult, ActionError>> {
        Box::pin(async move { self.inner.execute_action(target, action).await })
    }

    fn update_overlay<'a>(
        &'a self,
        target: &'a DesktopTarget,
        command: OverlayCommand,
    ) -> DesktopFuture<'a, Result<(), ActionError>> {
        Box::pin(async move { self.inner.update_overlay(target, &command) })
    }
}

#[tokio::test]
async fn kill_switch_halts_before_vlm_and_before_dispatch() {
    let target = test_target();
    let host1 = FakeDesktopHost::new();
    let ks1 = KillSwitchLatch::new();
    ks1.trip(HaltSource::LocalHotkey);
    let clock = Arc::new(AtomicU64::new(10_000));
    let exec1 = Arc::new(ClockedExecutor::new(host1.clone(), ks1.clone(), &target, Arc::clone(&clock)));
    let vlm1 = Arc::new(MockVlm::new(vec![VlmToolCall::Click {
        point: [500, 500].try_into().unwrap(),
        button: autarky_core::desktop::MouseButton::Left,
        clicks: 1,
    }]));
    let (_tx1, rx1) = TaskControlChannel::pair(8);
    let exit1 = ComputerUseLoop::new(
        TaskId(8),
        target.clone(),
        ScrubbedText::from_static("halted"),
        make_deps(exec1, vlm1.clone(), ks1, Arc::clone(&clock), None, rx1, None),
    )
    .run()
    .await;
    assert!(matches!(exit1, LoopExit::Halted { .. }));
    assert!(vlm1.seen().is_empty());
    assert!(host1.events().is_empty());

    let host2 = FakeDesktopHost::new();
    let ks2 = KillSwitchLatch::new();
    let ks2_trip = ks2.clone();
    let exec2 = Arc::new(ClockedExecutor::new(host2.clone(), ks2.clone(), &target, Arc::clone(&clock)));
    let vlm2 = Arc::new(MockVlm::with_hook(
        vec![VlmToolCall::Click {
            point: [500, 500].try_into().unwrap(),
            button: autarky_core::desktop::MouseButton::Left,
            clicks: 1,
        }],
        move |_| {
            ks2_trip.trip(HaltSource::LocalHotkey);
        },
    ));
    let (_tx2, rx2) = TaskControlChannel::pair(8);
    let exit2 = ComputerUseLoop::new(
        TaskId(9),
        target,
        ScrubbedText::from_static("halt-during-vlm"),
        make_deps(exec2, vlm2, ks2, clock, None, rx2, None),
    )
    .run()
    .await;
    assert!(matches!(exit2, LoopExit::Halted { .. }));
    assert!(host2.events().is_empty());
}

#[tokio::test]
async fn consent_deny_and_ttl_expiry_never_execute_action() {
    let target = test_target();
    let host_deny = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let clock = Arc::new(AtomicU64::new(10_000));
    let exec_deny = Arc::new(ClockedExecutor::new(
        host_deny.clone(),
        ks.clone(),
        &target,
        Arc::clone(&clock),
    ));
    let (tx, rx) = TaskControlChannel::pair(8);
    let (prog_tx, mut prog_rx) = mpsc::channel(32);
    tokio::spawn(async move {
        while let Some(ev) = prog_rx.recv().await {
            if let LoopProgressEvent::AwaitingConsent(ref view) = ev {
                let _ = tx
                    .send(TaskControlCmd::ResolveConsent {
                        consent_id: view.consent_id,
                        decision: ConsentDecision::Deny,
                    })
                    .await;
            }
            if matches!(ev, LoopProgressEvent::Completed { .. }) {
                break;
            }
        }
    });
    let exit_deny = ComputerUseLoop::new(
        TaskId(10),
        target.clone(),
        ScrubbedText::from_static("deny"),
        make_deps(
            exec_deny,
            Arc::new(MockVlm::new(vec![VlmToolCall::PressKey {
                key: NamedKey::Enter,
                modifiers: Default::default(),
            }])),
            ks.clone(),
            Arc::clone(&clock),
            None,
            rx,
            Some(prog_tx),
        ),
    )
    .run()
    .await;
    assert!(matches!(exit_deny, LoopExit::Cancelled { .. }));
    assert!(host_deny.events().is_empty());

    let host_ttl = FakeDesktopHost::new();
    let clock_ttl = Arc::new(AtomicU64::new(10_000));
    let clock_bump = Arc::clone(&clock_ttl);
    let exec_ttl = Arc::new(ClockedExecutor::new(
        host_ttl.clone(),
        ks.clone(),
        &target,
        Arc::clone(&clock_ttl),
    ));
    let (tx2, rx2) = TaskControlChannel::pair(8);
    let (prog_tx2, mut prog_rx2) = mpsc::channel(32);
    tokio::spawn(async move {
        while let Some(ev) = prog_rx2.recv().await {
            if let LoopProgressEvent::AwaitingConsent(ref view) = ev {
                clock_bump.store(view.expires_at_ms + 1, Ordering::Release);
                let _ = tx2
                    .send(TaskControlCmd::ResolveConsent {
                        consent_id: view.consent_id,
                        decision: ConsentDecision::Approve,
                    })
                    .await;
            }
            if matches!(ev, LoopProgressEvent::Completed { .. }) {
                break;
            }
        }
    });
    let exit_ttl = ComputerUseLoop::new(
        TaskId(11),
        target,
        ScrubbedText::from_static("expire"),
        make_deps(
            exec_ttl,
            Arc::new(MockVlm::new(vec![VlmToolCall::PressKey {
                key: NamedKey::Enter,
                modifiers: Default::default(),
            }])),
            ks,
            clock_ttl,
            None,
            rx2,
            Some(prog_tx2),
        ),
    )
    .run()
    .await;
    assert!(matches!(exit_ttl, LoopExit::ConsentExpired { .. }));
    assert!(host_ttl.events().is_empty());
}

#[tokio::test]
async fn user_takeover_steer_resume_and_checkpoint_store_roundtrip() {
    let target = test_target();
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let clock = Arc::new(AtomicU64::new(10_000));
    let dir = temp_state_dir("checkpoints");
    let store = Arc::new(TaskCheckpointStore::new(&dir));
    let mut exec_inner =
        ClockedExecutor::new(host.clone(), ks.clone(), &target, Arc::clone(&clock));
    let (tx, rx) = TaskControlChannel::pair(16);
    let (prog_tx, mut prog_rx) = mpsc::channel(64);
    let tx_takeover = tx.clone();
    exec_inner.action_hook = Some(Arc::new(move |action| {
        if matches!(action, DesktopAction::Click { .. }) {
            let _ = tx_takeover.try_send(TaskControlCmd::UserTakeover);
        }
    }));
    let exec = Arc::new(exec_inner);
    let vlm = Arc::new(MockVlm::new(vec![
        VlmToolCall::Click {
            point: [400, 400].try_into().unwrap(),
            button: autarky_core::desktop::MouseButton::Left,
            clicks: 1,
        },
        VlmToolCall::Done {
            summary: "steered done".into(),
        },
    ]));

    let tx_clone = tx.clone();
    tokio::spawn(async move {
        while let Some(ev) = prog_rx.recv().await {
            if let LoopProgressEvent::Paused {
                user_takeover: true,
                ..
            } = ev
            {
                let _ = tx_clone
                    .send(TaskControlCmd::Steer {
                        correction: "use the right button next".to_string(),
                    })
                    .await;
                let _ = tx_clone.send(TaskControlCmd::Resume).await;
            } else if matches!(ev, LoopProgressEvent::Completed { .. }) {
                break;
            }
        }
    });

    let exit = ComputerUseLoop::new(
        TaskId(42),
        target.clone(),
        ScrubbedText::from_static("takeover flow"),
        make_deps(
            exec,
            vlm.clone(),
            ks.clone(),
            Arc::clone(&clock),
            Some(Arc::clone(&store)),
            rx,
            Some(prog_tx),
        ),
    )
    .run()
    .await;
    assert!(matches!(exit, LoopExit::Succeeded { .. }));
    assert!(vlm.seen()[1]
        .corrections
        .iter()
        .any(|c| c.contains("use the right button next")));

    let redactor = SecretRedactor::with_default_blocklist();
    let raw_running = serde_json::json!({
        "taskId": 99,
        "target": {
            "spokeId": "node1-mac",
            "displayId": 1,
            "sessionBootId": "boot-vlm-test-01"
        },
        "goal": "finish with ops_secret123",
        "status": "running",
        "completedSteps": [{
            "stepIdx": 0,
            "actionSummary": "click left x1",
            "fingerprintHex": "abcd",
            "verified": true,
            "postFrameSha256Hex": null,
            "executedAtMs": 100
        }],
        "corrections": [],
        "updatedAtMs": 200
    })
    .to_string();
    std::fs::write(store.path_for(TaskId(99)), &raw_running).expect("seed running cp");
    let loaded = store.load(TaskId(99), &redactor).expect("load scrubbed cp");
    assert_eq!(loaded.status, NodeTaskStatus::Paused);
    assert!(!loaded.goal.as_str().contains("ops_secret123"));

    let host_r = FakeDesktopHost::new();
    let exec_r = Arc::new(ClockedExecutor::new(host_r, ks.clone(), &target, Arc::clone(&clock)));
    let (_txr, rxr) = TaskControlChannel::pair(8);
    let vlm_r = Arc::new(MockVlm::new(vec![VlmToolCall::Done {
        summary: "resumed ok".into(),
    }]));
    let resumed_exit = ComputerUseLoop::resume_from_checkpoint(
        loaded,
        make_deps(
            exec_r,
            vlm_r.clone(),
            ks,
            Arc::clone(&clock),
            Some(Arc::clone(&store)),
            rxr,
            None,
        ),
    )
    .run()
    .await;
    assert!(matches!(resumed_exit, LoopExit::Succeeded { .. }));
    assert_eq!(vlm_r.seen()[0].completed_steps.len(), 1);
    assert!(vlm_r.seen()[0].completed_steps[0].contains("click left x1"));

    for i in 100..(100 + MAX_PERSISTED_CHECKPOINTS as u64 + 10) {
        let cp = TaskCheckpoint {
            task_id: TaskId(i),
            target: target.clone(),
            goal: ScrubbedText::from_static("prune"),
            status: NodeTaskStatus::Succeeded,
            completed_steps: Vec::new(),
            corrections: Vec::new(),
            updated_at_ms: i,
        };
        store.save(&cp).expect("save cp");
    }
    let remaining = store.list(&redactor).expect("list cps");
    assert_eq!(remaining.len(), MAX_PERSISTED_CHECKPOINTS);

    assert!(host
        .events()
        .iter()
        .any(|e| matches!(e, FakeInputEvent::MouseButton { .. })));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn newline_type_text_checks_pre_submit_mismatch_and_clears_last_typed_text() {
    let target = test_target();
    let host_bad = FakeDesktopHost::new();
    host_bad.with_state(|s| s.focused.value_preview = Some("drifted-text".to_string()));
    let ks = KillSwitchLatch::new();
    let clock = Arc::new(AtomicU64::new(10_000));
    let exec_bad = Arc::new(ClockedExecutor::new(
        host_bad,
        ks.clone(),
        &target,
        Arc::clone(&clock),
    ));
    let (tx, rx) = TaskControlChannel::pair(8);
    let (prog_tx, mut prog_rx) = mpsc::channel(32);
    tokio::spawn(async move {
        while let Some(ev) = prog_rx.recv().await {
            if let LoopProgressEvent::AwaitingConsent(ref view) = ev {
                let _ = tx
                    .send(TaskControlCmd::ResolveConsent {
                        consent_id: view.consent_id,
                        decision: ConsentDecision::Approve,
                    })
                    .await;
            }
            if matches!(ev, LoopProgressEvent::Completed { .. }) {
                break;
            }
        }
    });
    let exit_bad = ComputerUseLoop::new(
        TaskId(201),
        target.clone(),
        ScrubbedText::from_static("newline mismatch"),
        make_deps(
            exec_bad,
            Arc::new(MockVlm::new(vec![
                VlmToolCall::TypeText {
                    text: "expected-body".into(),
                },
                VlmToolCall::TypeText {
                    text: "\n".into(),
                },
            ])),
            ks.clone(),
            Arc::clone(&clock),
            None,
            rx,
            Some(prog_tx),
        ),
    )
    .run()
    .await;
    assert!(matches!(
        exit_bad,
        LoopExit::Failed {
            error: ActionError::PreSubmitMismatch,
            ..
        }
    ));

    let host_ok = FakeDesktopHost::new();
    host_ok.with_state(|s| s.focused.value_preview = Some("first-body".to_string()));
    let exec_ok = Arc::new(ClockedExecutor::new(
        host_ok.clone(),
        ks.clone(),
        &target,
        Arc::clone(&clock),
    ));
    let (tx2, rx2) = TaskControlChannel::pair(8);
    let (prog_tx2, mut prog_rx2) = mpsc::channel(32);
    let host_swap = host_ok.clone();
    tokio::spawn(async move {
        while let Some(ev) = prog_rx2.recv().await {
            if let LoopProgressEvent::AwaitingConsent(ref view) = ev {
                host_swap.with_state(|s| {
                    s.focused.value_preview = Some("first-body".to_string());
                });
                let _ = tx2
                    .send(TaskControlCmd::ResolveConsent {
                        consent_id: view.consent_id,
                        decision: ConsentDecision::Approve,
                    })
                    .await;
            }
            if let LoopProgressEvent::StepCompleted(ref rec) = ev {
                if rec.step_idx == 1 {
                    host_swap.with_state(|s| {
                        s.focused.value_preview = Some("unrelated-next-field".to_string());
                    });
                }
            }
            if matches!(ev, LoopProgressEvent::Completed { .. }) {
                break;
            }
        }
    });
    let exit_ok = ComputerUseLoop::new(
        TaskId(202),
        target,
        ScrubbedText::from_static("newline clears"),
        make_deps(
            exec_ok,
            Arc::new(MockVlm::new(vec![
                VlmToolCall::TypeText {
                    text: "first-body".into(),
                },
                VlmToolCall::TypeText {
                    text: "\r\n".into(),
                },
                VlmToolCall::PressKey {
                    key: NamedKey::Enter,
                    modifiers: Default::default(),
                },
                VlmToolCall::Done {
                    summary: "ok".into(),
                },
            ])),
            ks,
            clock,
            None,
            rx2,
            Some(prog_tx2),
        ),
    )
    .run()
    .await;
    assert!(matches!(exit_ok, LoopExit::Succeeded { .. }));
}

#[tokio::test]
async fn overlay_annotate_enforces_bounds_exact_highlight_corners_and_rejects_letterbox() {
    let over_points: Vec<[u16; 2]> = (0..=MAX_OVERLAY_STROKE_POINTS as u16)
        .map(|i| [i % 1000, 100])
        .collect();
    let too_many = RawToolCall {
        function: RawToolFunction {
            name: "overlay_annotate".to_string(),
            arguments: serde_json::json!({
                "kind": "freehand_stroke",
                "points": over_points
            }),
        },
    };
    assert!(decode_single_tool_call(&[too_many]).is_err());

    let too_long = "x".repeat(MAX_OVERLAY_TEXT_LEN + 1);
    let too_long_call = RawToolCall {
        function: RawToolFunction {
            name: "overlay_annotate".to_string(),
            arguments: serde_json::json!({
                "kind": "callout",
                "anchor": [500, 500],
                "text": too_long
            }),
        },
    };
    assert!(decode_single_tool_call(&[too_long_call]).is_err());

    let prefix = CompiledVlmPrefix::phase4_default();
    assert!(!prefix.tools_json_string().to_ascii_lowercase().contains("pixel"));
    let tools = prefix.tools_value().expect("tools json");
    let ov_tool = tools
        .as_array()
        .expect("array")
        .iter()
        .find(|t| t["function"]["name"] == "overlay_annotate")
        .expect("overlay_annotate tool");
    assert_eq!(ov_tool["function"]["parameters"]["properties"]["text"]["maxLength"], 240);
    assert_eq!(ov_tool["function"]["parameters"]["properties"]["points"]["maxItems"], 256);

    let target = DesktopTarget::new(
        SpokeId::parse("node1-mac").expect("spoke"),
        DisplayId(3),
        SessionBootId::parse("boot-ov-01").expect("boot"),
    );
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let clock = Arc::new(AtomicU64::new(10_000));
    let exec = Arc::new(ClockedExecutor::new(host.clone(), ks.clone(), &target, Arc::clone(&clock)));
    let (_tx, rx) = TaskControlChannel::pair(8);
    let vlm = Arc::new(MockVlm::new(vec![
        VlmToolCall::OverlayAnnotate {
            kind: OverlayAnnotateKind::HighlightBox,
            anchor: None,
            rect: Some([400, 200, 600, 500].try_into().unwrap()),
            text: Some("target".to_string()),
            points: None,
        },
        VlmToolCall::Done {
            summary: "highlighted".to_string(),
        },
    ]));
    let exit = ComputerUseLoop::new(
        TaskId(203),
        target.clone(),
        ScrubbedText::from_static("highlight"),
        make_deps(exec, vlm, ks.clone(), Arc::clone(&clock), None, rx, None),
    )
    .run()
    .await;
    assert!(matches!(exit, LoopExit::Succeeded { .. }));

    let hl = host
        .overlays()
        .into_iter()
        .find_map(|cmd| match cmd {
            OverlayCommand::Upsert {
                item: OverlayItem::HighlightBox { rect, .. },
                ..
            } => Some(rect),
            _ => None,
        })
        .expect("highlight box emitted");
    assert!((hl.height - (1680.0 * 0.3)).abs() < 2.0);
    assert!((hl.y - (-1050.0 + 1680.0 * 0.2)).abs() < 2.0);

    let host_lb = FakeDesktopHost::new();
    let exec_lb = Arc::new(LetterboxExecutor {
        inner: ClockedExecutor::new(host_lb.clone(), ks.clone(), &target, Arc::clone(&clock)),
    });
    let (_tx2, rx2) = TaskControlChannel::pair(8);
    let vlm_lb = Arc::new(MockVlm::new(vec![VlmToolCall::OverlayAnnotate {
        kind: OverlayAnnotateKind::HighlightBox,
        anchor: None,
        rect: Some([10, 100, 50, 400].try_into().unwrap()),
        text: None,
        points: None,
    }]));
    let exit_lb = ComputerUseLoop::new(
        TaskId(204),
        target,
        ScrubbedText::from_static("letterbox"),
        make_deps(exec_lb, vlm_lb, ks, clock, None, rx2, None),
    )
    .run()
    .await;
    assert!(matches!(
        exit_lb,
        LoopExit::Failed {
            error: ActionError::OutOfBounds,
            ..
        }
    ));
    assert!(host_lb.overlays().iter().any(|cmd| matches!(
        cmd,
        OverlayCommand::Clear { id, .. } if id == &OverlayId("autarky-annotation".to_string())
    )));
}

struct LetterboxExecutor {
    inner: ClockedExecutor,
}

impl DesktopExecutor for LetterboxExecutor {
    fn probe_capabilities(
        &self,
    ) -> DesktopFuture<'_, Result<DesktopCapabilitiesSnapshot, ActionError>> {
        self.inner.probe_capabilities()
    }

    fn observe_display<'a>(
        &'a self,
        target: &'a DesktopTarget,
        crop: Option<GlobalCgRect>,
        max_width: u32,
        max_height: u32,
    ) -> DesktopFuture<'a, Result<ObservedFramePayload, ActionError>> {
        Box::pin(async move {
            let mut obs = self
                .inner
                .observe_display(target, crop, max_width, max_height)
                .await?;
            let display_bounds = obs.meta.transform.display_bounds;
            let tf = autarky_core::desktop::FrameTransform::for_letterboxed_overview(
                display_bounds,
                960,
                540,
                obs.meta.transform.scale_factor,
            )
            .expect("letterbox transform");
            assert!(tf.content_rect_in_encoded.x > 100.0);
            obs.meta.transform = tf;
            obs.frame = make_redacted_frame(960, 540, obs.meta.captured_at_ms, 7);
            Ok(obs)
        })
    }

    fn inspect_focus<'a>(
        &'a self,
        target: &'a DesktopTarget,
    ) -> DesktopFuture<'a, Result<FocusedElementInfo, ActionError>> {
        self.inner.inspect_focus(target)
    }

    fn execute_action<'a>(
        &'a self,
        target: &'a DesktopTarget,
        action: DesktopAction,
    ) -> DesktopFuture<'a, Result<DesktopActionResult, ActionError>> {
        self.inner.execute_action(target, action)
    }

    fn update_overlay<'a>(
        &'a self,
        target: &'a DesktopTarget,
        command: OverlayCommand,
    ) -> DesktopFuture<'a, Result<(), ActionError>> {
        self.inner.update_overlay(target, command)
    }
}

#[tokio::test]
async fn steer_and_pause_during_vlm_call_discard_stale_action_and_reobserve() {
    let target = test_target();
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let clock = Arc::new(AtomicU64::new(10_000));
    let exec = Arc::new(ClockedExecutor::new(host.clone(), ks.clone(), &target, Arc::clone(&clock)));
    let (tx, rx) = TaskControlChannel::pair(16);
    let tx_hook = tx.clone();
    let vlm = Arc::new(MockVlm::with_hook(
        vec![
            VlmToolCall::Click {
                point: [500, 500].try_into().unwrap(),
                button: autarky_core::desktop::MouseButton::Left,
                clicks: 1,
            },
            VlmToolCall::Done {
                summary: "steered".to_string(),
            },
        ],
        move |idx| {
            if idx == 0 {
                let _ = tx_hook.try_send(TaskControlCmd::Steer {
                    correction: "do not click yet".to_string(),
                });
            }
        },
    ));
    let exit = ComputerUseLoop::new(
        TaskId(205),
        target.clone(),
        ScrubbedText::from_static("steer inflight"),
        make_deps(exec, vlm.clone(), ks.clone(), Arc::clone(&clock), None, rx, None),
    )
    .run()
    .await;
    assert!(matches!(exit, LoopExit::Succeeded { .. }));
    assert!(host.events().is_empty());
    assert!(vlm.seen()[1]
        .corrections
        .iter()
        .any(|c| c.contains("do not click yet")));

    let host_p = FakeDesktopHost::new();
    let exec_p = Arc::new(ClockedExecutor::new(
        host_p.clone(),
        ks.clone(),
        &target,
        Arc::clone(&clock),
    ));
    let (tx_p, rx_p) = TaskControlChannel::pair(16);
    let (prog_tx, mut prog_rx) = mpsc::channel(32);
    let tx_hook2 = tx_p.clone();
    let vlm_p = Arc::new(MockVlm::with_hook(
        vec![
            VlmToolCall::Click {
                point: [500, 500].try_into().unwrap(),
                button: autarky_core::desktop::MouseButton::Left,
                clicks: 1,
            },
            VlmToolCall::Done {
                summary: "resumed fresh".to_string(),
            },
        ],
        move |idx| {
            if idx == 0 {
                let _ = tx_hook2.try_send(TaskControlCmd::Pause);
            }
        },
    ));
    tokio::spawn(async move {
        while let Some(ev) = prog_rx.recv().await {
            if matches!(ev, LoopProgressEvent::Paused { .. }) {
                let _ = tx_p.send(TaskControlCmd::Resume).await;
            }
            if matches!(ev, LoopProgressEvent::Completed { .. }) {
                break;
            }
        }
    });
    let exit_p = ComputerUseLoop::new(
        TaskId(206),
        target,
        ScrubbedText::from_static("pause inflight"),
        make_deps(exec_p, vlm_p, ks, clock, None, rx_p, Some(prog_tx)),
    )
    .run()
    .await;
    assert!(matches!(exit_p, LoopExit::Succeeded { .. }));
    assert!(host_p.events().is_empty());
}

struct ScriptedErrorExecutor {
    inner: ClockedExecutor,
    next_action_error: Mutex<Option<ActionError>>,
}

impl DesktopExecutor for ScriptedErrorExecutor {
    fn probe_capabilities(
        &self,
    ) -> DesktopFuture<'_, Result<DesktopCapabilitiesSnapshot, ActionError>> {
        self.inner.probe_capabilities()
    }

    fn observe_display<'a>(
        &'a self,
        target: &'a DesktopTarget,
        crop: Option<GlobalCgRect>,
        max_width: u32,
        max_height: u32,
    ) -> DesktopFuture<'a, Result<ObservedFramePayload, ActionError>> {
        self.inner.observe_display(target, crop, max_width, max_height)
    }

    fn inspect_focus<'a>(
        &'a self,
        target: &'a DesktopTarget,
    ) -> DesktopFuture<'a, Result<FocusedElementInfo, ActionError>> {
        self.inner.inspect_focus(target)
    }

    fn execute_action<'a>(
        &'a self,
        target: &'a DesktopTarget,
        action: DesktopAction,
    ) -> DesktopFuture<'a, Result<DesktopActionResult, ActionError>> {
        let err = if !matches!(action, DesktopAction::ReleaseAllHeld) {
            self.next_action_error.lock().expect("err lock").take()
        } else {
            None
        };
        Box::pin(async move {
            if let Some(error) = err {
                return Err(error);
            }
            self.inner.execute_action(target, action).await
        })
    }

    fn update_overlay<'a>(
        &'a self,
        target: &'a DesktopTarget,
        command: OverlayCommand,
    ) -> DesktopFuture<'a, Result<(), ActionError>> {
        self.inner.update_overlay(target, command)
    }
}

#[tokio::test]
async fn mid_action_takeover_resumes_halted_exits_halted_and_paused_wakes_on_kill_switch() {
    let target = test_target();
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let clock = Arc::new(AtomicU64::new(10_000));
    let exec_t = Arc::new(ScriptedErrorExecutor {
        inner: ClockedExecutor::new(host.clone(), ks.clone(), &target, Arc::clone(&clock)),
        next_action_error: Mutex::new(Some(ActionError::UserTakeover)),
    });
    let (tx, rx) = TaskControlChannel::pair(16);
    let (prog_tx, mut prog_rx) = mpsc::channel(32);
    tokio::spawn(async move {
        while let Some(ev) = prog_rx.recv().await {
            if matches!(
                ev,
                LoopProgressEvent::Paused {
                    user_takeover: true,
                    ..
                }
            ) {
                let _ = tx.send(TaskControlCmd::Resume).await;
            }
            if matches!(ev, LoopProgressEvent::Completed { .. }) {
                break;
            }
        }
    });
    let exit_t = ComputerUseLoop::new(
        TaskId(207),
        target.clone(),
        ScrubbedText::from_static("mid takeover"),
        make_deps(
            exec_t,
            Arc::new(MockVlm::new(vec![
                VlmToolCall::Click {
                    point: [500, 500].try_into().unwrap(),
                    button: autarky_core::desktop::MouseButton::Left,
                    clicks: 1,
                },
                VlmToolCall::Done {
                    summary: "recovered".to_string(),
                },
            ])),
            ks.clone(),
            Arc::clone(&clock),
            None,
            rx,
            Some(prog_tx),
        ),
    )
    .run()
    .await;
    assert!(matches!(exit_t, LoopExit::Succeeded { .. }));

    let exec_h = Arc::new(ScriptedErrorExecutor {
        inner: ClockedExecutor::new(FakeDesktopHost::new(), ks.clone(), &target, Arc::clone(&clock)),
        next_action_error: Mutex::new(Some(ActionError::Halted)),
    });
    let (_tx_h, rx_h) = TaskControlChannel::pair(8);
    let exit_h = ComputerUseLoop::new(
        TaskId(208),
        target.clone(),
        ScrubbedText::from_static("mid halt"),
        make_deps(
            exec_h,
            Arc::new(MockVlm::new(vec![VlmToolCall::Click {
                point: [500, 500].try_into().unwrap(),
                button: autarky_core::desktop::MouseButton::Left,
                clicks: 1,
            }])),
            ks.clone(),
            Arc::clone(&clock),
            None,
            rx_h,
            None,
        ),
    )
    .run()
    .await;
    assert!(matches!(exit_h, LoopExit::Halted { .. }));

    let ks_wake = KillSwitchLatch::new();
    let exec_w = Arc::new(ClockedExecutor::new(
        FakeDesktopHost::new(),
        ks_wake.clone(),
        &target,
        Arc::clone(&clock),
    ));
    let (tx_w, rx_w) = TaskControlChannel::pair(8);
    let (prog_tx_w, mut prog_rx_w) = mpsc::channel(32);
    tx_w.send(TaskControlCmd::Pause).await.expect("send pause");
    let ks_trip = ks_wake.clone();
    tokio::spawn(async move {
        while let Some(ev) = prog_rx_w.recv().await {
            if matches!(ev, LoopProgressEvent::Paused { .. }) {
                ks_trip.trip(HaltSource::LocalHotkey);
            }
            if matches!(ev, LoopProgressEvent::Completed { .. }) {
                break;
            }
        }
    });
    let exit_w = tokio::time::timeout(
        Duration::from_secs(1),
        ComputerUseLoop::new(
            TaskId(209),
            target,
            ScrubbedText::from_static("wake on halt"),
            make_deps(
                exec_w,
                Arc::new(MockVlm::new(vec![])),
                ks_wake,
                clock,
                None,
                rx_w,
                Some(prog_tx_w),
            ),
        )
        .run(),
    )
    .await
    .expect("wait_while_paused must wake within 1s on external kill switch");
    assert!(matches!(exit_w, LoopExit::Halted { .. }));
}

#[tokio::test]
async fn post_consent_focus_drift_and_max_consecutive_crops_fail_closed() {
    let target = test_target();
    let host_drift = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let clock = Arc::new(AtomicU64::new(10_000));
    let exec_drift = Arc::new(ClockedExecutor::new(
        host_drift.clone(),
        ks.clone(),
        &target,
        Arc::clone(&clock),
    ));
    let (tx, rx) = TaskControlChannel::pair(8);
    let (prog_tx, mut prog_rx) = mpsc::channel(32);
    let host_mut = host_drift.clone();
    tokio::spawn(async move {
        while let Some(ev) = prog_rx.recv().await {
            if let LoopProgressEvent::AwaitingConsent(ref view) = ev {
                host_mut.with_state(|s| {
                    s.focused.app_name = "BankApp".to_string();
                    s.focused.bundle_id = Some("com.example.bank".to_string());
                    s.focused.window_title = "Wire Transfer Checkout".to_string();
                });
                let _ = tx
                    .send(TaskControlCmd::ResolveConsent {
                        consent_id: view.consent_id,
                        decision: ConsentDecision::Approve,
                    })
                    .await;
            }
            if matches!(ev, LoopProgressEvent::Completed { .. }) {
                break;
            }
        }
    });
    let exit_drift = ComputerUseLoop::new(
        TaskId(210),
        target.clone(),
        ScrubbedText::from_static("drift test"),
        make_deps(
            exec_drift,
            Arc::new(MockVlm::new(vec![VlmToolCall::PressKey {
                key: NamedKey::Enter,
                modifiers: Default::default(),
            }])),
            ks.clone(),
            Arc::clone(&clock),
            None,
            rx,
            Some(prog_tx),
        ),
    )
    .run()
    .await;
    assert!(matches!(exit_drift, LoopExit::Failed { .. }));
    assert!(host_drift
        .events()
        .iter()
        .all(|ev| !matches!(ev, FakeInputEvent::Key { key: NamedKey::Enter, .. })));

    let host_crop = FakeDesktopHost::new();
    let exec_crop = Arc::new(ClockedExecutor::new(
        host_crop,
        ks.clone(),
        &target,
        Arc::clone(&clock),
    ));
    let (_tx_c, rx_c) = TaskControlChannel::pair(8);
    let zoom = VlmToolCall::InspectRegion {
        bbox_2d: [200, 200, 600, 600].try_into().unwrap(),
        reason: "zoom again".into(),
    };
    let exit_crop = ComputerUseLoop::new(
        TaskId(211),
        target,
        ScrubbedText::from_static("too many crops"),
        make_deps(
            exec_crop,
            Arc::new(MockVlm::new(vec![
                zoom.clone(),
                zoom.clone(),
                zoom.clone(),
                zoom,
            ])),
            ks,
            clock,
            None,
            rx_c,
            None,
        ),
    )
    .run()
    .await;
    assert!(matches!(
        exit_crop,
        LoopExit::Failed {
            error: ActionError::Platform { ref message },
            ..
        } if message.contains("max consecutive inspect_region crops")
    ));
}

#[ignore]
#[tokio::test]
async fn live_qwen3_vl_8b_spawn_and_401_probe() {
    use autarky_runtime::vision_agent::{resolve_default_vlm_model_paths, VlmServerConfig};
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;

    let (model_path, mmproj_path) =
        resolve_default_vlm_model_paths().expect("cached Qwen3-VL-8B weights required");
    let client = OpenAiVisionToolClient::start_with_llama(
        VlmServerConfig {
            llama_server_bin: None,
            model_path,
            mmproj_path,
            startup_timeout: Duration::from_secs(60),
        },
        Duration::from_secs(60),
        true,
    )
    .await
    .expect("spawn vlm and pass 401 probe");

    let pid = client.supervisor_pid().expect("managed pid");
    probe_unauthenticated_401(client.base_url(), Duration::from_secs(5))
        .await
        .expect("unauthenticated request must return 401");

    let py_jpeg = std::process::Command::new("python3")
        .args([
            "-c",
            "import sys, io; from PIL import Image, ImageDraw; im=Image.new('RGB',(640,360),(24,24,28)); d=ImageDraw.Draw(im); d.rectangle((260,150,380,210),fill=(30,120,240),outline=(255,255,255)); b=io.BytesIO(); im.save(b,format='JPEG',quality=85); sys.stdout.buffer.write(b.getvalue())",
        ])
        .output()
        .expect("generate test jpeg");
    assert!(py_jpeg.status.success());

    let redactor = SecretRedactor::with_default_blocklist();
    let req = VisionStepRequest {
        prefix: CompiledVlmPrefix::phase4_default(),
        frame_jpeg_base64: STANDARD.encode(&py_jpeg.stdout),
        encoded_width: 640,
        encoded_height: 360,
        is_crop: false,
        source_rect: GlobalCgRect {
            x: 0.0,
            y: 0.0,
            width: 640.0,
            height: 360.0,
        },
        frame_seq: 1,
        goal: "Click the blue rectangle in the center of the screen.".to_string(),
        completed_steps: Vec::new(),
        corrections: Vec::new(),
        untrusted_envelope: UntrustedObservationEnvelope::wrap(
            "abcdef0123456789",
            &[("window_title", "demo")],
            &redactor,
        ),
        cache_prompt: true,
    };

    let resp = client.next_action(&req).await.expect("live vlm tool call");
    eprintln!(
        "live_vlm_response tool={} prompt_tokens={:?} cached_tokens={:?} call={:?}",
        resp.raw_tool_name, resp.prompt_tokens, resp.cached_tokens, resp.call
    );
    drop(client);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let alive = std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .expect("kill -0");
    assert!(!alive.success(), "llama-server pid {pid} must exit on drop");
}
