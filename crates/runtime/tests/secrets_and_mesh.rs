use autarky_core::decisions::FleetIntent;
use autarky_core::fleet::{
    DeviceTier, FleetId, HaltSource, KillSwitchLatch, MeshBindAddr, PairInviteUri, RoutePolicy,
    RoutePreference, ResolvedRoute, SpokeId,
};
use autarky_core::secrecy::{OpSecretRef, SealedSecret, SecretRedactor};
use autarky_core::tasks::TaskId;
use autarky_runtime::mcu::{McuBridge, McuCommand, McuTelemetry, McuTransport, MAX_MCU_FRAME_BYTES};
use autarky_runtime::mesh::{
    probe_route_candidates, MeshClient, MeshClientFrame, MeshError, MeshEvent, MeshServer,
    PairTokenLedger, PeerAllowlist, PeerIdentity, RemoteTaskOutcome, RemoteTaskProgress,
    RemoteTaskRequest, MAX_SCREEN_FRAME_WIRE_BYTES,
};
use autarky_runtime::secrets::{
    decrypt_mcu_lease, CommandSpec, EnvBinding, HealthCheckFuture, LeaseTarget, LeaseTtl,
    OpCliSecretBackend, ResolveFuture, SecretResolverBackend, SecretVault, SecretsError,
};
use rand_core::{OsRng, RngCore};
use zeroize::Zeroizing;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use x25519_dalek::{PublicKey, StaticSecret};

struct InMemoryTestBackend {
    values: HashMap<String, String>,
}

impl InMemoryTestBackend {
    fn new(entries: impl IntoIterator<Item = (&'static str, &'static str)>) -> Self {
        Self {
            values: entries
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }
}

impl SecretResolverBackend for InMemoryTestBackend {
    fn backend_label(&self) -> &'static str {
        "in-memory-test-backend"
    }

    fn resolve_all<'a>(&'a self, refs: &'a [OpSecretRef]) -> ResolveFuture<'a> {
        Box::pin(async move {
            let mut out = Vec::with_capacity(refs.len());
            for r in refs {
                let uri = r.canonical_uri();
                let val = self
                    .values
                    .get(&uri)
                    .ok_or_else(|| SecretsError::Sdk(format!("missing fixture {uri}")))?;
                out.push(SealedSecret::new(val.clone()));
            }
            Ok(out)
        })
    }

    fn health_check(&self) -> HealthCheckFuture<'_> {
        Box::pin(async move { Ok(true) })
    }
}

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_millis(),
    )
    .expect("timestamp fits u64")
}

#[tokio::test]
async fn spawn_with_env_injects_scrubs_and_unregisters_after_return() {
    let secret_value = "synthetic-super-confidential-token-987654321";
    let secret_uri = "op://Autarky/runtime-test/api_key";
    let secret_ref = OpSecretRef::parse(secret_uri).expect("valid ref");
    let redactor = SecretRedactor::with_default_blocklist();
    let backend = Arc::new(InMemoryTestBackend::new([(secret_uri, secret_value)]));
    let vault = SecretVault::open_with_backend("Autarky", redactor.clone(), backend)
        .expect("open vault");

    let binding = EnvBinding::new("AUTARKY_TEST_TOKEN", secret_ref.clone()).expect("valid env key");
    let cmd = CommandSpec::new(
        "sh",
        [
            "-c",
            "printf 'out=%s' \"$AUTARKY_TEST_TOKEN\"; printf 'err=%s' \"$AUTARKY_TEST_TOKEN\" >&2",
        ],
    );

    let output = vault
        .spawn_with_env(&[binding], &cmd)
        .await
        .expect("spawn child");

    assert!(output.success);
    assert_eq!(output.status_code, Some(0));
    assert_eq!(output.stdout.as_str(), "out=[REDACTED]");
    assert_eq!(output.stderr.as_str(), "err=[REDACTED]");
    assert!(!output.stdout.as_str().contains(secret_value));
    assert!(!output.stderr.as_str().contains(secret_value));

    let after_return = redactor.scrub(&format!("check={secret_value}"));
    assert_eq!(after_return.as_str(), format!("check={secret_value}"));

    let status = vault.status_view(&[secret_ref]);
    assert_eq!(status.vault_name, "Autarky");
    assert_eq!(status.bindings.len(), 1);
    assert!(status.bindings[0].healthy);
    assert_eq!(status.bindings[0].ref_uri, secret_uri);
    let status_json = serde_json::to_string(&status).expect("serialize status");
    assert!(!status_json.contains(secret_value));
}

#[tokio::test]
async fn mcu_lease_round_trips_and_rejects_wrong_key_target_and_expiry() {
    let secret_value = "wifi-psk-ephemeral-fixture-42";
    let secret_uri = "op://Autarky/esp32-lab/wifi_psk";
    let secret_ref = OpSecretRef::parse(secret_uri).expect("valid ref");
    let redactor = SecretRedactor::with_default_blocklist();
    let backend = Arc::new(InMemoryTestBackend::new([(secret_uri, secret_value)]));
    let vault = SecretVault::open_with_backend("Autarky", redactor, backend).expect("open vault");

    assert!(LeaseTtl::try_new(Duration::from_secs(0)).is_err());
    assert!(LeaseTtl::try_new(Duration::from_secs(15 * 60 + 1)).is_err());
    let ttl = LeaseTtl::try_new(Duration::from_secs(60)).expect("valid ttl");

    let device_secret = StaticSecret::random_from_rng(OsRng);
    let device_pubkey = PublicKey::from(&device_secret).to_bytes();
    let wrong_secret = StaticSecret::random_from_rng(OsRng);

    let target = LeaseTarget::Microcontroller {
        bridge_spoke: SpokeId::parse("node2-mac").expect("spoke id"),
        device_id: "esp32-kitchen".to_string(),
        x25519_pubkey: device_pubkey,
    };

    let minted_at = 1_750_000_000_000u64;
    let lease = vault
        .mint_mcu_lease_at(&target, &secret_ref, ttl, minted_at)
        .await
        .expect("mint lease");

    let serialized = serde_json::to_string(&lease).expect("serialize lease");
    assert!(!serialized.contains(secret_value));

    let recovered_len = McuBridge::decrypt_and_zeroize_lease(
        &lease,
        &device_secret,
        &target,
        minted_at + 10_000,
        |plaintext| {
            assert_eq!(plaintext, secret_value);
            plaintext.len()
        },
    )
    .expect("decrypt matching lease");
    assert_eq!(recovered_len, secret_value.len());

    let wrong_key = decrypt_mcu_lease(&lease, &wrong_secret, &target, minted_at + 10_000);
    assert!(matches!(wrong_key, Err(SecretsError::LeaseDecryptionFailed)));

    let expired = decrypt_mcu_lease(&lease, &device_secret, &target, minted_at + 60_000);
    assert!(matches!(expired, Err(SecretsError::LeaseExpired { .. })));

    let wrong_target = LeaseTarget::Bootstrap {
        pair_id: "pair-other".to_string(),
        x25519_pubkey: device_pubkey,
    };
    let mismatch = decrypt_mcu_lease(&lease, &device_secret, &wrong_target, minted_at + 10_000);
    assert!(matches!(mismatch, Err(SecretsError::LeaseTargetMismatch)));

    let mut tampered_max = lease.clone();
    tampered_max.expires_at_ms = u64::MAX;
    assert!(matches!(
        decrypt_mcu_lease(&tampered_max, &device_secret, &target, minted_at + 10_000),
        Err(SecretsError::LeaseDecryptionFailed)
    ));

    let mut tampered_in_window = lease;
    tampered_in_window.expires_at_ms = minted_at + 90_000;
    assert!(matches!(
        decrypt_mcu_lease(&tampered_in_window, &device_secret, &target, minted_at + 10_000),
        Err(SecretsError::LeaseDecryptionFailed)
    ));

    let weak_target = LeaseTarget::Microcontroller {
        bridge_spoke: SpokeId::parse("node2-mac").expect("spoke id"),
        device_id: "esp32-weak".to_string(),
        x25519_pubkey: [0u8; 32],
    };
    assert!(matches!(
        vault.mint_mcu_lease_at(&weak_target, &secret_ref, ttl, minted_at).await,
        Err(SecretsError::WeakRecipientKey)
    ));
}

#[tokio::test]
async fn bootstrap_and_open_reject_reserved_and_invalid_vaults() {
    let redactor = SecretRedactor::with_default_blocklist();
    let backend = Arc::new(InMemoryTestBackend::new([]));
    assert!(matches!(
        SecretVault::open_with_backend("Personal", redactor.clone(), backend.clone()),
        Err(SecretsError::ReservedVaultRejected(_))
    ));
    assert!(matches!(
        SecretVault::open_with_backend("Private", redactor, backend),
        Err(SecretsError::ReservedVaultRejected(_))
    ));
    assert!(matches!(
        SecretVault::bootstrap_dedicated_vault("Personal", "autarky-one").await,
        Err(SecretsError::ReservedVaultRejected(_))
    ));
    for bad_vault in ["-flag", "vault:write", "a,b", "bad name", "bad\nname"] {
        assert!(
            matches!(
                SecretVault::bootstrap_dedicated_vault(bad_vault, "autarky-one").await,
                Err(SecretsError::BootstrapCliFailed(_))
            ),
            "expected vault {bad_vault:?} to be rejected"
        );
    }
}

#[cfg(unix)]
#[test]
fn probe_ssh_agent_at_detects_unix_socket_and_rejects_missing_or_regular_file() {
    let temp = std::env::temp_dir().join(format!("autarky-ssh-probe-{}", now_ms()));
    std::fs::create_dir_all(&temp).expect("create temp dir");
    let sock_path = temp.join("agent.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock_path).expect("bind unix socket");
    let regular_path = temp.join("not-a-socket");
    std::fs::write(&regular_path, b"x").expect("write regular file");
    let missing_path = temp.join("missing.sock");

    assert!(SecretVault::probe_ssh_agent_at(&sock_path).available);
    assert!(!SecretVault::probe_ssh_agent_at(&regular_path).available);
    assert!(!SecretVault::probe_ssh_agent_at(&missing_path).available);
    let _ = SecretVault::probe_ssh_agent();

    drop(listener);
    let _ = std::fs::remove_dir_all(&temp);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires live 1Password desktop SSH agent on host"]
fn probe_ssh_agent_detects_live_macos_1password_socket() {
    let status = SecretVault::probe_ssh_agent();
    assert_eq!(status.platform, "macos");
    assert!(status.socket_path.is_some());
    assert!(
        status.available,
        "expected live 1Password SSH agent socket at {:?}",
        status.socket_path
    );
}

#[tokio::test]
async fn mesh_mutual_auth_pair_ledger_replay_and_halt_under_10ms() {
    let server_id = PeerIdentity::generate();
    let paired_client_id = PeerIdentity::generate();
    let invited_client_id = PeerIdentity::generate();
    let rogue_client_id = PeerIdentity::generate();

    let allowlist = PeerAllowlist::new();
    allowlist.insert(
        paired_client_id.public_key_bytes(),
        SpokeId::parse("node2-mac").expect("spoke"),
    );

    let ledger = PairTokenLedger::new();
    let brain_mesh_addr = MeshBindAddr::parse("100.96.0.2:7421").expect("mesh addr");
    let now = now_ms();
    let invite = ledger.mint(
        brain_mesh_addr,
        server_id.public_key_bytes(),
        DeviceTier::TierBEdgeSbc,
        Duration::from_secs(60),
        now,
    );
    let invite_uri = invite.format();
    let parsed_invite = PairInviteUri::parse(&invite_uri).expect("parse invite");
    assert_eq!(parsed_invite, invite);

    let expired_invite = ledger.mint(
        brain_mesh_addr,
        server_id.public_key_bytes(),
        DeviceTier::TierBEdgeSbc,
        Duration::from_secs(1),
        now.saturating_sub(5_000),
    );

    let latch = KillSwitchLatch::new();
    let server = MeshServer::bind_loopback_for_tests(
        server_id.clone(),
        allowlist,
        ledger,
        latch.clone(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind loopback server");
    let handle = server.spawn().expect("spawn server");
    let addr = handle.local_addr();

    let unknown_err = MeshClient::connect(
        addr,
        rogue_client_id.clone(),
        Some(server_id.public_key_bytes()),
        None,
    )
    .await;
    assert!(unknown_err.is_err());

    let wrong_server_err = MeshClient::connect(
        addr,
        paired_client_id.clone(),
        Some(rogue_client_id.public_key_bytes()),
        None,
    )
    .await;
    assert!(wrong_server_err.is_err());

    let expired_err = MeshClient::connect(
        addr,
        rogue_client_id.clone(),
        Some(server_id.public_key_bytes()),
        Some(expired_invite.token_id),
    )
    .await;
    assert!(expired_err.is_err());

    let mut invited = MeshClient::connect(
        addr,
        invited_client_id,
        Some(server_id.public_key_bytes()),
        Some(invite.token_id.clone()),
    )
    .await
    .expect("invited peer pairs once");
    assert!(invited.ping(7).await.is_ok());

    let replay_err = MeshClient::connect(
        addr,
        rogue_client_id,
        Some(server_id.public_key_bytes()),
        Some(invite.token_id),
    )
    .await;
    assert!(replay_err.is_err());

    let mut paired = MeshClient::connect(
        addr,
        paired_client_id,
        Some(server_id.public_key_bytes()),
        None,
    )
    .await
    .expect("paired peer connects");
    assert_eq!(paired.spoke_id().as_str(), "node2-mac");

    let caps = paired.get_capabilities().await.expect("capabilities");
    assert_eq!(caps.tier, DeviceTier::TierACompute);

    let epoch = paired
        .heartbeat(SpokeId::parse("node2-mac").expect("spoke"), 1_234, false)
        .await
        .expect("heartbeat");
    assert_eq!(epoch, 0);

    let secret_ref = OpSecretRef::parse("op://Autarky/mcu-mesh/token").expect("ref");
    let redactor = SecretRedactor::with_default_blocklist();
    let backend = Arc::new(InMemoryTestBackend::new([("op://Autarky/mcu-mesh/token", "ephemeral-secret")]));
    let vault = SecretVault::open_with_backend("Autarky", redactor, backend).expect("vault");
    let mcu_secret = StaticSecret::random_from_rng(OsRng);
    let target = LeaseTarget::Bootstrap {
        pair_id: "pair-1".to_string(),
        x25519_pubkey: PublicKey::from(&mcu_secret).to_bytes(),
    };
    let lease = vault
        .mint_mcu_lease(&target, &secret_ref, LeaseTtl::try_new(Duration::from_secs(60)).expect("ttl"))
        .await
        .expect("mint lease");
    let mut over_window = lease.clone();
    over_window.expires_at_ms = u64::MAX;
    assert!(!paired.deliver_mcu_lease(over_window).await.expect("reject over-window lease"));
    assert!(paired.deliver_mcu_lease(lease).await.expect("deliver lease"));

    assert!(!latch.is_halted());
    let halt_start = Instant::now();
    let halt_state = paired
        .halt_immediate(HaltSource::VoiceCommand, 1)
        .await
        .expect("halt immediate");
    let halt_elapsed = halt_start.elapsed();
    assert!(halt_state.halted);
    assert_eq!(halt_state.source, Some(HaltSource::VoiceCommand));
    assert!(latch.is_halted());
    assert!(
        halt_elapsed < Duration::from_millis(10),
        "halt propagation took {halt_elapsed:?}, expected <10ms"
    );

    handle.shutdown();
}

#[tokio::test]
async fn route_prober_selects_reachable_local_endpoint() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind listener");
    let port = listener.local_addr().expect("local addr").port();

    let route = probe_route_candidates(
        Some(("127.0.0.1", port)),
        None,
        None,
        RoutePolicy::Automatic {
            prefer: RoutePreference::LocalFirst,
        },
        DeviceTier::TierACompute,
        Duration::from_millis(250),
    )
    .await;

    assert!(matches!(route, ResolvedRoute::LocalMdns { .. }));
    drop(listener);
}

#[test]
fn mcu_bridge_scans_usb_ports_and_frames_json_lines() {
    let temp = std::env::temp_dir().join(format!("autarky-mcu-scan-{}", now_ms()));
    std::fs::create_dir_all(&temp).expect("create temp dir");
    std::fs::write(temp.join("cu.usbserial-1410"), b"").expect("write usbserial");
    std::fs::write(temp.join("ttyACM0"), b"").expect("write ttyACM0");
    std::fs::write(temp.join("random-file"), b"").expect("write random");

    let ports = McuBridge::scan_usb_serial_dir(&temp);
    let _ = std::fs::remove_dir_all(&temp);

    assert_eq!(ports.len(), 2);
    assert_eq!(ports[0].label, "cu.usbserial-1410");
    assert_eq!(ports[0].transport, McuTransport::UsbSerial);
    assert_eq!(ports[1].label, "ttyACM0");

    let line = McuBridge::encode_command_line(&McuCommand::SetPin { pin: 13, high: true })
        .expect("encode command");
    assert!(line.ends_with('\n'));

    let telemetry = McuBridge::decode_telemetry_line(r#"{"event":"pin_state","pin":13,"high":true}"#)
        .expect("decode telemetry");
    assert_eq!(telemetry, McuTelemetry::PinState { pin: 13, high: true });

    let huge = format!("{{\"event\":\"fault\",\"reason\":\"{}\"}}", "a".repeat(MAX_MCU_FRAME_BYTES));
    assert!(McuBridge::decode_telemetry_line(&huge).is_err());
}

#[cfg(unix)]
#[test]
fn peer_identity_and_allowlist_persist_with_0600_mode() {
    use std::os::unix::fs::PermissionsExt;

    let mut nonce = [0u8; 4];
    OsRng.fill_bytes(&mut nonce);
    let temp = std::env::temp_dir().join(format!(
        "autarky-mesh-persist-{}-{:08x}",
        std::process::id(),
        u32::from_le_bytes(nonce)
    ));
    let _ = std::fs::remove_dir_all(&temp);

    let id_path = temp.join("identity.seed");
    let allowlist_path = temp.join("allowlist.json");

    let first = PeerIdentity::load_or_generate(&id_path).expect("generate identity");
    let reloaded = PeerIdentity::load_or_generate(&id_path).expect("reload identity");
    assert_eq!(first.public_key_bytes(), reloaded.public_key_bytes());

    let id_mode = std::fs::metadata(&id_path)
        .expect("identity meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(id_mode, 0o600);

    let allowlist = PeerAllowlist::load_or_empty(&allowlist_path).expect("empty allowlist");
    let spoke_id = SpokeId::parse("pi-lab").expect("spoke id");
    allowlist.insert(first.public_key_bytes(), spoke_id.clone());
    allowlist.save_atomic(&allowlist_path).expect("save allowlist");

    let allow_mode = std::fs::metadata(&allowlist_path)
        .expect("allowlist meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(allow_mode, 0o600);

    let reloaded_allowlist =
        PeerAllowlist::load_or_empty(&allowlist_path).expect("reload allowlist");
    assert_eq!(
        reloaded_allowlist.lookup(&first.public_key_bytes()),
        Some(spoke_id)
    );

    let _ = std::fs::remove_dir_all(&temp);
}

#[tokio::test]
async fn mesh_pair_with_invite_events_and_brain_halt_broadcast_under_10ms() {
    let brain_id = PeerIdentity::generate();
    let spoke_id_keys = PeerIdentity::generate();
    let allowlist = PeerAllowlist::new();
    let ledger = PairTokenLedger::new();
    let brain_mesh_addr = MeshBindAddr::parse("100.96.0.2:7421").expect("mesh addr");
    let invite = ledger.mint(
        brain_mesh_addr,
        brain_id.public_key_bytes(),
        DeviceTier::TierBEdgeSbc,
        Duration::from_secs(60),
        now_ms(),
    );

    let latch = KillSwitchLatch::new();
    let server = MeshServer::bind_loopback_for_tests(
        brain_id.clone(),
        allowlist.clone(),
        ledger.clone(),
        latch,
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind server");
    let handle = server.spawn().expect("spawn server");
    let mut events = handle.subscribe_events();

    let requested_spoke = SpokeId::parse("pi-kitchen").expect("spoke id");
    let (mut client, verified_brain_pub) = MeshClient::pair_with_invite_at(
        &invite,
        &spoke_id_keys,
        requested_spoke.clone(),
        handle.local_addr(),
    )
    .await
    .expect("pair with invite");

    assert_eq!(verified_brain_pub, brain_id.public_key_bytes());
    assert_eq!(client.spoke_id(), &requested_spoke);
    assert_eq!(
        allowlist.lookup(&spoke_id_keys.public_key_bytes()),
        Some(requested_spoke.clone())
    );

    let paired_event = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("paired event timeout")
        .expect("paired event recv");
    assert_eq!(
        paired_event,
        MeshEvent::PeerPaired {
            spoke_id: requested_spoke.clone(),
            pubkey: spoke_id_keys.public_key_bytes(),
            tier: DeviceTier::TierBEdgeSbc,
            peer_mesh_ip: None,
        }
    );
    let consumed = ledger
        .consumed_record(&invite.token_id)
        .expect("consumed token must retain metadata");
    assert_eq!(consumed.1, spoke_id_keys.public_key_bytes());
    assert!(consumed.0 > 0);

    client
        .send_heartbeat(requested_spoke.clone(), 4_200, false)
        .await
        .expect("send heartbeat");
    let hb_event = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("heartbeat event timeout")
        .expect("heartbeat event recv");
    assert_eq!(
        hb_event,
        MeshEvent::Heartbeat {
            spoke_id: requested_spoke,
            uptime_ms: 4_200,
            halted: false,
        }
    );

    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), client.recv_frame())
            .await
            .expect("hb ack timeout")
            .expect("hb ack"),
        MeshClientFrame::HeartbeatAck { server_epoch: 0 }
    ));

    let spoofed_spoke = SpokeId::parse("spoke-impostor").expect("spoofed spoke");
    let spoof_err = client
        .heartbeat(spoofed_spoke, 5_000, false)
        .await
        .expect_err("spoofed heartbeat must be rejected");
    assert!(
        matches!(spoof_err, MeshError::RemoteError(_)),
        "expected RemoteError, got {spoof_err:?}"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), events.recv())
            .await
            .is_err(),
        "spoofed heartbeat must not emit MeshEvent::Heartbeat"
    );

    let t0 = Instant::now();
    let receivers = handle.broadcast_halt(HaltSource::BrainBroadcast, 9);
    assert_eq!(receivers, 1);
    let halt_frame = tokio::time::timeout(Duration::from_secs(2), client.recv_frame())
        .await
        .expect("halt frame timeout")
        .expect("halt frame");
    let elapsed = t0.elapsed();
    assert_eq!(
        halt_frame,
        MeshClientFrame::HaltImmediate {
            source: HaltSource::BrainBroadcast,
            epoch: 9,
        }
    );
    assert!(
        elapsed < Duration::from_millis(10),
        "brain->spoke halt broadcast took {elapsed:?}, expected <10ms"
    );

    handle.shutdown();
}

#[tokio::test]
async fn mesh_disconnect_event_refcounts_and_enrolled_reconnect() {
    let brain_id = PeerIdentity::generate();
    let spoke_keys = PeerIdentity::generate();
    let allowlist = PeerAllowlist::new();
    let ledger = PairTokenLedger::new();
    let brain_mesh_addr = MeshBindAddr::parse("100.96.0.2:7421").expect("mesh addr");
    let invite = ledger.mint(
        brain_mesh_addr,
        brain_id.public_key_bytes(),
        DeviceTier::TierBEdgeSbc,
        Duration::from_secs(60),
        now_ms(),
    );

    let server = MeshServer::bind_loopback_for_tests(
        brain_id.clone(),
        allowlist,
        ledger,
        KillSwitchLatch::new(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind server");
    let handle = server.spawn().expect("spawn server");
    let mut events = handle.subscribe_events();
    let spoke_id = SpokeId::parse("edge-reconnect-1").expect("spoke id");

    let (client_one, _) = MeshClient::pair_with_invite_at(
        &invite,
        &spoke_keys,
        spoke_id.clone(),
        handle.local_addr(),
    )
    .await
    .expect("initial pair");

    let paired_ev = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("paired timeout")
        .expect("paired recv");
    assert_eq!(
        paired_ev,
        MeshEvent::PeerPaired {
            spoke_id: spoke_id.clone(),
            pubkey: spoke_keys.public_key_bytes(),
            tier: DeviceTier::TierBEdgeSbc,
            peer_mesh_ip: None,
        }
    );

    drop(client_one);

    let disc_ev = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("disconnect timeout")
        .expect("disconnect recv");
    assert_eq!(
        disc_ev,
        MeshEvent::PeerDisconnected {
            spoke_id: spoke_id.clone(),
        }
    );

    let mut enrolled_a = MeshClient::connect_enrolled_at(
        handle.local_addr(),
        brain_id.public_key_bytes(),
        &spoke_keys,
        spoke_id.clone(),
    )
    .await
    .expect("reconnect without invite token");

    let conn_ev = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("connected timeout")
        .expect("connected recv");
    assert_eq!(
        conn_ev,
        MeshEvent::PeerConnected {
            spoke_id: spoke_id.clone(),
            peer_mesh_ip: None,
        }
    );

    let epoch = enrolled_a
        .heartbeat(spoke_id.clone(), 500, false)
        .await
        .expect("heartbeat after reconnect");
    assert_eq!(epoch, 0);
    let hb_ev = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("hb timeout")
        .expect("hb recv");
    assert_eq!(
        hb_ev,
        MeshEvent::Heartbeat {
            spoke_id: spoke_id.clone(),
            uptime_ms: 500,
            halted: false,
        }
    );

    let enrolled_b = MeshClient::connect_enrolled_at(
        handle.local_addr(),
        brain_id.public_key_bytes(),
        &spoke_keys,
        spoke_id.clone(),
    )
    .await
    .expect("second concurrent enrolled connection");

    drop(enrolled_a);
    assert!(
        tokio::time::timeout(Duration::from_millis(80), events.recv())
            .await
            .is_err(),
        "closing one of two active connections must not emit PeerDisconnected or duplicate PeerConnected"
    );

    drop(enrolled_b);
    let final_disc = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("final disconnect timeout")
        .expect("final disconnect recv");
    assert_eq!(final_disc, MeshEvent::PeerDisconnected { spoke_id });

    handle.shutdown();
}

#[tokio::test]
async fn connect_enrolled_rejects_unenrolled_peer() {
    let brain_id = PeerIdentity::generate();
    let unenrolled_keys = PeerIdentity::generate();
    let server = MeshServer::bind_loopback_for_tests(
        brain_id.clone(),
        PeerAllowlist::new(),
        PairTokenLedger::new(),
        KillSwitchLatch::new(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind server");
    let handle = server.spawn().expect("spawn server");

    let err = MeshClient::connect_enrolled_at(
        handle.local_addr(),
        brain_id.public_key_bytes(),
        &unenrolled_keys,
        SpokeId::parse("rogue-spoke").expect("spoke id"),
    )
    .await;
    handle.shutdown();

    match err {
        Err(MeshError::AuthFailed(_)) => {}
        Err(other) => panic!("expected AuthFailed for unenrolled peer, got {other:?}"),
        Ok(_) => panic!("expected unenrolled peer to be rejected"),
    }
}

#[tokio::test]
async fn mesh_pair_with_invite_rejects_mitm_server_pubkey() {
    let real_brain = PeerIdentity::generate();
    let mitm_server = PeerIdentity::generate();
    let spoke_keys = PeerIdentity::generate();
    let ledger = PairTokenLedger::new();
    let brain_mesh_addr = MeshBindAddr::parse("100.96.0.2:7421").expect("mesh addr");
    let invite = ledger.mint(
        brain_mesh_addr,
        real_brain.public_key_bytes(),
        DeviceTier::TierBEdgeSbc,
        Duration::from_secs(60),
        now_ms(),
    );

    let server = MeshServer::bind_loopback_for_tests(
        mitm_server,
        PeerAllowlist::new(),
        ledger,
        KillSwitchLatch::new(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind mitm server");
    let handle = server.spawn().expect("spawn mitm server");

    let err = MeshClient::pair_with_invite_at(
        &invite,
        &spoke_keys,
        SpokeId::parse("pi-victim").expect("spoke id"),
        handle.local_addr(),
    )
    .await;
    handle.shutdown();

    match err {
        Err(MeshError::AuthFailed("server public key mismatch")) => {}
        Err(other) => panic!("expected server public key mismatch, got {other:?}"),
        Ok(_) => panic!("expected MITM server handshake to be rejected"),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn op_cli_backend_clears_env_passes_token_scrubs_stderr_and_checks_health() {
    use std::os::unix::fs::PermissionsExt;

    let mut nonce = [0u8; 4];
    OsRng.fill_bytes(&mut nonce);
    let dir = std::env::temp_dir().join(format!(
        "autarky-op-cli-mock-{}-{:08x}",
        std::process::id(),
        u32::from_le_bytes(nonce)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let script_path = dir.join("mock-op");
    let script = r#"#!/bin/sh
if [ -n "${AUTARKY_SHOULD_NOT_LEAK:-}" ]; then
  echo "parent env leaked" >&2
  exit 99
fi
if [ -z "${OP_SERVICE_ACCOUNT_TOKEN:-}" ]; then
  echo "missing token" >&2
  exit 98
fi
if [ "$1" = "whoami" ] && [ "$2" = "--format" ] && [ "$3" = "json" ]; then
  if [ "$OP_SERVICE_ACCOUNT_TOKEN" = "good-sa-token-xyz" ]; then
    printf '{"account_uuid":"test"}\n'
    exit 0
  fi
  echo "auth failed for $OP_SERVICE_ACCOUNT_TOKEN" >&2
  exit 1
fi
if [ "$1" = "read" ] && [ "$2" = "--no-newline" ]; then
  if [ "$3" = "op://Autarky/app/api_key" ] && [ "$OP_SERVICE_ACCOUNT_TOKEN" = "good-sa-token-xyz" ]; then
    printf 'resolved-secret-value-123'
    exit 0
  fi
  echo "denied using token=$OP_SERVICE_ACCOUNT_TOKEN" >&2
  exit 1
fi
echo "unexpected args: $@" >&2
exit 2
"#;
    std::fs::write(&script_path, script).expect("write mock op");
    let mut perms = std::fs::metadata(&script_path).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).expect("chmod mock op");

    std::env::set_var("AUTARKY_SHOULD_NOT_LEAK", "must-not-appear");

    let redactor = SecretRedactor::with_default_blocklist();
    let good_backend = OpCliSecretBackend::from_service_account_token(
        Zeroizing::new("good-sa-token-xyz".to_string()),
        redactor.clone(),
    )
    .with_binary_and_timeout(&script_path, Duration::from_secs(5));

    assert!(good_backend.health_check().await.expect("health ok"));
    let secret_ref = OpSecretRef::parse("op://Autarky/app/api_key").expect("valid ref");
    let vault = SecretVault::open_with_backend("Autarky", redactor.clone(), Arc::new(good_backend))
        .expect("open vault");
    let binding = EnvBinding::new("INJECTED_KEY", secret_ref.clone()).expect("valid env binding");
    assert_eq!(binding.key(), "INJECTED_KEY");
    assert_eq!(binding.secret_ref(), &secret_ref);

    let cmd = CommandSpec::new("sh", ["-c", "printf 'val=%s' \"$INJECTED_KEY\""]);
    let out = vault
        .spawn_with_env(&[binding], &cmd)
        .await
        .expect("spawn with op cli");
    assert!(out.success);
    assert_eq!(out.stdout.as_str(), "val=[REDACTED]");

    let bad_token = "bad-sa-token-secret-999";
    let bad_backend = OpCliSecretBackend::from_service_account_token(
        Zeroizing::new(bad_token.to_string()),
        redactor,
    )
    .with_binary_and_timeout(&script_path, Duration::from_secs(5));

    assert!(!bad_backend.health_check().await.expect("health false"));
    let err = bad_backend
        .resolve_all(std::slice::from_ref(&secret_ref))
        .await
        .expect_err("bad token must fail");
    let err_msg = err.to_string();
    assert!(err_msg.contains("[REDACTED]"), "expected redaction in {err_msg}");
    assert!(!err_msg.contains(bad_token), "token leaked in {err_msg}");

    std::env::remove_var("AUTARKY_SHOULD_NOT_LEAK");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn mesh_server_idle_timeout_disconnects_silent_peer() {
    let brain_id = PeerIdentity::generate();
    let spoke_keys = PeerIdentity::generate();
    let allowlist = PeerAllowlist::new();
    let spoke_id = SpokeId::parse("silent-edge-1").expect("spoke id");
    allowlist.insert(spoke_keys.public_key_bytes(), spoke_id.clone());

    let server = MeshServer::bind_loopback_with_idle_timeout_for_tests(
        brain_id.clone(),
        allowlist,
        PairTokenLedger::new(),
        KillSwitchLatch::new(),
        DeviceTier::TierBEdgeSbc,
        Duration::from_millis(150),
    )
    .await
    .expect("bind idle-timeout server");
    let handle = server.spawn().expect("spawn server");
    let mut events = handle.subscribe_events();

    let mut client = MeshClient::connect_enrolled_at(
        handle.local_addr(),
        brain_id.public_key_bytes(),
        &spoke_keys,
        spoke_id.clone(),
    )
    .await
    .expect("connect enrolled peer");

    let conn_ev = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("connected timeout")
        .expect("connected recv");
    assert_eq!(
        conn_ev,
        MeshEvent::PeerConnected {
            spoke_id: spoke_id.clone(),
            peer_mesh_ip: None,
        }
    );

    tokio::time::sleep(Duration::from_millis(90)).await;
    let _ = client
        .heartbeat(spoke_id.clone(), 90, false)
        .await
        .expect("heartbeat resets idle timer");
    let hb_ev = tokio::time::timeout(Duration::from_secs(1), events.recv())
        .await
        .expect("hb timeout")
        .expect("hb recv");
    assert!(matches!(hb_ev, MeshEvent::Heartbeat { .. }));

    let silent_start = Instant::now();
    let disc_ev = tokio::time::timeout(Duration::from_millis(500), events.recv())
        .await
        .expect("silent peer must emit PeerDisconnected within 500ms")
        .expect("disconnect recv");
    let elapsed = silent_start.elapsed();
    assert_eq!(disc_ev, MeshEvent::PeerDisconnected { spoke_id });
    assert!(
        elapsed < Duration::from_millis(500),
        "idle disconnect took {elapsed:?}"
    );

    drop(client);
    handle.shutdown();
}

#[tokio::test]
async fn mesh_dispatch_runs_parallel_across_spokes_cancels_and_fails_on_disconnect() {
    let brain_id = PeerIdentity::generate();
    let spoke_a_keys = PeerIdentity::generate();
    let spoke_b_keys = PeerIdentity::generate();
    let spoke_a = SpokeId::parse("node1-mac").expect("spoke a");
    let spoke_b = SpokeId::parse("node2-mac").expect("spoke b");
    let allowlist = PeerAllowlist::new();
    allowlist.insert(spoke_a_keys.public_key_bytes(), spoke_a.clone());
    allowlist.insert(spoke_b_keys.public_key_bytes(), spoke_b.clone());

    let ledger = PairTokenLedger::new();
    let studio_fleet = FleetId::parse("studio").expect("fleet id");
    let invite = ledger.mint_for_fleet(
        MeshBindAddr::parse("100.96.0.2:7421").expect("mesh addr"),
        brain_id.public_key_bytes(),
        DeviceTier::TierACompute,
        Duration::from_secs(60),
        now_ms(),
        Some(studio_fleet.clone()),
    );
    assert_eq!(invite.fleet, Some(studio_fleet));

    let server = MeshServer::bind_loopback_for_tests(
        brain_id.clone(),
        allowlist,
        ledger,
        KillSwitchLatch::new(),
        DeviceTier::TierACompute,
    )
    .await
    .expect("bind server");
    let handle = Arc::new(server.spawn().expect("spawn server"));

    let client_a = MeshClient::connect_enrolled_at(
        handle.local_addr(),
        brain_id.public_key_bytes(),
        &spoke_a_keys,
        spoke_a.clone(),
    )
    .await
    .expect("connect spoke a");
    let mut client_b = MeshClient::connect_enrolled_at(
        handle.local_addr(),
        brain_id.public_key_bytes(),
        &spoke_b_keys,
        spoke_b.clone(),
    )
    .await
    .expect("connect spoke b");

    let wait_deadline = Instant::now() + Duration::from_secs(2);
    while !(handle.is_peer_connected(&spoke_a) && handle.is_peer_connected(&spoke_b)) {
        assert!(Instant::now() < wait_deadline, "peers did not register");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let (mut reader_a, tx_a) = client_a.split();
    let (progress_tx_a, mut progress_rx_a) = tokio::sync::mpsc::channel(8);
    let handle_a = Arc::clone(&handle);
    let spoke_a_clone = spoke_a.clone();
    let dispatch_a = tokio::spawn(async move {
        handle_a
            .dispatch_task(
                &spoke_a_clone,
                TaskId(101),
                RemoteTaskRequest::ExecuteIntent {
                    intent: FleetIntent::CheckTests,
                    instruction: "slow task".to_string(),
                },
                Some(progress_tx_a),
                Duration::from_secs(5),
            )
            .await
    });

    let handle_b = Arc::clone(&handle);
    let spoke_b_clone = spoke_b.clone();
    let dispatch_b = tokio::spawn(async move {
        handle_b
            .dispatch_task(
                &spoke_b_clone,
                TaskId(202),
                RemoteTaskRequest::ExecuteIntent {
                    intent: FleetIntent::InspectLogs,
                    instruction: "fast task".to_string(),
                },
                None,
                Duration::from_secs(5),
            )
            .await
    });

    let frame_a = tokio::time::timeout(Duration::from_secs(2), reader_a.recv_frame())
        .await
        .expect("spoke a recv timeout")
        .expect("spoke a recv");
    assert!(matches!(
        frame_a,
        MeshClientFrame::TaskDispatch {
            task_id: TaskId(101),
            ..
        }
    ));
    tx_a.send_task_progress(TaskId(101), RemoteTaskProgress::Started)
        .await
        .expect("send progress");

    let frame_b = tokio::time::timeout(Duration::from_secs(2), client_b.recv_frame())
        .await
        .expect("spoke b recv timeout")
        .expect("spoke b recv");
    assert!(matches!(
        frame_b,
        MeshClientFrame::TaskDispatch {
            task_id: TaskId(202),
            ..
        }
    ));

    client_b
        .send_task_result(
            TaskId(202),
            RemoteTaskOutcome::Summary {
                text: "fast ok".to_string(),
                latency_ms: 12,
            },
        )
        .await
        .expect("spoke b send result");

    let outcome_b = tokio::time::timeout(Duration::from_secs(1), dispatch_b)
        .await
        .expect("dispatch b must finish while a is blocked")
        .expect("join b")
        .expect("outcome b ok");
    assert_eq!(
        outcome_b,
        RemoteTaskOutcome::Summary {
            text: "fast ok".to_string(),
            latency_ms: 12,
        }
    );

    let progress = tokio::time::timeout(Duration::from_secs(1), progress_rx_a.recv())
        .await
        .expect("progress recv timeout")
        .expect("progress item");
    assert_eq!(progress, RemoteTaskProgress::Started);

    assert!(handle.cancel_task(&spoke_a, TaskId(101), "operator cancelled"));
    let cancel_frame = tokio::time::timeout(Duration::from_secs(1), reader_a.recv_frame())
        .await
        .expect("cancel recv timeout")
        .expect("cancel frame");
    assert_eq!(
        cancel_frame,
        MeshClientFrame::TaskCancel {
            task_id: TaskId(101),
            reason: "operator cancelled".to_string(),
        }
    );

    tx_a.send_task_result(TaskId(101), RemoteTaskOutcome::Cancelled)
        .await
        .expect("send cancelled result");
    let outcome_a = dispatch_a
        .await
        .expect("join a")
        .expect("outcome a ok");
    assert_eq!(outcome_a, RemoteTaskOutcome::Cancelled);

    let oversized_err = client_b
        .send_task_result(
            TaskId(999),
            RemoteTaskOutcome::ScreenCaptured {
                app_name: "Ghostty".to_string(),
                bundle_id: None,
                window_title: "term".to_string(),
                width: 960,
                height: 540,
                jpeg_bytes: vec![0u8; MAX_SCREEN_FRAME_WIRE_BYTES + 1],
                frame_sha256: [0u8; 32],
                captured_at_ms: 1,
            },
        )
        .await
        .expect_err("oversized frame must be rejected");
    assert!(matches!(oversized_err, MeshError::FrameTooLarge { .. }));

    let handle_disc = Arc::clone(&handle);
    let spoke_b_disc = spoke_b.clone();
    let disc_start = Instant::now();
    let dispatch_disc = tokio::spawn(async move {
        handle_disc
            .dispatch_task(
                &spoke_b_disc,
                TaskId(303),
                RemoteTaskRequest::CaptureScreenForTriage {
                    state_prefix: "test".to_string(),
                },
                None,
                Duration::from_secs(10),
            )
            .await
    });
    let frame_disc = tokio::time::timeout(Duration::from_secs(2), client_b.recv_frame())
        .await
        .expect("disc frame timeout")
        .expect("disc frame");
    assert!(matches!(
        frame_disc,
        MeshClientFrame::TaskDispatch {
            task_id: TaskId(303),
            ..
        }
    ));
    drop(client_b);
    let disc_err = tokio::time::timeout(Duration::from_secs(1), dispatch_disc)
        .await
        .expect("disconnect must fail dispatch immediately")
        .expect("join disc")
        .expect_err("expected PeerDisconnected");
    assert!(disc_start.elapsed() < Duration::from_secs(2));
    assert!(matches!(disc_err, MeshError::PeerDisconnected(ref id) if id == &spoke_b));

    let mut reconnected = MeshClient::connect_enrolled_at(
        handle.local_addr(),
        brain_id.public_key_bytes(),
        &spoke_a_keys,
        spoke_a.clone(),
    )
    .await
    .expect("reconnect spoke a");
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(reader_a);
    drop(tx_a);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        handle.is_peer_connected(&spoke_a),
        "dropping old socket must not evict newer reconnected socket"
    );

    let handle_reconn = Arc::clone(&handle);
    let spoke_a_reconn = spoke_a.clone();
    let dispatch_reconn = tokio::spawn(async move {
        handle_reconn
            .dispatch_task(
                &spoke_a_reconn,
                TaskId(404),
                RemoteTaskRequest::ExecuteIntent {
                    intent: FleetIntent::StatusSummary,
                    instruction: "after reconnect".to_string(),
                },
                None,
                Duration::from_secs(2),
            )
            .await
    });
    let reconn_frame = tokio::time::timeout(Duration::from_secs(1), reconnected.recv_frame())
        .await
        .expect("reconnected recv timeout")
        .expect("reconnected frame");
    assert!(matches!(
        reconn_frame,
        MeshClientFrame::TaskDispatch {
            task_id: TaskId(404),
            ..
        }
    ));
    reconnected
        .send_task_result(
            TaskId(404),
            RemoteTaskOutcome::Summary {
                text: "reconnected ok".to_string(),
                latency_ms: 5,
            },
        )
        .await
        .expect("send reconnected result");
    let reconn_outcome = dispatch_reconn
        .await
        .expect("join reconn")
        .expect("reconn outcome ok");
    assert_eq!(
        reconn_outcome,
        RemoteTaskOutcome::Summary {
            text: "reconnected ok".to_string(),
            latency_ms: 5,
        }
    );

    drop(reconnected);
    if let Ok(owned) = Arc::try_unwrap(handle) {
        owned.shutdown();
    }
}
