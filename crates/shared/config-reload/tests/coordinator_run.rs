//! Integration tests for the `ReloadCoordinator::run()` loop.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use time::OffsetDateTime;
use uptrakit_config_reload::audit::ReloadAuditEvent;
use uptrakit_config_reload::coordinator::{ReloadRequest, ReloadSource};
use uptrakit_config_reload::delta::RuntimeConfigDelta;
use uptrakit_config_reload::{CoordinatorState, ReloadCoordinator};

// Minimal no-op reloadable that records apply calls.
struct CountingReloadable {
    count: Arc<std::sync::atomic::AtomicU32>,
}

#[async_trait::async_trait]
impl uptrakit_config_reload::reloadable::ReloadableErased for CountingReloadable {
    fn name(&self) -> &'static str {
        "counter"
    }
    fn validate(&self, _: &RuntimeConfigDelta) -> Result<(), rootcause::Report> {
        Ok(())
    }
    async fn apply(&self, delta: &RuntimeConfigDelta) -> Result<(), rootcause::Report> {
        if matches!(delta, RuntimeConfigDelta::Audit(_)) {
            self.count.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }
    async fn revert(&self) -> Result<(), rootcause::Report> {
        Ok(())
    }
    async fn health_check(&self) -> Result<(), rootcause::Report> {
        Ok(())
    }
    fn rollback_window(&self) -> std::time::Duration {
        std::time::Duration::from_secs(1)
    }
}

#[tokio::test(flavor = "current_thread")]
async fn run_loop_routes_db_bump_to_run_cycle() {
    let count = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let reloadable = Arc::new(CountingReloadable {
        count: Arc::clone(&count),
    });
    let coord = ReloadCoordinator::new_for_test(vec![reloadable]);
    let handle = coord.handle();
    let _task = tokio::spawn(coord.run());

    handle
        .sender()
        .send(ReloadRequest {
            source: ReloadSource::DbBump {
                scope: uptrakit_config_reload::Scope::Global,
                sections: vec!["audit".to_string()],
            },
            timestamp: OffsetDateTime::now_utc(),
        })
        .await
        .unwrap();

    // Yield to let the coordinator task process the message.
    // Never use tokio::time::sleep — yield_now is deterministic and avoids
    // wall-clock coupling (testing.md: "never sleep on wall-clock").
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        count.load(Ordering::SeqCst),
        1,
        "apply should have been called once"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_loop_empty_db_bump_emits_only_noop() {
    use tokio::sync::mpsc;

    let (audit_tx, mut audit_rx) = mpsc::unbounded_channel();
    let (coord, handle) = uptrakit_config_reload::ReloadCoordinator::new(
        vec![],
        audit_tx,
        Arc::new(uptrakit_config_reload::NoopAlertWriter),
    );
    let _task = tokio::spawn(coord.run());

    handle
        .sender()
        .send(ReloadRequest {
            source: ReloadSource::DbBump {
                scope: uptrakit_config_reload::Scope::Global,
                sections: vec![],
            },
            timestamp: OffsetDateTime::now_utc(),
        })
        .await
        .unwrap();

    // Yield to let the coordinator loop process the message without sleeping.
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }

    // Drain without timeout — events are already in the channel after yielding.
    let mut events = Vec::new();
    while let Ok(e) = audit_rx.try_recv() {
        events.push(e);
    }

    assert!(
        matches!(
            events.as_slice(),
            [ReloadAuditEvent::NoOp { digest: None, .. }]
        ),
        "expected exactly [NoOp {{ digest: None }}]; got: {events:?}"
    );
    assert!(matches!(handle.state(), CoordinatorState::Idle));
}

// start_paused = true because run_cycle's watchdog uses tokio::time::timeout.
// health_check() returns Err immediately, so the timeout resolves synchronously
// regardless of wall-clock time — paused time makes this deterministic.
#[tokio::test(start_paused = true)]
async fn run_loop_refuses_when_degraded() {
    use tokio::sync::mpsc;

    // Use a reloadable that passes apply but fails health_check (watchdog phase).
    // This makes apply_and_watch_phase call revert, which also fails, forcing Degraded.
    struct FailingWatchdogReloadable;
    #[async_trait::async_trait]
    impl uptrakit_config_reload::reloadable::ReloadableErased for FailingWatchdogReloadable {
        fn name(&self) -> &'static str {
            "watchdog-fail"
        }
        fn validate(&self, _: &RuntimeConfigDelta) -> Result<(), rootcause::Report> {
            Ok(())
        }
        async fn apply(&self, _: &RuntimeConfigDelta) -> Result<(), rootcause::Report> {
            Ok(())
        }
        async fn revert(&self) -> Result<(), rootcause::Report> {
            Err(rootcause::report!("revert failure — triggers Degraded"))
        }
        async fn health_check(&self) -> Result<(), rootcause::Report> {
            Err(rootcause::report!("watchdog health check failure"))
        }
        fn rollback_window(&self) -> std::time::Duration {
            std::time::Duration::from_millis(10)
        }
    }

    let (audit_tx, mut audit_rx) = mpsc::unbounded_channel();
    let (coord, handle) = uptrakit_config_reload::ReloadCoordinator::new(
        vec![Arc::new(FailingWatchdogReloadable)],
        audit_tx,
        Arc::new(uptrakit_config_reload::NoopAlertWriter),
    );
    let _task = tokio::spawn(coord.run());

    // Send first request; apply succeeds, watchdog (health_check) fails, revert fails → Degraded.
    handle
        .sender()
        .send(ReloadRequest {
            source: ReloadSource::DbBump {
                scope: uptrakit_config_reload::Scope::Global,
                sections: vec!["audit".to_string()],
            },
            timestamp: OffsetDateTime::now_utc(),
        })
        .await
        .unwrap();
    // Yield to let the coordinator process the request and run all phases.
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }

    // Send second request; Degraded coordinator should emit Refused.
    handle
        .sender()
        .send(ReloadRequest {
            source: ReloadSource::DbBump {
                scope: uptrakit_config_reload::Scope::Global,
                sections: vec!["config".to_string()],
            },
            timestamp: OffsetDateTime::now_utc(),
        })
        .await
        .unwrap();
    // Yield to let the coordinator check the Degraded state and emit Refused.
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }

    let mut events = Vec::new();
    while let Ok(e) = audit_rx.try_recv() {
        events.push(e);
    }

    assert!(
        events
            .iter()
            .any(|e| matches!(e, ReloadAuditEvent::Refused { .. })),
        "expected Refused event after Degraded; got: {events:?}"
    );

    // Two more requests while Degraded: each is refused, nothing else is sent.
    events.clear();
    for _ in 0..2 {
        handle
            .sender()
            .send(ReloadRequest {
                source: ReloadSource::Sighup,
                timestamp: OffsetDateTime::now_utc(),
            })
            .await
            .unwrap();
    }
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    while let Ok(e) = audit_rx.try_recv() {
        events.push(e);
    }
    assert!(
        events.len() == 2
            && events
                .iter()
                .all(|e| matches!(e, ReloadAuditEvent::Refused { .. })),
        "expected exactly 2 Refused; got: {events:?}"
    );
    assert!(matches!(handle.state(), CoordinatorState::Degraded(_)));
}

// ── Reexec hook: decision (`reexec_needed`) and trigger (`trigger_reexec`) ──

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU32;

use uptrakit_config_reload::{ReexecHook, RuntimeConfig, TomlConfigLoader};

const BASE: &str = "master_key = \"env:UT\"\n\
[db]\nurl = \"sqlite://x\"\npool_size = 1\nacquire_timeout_ms = 5000\n\
[network]\naddr = \"0.0.0.0:8443\"\npki_addr = \"0.0.0.0:8444\"\n\
[audit]\nfilter = \"all\"\nretention_days = 90\n\
[log]\npath = \"/tmp/ut.log\"\nlevel = \"info\"\n";

/// Write `content` to `dir/config.toml` with mode 0600 (an inline-key check
/// rejects group/other-readable files) and return the path.
fn write_config(dir: &Path, content: &str) -> std::io::Result<PathBuf> {
    let path = dir.join("config.toml");
    std::fs::write(&path, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(path)
}

/// Test hook: the decision is a plain function of the two configs; the trigger
/// counts its calls and reports a failed exec instead of replacing the process.
struct FieldHook {
    needed: fn(&RuntimeConfig, &RuntimeConfig) -> bool,
    triggered: Arc<AtomicU32>,
}

impl ReexecHook for FieldHook {
    fn reexec_needed(&self, prior: &RuntimeConfig, new: &RuntimeConfig) -> bool {
        (self.needed)(prior, new)
    }
    fn trigger_reexec(&self) -> rootcause::Report {
        self.triggered.fetch_add(1, Ordering::SeqCst);
        rootcause::report!("exec failed (test)")
    }
}

/// Spawn a file-sourced coordinator over `path` with `hook` registered.
fn spawn_file_coordinator(
    path: &Path,
    hook: FieldHook,
) -> Result<
    (
        uptrakit_config_reload::ReloadCoordinatorHandle,
        tokio::sync::mpsc::UnboundedReceiver<ReloadAuditEvent>,
    ),
    String,
> {
    let (audit_tx, audit_rx) = tokio::sync::mpsc::unbounded_channel();
    let (mut coord, handle) = ReloadCoordinator::new(
        vec![],
        audit_tx,
        Arc::new(uptrakit_config_reload::NoopAlertWriter),
    );
    coord.set_config_path(path.to_path_buf());
    let loaded = TomlConfigLoader::load(path).map_err(|e| format!("load base config: {e:?}"))?;
    coord.set_current_config(Arc::new(loaded.config));
    coord.set_reexec_hook(Box::new(hook));
    let _task = tokio::spawn(coord.run());
    Ok((handle, audit_rx))
}

async fn send_and_drain(
    handle: &uptrakit_config_reload::ReloadCoordinatorHandle,
    audit_rx: &mut tokio::sync::mpsc::UnboundedReceiver<ReloadAuditEvent>,
    source: ReloadSource,
) -> Result<Vec<ReloadAuditEvent>, String> {
    handle
        .sender()
        .send(ReloadRequest {
            source,
            timestamp: OffsetDateTime::now_utc(),
        })
        .await
        .map_err(|e| format!("send reload request: {e}"))?;
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    let mut events = Vec::new();
    while let Ok(e) = audit_rx.try_recv() {
        events.push(e);
    }
    Ok(events)
}

#[tokio::test(flavor = "current_thread")]
async fn reexec_only_edit_triggers_reexec_and_is_audited() -> Result<(), String> {
    type Needed = fn(&RuntimeConfig, &RuntimeConfig) -> bool;
    let cases: Vec<(&str, String, Needed)> = vec![
        (
            "master_key",
            BASE.replace("env:UT\"", "env:UT2\""),
            |p, n| p.master_key != n.master_key,
        ),
        (
            "log.path",
            BASE.replace("/tmp/ut.log", "/tmp/ut2.log"),
            |p, n| p.log.path != n.log.path,
        ),
        (
            "embedded_services",
            format!("{BASE}[embedded_services]\nscheduler = true\n"),
            |p, n| p.embedded_services != n.embedded_services,
        ),
    ];

    for (field, edited, needed) in cases {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let path = write_config(dir.path(), BASE).map_err(|e| e.to_string())?;
        let triggered = Arc::new(AtomicU32::new(0));
        let (handle, mut audit_rx) = spawn_file_coordinator(
            &path,
            FieldHook {
                needed,
                triggered: Arc::clone(&triggered),
            },
        )?;
        write_config(dir.path(), &edited).map_err(|e| e.to_string())?;

        let events = send_and_drain(&handle, &mut audit_rx, ReloadSource::Sighup).await?;

        assert!(
            matches!(
                events.as_slice(),
                [
                    ReloadAuditEvent::Requested { .. },
                    ReloadAuditEvent::FileChanged { .. },
                    ReloadAuditEvent::Failed { .. }
                ]
            ),
            "{field}: expected [Requested, FileChanged, Failed]; got: {events:?}"
        );
        assert_eq!(
            triggered.load(Ordering::SeqCst),
            1,
            "{field}: trigger count"
        );
        assert!(
            matches!(handle.state(), CoordinatorState::Idle),
            "{field}: state must be Idle"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn hook_not_needed_never_triggers() -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = write_config(dir.path(), BASE).map_err(|e| e.to_string())?;
    let triggered = Arc::new(AtomicU32::new(0));
    let (handle, mut audit_rx) = spawn_file_coordinator(
        &path,
        FieldHook {
            needed: |_, _| false,
            triggered: Arc::clone(&triggered),
        },
    )?;

    let events = send_and_drain(&handle, &mut audit_rx, ReloadSource::Sighup).await?;

    assert_eq!(triggered.load(Ordering::SeqCst), 0);
    assert!(
        matches!(events.as_slice(), [ReloadAuditEvent::NoOp { .. }]),
        "expected exactly [NoOp]; got: {events:?}"
    );
    Ok(())
}

// ── No-op cycles send only `NoOp`; cycles with work or a failure are audited ──

fn never_reexec() -> FieldHook {
    FieldHook {
        needed: |_, _| false,
        triggered: Arc::new(AtomicU32::new(0)),
    }
}

fn digest_of(path: &Path) -> Result<String, String> {
    uptrakit_config_reload::file_digest(path).map_err(|e| format!("digest: {e:?}"))
}

fn expect_only_noop(
    label: &str,
    events: &[ReloadAuditEvent],
    digest: Option<&str>,
) -> Result<(), String> {
    match events {
        [ReloadAuditEvent::NoOp { digest: d, .. }] if d.as_deref() == digest => Ok(()),
        _ => Err(format!(
            "{label}: expected exactly [NoOp {{ {digest:?} }}]; got: {events:?}"
        )),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn file_reload_unchanged_emits_only_noop() -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = write_config(dir.path(), BASE).map_err(|e| e.to_string())?;
    let count = Arc::new(AtomicU32::new(0));
    let (audit_tx, mut audit_rx) = tokio::sync::mpsc::unbounded_channel();
    let (mut coord, handle) = ReloadCoordinator::new(
        vec![Arc::new(CountingReloadable {
            count: Arc::clone(&count),
        })],
        audit_tx,
        Arc::new(uptrakit_config_reload::NoopAlertWriter),
    );
    coord.set_config_path(path.clone());
    let loaded = TomlConfigLoader::load(&path).map_err(|e| format!("{e:?}"))?;
    coord.set_current_config(Arc::new(loaded.config));
    let _task = tokio::spawn(coord.run());
    let expected = digest_of(&path)?;

    for source in [
        ReloadSource::Sighup,
        ReloadSource::FileWatch { path: path.clone() },
    ] {
        let events = send_and_drain(&handle, &mut audit_rx, source).await?;
        expect_only_noop("unchanged", &events, Some(&expected))?;
        assert!(matches!(handle.state(), CoordinatorState::Idle));
    }
    assert_eq!(count.load(Ordering::SeqCst), 0, "no apply may run");
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn file_reload_whitespace_edit_emits_only_noop_with_new_digest() -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = write_config(dir.path(), BASE).map_err(|e| e.to_string())?;
    let (handle, mut audit_rx) = spawn_file_coordinator(&path, never_reexec())?;
    let old = digest_of(&path)?;
    write_config(dir.path(), &format!("# c\n\n{BASE}\n")).map_err(|e| e.to_string())?;
    let new = digest_of(&path)?;
    assert_ne!(old, new);

    let events = send_and_drain(&handle, &mut audit_rx, ReloadSource::Sighup).await?;
    expect_only_noop("whitespace", &events, Some(&new))?;
    assert!(matches!(handle.state(), CoordinatorState::Idle));
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn file_reload_log_level_edit_emits_only_noop() -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = write_config(dir.path(), BASE).map_err(|e| e.to_string())?;
    let (handle, mut audit_rx) = spawn_file_coordinator(&path, never_reexec())?;
    write_config(
        dir.path(),
        &BASE.replace("level = \"info\"", "level = \"debug\""),
    )
    .map_err(|e| e.to_string())?;
    let new = digest_of(&path)?;

    let events = send_and_drain(&handle, &mut audit_rx, ReloadSource::Sighup).await?;
    expect_only_noop("log level", &events, Some(&new))?;
    assert!(matches!(handle.state(), CoordinatorState::Idle));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn file_reload_changed_section_is_audited() -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = write_config(dir.path(), BASE).map_err(|e| e.to_string())?;
    let count = Arc::new(AtomicU32::new(0));
    let (audit_tx, mut audit_rx) = tokio::sync::mpsc::unbounded_channel();
    let (mut coord, handle) = ReloadCoordinator::new(
        vec![Arc::new(CountingReloadable {
            count: Arc::clone(&count),
        })],
        audit_tx,
        Arc::new(uptrakit_config_reload::NoopAlertWriter),
    );
    coord.set_config_path(path.clone());
    let loaded = TomlConfigLoader::load(&path).map_err(|e| format!("{e:?}"))?;
    coord.set_current_config(Arc::new(loaded.config));
    let _task = tokio::spawn(coord.run());
    write_config(
        dir.path(),
        &BASE.replace("retention_days = 90", "retention_days = 30"),
    )
    .map_err(|e| e.to_string())?;

    let events = send_and_drain(&handle, &mut audit_rx, ReloadSource::Sighup).await?;
    match events.as_slice() {
        [
            ReloadAuditEvent::Requested { .. },
            ReloadAuditEvent::FileChanged { .. },
            ReloadAuditEvent::Applied { sections, .. },
        ] => assert_eq!(sections, &vec!["counter".to_string()]),
        _ => {
            return Err(format!(
                "expected [Requested, FileChanged, Applied]; got: {events:?}"
            ));
        }
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert!(matches!(handle.state(), CoordinatorState::Idle));

    // current_config advanced: the same file is now a no-op.
    let events = send_and_drain(&handle, &mut audit_rx, ReloadSource::Sighup).await?;
    expect_only_noop("second sighup", &events, Some(&digest_of(&path)?))?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn file_reload_invalid_toml_is_audited() -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = write_config(dir.path(), BASE).map_err(|e| e.to_string())?;
    let (handle, mut audit_rx) = spawn_file_coordinator(&path, never_reexec())?;
    write_config(dir.path(), "not = [toml").map_err(|e| e.to_string())?;

    let events = send_and_drain(&handle, &mut audit_rx, ReloadSource::Sighup).await?;
    assert!(
        matches!(
            events.as_slice(),
            [
                ReloadAuditEvent::Requested { .. },
                ReloadAuditEvent::Failed { .. }
            ]
        ),
        "expected [Requested, Failed]; got: {events:?}"
    );
    assert!(matches!(handle.state(), CoordinatorState::Idle));
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn file_reload_validate_failure_is_audited() -> Result<(), String> {
    struct RejectingReloadable;
    #[async_trait::async_trait]
    impl uptrakit_config_reload::reloadable::ReloadableErased for RejectingReloadable {
        fn name(&self) -> &'static str {
            "rejecting"
        }
        fn validate(&self, _: &RuntimeConfigDelta) -> Result<(), rootcause::Report> {
            Err(rootcause::report!("validate rejected (test)"))
        }
        async fn apply(&self, _: &RuntimeConfigDelta) -> Result<(), rootcause::Report> {
            Ok(())
        }
        async fn revert(&self) -> Result<(), rootcause::Report> {
            Ok(())
        }
        async fn health_check(&self) -> Result<(), rootcause::Report> {
            Ok(())
        }
        fn rollback_window(&self) -> std::time::Duration {
            std::time::Duration::from_secs(1)
        }
    }

    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = write_config(dir.path(), BASE).map_err(|e| e.to_string())?;
    let (audit_tx, mut audit_rx) = tokio::sync::mpsc::unbounded_channel();
    let (mut coord, handle) = ReloadCoordinator::new(
        vec![Arc::new(RejectingReloadable)],
        audit_tx,
        Arc::new(uptrakit_config_reload::NoopAlertWriter),
    );
    coord.set_config_path(path.clone());
    let loaded = TomlConfigLoader::load(&path).map_err(|e| format!("{e:?}"))?;
    coord.set_current_config(Arc::new(loaded.config));
    let _task = tokio::spawn(coord.run());
    write_config(
        dir.path(),
        &BASE.replace("retention_days = 90", "retention_days = 30"),
    )
    .map_err(|e| e.to_string())?;

    let events = send_and_drain(&handle, &mut audit_rx, ReloadSource::Sighup).await?;
    assert!(
        matches!(
            events.as_slice(),
            [
                ReloadAuditEvent::Requested { .. },
                ReloadAuditEvent::FileChanged { .. },
                ReloadAuditEvent::Failed { .. }
            ]
        ),
        "expected [Requested, FileChanged, Failed]; got: {events:?}"
    );
    assert!(matches!(handle.state(), CoordinatorState::Idle));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn db_bump_with_audit_section_is_audited() -> Result<(), String> {
    let count = Arc::new(AtomicU32::new(0));
    let (audit_tx, mut audit_rx) = tokio::sync::mpsc::unbounded_channel();
    let (coord, handle) = ReloadCoordinator::new(
        vec![Arc::new(CountingReloadable {
            count: Arc::clone(&count),
        })],
        audit_tx,
        Arc::new(uptrakit_config_reload::NoopAlertWriter),
    );
    let _task = tokio::spawn(coord.run());

    let events = send_and_drain(
        &handle,
        &mut audit_rx,
        ReloadSource::DbBump {
            scope: uptrakit_config_reload::Scope::Global,
            sections: vec!["audit".to_string()],
        },
    )
    .await?;
    match events.as_slice() {
        [
            ReloadAuditEvent::Requested { .. },
            ReloadAuditEvent::Applied { sections, .. },
        ] => assert_eq!(sections, &vec!["counter".to_string()]),
        _ => return Err(format!("expected [Requested, Applied]; got: {events:?}")),
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert!(matches!(handle.state(), CoordinatorState::Idle));
    Ok(())
}
