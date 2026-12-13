use super::*;
use opencrab_process_supervisor::{ChildSpawner, SupervisedChild};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

struct RecoveryFactory {
    observation: opencrab_process_supervisor::lifecycle::ProcessObservation,
    reaped: Arc<AtomicUsize>,
    cleaned: Arc<AtomicUsize>,
    exit: Arc<Notify>,
    kills: Arc<AtomicUsize>,
}
impl SpawnerFactory for RecoveryFactory {
    fn observe_process(
        &self,
        _: &InstanceRow,
    ) -> Result<opencrab_process_supervisor::lifecycle::ProcessObservation> {
        Ok(self.observation)
    }
    fn reap_stale(&self, _: &InstanceRow) -> Result<()> {
        self.reaped.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn cleanup_artifacts(&self, _: &InstanceRow) -> Result<()> {
        self.cleaned.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn adopted_child(&self, _: &InstanceRow) -> Result<Option<Box<dyn SupervisedChild>>> {
        Ok(Some(Box::new(FakeChild {
            exit: self.exit.clone(),
            kills: self.kills.clone(),
        })))
    }
    fn for_instance(
        &self,
        _: &InstanceRow,
        _: zeroize::Zeroizing<Vec<u8>>,
        _: &str,
    ) -> Result<Arc<dyn ChildSpawner>> {
        anyhow::bail!("spawn not expected during startup matrix")
    }
}

struct FakeChild {
    exit: Arc<Notify>,
    kills: Arc<AtomicUsize>,
}
#[async_trait]
impl SupervisedChild for FakeChild {
    async fn wait_exit(&mut self) -> String {
        self.exit.notified().await;
        "crash".into()
    }
    async fn kill(&mut self) {
        self.kills.fetch_add(1, Ordering::SeqCst);
    }
    fn pid(&self) -> Option<u32> {
        Some(4242)
    }
}

struct FakeSpawner {
    target: String,
    started: Arc<AtomicUsize>,
    exit: Arc<Notify>,
    kills: Arc<AtomicUsize>,
}
#[async_trait]
impl ChildSpawner for FakeSpawner {
    async fn spawn(&self) -> std::io::Result<Box<dyn SupervisedChild>> {
        self.started.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeChild {
            exit: self.exit.clone(),
            kills: self.kills.clone(),
        }))
    }
    fn target_id(&self) -> &str {
        &self.target
    }
    fn service_name(&self) -> &str {
        "nostr-adapter"
    }
}

struct FakeFactory {
    started: Arc<AtomicUsize>,
    exit: Arc<Notify>,
    kills: Arc<AtomicUsize>,
}
impl SpawnerFactory for FakeFactory {
    fn for_instance(
        &self,
        row: &InstanceRow,
        credential: zeroize::Zeroizing<Vec<u8>>,
        _: &str,
    ) -> Result<Arc<dyn ChildSpawner>> {
        assert_eq!(&*credential, b"token-secret");
        Ok(Arc::new(FakeSpawner {
            target: row.instance_id.clone(),
            started: self.started.clone(),
            exit: self.exit.clone(),
            kills: self.kills.clone(),
        }))
    }
}

fn daemon(
    enabled: bool,
) -> (
    tempfile::TempDir,
    NostrDaemon<FakeFactory>,
    Arc<AtomicUsize>,
    Arc<Notify>,
) {
    let temp = tempfile::tempdir().unwrap();
    let store = NostrStore::open(&temp.path().join("owner.db")).unwrap();
    store
        .upsert_desired(
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "agent",
            "e30=",
            &["opaque-address".into()],
            "token-secret",
            enabled,
            &[9; 32],
        )
        .unwrap();
    let started = Arc::new(AtomicUsize::new(0));
    let exit = Arc::new(Notify::new());
    let factory = Arc::new(FakeFactory {
        started: started.clone(),
        exit: exit.clone(),
        kills: Arc::new(AtomicUsize::new(0)),
    });
    (
        temp,
        NostrDaemon::new(store, [9; 32], factory).unwrap(),
        started,
        exit,
    )
}

#[tokio::test]
async fn s5_nostr_daemon_runs_and_crash_state_persists_while_server_is_stopped() {
    let (_temp, daemon, started, exit) = daemon(true);
    daemon.reconcile_once().await.unwrap();
    for _ in 0..100 {
        if started.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(started.load(Ordering::SeqCst), 1);
    let store = daemon.store();
    let ready = store
        .lock()
        .unwrap()
        .get("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa")
        .unwrap()
        .unwrap();
    assert_eq!(
        ready.lifecycle_state,
        opencrab_process_supervisor::lifecycle::LifecycleState::Ready
    );
    let nonce = ready.process_nonce.clone().unwrap();
    assert!(daemon
        .confirm_child_ready(&ready.instance_id, ready.desired_generation, 4242, &nonce)
        .unwrap());
    exit.notify_one();
    for _ in 0..100 {
        if store
            .lock()
            .unwrap()
            .get(&ready.instance_id)
            .unwrap()
            .unwrap()
            .lifecycle_state
            == opencrab_process_supervisor::lifecycle::LifecycleState::Error
        {
            break;
        }
        tokio::task::yield_now().await;
    }
    let crashed = store
        .lock()
        .unwrap()
        .get(&ready.instance_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        crashed.lifecycle_state,
        opencrab_process_supervisor::lifecycle::LifecycleState::Error
    );
    assert_eq!(
        started.load(Ordering::SeqCst),
        1,
        "durable daemon, not utility, owns retry"
    );
    tokio::time::sleep(std::time::Duration::from_millis(1_050)).await;
    daemon.reconcile_once().await.unwrap();
    assert_eq!(
        daemon
            .store()
            .lock()
            .unwrap()
            .get(&ready.instance_id)
            .unwrap()
            .unwrap()
            .lifecycle_state,
        opencrab_process_supervisor::lifecycle::LifecycleState::Pending
    );
    daemon.reconcile_once().await.unwrap();
    for _ in 0..100 {
        if started.load(Ordering::SeqCst) == 2 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(started.load(Ordering::SeqCst), 2);
    daemon.shutdown().await;
}

#[tokio::test]
async fn s5_nostr_restart_starts_persisted_ready_child_while_server_is_stopped() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("owner.db");
    let store = NostrStore::open(&path).unwrap();
    let generation = store
        .upsert_desired(
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "agent",
            "e30=",
            &["opaque-address".into()],
            "token-secret",
            true,
            &[9; 32],
        )
        .unwrap();
    assert!(store
        .mark_provisioning("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", generation)
        .unwrap());
    assert!(store
        .mark_verified("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", generation, true)
        .unwrap());
    drop(store);

    let started = Arc::new(AtomicUsize::new(0));
    let daemon = NostrDaemon::new(
        NostrStore::open(&path).unwrap(),
        [9; 32],
        Arc::new(FakeFactory {
            started: started.clone(),
            exit: Arc::new(Notify::new()),
            kills: Arc::new(AtomicUsize::new(0)),
        }),
    )
    .unwrap();
    daemon.reconcile_once().await.unwrap();
    for _ in 0..100 {
        if started.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(started.load(Ordering::SeqCst), 1);
    daemon.shutdown().await;
}

#[tokio::test]
async fn s5_nostr_disabled_and_nonready_instances_never_spawn() {
    let (_temp, daemon, started, _) = daemon(false);
    daemon.reconcile_once().await.unwrap();
    tokio::task::yield_now().await;
    assert_eq!(started.load(Ordering::SeqCst), 0);
    let row = daemon
        .store()
        .lock()
        .unwrap()
        .get("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa")
        .unwrap()
        .unwrap();
    assert_eq!(
        row.lifecycle_state,
        opencrab_process_supervisor::lifecycle::LifecycleState::Disabled
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn s5_nostr_daemon_startup_recovery_matrix_uses_process_observations() {
    use opencrab_process_supervisor::lifecycle::{LifecycleState, ProcessObservation};
    for state in [
        LifecycleState::Disabled,
        LifecycleState::Pending,
        LifecycleState::Provisioning,
        LifecycleState::Ready,
        LifecycleState::Running,
        LifecycleState::Error,
    ] {
        let temp = tempfile::tempdir().unwrap();
        let store = NostrStore::open(&temp.path().join("owner.db")).unwrap();
        let enabled = state != LifecycleState::Disabled;
        let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let generation = store
            .upsert_desired(id, "agent", "e30=", &[], "token", enabled, &[9; 32])
            .unwrap();
        if !matches!(state, LifecycleState::Pending) {
            store.mark_provisioning(id, generation).unwrap();
        }
        if matches!(
            state,
            LifecycleState::Disabled
                | LifecycleState::Ready
                | LifecycleState::Running
                | LifecycleState::Error
        ) {
            store.mark_verified(id, generation, enabled).unwrap();
        }
        if matches!(state, LifecycleState::Running) {
            store.record_started(id, generation, 4242, "nonce").unwrap();
            store.mark_running(id, generation, 4242, "nonce").unwrap();
        }
        if matches!(state, LifecycleState::Error) {
            store
                .mark_error(
                    id,
                    generation,
                    "failed",
                    chrono::Utc::now().timestamp_millis() + 60_000,
                )
                .unwrap();
        }
        let reaped = Arc::new(AtomicUsize::new(0));
        let cleaned = Arc::new(AtomicUsize::new(0));
        let daemon = NostrDaemon::new(
            store,
            [9; 32],
            Arc::new(RecoveryFactory {
                observation: if state == LifecycleState::Running {
                    ProcessObservation::ExactLive
                } else {
                    ProcessObservation::Missing
                },
                reaped: reaped.clone(),
                cleaned: cleaned.clone(),
                exit: Arc::new(Notify::new()),
                kills: Arc::new(AtomicUsize::new(0)),
            }),
        )
        .unwrap();
        daemon.recover_startup().await.unwrap();
        let recovered = daemon.store().lock().unwrap().get(id).unwrap().unwrap();
        let expected = match state {
            LifecycleState::Provisioning => LifecycleState::Pending,
            other => other,
        };
        assert_eq!(recovered.lifecycle_state, expected, "{state:?}");
        assert_eq!(
            reaped.load(Ordering::SeqCst),
            usize::from(state != LifecycleState::Running),
            "{state:?}"
        );
        assert_eq!(
            cleaned.load(Ordering::SeqCst),
            usize::from(state != LifecycleState::Running),
            "{state:?}"
        );
        daemon.shutdown().await;
    }
}

#[tokio::test]
async fn s5_nostr_running_loss_and_stale_process_are_reaped_to_durable_error() {
    use opencrab_process_supervisor::lifecycle::{LifecycleState, ProcessObservation};
    for observation in [ProcessObservation::Missing, ProcessObservation::StaleLive] {
        let temp = tempfile::tempdir().unwrap();
        let store = NostrStore::open(&temp.path().join("owner.db")).unwrap();
        let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let generation = store
            .upsert_desired(id, "agent", "e30=", &[], "token", true, &[9; 32])
            .unwrap();
        store.mark_provisioning(id, generation).unwrap();
        store.mark_verified(id, generation, true).unwrap();
        store.record_started(id, generation, 4242, "nonce").unwrap();
        store.mark_running(id, generation, 4242, "nonce").unwrap();
        let reaped = Arc::new(AtomicUsize::new(0));
        let daemon = NostrDaemon::new(
            store,
            [9; 32],
            Arc::new(RecoveryFactory {
                observation,
                reaped: reaped.clone(),
                cleaned: Arc::new(AtomicUsize::new(0)),
                exit: Arc::new(Notify::new()),
                kills: Arc::new(AtomicUsize::new(0)),
            }),
        )
        .unwrap();
        daemon.recover_startup().await.unwrap();
        assert_eq!(
            daemon
                .store()
                .lock()
                .unwrap()
                .get(id)
                .unwrap()
                .unwrap()
                .lifecycle_state,
            LifecycleState::Error
        );
        assert_eq!(reaped.load(Ordering::SeqCst), 1);
        daemon.shutdown().await;
    }
}

#[test]
fn production_placement_uses_gateway_access_and_names_the_agent() {
    use crate::config::{decode_config_b64, parse_instance_config, AccessConfig};
    use opencrab_process_supervisor::lifecycle::LifecycleState;

    let temp = tempfile::tempdir().unwrap();
    let runtime_config = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(
            serde_json::to_vec(&serde_json::json!({
                "relays": ["wss://example.invalid"],
                "self_pubkey": "aa".repeat(32),
                "name": "crab",
                "access": { "owner": ["bb".repeat(32)] }
            }))
            .unwrap(),
        )
    };
    let row = InstanceRow {
        instance_id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".into(),
        agent_id: "agent".into(),
        config_b64: runtime_config,
        addresses: vec!["nostr-a1".into()],
        credential_envelope: String::new(),
        enabled: true,
        desired_generation: 1,
        applied_generation: Some(1),
        lifecycle_state: LifecycleState::Ready,
        process_id: None,
        process_nonce: None,
        failure_count: 0,
        retry_at_unix_ms: None,
        access: AccessConfig {
            trusted_users: vec!["cc".repeat(32)],
            ..AccessConfig::default()
        },
    };
    let factory = ProductionFactory {
        child_binary: "/bin/true".into(),
        core_socket: "/tmp/opencrab-core.sock".into(),
        placement_dir: temp.path().into(),
        nostaro_bin: "/bin/true".into(),
        attachment_outbox_root: Some(temp.path().join("outbox")),
    };

    let _spawner = factory
        .for_instance(&row, zeroize::Zeroizing::new(b"secret".to_vec()), "nonce")
        .unwrap();
    let placement_path = temp.path().join(format!("{}.json", row.instance_id));
    let value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(placement_path).unwrap()).unwrap();
    let placement: crate::config::Placement = serde_json::from_value(value.clone()).unwrap();
    placement.validate().unwrap();
    assert_eq!(
        placement.attachment_outbox_root,
        factory.attachment_outbox_root
    );
    let mut relative = placement;
    relative.attachment_outbox_root = Some("relative".into());
    assert!(relative.validate().is_err());
    let instance = &value["instances"][0];
    assert!(
        instance.get("core_config_b64").is_none(),
        "core keeps no config"
    );
    assert_eq!(
        instance["agent_id"], "agent",
        "the child says hello with its agent"
    );
    let cfg = parse_instance_config(
        &decode_config_b64(instance["config_b64"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert!(
        cfg.access.owner.is_empty(),
        "legacy config access must not survive"
    );
    assert_eq!(cfg.access.trusted_users, vec!["cc".repeat(32)]);
}

#[test]
fn production_placement_fails_loud_without_gateway_access() {
    use crate::config::AccessConfig;
    use opencrab_process_supervisor::lifecycle::LifecycleState;

    let temp = tempfile::tempdir().unwrap();
    let runtime_config = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(
            serde_json::to_vec(&serde_json::json!({
                "relays": ["wss://example.invalid"],
                "self_pubkey": "aa".repeat(32),
                "name": "crab",
                "access": { "owner": ["bb".repeat(32)] }
            }))
            .unwrap(),
        )
    };
    let row = InstanceRow {
        instance_id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".into(),
        agent_id: "agent".into(),
        config_b64: runtime_config,
        addresses: vec!["nostr-a1".into()],
        credential_envelope: String::new(),
        enabled: true,
        desired_generation: 1,
        applied_generation: Some(1),
        lifecycle_state: LifecycleState::Ready,
        process_id: None,
        process_nonce: None,
        failure_count: 0,
        retry_at_unix_ms: None,
        access: AccessConfig::default(),
    };
    let factory = ProductionFactory {
        child_binary: "/bin/true".into(),
        core_socket: "/tmp/opencrab-core.sock".into(),
        placement_dir: temp.path().into(),
        nostaro_bin: "/bin/true".into(),
        attachment_outbox_root: Some(temp.path().join("outbox")),
    };

    let result = factory.for_instance(&row, zeroize::Zeroizing::new(b"secret".to_vec()), "nonce");
    let Err(err) = result else {
        panic!("placement unexpectedly accepted empty gateway access");
    };
    assert!(err.to_string().contains("access"), "{err}");
}

#[test]
fn s5_nostr_runtime_config_rejects_core_and_legacy_database_paths() {
    let value = serde_json::json!({
        "database_path":"/tmp/nostr.db","admin_socket":"/tmp/admin.sock",

        "core_socket":"/tmp/runtime.sock","child_binary":"/bin/true","placement_dir":"/tmp/place","nostaro_bin":"/bin/true",
        "core_database_path":"/tmp/core.db"
    });
    assert!(serde_json::from_value::<DaemonConfig>(value).is_err());
    let legacy = serde_json::json!({
        "database_path":"/tmp/nostr.db","admin_socket":"/tmp/admin.sock",

        "core_socket":"/tmp/runtime.sock","child_binary":"/bin/true","placement_dir":"/tmp/place","nostaro_bin":"/bin/true",
        "legacy_database_path":"/tmp/core.db"
    });
    assert!(serde_json::from_value::<DaemonConfig>(legacy).is_err());
}

/// The child can report readiness before the supervisor records its pid and nonce. The row must
/// still become `running`, and a restart must not find a `ready` row holding a dead child's nonce.
#[test]
fn readiness_before_record_started_still_marks_running() {
    use opencrab_process_supervisor::lifecycle::LifecycleState;
    let temp = tempfile::tempdir().unwrap();
    let store = NostrStore::open(&temp.path().join("owner.db")).unwrap();
    let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let generation = store
        .upsert_desired(id, "agent", "e30=", &[], "token", true, &[9; 32])
        .unwrap();
    store.mark_provisioning(id, generation).unwrap();
    store.mark_verified(id, generation, true).unwrap();
    assert!(store.mark_running(id, generation, 4242, "nonce").unwrap());
    // The late `spawned` callback finds the row already running and changes nothing.
    assert!(!store.record_started(id, generation, 4242, "nonce").unwrap());
    let row = store.get(id).unwrap().unwrap();
    assert_eq!(row.lifecycle_state, LifecycleState::Running);
    assert_eq!(row.process_id, Some(4242));
    assert_eq!(row.process_nonce.as_deref(), Some("nonce"));
}

#[test]
fn mark_running_refuses_a_different_nonce() {
    let temp = tempfile::tempdir().unwrap();
    let store = NostrStore::open(&temp.path().join("owner.db")).unwrap();
    let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let generation = store
        .upsert_desired(id, "agent", "e30=", &[], "token", true, &[9; 32])
        .unwrap();
    store.mark_provisioning(id, generation).unwrap();
    store.mark_verified(id, generation, true).unwrap();
    store.record_started(id, generation, 4242, "new").unwrap();
    assert!(!store.mark_running(id, generation, 4242, "old").unwrap());
}

#[tokio::test]
async fn startup_clears_a_dead_child_left_on_a_ready_row() {
    use opencrab_process_supervisor::lifecycle::{LifecycleState, ProcessObservation};
    let temp = tempfile::tempdir().unwrap();
    let store = NostrStore::open(&temp.path().join("owner.db")).unwrap();
    let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let generation = store
        .upsert_desired(id, "agent", "e30=", &[], "token", true, &[9; 32])
        .unwrap();
    store.mark_provisioning(id, generation).unwrap();
    store.mark_verified(id, generation, true).unwrap();
    store.record_started(id, generation, 4242, "nonce").unwrap();
    let daemon = NostrDaemon::new(
        store,
        [9; 32],
        Arc::new(RecoveryFactory {
            observation: ProcessObservation::Missing,
            reaped: Arc::new(AtomicUsize::new(0)),
            cleaned: Arc::new(AtomicUsize::new(0)),
            exit: Arc::new(Notify::new()),
            kills: Arc::new(AtomicUsize::new(0)),
        }),
    )
    .unwrap();
    daemon.recover_startup().await.unwrap();
    let row = daemon.store().lock().unwrap().get(id).unwrap().unwrap();
    assert_eq!(row.lifecycle_state, LifecycleState::Ready);
    assert_eq!(row.process_id, None);
    assert_eq!(row.process_nonce, None);
    assert!(row.lifecycle().child_may_start());
    daemon.shutdown().await;
}
