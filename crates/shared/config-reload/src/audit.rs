//! Audit events emitted by the reload coordinator.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::coordinator::{ReloadPhase, ReloadSource};

/// An event emitted by the [`crate::coordinator::ReloadCoordinator`] during a
/// reload lifecycle.
///
/// Consumers (e.g. the audit-log subsystem) receive these events on an
/// unbounded channel and persist or forward them as needed.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ReloadAuditEvent {
    /// A reload request was received but rejected (e.g. coordinator Degraded).
    Refused {
        /// The source that submitted the refused request.
        source: ReloadSource,
        /// Human-readable reason for rejection.
        reason: String,
    },
    /// A reload request was accepted and has work to do, or failed while loading; never sent
    /// for a no-op. Sent before a reexec is triggered; the audit row is written best-effort
    /// and may be missing after a successful reexec.
    Requested {
        /// The source that submitted the request.
        source: ReloadSource,
    },
    /// The coordinator loaded a TOML file and is about to apply it or to reexec.
    ///
    /// Emitted between `Requested` and `Applied`/`Failed`. The bridge uses
    /// this to set `ConfigFileState::pending_digest` / `pending_detected_at`.
    /// The coordinator emits the path rather than the digest; the bridge
    /// computes the digest (via `sha2`) when it receives this event.
    FileChanged {
        /// Path of the newly-loaded TOML file.
        path: PathBuf,
    },
    /// The reload cycle completed successfully.
    Applied {
        /// Which config sections were changed.
        sections: Vec<String>,
        /// Wall-clock milliseconds spent per subsystem (apply + health-check).
        per_subsystem_ms: BTreeMap<String, u64>,
        /// The source that triggered this reload cycle.
        ///
        /// Used by `reload_audit_bridge` to decide whether to re-read the
        /// config file and update `ConfigFileState`.
        source: ReloadSource,
    },
    /// The reload cycle failed at the given phase.
    Failed {
        /// The coordinator phase in which the failure occurred.
        phase: ReloadPhase,
        /// The subsystem that failed, if failure was subsystem-specific.
        subsystem: Option<String>,
        /// Human-readable description of the error.
        error: String,
    },
    /// A subsystem was reverted after a failed apply.
    Reverted {
        /// The subsystem that was reverted.
        subsystem: String,
        /// Human-readable reason the revert was triggered.
        reason: String,
    },
    /// The request was processed and there was nothing to do: no config section
    /// changed and no reexec is needed. Status-only: never written to the audit log,
    /// and not preceded by `Requested`.
    NoOp {
        /// The source that submitted the request.
        source: ReloadSource,
        /// `sha256:<hex>` of the file the coordinator loaded and validated;
        /// `None` for sources that read no file.
        digest: Option<String>,
    },
}
