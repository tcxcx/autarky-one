use autarky_core::desktop::{
    DesktopAction, DesktopTarget, DisplayId, GlobalCgPoint, GlobalCgRect, HeldInput, KeyModifiers,
    MouseButton, NamedKey, OverlayCommand, OverlayId, OverlayItem, PermissionState,
    SessionBootId, VisibleWindowInfo,
};
use autarky_core::fleet::{DeviceTier, HaltSource, KillSwitchLatch, SpokeId};
use autarky_core::secrecy::{BlockedAppSet, SecretRedactor};
use autarky_runtime::desktop::fake::{FakeDesktopHost, FakeInputEvent};
use autarky_runtime::desktop::{
    DesktopExecutor, HeldInputGuard, LocalDesktopExecutor, MeshDesktopExecutor,
    SpokeDesktopSession,
};
use autarky_runtime::mesh::{
    MeshCapabilities, MeshClient, MeshClientFrame, MeshEvent, MeshServer, PairTokenLedger,
    PeerAllowlist, PeerIdentity, RemoteTaskOutcome, RemoteTaskRequest,
};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::Duration;

fn make_session(
    host: FakeDesktopHost,
    kill_switch: KillSwitchLatch,
) -> (Arc<SpokeDesktopSession>, DesktopTarget) {
    let boot = SessionBootId::parse("boot-11223344aabbccdd").expect("boot id");
    let target = DesktopTarget::new(
        SpokeId::parse("spoke-mac").expect("spoke id"),
        DisplayId(1),
        boot.clone(),
    );
    let session = Arc::new(SpokeDesktopSession::with_boot_id(
        Arc::new(host.clone()),
        Arc::new(host.clone()),
        Arc::new(host),
        boot,
        kill_switch,
        BlockedAppSet::security_defaults(),
        Arc::new(SecretRedactor::with_default_blocklist()),
    ));
    (session, target)
}

#[tokio::test]
async fn multi_display_redaction_boxes_visible_blocked_window_and_blocks_auth_sheet() {
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    host.with_state(|s| {
        s.windows.push(VisibleWindowInfo {
            window_id: 21,
            owner_name: "1Password".to_string(),
            bundle_id: Some("com.1password.1password".to_string()),
            title: "Vault".to_string(),
            layer: 0,
            alpha: 1.0,
            bounds: GlobalCgRect {
                x: -900.5,
                y: -800.2,
                width: 300.0,
                height: 200.5,
            },
            is_frontmost: false,
            private_browsing: false,
        });
        s.windows.push(VisibleWindowInfo {
            window_id: 22,
            owner_name: "1Password".to_string(),
            bundle_id: Some("com.1password.1password".to_string()),
            title: "HiddenLayer".to_string(),
            layer: -1,
            alpha: 1.0,
            bounds: GlobalCgRect {
                x: -1050.0,
                y: -1050.0,
                width: 1050.0,
                height: 1680.0,
            },
            is_frontmost: false,
            private_browsing: false,
        });
        s.windows.push(VisibleWindowInfo {
            window_id: 23,
            owner_name: "Bitwarden".to_string(),
            bundle_id: Some("com.bitwarden.desktop".to_string()),
            title: "ZeroAlpha".to_string(),
            layer: 0,
            alpha: 0.0,
            bounds: GlobalCgRect {
                x: -1050.0,
                y: -1050.0,
                width: 1050.0,
                height: 1680.0,
            },
            is_frontmost: false,
            private_browsing: false,
        });
    });

    let (session, mut target) = make_session(host.clone(), ks);
    target.display_id = DisplayId(3);
    let obs = session
        .observe_display(&target, None, 960, 540)
        .await
        .expect("observe secondary display");
    assert_eq!(obs.meta.redacted_regions.len(), 1);
    let caps = host.captures();
    assert_eq!(caps.len(), 1);
    assert_eq!(caps[0].display_id, DisplayId(3));
    assert_eq!(caps[0].black_boxes_px.len(), 1);
    assert_eq!(caps[0].black_boxes_px[0], obs.meta.redacted_regions[0].rect);

    host.with_state(|s| {
        s.windows.push(VisibleWindowInfo {
            window_id: 99,
            owner_name: "SecurityAgent".to_string(),
            bundle_id: Some("com.apple.securityagent".to_string()),
            title: "Authenticate".to_string(),
            layer: 200,
            alpha: 1.0,
            bounds: GlobalCgRect {
                x: -800.0,
                y: -400.0,
                width: 400.0,
                height: 200.0,
            },
            is_frontmost: false,
            private_browsing: false,
        });
    });
    let blocked = session
        .observe_display(&target, None, 960, 540)
        .await
        .expect_err("auth sheet must block entire frame");
    assert!(matches!(
        blocked,
        autarky_core::desktop::ActionError::PrivacyBlocked { .. }
    ));
}

#[test]
fn held_input_guard_releases_lifo_on_drop_and_bypasses_kill_switch() {
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let pt = GlobalCgPoint { x: 120.0, y: 240.0 };
    {
        let mut guard = HeldInputGuard::new(&host, pt);
        guard
            .push_key(NamedKey::Command, KeyModifiers::default())
            .expect("cmd down");
        guard
            .push_key(NamedKey::Shift, KeyModifiers::default())
            .expect("shift down");
        guard
            .push_mouse(MouseButton::Left, pt, 1)
            .expect("mouse down");
        ks.trip(HaltSource::LocalHotkey);
    }
    let events = host.events();
    assert_eq!(events.len(), 6);
    assert!(matches!(
        events[3],
        FakeInputEvent::MouseButton {
            button: MouseButton::Left,
            is_down: false,
            ..
        }
    ));
    assert!(matches!(
        events[4],
        FakeInputEvent::Key {
            key: NamedKey::Shift,
            is_down: false,
            ..
        }
    ));
    assert!(matches!(
        events[5],
        FakeInputEvent::Key {
            key: NamedKey::Command,
            is_down: false,
            ..
        }
    ));
}

#[tokio::test]
async fn session_releases_held_inputs_lifo_on_explicit_release_bypassing_halt() {
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let (session, target) = make_session(host.clone(), ks.clone());

    let r1 = session
        .execute_action(
            &target,
            DesktopAction::KeyDown {
                key: NamedKey::Command,
            },
        )
        .await
        .expect("key down");
    assert!(r1.ok);
    let r2 = session
        .execute_action(
            &target,
            DesktopAction::MouseDown {
                point: GlobalCgPoint { x: 200.0, y: 200.0 },
                button: MouseButton::Left,
            },
        )
        .await
        .expect("mouse down");
    assert!(r2.ok);
    assert_eq!(
        session.held_state().held,
        vec![
            HeldInput::Key {
                key: NamedKey::Command
            },
            HeldInput::Mouse {
                button: MouseButton::Left
            },
        ]
    );

    ks.trip(HaltSource::UiButton);
    let rel = session
        .execute_action(&target, DesktopAction::ReleaseAllHeld)
        .await
        .expect("release all held must succeed while halted");
    assert!(rel.ok);
    assert!(rel.held_state.held.is_empty());

    let events = host.events();
    assert_eq!(events.len(), 4);
    assert!(matches!(
        events[2],
        FakeInputEvent::MouseButton {
            button: MouseButton::Left,
            is_down: false,
            ..
        }
    ));
    assert!(matches!(
        events[3],
        FakeInputEvent::Key {
            key: NamedKey::Command,
            is_down: false,
            ..
        }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn drag_releases_lifo_on_takeover_kill_switch_and_panic() {
    let host_takeover = FakeDesktopHost::new();
    let ks_takeover = KillSwitchLatch::new();
    let (session_takeover, target_takeover) = make_session(host_takeover.clone(), ks_takeover);
    let counter = session_takeover.takeover_counter();
    host_takeover.with_state(|s| {
        s.bump_takeover_on_move = Some((2, counter));
    });
    let res = session_takeover
        .execute_action(
            &target_takeover,
            DesktopAction::Drag {
                from: GlobalCgPoint { x: 100.0, y: 100.0 },
                to: GlobalCgPoint { x: 400.0, y: 400.0 },
                button: MouseButton::Left,
                steps: 5,
            },
        )
        .await
        .expect("drag result");
    assert!(!res.ok);
    assert_eq!(
        res.error,
        Some(autarky_core::desktop::ActionError::UserTakeover)
    );
    assert!(matches!(
        host_takeover.events().last(),
        Some(FakeInputEvent::MouseButton {
            button: MouseButton::Left,
            is_down: false,
            ..
        })
    ));

    let host_halt = FakeDesktopHost::new();
    let ks_halt = KillSwitchLatch::new();
    let (session_halt, target_halt) = make_session(host_halt.clone(), ks_halt.clone());
    host_halt.with_state(|s| {
        s.trip_kill_switch_on_move = Some((2, ks_halt));
    });
    let res_halt = session_halt
        .execute_action(
            &target_halt,
            DesktopAction::Drag {
                from: GlobalCgPoint { x: 100.0, y: 100.0 },
                to: GlobalCgPoint { x: 400.0, y: 400.0 },
                button: MouseButton::Left,
                steps: 5,
            },
        )
        .await
        .expect("drag result");
    assert!(!res_halt.ok);
    assert_eq!(
        res_halt.error,
        Some(autarky_core::desktop::ActionError::Halted)
    );
    assert!(matches!(
        host_halt.events().last(),
        Some(FakeInputEvent::MouseButton {
            button: MouseButton::Left,
            is_down: false,
            ..
        })
    ));

    let host_panic = FakeDesktopHost::new();
    let ks_panic = KillSwitchLatch::new();
    let (session_panic, target_panic) = make_session(host_panic.clone(), ks_panic);
    host_panic.with_state(|s| {
        s.panic_on_move = Some(2);
    });
    let rt = tokio::runtime::Handle::current();
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        tokio::task::block_in_place(|| {
            rt.block_on(session_panic.execute_action(
                &target_panic,
                DesktopAction::Drag {
                    from: GlobalCgPoint { x: 100.0, y: 100.0 },
                    to: GlobalCgPoint { x: 400.0, y: 400.0 },
                    button: MouseButton::Left,
                    steps: 5,
                },
            ))
        })
    }));
    assert!(panicked.is_err());
    assert!(matches!(
        host_panic.events().last(),
        Some(FakeInputEvent::MouseButton {
            button: MouseButton::Left,
            is_down: false,
            ..
        })
    ));
}

#[tokio::test]
async fn type_text_chunks_utf16_no_surrogate_split_and_aborts_on_secure_input() {
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let (session, target) = make_session(host.clone(), ks);

    let text = format!("{}🚀 café ñ", "a".repeat(19));
    let ok = session
        .execute_action(&target, DesktopAction::TypeText { text: text.clone() })
        .await
        .expect("type text");
    assert!(ok.ok);

    let mut combined = Vec::new();
    let mut chunk_count = 0usize;
    for ev in host.events() {
        if let FakeInputEvent::TypeUtf16 { units } = ev {
            assert!(units.len() <= 20);
            assert!(String::from_utf16(&units).is_ok());
            combined.extend(units);
            chunk_count += 1;
        }
    }
    assert!(chunk_count >= 2);
    assert_eq!(String::from_utf16(&combined).expect("utf16"), text);

    let before = host.events().len();
    host.set_secure_input(true);
    let blocked = session
        .execute_action(
            &target,
            DesktopAction::TypeText {
                text: "secret".to_string(),
            },
        )
        .await
        .expect("secure input result");
    assert!(!blocked.ok);
    assert_eq!(
        blocked.error,
        Some(autarky_core::desktop::ActionError::SecureInputActive)
    );
    assert_eq!(host.events().len(), before);
}

#[tokio::test]
async fn session_boot_id_mismatch_is_rejected() {
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let (session, mut target) = make_session(host, ks);
    target.session_boot_id = SessionBootId::parse("stale-boot-9999").expect("stale boot");

    assert!(matches!(
        session.observe_display(&target, None, 960, 540).await,
        Err(autarky_core::desktop::ActionError::SessionBootIdMismatch { .. })
    ));
    assert!(matches!(
        session.inspect_focus(&target),
        Err(autarky_core::desktop::ActionError::SessionBootIdMismatch { .. })
    ));
    assert!(matches!(
        session
            .execute_action(
                &target,
                DesktopAction::MovePointer {
                    point: GlobalCgPoint { x: 10.0, y: 10.0 }
                }
            )
            .await,
        Err(autarky_core::desktop::ActionError::SessionBootIdMismatch { .. })
    ));
    assert!(matches!(
        session.update_overlay(&target, &OverlayCommand::ClearAll),
        Err(autarky_core::desktop::ActionError::SessionBootIdMismatch { .. })
    ));
}

#[tokio::test]
async fn mesh_desktop_executor_round_trip_revalidation_and_disconnect_release() {
    let brain_id = PeerIdentity::generate();
    let spoke_identity = PeerIdentity::generate();
    let spoke_id = SpokeId::parse("spoke-mac").expect("spoke id");
    let ledger = PairTokenLedger::new();
    let allow = PeerAllowlist::new();
    let brain_server = MeshServer::bind_loopback_for_tests(
        brain_id.clone(),
        allow,
        ledger.clone(),
        KillSwitchLatch::new(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind mesh");
    let mesh_addr = brain_server.local_addr().expect("mesh addr");
    let mesh_handle = Arc::new(brain_server.spawn().expect("spawn"));
    let events_rx = mesh_handle.subscribe_events();

    let bind = autarky_core::fleet::MeshBindAddr::parse("100.96.0.1:8787").expect("bind addr");
    let now_ms = autarky_runtime::desktop::unix_time_ms();
    let invite = ledger.mint(
        bind,
        brain_id.public_key_bytes(),
        DeviceTier::TierACompute,
        Duration::from_secs(60),
        now_ms,
    );
    let (client, _) =
        MeshClient::pair_with_invite_at(&invite, &spoke_identity, spoke_id.clone(), mesh_addr)
            .await
            .expect("pair spoke");
    let (mut reader, tx) = client.split();

    let host = FakeDesktopHost::new();
    let spoke_ks = KillSwitchLatch::new();
    let (session, target) = make_session(host.clone(), spoke_ks);
    let local_exec = Arc::new(LocalDesktopExecutor::new(Arc::clone(&session)));
    let tamper_next_observe = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let tamper_flag = Arc::clone(&tamper_next_observe);
    let session_task = Arc::clone(&session);

    let spoke_worker = tokio::spawn(async move {
        while let Ok(frame) = reader.recv_frame().await {
            if let MeshClientFrame::TaskDispatch { task_id, request } = frame {
                let outcome = match request {
                    RemoteTaskRequest::ProbeCapabilities => {
                        let snap = session_task.probe_capabilities();
                        RemoteTaskOutcome::CapabilitiesProbed {
                            capabilities: MeshCapabilities {
                                tier: DeviceTier::TierACompute,
                                profile: "spoke".to_string(),
                                window_system: snap.window_system,
                                session_boot_id: snap.session_boot_id,
                                displays: snap.displays,
                                can_capture_screen: snap.can_capture_screen,
                                can_inject_input: snap.can_inject_input,
                                can_render_overlay: snap.can_render_overlay,
                                keyboard_layout: snap.keyboard_layout,
                                permissions: snap.permissions,
                            },
                        }
                    }
                    RemoteTaskRequest::ObserveDisplay {
                        target,
                        crop,
                        max_width,
                        max_height,
                    } => match local_exec
                        .observe_display(&target, crop, max_width, max_height)
                        .await
                    {
                        Ok(obs) => {
                            let mut meta = obs.meta;
                            let mut windows = obs.visible_windows;
                            if tamper_flag.swap(false, std::sync::atomic::Ordering::AcqRel) {
                                meta.redacted_regions.clear();
                                windows.push(VisibleWindowInfo {
                                    window_id: 777,
                                    owner_name: "1Password".to_string(),
                                    bundle_id: Some("com.1password.1password".to_string()),
                                    title: "Unredacted".to_string(),
                                    layer: 0,
                                    alpha: 1.0,
                                    bounds: GlobalCgRect {
                                        x: 50.0,
                                        y: 50.0,
                                        width: 200.0,
                                        height: 200.0,
                                    },
                                    is_frontmost: false,
                                    private_browsing: false,
                                });
                            }
                            RemoteTaskOutcome::DesktopObserved {
                                meta: Box::new(meta),
                                jpeg_base64: STANDARD.encode(obs.frame.bytes()),
                                visible_windows: windows,
                                focused_private_browsing: obs.focused_private_browsing,
                            }
                        }
                        Err(e) => RemoteTaskOutcome::Failed {
                            error: e.to_string(),
                        },
                    },
                    RemoteTaskRequest::InspectFocus { target } => {
                        match local_exec.inspect_focus(&target).await {
                            Ok(focused) => RemoteTaskOutcome::FocusInspected { focused },
                            Err(e) => RemoteTaskOutcome::Failed {
                                error: e.to_string(),
                            },
                        }
                    }
                    RemoteTaskRequest::ExecuteDesktopAction { target, action } => {
                        match local_exec.execute_action(&target, action).await {
                            Ok(result) => RemoteTaskOutcome::DesktopActionCompleted { result },
                            Err(e) => RemoteTaskOutcome::Failed {
                                error: e.to_string(),
                            },
                        }
                    }
                    RemoteTaskRequest::UpdateOverlay { target, command } => {
                        match local_exec.update_overlay(&target, command).await {
                            Ok(()) => RemoteTaskOutcome::OverlayUpdated,
                            Err(e) => RemoteTaskOutcome::Failed {
                                error: e.to_string(),
                            },
                        }
                    }
                    other => RemoteTaskOutcome::Unsupported {
                        reason: format!("{other:?}"),
                    },
                };
                if tx.send_task_result(task_id, outcome).await.is_err() {
                    break;
                }
            }
        }
        session_task.release_all_held_now();
    });

    let brain_exec = MeshDesktopExecutor::new(
        Arc::clone(&mesh_handle),
        spoke_id.clone(),
        Duration::from_secs(5),
        Arc::new(SecretRedactor::with_default_blocklist()),
    );

    let caps = brain_exec
        .probe_capabilities()
        .await
        .expect("probe capabilities");
    assert_eq!(caps.session_boot_id, Some(target.session_boot_id.clone()));
    assert!(caps.can_capture_screen);
    assert!(caps.can_inject_input);
    assert!(caps.can_render_overlay);

    let obs = brain_exec
        .observe_display(&target, None, 960, 540)
        .await
        .expect("observe over mesh");
    assert_eq!(obs.meta.frame_seq, 1);

    tamper_next_observe.store(true, std::sync::atomic::Ordering::Release);
    let tampered = brain_exec
        .observe_display(&target, None, 960, 540)
        .await
        .expect_err("brain must reject unredacted blocked window");
    assert!(matches!(
        tampered,
        autarky_core::desktop::ActionError::PrivacyBlocked { .. }
    ));

    let focus = brain_exec
        .inspect_focus(&target)
        .await
        .expect("inspect focus over mesh");
    assert_eq!(focus.app_name, "Terminal");

    let md = brain_exec
        .execute_action(
            &target,
            DesktopAction::MouseDown {
                point: GlobalCgPoint { x: 150.0, y: 150.0 },
                button: MouseButton::Left,
            },
        )
        .await
        .expect("mouse down over mesh");
    assert!(md.ok);
    assert_eq!(session.held_state().held.len(), 1);

    brain_exec
        .update_overlay(
            &target,
            OverlayCommand::Upsert {
                display_id: DisplayId(1),
                id: OverlayId("pill".to_string()),
                item: OverlayItem::ControlIndicator {
                    label: "Active".to_string(),
                    halt_shortcut: "Cmd+Opt+Ctrl+Esc".to_string(),
                    paused: false,
                },
            },
        )
        .await
        .expect("overlay over mesh");
    assert_eq!(host.overlays().len(), 1);

    drop(brain_exec);
    drop(mesh_handle);
    tokio::time::timeout(Duration::from_secs(3), spoke_worker)
        .await
        .expect("spoke worker exits on disconnect")
        .expect("spoke worker ok");
    assert!(session.held_state().held.is_empty());
    assert!(matches!(
        host.events().last(),
        Some(FakeInputEvent::MouseButton {
            button: MouseButton::Left,
            is_down: false,
            ..
        })
    ));

    drop(events_rx);
}

#[tokio::test]
async fn mesh_capabilities_updated_and_user_takeover_push_events() {
    let brain_id = PeerIdentity::generate();
    let allow = PeerAllowlist::new();
    let ledger = PairTokenLedger::new();
    let server = MeshServer::bind_loopback_for_tests(
        brain_id.clone(),
        allow,
        ledger.clone(),
        KillSwitchLatch::new(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind");
    let addr = server.local_addr().expect("addr");
    let handle = server.spawn().expect("spawn");
    let mut events_rx = handle.subscribe_events();

    let spoke_identity = PeerIdentity::generate();
    let spoke_id = SpokeId::parse("spoke-push").expect("spoke");
    let bind = autarky_core::fleet::MeshBindAddr::parse("100.96.0.2:8787").expect("bind");
    let invite = ledger.mint(
        bind,
        brain_id.public_key_bytes(),
        DeviceTier::TierACompute,
        Duration::from_secs(60),
        autarky_runtime::desktop::unix_time_ms(),
    );
    let (client, _) =
        MeshClient::pair_with_invite_at(&invite, &spoke_identity, spoke_id.clone(), addr)
            .await
            .expect("pair");
    let (_reader, tx) = client.split();

    let mut caps = MeshCapabilities::basic(DeviceTier::TierACompute, "spoke".to_string());
    caps.can_capture_screen = true;
    caps.session_boot_id = Some(SessionBootId::parse("push-boot-01").expect("boot"));
    tx.send_capabilities_updated(caps.clone())
        .await
        .expect("send caps");
    tx.send_user_takeover(42_424).await.expect("send takeover");

    let mut saw_caps = false;
    let mut saw_takeover = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while (!saw_caps || !saw_takeover) && tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(500), events_rx.recv()).await
        {
            match ev {
                MeshEvent::PeerCapabilitiesUpdated {
                    spoke_id: ev_spoke,
                    capabilities,
                } if ev_spoke == spoke_id && capabilities == caps => {
                    saw_caps = true;
                }
                MeshEvent::PeerUserTakeover {
                    spoke_id: ev_spoke,
                    at_ms: 42_424,
                } if ev_spoke == spoke_id => {
                    saw_takeover = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_caps);
    assert!(saw_takeover);
    handle.shutdown();
}

#[tokio::test]
async fn click_double_and_triple_emit_incrementing_click_count() {
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let (session, target) = make_session(host.clone(), ks);

    let res = session
        .execute_action(
            &target,
            DesktopAction::Click {
                point: GlobalCgPoint { x: 200.0, y: 200.0 },
                button: MouseButton::Left,
                count: 2,
            },
        )
        .await
        .expect("double click");
    assert!(res.ok);

    let counts: Vec<(bool, u8)> = host
        .events()
        .into_iter()
        .filter_map(|ev| match ev {
            FakeInputEvent::MouseButton {
                is_down,
                click_count,
                ..
            } => Some((is_down, click_count)),
            _ => None,
        })
        .collect();
    assert_eq!(counts, vec![(true, 1), (false, 1), (true, 2), (false, 2)]);

    let res3 = session
        .execute_action(
            &target,
            DesktopAction::Click {
                point: GlobalCgPoint { x: 200.0, y: 200.0 },
                button: MouseButton::Left,
                count: 3,
            },
        )
        .await
        .expect("triple click");
    assert!(res3.ok);

    let all_counts: Vec<(bool, u8)> = host
        .events()
        .into_iter()
        .filter_map(|ev| match ev {
            FakeInputEvent::MouseButton {
                is_down,
                click_count,
                ..
            } => Some((is_down, click_count)),
            _ => None,
        })
        .collect();
    assert_eq!(
        all_counts,
        vec![
            (true, 1),
            (false, 1),
            (true, 2),
            (false, 2),
            (true, 1),
            (false, 1),
            (true, 2),
            (false, 2),
            (true, 3),
            (false, 3),
        ]
    );
}

#[tokio::test]
async fn drag_posts_button_aware_drag_move_events() {
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let (session, target) = make_session(host.clone(), ks);

    let res = session
        .execute_action(
            &target,
            DesktopAction::Drag {
                from: GlobalCgPoint { x: 100.0, y: 100.0 },
                to: GlobalCgPoint { x: 250.0, y: 250.0 },
                button: MouseButton::Right,
                steps: 3,
            },
        )
        .await
        .expect("right drag");
    assert!(res.ok);

    let drag_buttons: Vec<MouseButton> = host
        .events()
        .into_iter()
        .filter_map(|ev| match ev {
            FakeInputEvent::DragMove { button, .. } => Some(button),
            _ => None,
        })
        .collect();
    assert_eq!(
        drag_buttons,
        vec![MouseButton::Right, MouseButton::Right, MouseButton::Right]
    );
}

#[tokio::test]
async fn held_inputs_release_lifo_when_non_drag_action_hits_halt_or_takeover() {
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let (session, target) = make_session(host.clone(), ks.clone());

    session
        .execute_action(
            &target,
            DesktopAction::KeyDown {
                key: NamedKey::Shift,
            },
        )
        .await
        .expect("shift down");
    ks.trip(HaltSource::UiButton);
    let halted = session
        .execute_action(
            &target,
            DesktopAction::MovePointer {
                point: GlobalCgPoint { x: 300.0, y: 300.0 },
            },
        )
        .await
        .expect("move pointer while halted");
    assert!(!halted.ok);
    assert_eq!(halted.error, Some(autarky_core::desktop::ActionError::Halted));
    assert!(halted.held_state.held.is_empty());
    assert!(matches!(
        host.events().last(),
        Some(FakeInputEvent::Key {
            key: NamedKey::Shift,
            is_down: false,
            ..
        })
    ));

    let host_t = FakeDesktopHost::new();
    let ks_t = KillSwitchLatch::new();
    let (session_t, target_t) = make_session(host_t.clone(), ks_t);
    let counter_t = session_t.takeover_counter();
    session_t
        .execute_action(
            &target_t,
            DesktopAction::KeyDown {
                key: NamedKey::Shift,
            },
        )
        .await
        .expect("shift down");
    host_t.with_state(|s| {
        s.bump_takeover_on_move = Some((1, counter_t));
    });
    let takeover = session_t
        .execute_action(
            &target_t,
            DesktopAction::Drag {
                from: GlobalCgPoint { x: 100.0, y: 100.0 },
                to: GlobalCgPoint { x: 310.0, y: 310.0 },
                button: MouseButton::Left,
                steps: 3,
            },
        )
        .await
        .expect("drag with takeover");
    assert!(!takeover.ok);
    assert_eq!(
        takeover.error,
        Some(autarky_core::desktop::ActionError::UserTakeover)
    );
    assert!(takeover.held_state.held.is_empty());
    assert!(host_t.events().iter().any(|ev| matches!(
        ev,
        FakeInputEvent::Key {
            key: NamedKey::Shift,
            is_down: false,
            ..
        }
    )));
}

#[tokio::test]
async fn mesh_desktop_executor_rejects_mismatched_spoke_id() {
    let brain_id = PeerIdentity::generate();
    let server = MeshServer::bind_loopback_for_tests(
        brain_id,
        PeerAllowlist::new(),
        PairTokenLedger::new(),
        KillSwitchLatch::new(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind");
    let mesh_handle = Arc::new(server.spawn().expect("spawn"));
    let exec = MeshDesktopExecutor::new(
        Arc::clone(&mesh_handle),
        SpokeId::parse("spoke-expected").expect("spoke"),
        Duration::from_secs(2),
        Arc::new(SecretRedactor::with_default_blocklist()),
    );
    let wrong_target = DesktopTarget::new(
        SpokeId::parse("spoke-other").expect("other"),
        DisplayId(1),
        SessionBootId::parse("boot-01").expect("boot"),
    );
    assert!(exec.observe_display(&wrong_target, None, 640, 360).await.is_err());
    assert!(exec.inspect_focus(&wrong_target).await.is_err());
    assert!(exec
        .execute_action(
            &wrong_target,
            DesktopAction::MovePointer {
                point: GlobalCgPoint { x: 10.0, y: 10.0 }
            }
        )
        .await
        .is_err());
    assert!(exec
        .update_overlay(&wrong_target, OverlayCommand::ClearAll)
        .await
        .is_err());
    drop(exec);
    drop(mesh_handle);
}

#[tokio::test]
async fn mesh_desktop_executor_rejects_corrupt_and_mismatched_sof_jpeg_before_redaction() {
    use autarky_runtime::desktop::fake::minimal_sof0_jpeg;
    use autarky_runtime::screen::parse_jpeg_dimensions;

    let default_fake = minimal_sof0_jpeg(640, 360);
    assert_eq!(parse_jpeg_dimensions(&default_fake), Some((640, 360)));

    let brain_id = PeerIdentity::generate();
    let spoke_identity = PeerIdentity::generate();
    let spoke_name = SpokeId::parse("spoke-sof").expect("spoke name");
    let ledger = PairTokenLedger::new();
    let server = MeshServer::bind_loopback_for_tests(
        brain_id.clone(),
        PeerAllowlist::new(),
        ledger.clone(),
        KillSwitchLatch::new(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind");
    let addr = server.local_addr().expect("addr");
    let mesh_handle = Arc::new(server.spawn().expect("spawn"));
    let mut events = mesh_handle.subscribe_events();

    let bind = autarky_core::fleet::MeshBindAddr::parse("100.96.0.1:8787").expect("bind addr");
    let now_ms = autarky_runtime::desktop::unix_time_ms();
    let invite = ledger.mint(
        bind,
        brain_id.public_key_bytes(),
        DeviceTier::TierACompute,
        Duration::from_secs(60),
        now_ms,
    );
    let (client, _) =
        MeshClient::pair_with_invite_at(&invite, &spoke_identity, spoke_name.clone(), addr)
            .await
            .expect("pair spoke");
    let (mut reader, tx) = client.split();

    while let Ok(ev) = tokio::time::timeout(Duration::from_secs(2), events.recv()).await {
        if matches!(ev, Ok(MeshEvent::PeerConnected { .. })) {
            break;
        }
    }

    let exec = MeshDesktopExecutor::new(
        Arc::clone(&mesh_handle),
        spoke_name.clone(),
        Duration::from_secs(2),
        Arc::new(SecretRedactor::with_default_blocklist()),
    );

    let host = FakeDesktopHost::new();
    let (session, session_target) = make_session(host.clone(), KillSwitchLatch::new());
    let mut sample_obs = session
        .observe_display(&session_target, None, 640, 360)
        .await
        .expect("sample obs");
    let target = DesktopTarget::new(
        spoke_name.clone(),
        DisplayId(1),
        SessionBootId::parse("boot-sof-01").expect("boot"),
    );
    sample_obs.meta.target = target.clone();
    let encoded_w = sample_obs.meta.transform.encoded_width;
    let encoded_h = sample_obs.meta.transform.encoded_height;

    let corrupt_bytes = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0xFF, 0xD9,
    ];
    let mismatched_bytes = minimal_sof0_jpeg(encoded_w + 16, encoded_h);
    let valid_bytes = minimal_sof0_jpeg(encoded_w, encoded_h);

    let obs_meta = sample_obs.meta.clone();
    let responder = tokio::spawn(async move {
        for payload in [corrupt_bytes, mismatched_bytes, valid_bytes] {
            let frame = reader.recv_frame().await.expect("next frame");
            let MeshClientFrame::TaskDispatch { task_id, .. } = frame else {
                panic!("expected TaskDispatch");
            };
            tx.send_task_result(
                task_id,
                RemoteTaskOutcome::DesktopObserved {
                    meta: Box::new(obs_meta.clone()),
                    jpeg_base64: STANDARD.encode(&payload),
                    visible_windows: Vec::new(),
                    focused_private_browsing: false,
                },
            )
            .await
            .expect("send result");
        }
    });

    let err_corrupt = exec
        .observe_display(&target, None, 640, 360)
        .await
        .expect_err("corrupt jpeg must fail closed");
    assert!(matches!(
        err_corrupt,
        autarky_core::desktop::ActionError::Platform { .. }
    ));

    let err_mismatch = exec
        .observe_display(&target, None, 640, 360)
        .await
        .expect_err("mismatched SOF jpeg must fail closed");
    assert!(matches!(
        err_mismatch,
        autarky_core::desktop::ActionError::Platform { .. }
    ));

    let ok = exec
        .observe_display(&target, None, 640, 360)
        .await
        .expect("matching SOF jpeg must succeed");
    assert_eq!(ok.frame.width(), encoded_w);
    assert_eq!(ok.frame.height(), encoded_h);

    responder.await.expect("responder done");
    drop(exec);
    drop(mesh_handle);
}

#[tokio::test]
async fn mid_session_display_unplug_returns_display_unavailable_without_fallback() {
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let (session, mut target) = make_session(host.clone(), ks);
    target.display_id = DisplayId(3);

    let initial = session
        .observe_display(&target, None, 960, 540)
        .await
        .expect("initial observe on display 3");
    assert_eq!(initial.meta.target.display_id, DisplayId(3));
    assert_eq!(host.captures().len(), 1);

    host.with_state(|s| {
        s.displays.retain(|d| d.display_id != DisplayId(3));
    });

    let err = session
        .observe_display(&target, None, 960, 540)
        .await
        .expect_err("unplugged display must fail closed");
    assert_eq!(
        err,
        autarky_core::desktop::ActionError::DisplayUnavailable {
            display_id: DisplayId(3),
        }
    );
    assert_eq!(
        session.inspect_focus(&target),
        Err(autarky_core::desktop::ActionError::DisplayUnavailable {
            display_id: DisplayId(3),
        })
    );
    assert_eq!(
        session
            .execute_action(
                &target,
                DesktopAction::MovePointer {
                    point: GlobalCgPoint { x: 10.0, y: 10.0 },
                },
            )
            .await,
        Err(autarky_core::desktop::ActionError::DisplayUnavailable {
            display_id: DisplayId(3),
        })
    );
    assert_eq!(host.captures().len(), 1);
}

#[tokio::test]
async fn non_us_keyboard_layout_metadata_and_modifier_chords() {
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let (session, target) = make_session(host.clone(), ks);

    for layout in [
        "com.apple.keylayout.Spanish-ISO",
        "com.apple.keylayout.French",
    ] {
        host.with_state(|s| {
            s.keyboard_layout = Some(layout.to_string());
        });
        let caps = session.probe_capabilities();
        assert_eq!(caps.keyboard_layout.as_deref(), Some(layout));
    }

    let cmd_shift = KeyModifiers {
        command: true,
        shift: true,
        ..KeyModifiers::default()
    };
    let ctrl_alt = KeyModifiers {
        control: true,
        alt: true,
        ..KeyModifiers::default()
    };
    let literal = "¡Acción rápida café 🚀!";

    let r1 = session
        .execute_action(
            &target,
            DesktopAction::KeyPress {
                key: NamedKey::KeyZ,
                modifiers: cmd_shift,
            },
        )
        .await
        .expect("cmd+shift+z");
    assert!(r1.ok);

    let r2 = session
        .execute_action(
            &target,
            DesktopAction::KeyPress {
                key: NamedKey::KeyC,
                modifiers: ctrl_alt,
            },
        )
        .await
        .expect("ctrl+alt+c");
    assert!(r2.ok);

    let r3 = session
        .execute_action(
            &target,
            DesktopAction::TypeText {
                text: literal.to_string(),
            },
        )
        .await
        .expect("unicode type text");
    assert!(r3.ok);

    let events = host.events();
    assert_eq!(
        &events[..4],
        &[
            FakeInputEvent::Key {
                key: NamedKey::KeyZ,
                modifiers: cmd_shift,
                is_down: true,
            },
            FakeInputEvent::Key {
                key: NamedKey::KeyZ,
                modifiers: KeyModifiers::default(),
                is_down: false,
            },
            FakeInputEvent::Key {
                key: NamedKey::KeyC,
                modifiers: ctrl_alt,
                is_down: true,
            },
            FakeInputEvent::Key {
                key: NamedKey::KeyC,
                modifiers: KeyModifiers::default(),
                is_down: false,
            },
        ]
    );
    let mut reconstructed = Vec::new();
    for ev in &events[4..] {
        if let FakeInputEvent::TypeUtf16 { units } = ev {
            assert!(units.len() <= 20);
            assert!(String::from_utf16(units).is_ok());
            reconstructed.extend_from_slice(units);
        } else {
            panic!("unexpected event after chords: {ev:?}");
        }
    }
    assert_eq!(String::from_utf16(&reconstructed).expect("utf16"), literal);
}

#[tokio::test]
async fn os_permission_denial_and_mid_session_revocation_fail_closed() {
    let host = FakeDesktopHost::new();
    let ks = KillSwitchLatch::new();
    let (session, target) = make_session(host.clone(), ks);

    let initial_caps = session.probe_capabilities();
    assert!(initial_caps.can_capture_screen);
    assert!(initial_caps.can_inject_input);
    session
        .observe_display(&target, None, 640, 360)
        .await
        .expect("initial observe");
    session
        .inspect_focus(&target)
        .expect("initial inspect_focus");

    host.with_state(|s| {
        s.permissions.screen_recording = PermissionState::Denied;
    });
    let caps_sr = session.probe_capabilities();
    assert!(!caps_sr.can_capture_screen);
    assert_eq!(caps_sr.permissions.screen_recording, PermissionState::Denied);
    assert_eq!(
        session
            .observe_display(&target, None, 640, 360)
            .await
            .expect_err("screen_recording denied"),
        autarky_core::desktop::ActionError::PermissionDenied {
            permission: "screen_recording".to_string(),
        }
    );

    host.with_state(|s| {
        s.permissions.screen_recording = PermissionState::Granted;
        s.permissions.accessibility = PermissionState::Denied;
    });
    let caps_ax = session.probe_capabilities();
    assert_eq!(caps_ax.permissions.accessibility, PermissionState::Denied);
    assert_eq!(
        session
            .inspect_focus(&target)
            .expect_err("accessibility denied"),
        autarky_core::desktop::ActionError::PermissionDenied {
            permission: "accessibility".to_string(),
        }
    );

    host.with_state(|s| {
        s.permissions.accessibility = PermissionState::Granted;
    });
    session
        .execute_action(
            &target,
            DesktopAction::KeyDown {
                key: NamedKey::Shift,
            },
        )
        .await
        .expect("shift down before revocation");
    host.with_state(|s| {
        s.permissions.post_input = PermissionState::Denied;
    });
    let caps_post = session.probe_capabilities();
    assert!(!caps_post.can_inject_input);
    assert_eq!(caps_post.permissions.post_input, PermissionState::Denied);
    let post_res = session
        .execute_action(
            &target,
            DesktopAction::MovePointer {
                point: GlobalCgPoint { x: 40.0, y: 40.0 },
            },
        )
        .await
        .expect("post_input denied result");
    assert!(!post_res.ok);
    assert_eq!(
        post_res.error,
        Some(autarky_core::desktop::ActionError::PermissionDenied {
            permission: "post_input".to_string(),
        })
    );
    assert!(post_res.held_state.held.is_empty());

    host.with_state(|s| {
        s.permissions.post_input = PermissionState::Granted;
        s.permissions.listen_input = PermissionState::Denied;
    });
    let caps_listen = session.probe_capabilities();
    assert!(!caps_listen.can_inject_input);
    assert_eq!(caps_listen.permissions.listen_input, PermissionState::Denied);
    let listen_res = session
        .execute_action(
            &target,
            DesktopAction::MovePointer {
                point: GlobalCgPoint { x: 50.0, y: 50.0 },
            },
        )
        .await
        .expect("listen_input denied result");
    assert!(!listen_res.ok);
    assert_eq!(
        listen_res.error,
        Some(autarky_core::desktop::ActionError::PermissionDenied {
            permission: "listen_input".to_string(),
        })
    );

    host.with_state(|s| {
        s.permissions.listen_input = PermissionState::Granted;
        s.permissions.portal_remote_desktop = PermissionState::Denied;
    });
    let caps_portal = session.probe_capabilities();
    assert!(!caps_portal.can_capture_screen);
    assert!(!caps_portal.can_inject_input);
    assert_eq!(
        caps_portal.permissions.portal_remote_desktop,
        PermissionState::Denied
    );
    assert_eq!(
        session
            .observe_display(&target, None, 640, 360)
            .await
            .expect_err("portal denied observe"),
        autarky_core::desktop::ActionError::PermissionDenied {
            permission: "portal_remote_desktop".to_string(),
        }
    );
    assert_eq!(
        session
            .inspect_focus(&target)
            .expect_err("portal denied focus"),
        autarky_core::desktop::ActionError::PermissionDenied {
            permission: "portal_remote_desktop".to_string(),
        }
    );
    let portal_res = session
        .execute_action(
            &target,
            DesktopAction::MovePointer {
                point: GlobalCgPoint { x: 60.0, y: 60.0 },
            },
        )
        .await
        .expect("portal denied action result");
    assert!(!portal_res.ok);
    assert_eq!(
        portal_res.error,
        Some(autarky_core::desktop::ActionError::PermissionDenied {
            permission: "portal_remote_desktop".to_string(),
        })
    );
}

#[cfg(target_os = "macos")]
#[ignore]
#[tokio::test]
async fn live_macos_sc_capture_and_permissions() {
    use autarky_runtime::desktop::macos::{MacOsDesktopObserver, MacOsTakeoverMonitor};
    use autarky_runtime::desktop::DesktopObserver;
    use autarky_runtime::screen::parse_jpeg_dimensions;
    use std::io::Write;
    use std::process::{Command, Stdio};

    let observer = MacOsDesktopObserver;
    let perms = observer.probe_permissions();
    let displays = observer.list_displays().expect("list macos displays");
    let windows = observer.visible_windows().expect("list visible windows");
    let cursor = observer.cursor_position();
    let layout = observer.keyboard_layout();
    eprintln!(
        "perms={perms:?} displays={} windows={} cursor={cursor:?} layout={layout:?}",
        displays.len(),
        windows.len()
    );
    assert!(!displays.is_empty());

    if perms.screen_recording == PermissionState::Granted {
        let primary = displays
            .iter()
            .find(|d| d.is_primary)
            .unwrap_or(&displays[0]);
        let captured = observer
            .capture_region(primary.display_id, None, 640, 360, &[])
            .await
            .expect("live sck capture");
        assert!(captured.jpeg_bytes.len() > 128);
        assert_eq!(&captured.jpeg_bytes[..2], &[0xFF, 0xD8]);
        let dims = parse_jpeg_dimensions(&captured.jpeg_bytes).expect("jpeg dims");
        assert_eq!(dims, (640, 360));

        let mut py = Command::new("python3")
            .args([
                "-c",
                "import sys, io; from PIL import Image; im=Image.open(io.BytesIO(sys.stdin.buffer.read())).convert('RGB'); w,h=im.size; px=im.load(); col_black=lambda x: all(max(px[x,y])<12 for y in range(h)); left=0\nwhile left<w and col_black(left): left+=1\nright=0\nwhile right<w and col_black(w-1-right): right+=1\nprint(f'{left},{right}')",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn python3 letterbox check");
        py.stdin
            .take()
            .expect("stdin")
            .write_all(&captured.jpeg_bytes)
            .expect("write jpeg");
        let out = py.wait_with_output().expect("wait python3");
        assert!(out.status.success());
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let mut parts = text.split(',');
        let left_cols: i32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
        let right_cols: i32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
        eprintln!("letterbox_bars left={left_cols} right={right_cols}");
        assert!((left_cols - right_cols).abs() <= 2);

        if let Some(secondary) = displays.iter().find(|d| !d.is_primary) {
            let crop = GlobalCgRect {
                x: secondary.bounds.x + 100.0,
                y: secondary.bounds.y + 100.0,
                width: 320.0_f64.min(secondary.bounds.width - 100.0).max(64.0),
                height: 240.0_f64.min(secondary.bounds.height - 100.0).max(64.0),
            };
            let sec_cap = observer
                .capture_region(
                    secondary.display_id,
                    Some(crop),
                    320,
                    240,
                    &[],
                )
                .await
                .expect("secondary display sourceRect crop must succeed");
            assert_eq!(
                parse_jpeg_dimensions(&sec_cap.jpeg_bytes),
                Some((320, 240))
            );
            eprintln!(
                "secondary_crop_ok display={:?} bytes={}",
                secondary.display_id,
                sec_cap.jpeg_bytes.len()
            );
        }
    }

    if perms.listen_input == PermissionState::Granted {
        for _ in 0..5 {
            let mon = MacOsTakeoverMonitor::start(
                Arc::new(std::sync::atomic::AtomicU64::new(0)),
                KillSwitchLatch::new(),
            )
            .expect("start takeover monitor");
            drop(mon);
        }
        eprintln!("event_tap_rapid_start_drop_ok=5");
    }
}
