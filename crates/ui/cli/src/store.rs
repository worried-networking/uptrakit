//! Keyed CLI auth-profile store: the on-disk model plus its plain
//! (unlocked) I/O.
//!
//! `config.json` (config dir, non-secret) holds a [`Config`] keyed by
//! [`crate::profile::ProfileName`]; `credentials.json` (state dir, `0600`)
//! holds the matching [`Credentials`]. Every I/O function takes an explicit
//! `&AppDirs` handle rather than resolving one internally, so callers (and
//! tests) control exactly which directories are touched.
//!
//! This module owns the on-disk model, the fail-closed **unlocked read
//! primitive** ([`read_store_unlocked`]), and the advisory-locked
//! read-modify-write API ([`with_locked_store`], [`with_locked_config_only`])
//! the mutation helpers build on. Every load and every locked re-read goes
//! through the unlocked read primitive. For each file it gates the parsed
//! JSON's untyped shape before trusting it, then runs every profile-map key
//! (and `config.json`'s `default_profile` value) through
//! [`ProfileName::from_str`], and only then deserializes into the typed
//! [`Config`]/[`Credentials`] structs — see [`gate_store_shape`] for why the
//! shape gate cannot be skipped. A legacy scalar file (the pre-profile shape)
//! deserializes as an *empty* profile set: unknown top-level fields
//! (`server`, `ca_pem`, `token`) are ignored by serde, and
//! `#[serde(default)]` fills the `profiles`/`tokens` maps and
//! `default_profile` with their empty defaults. A deserialization test below
//! covers this.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use rootcause::prelude::*;
use serde::{Deserialize, Serialize};
use uptrakit_directories::AppDirs;
use uptrakit_shared_types::SecretString;

use crate::error::{CliError, Result};
use crate::profile::{ProfileName, derive_host_form_name};

/// Non-secret, per-profile connection settings (`config.json`).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileConfig {
    /// Normalized Controller base URL (the output of
    /// [`crate::profile::capture_server_url`]).
    pub server: String,
    /// `None` marks a pin-only entry (CA trust without a login: created by
    /// `auth ca trust` or kept by `auth remove`).
    #[serde(default)]
    pub email: Option<String>,
    /// PEM-encoded certificate of the trusted controller CA.
    /// `None` = use system roots.
    #[serde(default)]
    pub ca_pem: Option<String>,
}

impl ProfileConfig {
    /// Build a profile entry; `email: None` makes it a pin-only entry.
    #[must_use]
    pub fn new(server: String, email: Option<String>, ca_pem: Option<String>) -> Self {
        Self {
            server,
            email,
            ca_pem,
        }
    }
}

/// Keyed store of non-secret profile settings (`config.json`).
#[non_exhaustive]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    /// Every stored entry (full profiles and pin-only entries), keyed by name.
    #[serde(default)]
    pub profiles: BTreeMap<ProfileName, ProfileConfig>,
    /// The profile used when no `--profile` or `--token` is given; it also
    /// supplies the server for `--token` without `--server`. Never a
    /// pin-only entry; `None` when no profile is the default.
    #[serde(default)]
    pub default_profile: Option<ProfileName>,
}

/// Secret per-profile credential (`credentials.json`, `0600`).
#[non_exhaustive]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileCredential {
    /// The API token minted by the most recent login to this profile.
    pub token: SecretString,
}

impl ProfileCredential {
    /// Wrap a token as a stored credential.
    #[must_use]
    pub fn new(token: SecretString) -> Self {
        Self { token }
    }
}

/// Keyed store of secret per-profile credentials (`credentials.json`).
#[non_exhaustive]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Credentials {
    /// Tokens keyed by the name of the profile they belong to.
    #[serde(default)]
    pub tokens: BTreeMap<ProfileName, ProfileCredential>,
}

// ---------------------------------------------------------------------
// Fail-closed unlocked read primitive
// ---------------------------------------------------------------------

/// Field name of the profile map inside `config.json`.
const CONFIG_MAP_FIELD: &str = "profiles";

/// Field name of the token map inside `credentials.json`.
const CREDENTIALS_MAP_FIELD: &str = "tokens";

/// Errors raised by the store's untyped shape gate and key pre-pass, before
/// any typed deserialization is attempted. Every variant names the file path
/// and (where applicable) the offending key or field — never a value: a
/// `credentials.json` entry value holds token material, and this error type
/// must never carry it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// The file's top-level JSON value is not an object (e.g. an array).
    #[error("store file '{path}' is not a JSON object at the top level")]
    TopLevelNotObject { path: String },

    /// The `profiles`/`tokens` field is present but is not a JSON object.
    #[error("store file '{path}' field '{field}' is not a JSON object")]
    FieldNotObject { path: String, field: String },

    /// `default_profile` is present but is neither a JSON string nor `null`.
    #[error("store file '{path}' field 'default_profile' is not a JSON string or null")]
    DefaultProfileNotStringOrNull { path: String },

    /// A map-entry value is present but is not a JSON object.
    #[error("store file '{path}' entry '{key}' is not a JSON object")]
    EntryValueNotObject { path: String, key: String },

    /// A profile-map key failed [`ProfileName::from_str`].
    #[error("store file '{path}' has an invalid profile key '{key}': {reason}")]
    InvalidKey {
        path: String,
        key: String,
        reason: String,
    },

    /// The `default_profile` string value failed [`ProfileName::from_str`].
    #[error("store file '{path}' has an invalid 'default_profile' value: {reason}")]
    InvalidDefaultProfile { path: String, reason: String },

    /// Bounded, non-blocking lock acquisition (exclusive or shared) exceeded
    /// its retry budget. Names only the lock file path — never token
    /// material, which this variant never carries.
    #[error("timed out acquiring a lock on '{path}' after {budget_secs}s")]
    LockTimeout { path: String, budget_secs: u64 },

    /// `switch_default_profile`'s locked write targeted a pin-only entry
    /// (`email: None`), which can never become the default.
    #[error(
        "profile '{name}' (pin only) holds only a CA pin and cannot become the default profile; \
         run `uptrakit auth login --profile {name}` to log in to it first"
    )]
    SwitchTargetPinOnly { name: String },

    /// `switch_default_profile`'s locked write targeted a key that exists
    /// only in `credentials.json` (a stored token with no profile entry).
    #[error(
        "profile '{name}' is an orphaned credential (a stored token with no profile entry) and \
         cannot become the default; run `uptrakit auth remove {name}` to delete it, or \
         `uptrakit auth login --profile {name}` to claim the key with a fresh login"
    )]
    SwitchTargetOrphanedCredential { name: String },

    /// A removal targeted the current `default_profile` while another full
    /// profile still exists in the store — the caller must switch the
    /// default first. `default_profile` only ever clears as part of a
    /// removal under the sole-full-profile rule.
    #[error(
        "cannot remove '{name}': it is the default profile and other full profiles remain; \
         run `uptrakit auth switch` to a different profile first"
    )]
    DefaultProfileRemovalBlocked { name: String },

    /// `auth remove`'s trust-preserving degradation-rename (the last full,
    /// pinned profile for a server degrades to a renamed pin-only survivor
    /// instead of being deleted outright) exhausted every suffix width the
    /// pin-only naming helper ([`derive_host_form_name`](crate::profile::derive_host_form_name))
    /// tries. Distinct from [`CliError::UnknownProfile`] and
    /// [`StoreError::DefaultProfileRemovalBlocked`]: this is the naming
    /// helper's own typed failure, surfaced as a mutation failure. Neither
    /// `config.json` nor `credentials.json` is written when this fires.
    #[error("cannot rename the surviving pinned profile: {reason}")]
    DegradationRenameExhausted { reason: String },

    /// `ca trust` found no entry for the server under the lock and could not
    /// name the pin-only entry it would create. Nothing is written.
    #[error("cannot name the new pin-only entry: {reason}")]
    PinOnlyNameExhausted { reason: String },

    /// `ca forget` found no entry for the server that holds CA trust (under
    /// the lock). Nothing is written.
    #[error("no stored profile for server '{server}' holds CA trust; there is nothing to forget")]
    NothingToForget { server: String },
}

/// Result alias for the shape-gate and key-pre-pass helpers below, whose
/// errors are always [`StoreError`] before [`crate::error::Result`]'s
/// `.context_to()` folds them into [`crate::error::CliError::Store`].
type StoreResult<T> = std::result::Result<T, rootcause::prelude::Report<StoreError>>;

/// Gate a parsed store file's untyped shape before any key parsing or typed
/// deserialization is attempted.
///
/// Load-bearing: serde's derived struct `Deserialize`
/// also accepts the JSON **sequence** form and silently ignores unknown
/// fields, so a top-level array (`[]`, or a populated
/// `[{...}, "name"]`) deserializes *cleanly* into [`Config`]/[`Credentials`]
/// — an empty array would be indistinguishable from the legacy-file "no
/// profiles" outcome, and a one-element array as a profile value would
/// populate [`ProfileConfig`]/[`ProfileCredential`] positionally. Typed
/// deserialization alone cannot produce this error; this gate must run
/// first, on the untyped [`serde_json::Value`].
///
/// Checks, in order: the top-level value is a JSON object; the named
/// `map_field` (when present) is a JSON object; `default_profile` (when
/// `check_default_profile` and present) is a JSON string or `null`; every
/// map-entry value is a JSON object (naming the offending key, never the
/// value — a `credentials.json` entry value holds token material).
fn gate_store_shape(
    value: &serde_json::Value,
    path: &str,
    map_field: &str,
    check_default_profile: bool,
) -> StoreResult<()> {
    let top = value.as_object().ok_or_else(|| {
        report!(StoreError::TopLevelNotObject {
            path: path.to_string(),
        })
    })?;

    if let Some(map_value) = top.get(map_field) {
        let map_obj = map_value.as_object().ok_or_else(|| {
            report!(StoreError::FieldNotObject {
                path: path.to_string(),
                field: map_field.to_string(),
            })
        })?;
        for (key, entry) in map_obj {
            if !entry.is_object() {
                bail!(StoreError::EntryValueNotObject {
                    path: path.to_string(),
                    key: key.clone(),
                });
            }
        }
    }

    if check_default_profile
        && let Some(default_profile) = top.get("default_profile")
        && !default_profile.is_string()
        && !default_profile.is_null()
    {
        bail!(StoreError::DefaultProfileNotStringOrNull {
            path: path.to_string(),
        });
    }

    Ok(())
}

/// Run every key of the `map_field` map through [`ProfileName::from_str`].
/// Must run only after [`gate_store_shape`] has confirmed the field, when
/// present, is an object.
fn validate_map_keys(value: &serde_json::Value, path: &str, map_field: &str) -> StoreResult<()> {
    let Some(map_obj) = value.get(map_field).and_then(serde_json::Value::as_object) else {
        return Ok(());
    };
    for key in map_obj.keys() {
        key.parse::<ProfileName>().map_err(|e| {
            report!(StoreError::InvalidKey {
                path: path.to_string(),
                key: key.clone(),
                reason: e.to_string(),
            })
        })?;
    }
    Ok(())
}

/// Run `config.json`'s `default_profile` string value (when present and
/// non-null) through [`ProfileName::from_str`]. Must run only after
/// [`gate_store_shape`] has confirmed the field, when present, is a string
/// or `null`.
fn validate_default_profile_value(value: &serde_json::Value, path: &str) -> StoreResult<()> {
    let Some(default_profile) = value
        .get("default_profile")
        .and_then(serde_json::Value::as_str)
    else {
        return Ok(());
    };
    default_profile.parse::<ProfileName>().map_err(|e| {
        report!(StoreError::InvalidDefaultProfile {
            path: path.to_string(),
            reason: e.to_string(),
        })
    })?;
    Ok(())
}

/// Read and fail-closed-validate `config.json` at `path`, or [`Config::default`]
/// when the file does not exist.
fn read_config_unlocked(path: &Path) -> Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let data = std::fs::read_to_string(path).context_to()?;
    let path_display = path.display().to_string();

    let untyped: serde_json::Value = serde_json::from_str(&data).context_to()?;
    gate_store_shape(&untyped, &path_display, CONFIG_MAP_FIELD, true).context_to()?;
    validate_map_keys(&untyped, &path_display, CONFIG_MAP_FIELD).context_to()?;
    validate_default_profile_value(&untyped, &path_display).context_to()?;
    drop(untyped);

    serde_json::from_str(&data).context_to()
}

/// Read and fail-closed-validate `credentials.json` at `path`, or
/// [`Credentials::default`] when the file does not exist.
///
/// The untyped [`serde_json::Value`] parsed here holds token material in a
/// plain, `Debug`-printing type — the opposite of [`SecretString`]. It is
/// dropped as soon as the shape gate and key pre-pass are done and is never
/// carried into an error, a `rootcause` attachment, or a log; only the typed
/// [`Credentials`] (whose token fields are `SecretString`) survives past
/// this function.
fn read_credentials_unlocked(path: &Path) -> Result<Credentials> {
    if !path.exists() {
        return Ok(Credentials::default());
    }
    let data = std::fs::read_to_string(path).context_to()?;
    let path_display = path.display().to_string();

    let untyped: serde_json::Value = serde_json::from_str(&data).context_to()?;
    gate_store_shape(&untyped, &path_display, CREDENTIALS_MAP_FIELD, false).context_to()?;
    validate_map_keys(&untyped, &path_display, CREDENTIALS_MAP_FIELD).context_to()?;
    drop(untyped);

    serde_json::from_str(&data).context_to()
}

/// Fail-closed unlocked read of both store files: `config.json` and
/// `credentials.json`.
///
/// The single layer every load and every locked re-read goes through.
/// Reads both files even when only one half is
/// needed (see [`load_config`]/[`load_credentials`]) so a load fails closed
/// on either corrupt file. A missing file yields that file's `Default`.
pub fn read_store_unlocked(dirs: &AppDirs) -> Result<(Config, Credentials)> {
    let config_path = dirs.config_path("config.json").context_to()?;
    let credentials_path = dirs.state_path("credentials.json").context_to()?;

    let config = read_config_unlocked(&config_path)?;
    let credentials = read_credentials_unlocked(&credentials_path)?;

    Ok((config, credentials))
}

/// Write `config.json` (mode `0600`) without taking the store lock. Store
/// mutations go through [`with_locked_store`] instead; this is the plain write
/// that those helpers and test fixtures build on.
pub async fn save_config(dirs: &AppDirs, config: &Config) -> Result<()> {
    dirs.ensure_config_dir().await.context_to()?;
    let path = dirs.config_path("config.json").context_to()?;
    let data = serde_json::to_string_pretty(config).context_to()?;
    uptrakit_directories::write_secure_file_str(&path, &data)
        .await
        .context_to()
}

/// Write `credentials.json` (mode `0600`) without taking the store lock. See
/// [`save_config`].
pub async fn save_credentials(dirs: &AppDirs, creds: &Credentials) -> Result<()> {
    dirs.ensure_state_dir().await.context_to()?;
    let path = dirs.state_path("credentials.json").context_to()?;
    let data = serde_json::to_string_pretty(creds).context_to()?;
    uptrakit_directories::write_secure_file_str(&path, &data)
        .await
        .context_to()
}

// ---------------------------------------------------------------------
// Advisory locking: bounded acquisition, locked RMW, degraded reads
// ---------------------------------------------------------------------

/// Advisory lock file name, held in the CONFIG directory. Never holds any
/// content of interest itself — only its presence/lock-state matters.
pub(crate) const LOCK_FILE_NAME: &str = ".profiles.lock";

/// Interval between non-blocking `try_lock`/`try_lock_shared` retries.
pub(crate) const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// Total budget for a single bounded lock-acquisition attempt.
const LOCK_ACQUIRE_BUDGET: Duration = Duration::from_secs(5);

/// Which kind of advisory lock to acquire on `.profiles.lock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockKind {
    /// Exclusive (writer) lock: serializes against every other exclusive
    /// and shared holder.
    Exclusive,
    /// Shared (reader) lock: serializes only against exclusive holders;
    /// any number of shared holders may coexist.
    Shared,
}

/// Open (creating if absent) the advisory lock file at `lock_path`.
fn open_lock_file(lock_path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)
}

/// Bounded, non-blocking acquisition of `kind` on `file`.
///
/// Retries `try_lock()`/`try_lock_shared()` every [`LOCK_RETRY_INTERVAL`] via
/// `tokio::time::sleep` (never a blocking `lock()`/`lock_shared()` call,
/// never `spawn_blocking`) until either the lock is acquired or
/// [`LOCK_ACQUIRE_BUDGET`] elapses, at which point acquisition fails with a
/// [`StoreError::LockTimeout`] naming `lock_path_display` (never token
/// material — this path is always `.profiles.lock`'s own path).
async fn acquire_lock(file: &std::fs::File, kind: LockKind, lock_path_display: &str) -> Result<()> {
    let deadline = tokio::time::Instant::now() + LOCK_ACQUIRE_BUDGET;
    loop {
        let attempt = match kind {
            LockKind::Exclusive => file.try_lock(),
            LockKind::Shared => file.try_lock_shared(),
        };
        match attempt {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) => {
                if tokio::time::Instant::now() >= deadline {
                    bail!(CliError::Store(StoreError::LockTimeout {
                        path: lock_path_display.to_string(),
                        budget_secs: LOCK_ACQUIRE_BUDGET.as_secs(),
                    }));
                }
                tokio::time::sleep(LOCK_RETRY_INTERVAL).await;
            }
            Err(std::fs::TryLockError::Error(source)) => return Err(source).context_to(),
        }
    }
}

/// Write preamble: unconditionally ensure both the config and state
/// directories exist (with secure `0o700` permissions) before any lock
/// acquisition. Unlike the read preamble, a write always needs both
/// directories to exist, so there is no degradation path here — a failure
/// here is a genuine, propagated error.
async fn write_preamble(dirs: &AppDirs) -> Result<()> {
    dirs.ensure_dirs().await.context_to()
}

/// Read preamble: existence-check-first directory handling, then open the
/// lock file for create.
///
/// [`uptrakit_directories::create_secure_dir`] unconditionally re-chmods its
/// target to `0o700` even when the directory already exists, so this
/// preamble only calls it when the config directory is *absent* — an
/// operator-narrowed config directory must never be silently widened back to
/// `0o700` by a plain read.
///
/// Returns `Some((file, lock_path_display))` on success. Returns `None` when
/// either step fails (directory creation, or opening the lock file for
/// create) — this is the read path's fail-open **degradation** trigger: the
/// caller falls back to a plain [`read_store_unlocked`] so a raw-token
/// invocation over a read-only `HOME` keeps working. A missing `AppDirs`
/// (`DirectoryError::NoProjectDirs`) fails upstream, before this preamble
/// ever runs.
async fn read_preamble(dirs: &AppDirs) -> Option<(std::fs::File, String)> {
    let config_dir = dirs.config_dir();
    if tokio::fs::metadata(config_dir).await.is_err()
        && uptrakit_directories::create_secure_dir(config_dir)
            .await
            .is_err()
    {
        return None;
    }

    let lock_path = dirs.config_path(LOCK_FILE_NAME).ok()?;
    let lock_path_display = lock_path.display().to_string();
    let file = open_lock_file(&lock_path).ok()?;
    Some((file, lock_path_display))
}

/// Shared-locked load: the counterpart of [`read_store_unlocked`] that
/// serializes against concurrent exclusive writers via
/// [`with_locked_store`].
///
/// Readers never block each other (any number of shared holders may
/// coexist); an exclusive writer serializes against all of them, so a load
/// through this function observes only a pre- or post-write state, never a
/// torn one. The shared lock is always released (the lock file descriptor
/// is dropped) before returning, well before any exclusive acquisition the
/// caller might subsequently perform.
///
/// Degradation: when the [read preamble](read_preamble) itself fails (a
/// read-only `HOME`, most notably), this degrades to a plain
/// [`read_store_unlocked`] rather than failing the load — a raw-token CI
/// invocation must keep working. A **bounded acquisition timeout** is not a
/// degradation trigger: the lock file exists and could be held by a wedged
/// writer, so it fails closed with a typed [`StoreError::LockTimeout`]
/// instead of silently reading unlocked.
pub async fn load_store_locked(dirs: &AppDirs) -> Result<(Config, Credentials)> {
    let Some((file, lock_path_display)) = read_preamble(dirs).await else {
        return read_store_unlocked(dirs);
    };

    acquire_lock(&file, LockKind::Shared, &lock_path_display).await?;
    let result = read_store_unlocked(dirs);
    drop(file);
    result
}

/// Load the profile half of the store under the shared lock (see
/// [`load_store_locked`]).
pub async fn load_config(dirs: &AppDirs) -> Result<Config> {
    Ok(load_store_locked(dirs).await?.0)
}

/// Load the credentials half of the store under the shared lock (see
/// [`load_store_locked`]).
pub async fn load_credentials(dirs: &AppDirs) -> Result<Credentials> {
    Ok(load_store_locked(dirs).await?.1)
}

/// Which file a two-file locked mutation writes first.
///
/// Whichever file is written **second** is "the extra": a crash between the
/// two writes leaves that file's change unobserved. The choice of order is
/// what preserves the "never a token-less profile" invariant across a crash:
///
/// - Creation, refresh, and login (insert-and-repoint) write credentials
///   first, then config — a crash leaves an [orphaned
///   credential](ProfileRowState::OrphanedCredential), never a config entry
///   with no matching token.
/// - Deletion and the degradation-rename mutation write config first, then
///   delete/rewrite credentials — a crash again leaves only an orphaned
///   credential (under the removed key), never a dangling reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOrder {
    /// `credentials.json` first, then `config.json`.
    CredentialsFirst,
    /// `config.json` first, then `credentials.json`.
    ConfigFirst,
}

/// Exclusive locked read-modify-write over both store files, in the given
/// [`WriteOrder`].
///
/// Acquires the exclusive lock on `.profiles.lock` **exactly once** — the
/// delta closure runs against a *fresh* re-read of both files taken inside
/// this same critical section, never through [`load_store_locked`], since
/// `File::lock`/`try_lock` block between two descriptors of the same
/// process in both directions (EX→SH and EX→EX): a nested acquisition here
/// would deadlock against itself.
///
/// Sequence: [write preamble](write_preamble) (unconditionally ensures both
/// directories exist) → open + exclusively acquire `.profiles.lock` → fresh
/// re-read via [`read_store_unlocked`] → `delta(config, credentials)` (the
/// caller re-validates any precondition against this fresh state; a stale
/// precondition fails with the caller's own typed error, and neither file is
/// written) → write both files in `order` → release (the lock file
/// descriptor drops when this function returns).
///
/// `delta` also returns an arbitrary `Out` value threaded back to the
/// caller — e.g. a displaced-credential notice or a degradation-rename
/// survivor name — so higher-level mutations built on this primitive can
/// report what happened without the store printing anything itself.
pub async fn with_locked_store<F, Out>(dirs: &AppDirs, order: WriteOrder, delta: F) -> Result<Out>
where
    F: FnOnce(Config, Credentials) -> Result<(Config, Credentials, Out)>,
{
    write_preamble(dirs).await?;

    let lock_path = dirs.config_path(LOCK_FILE_NAME).context_to()?;
    let lock_path_display = lock_path.display().to_string();
    let file = open_lock_file(&lock_path).context_to()?;

    acquire_lock(&file, LockKind::Exclusive, &lock_path_display).await?;

    let (config, credentials) = read_store_unlocked(dirs)?;
    let delta_result = delta(config, credentials);

    let (config, credentials, out) = match delta_result {
        Ok(v) => v,
        Err(e) => {
            drop(file);
            return Err(e);
        }
    };

    let write_result: Result<()> = async {
        match order {
            WriteOrder::CredentialsFirst => {
                save_credentials(dirs, &credentials).await?;
                save_config(dirs, &config).await?;
            }
            WriteOrder::ConfigFirst => {
                save_config(dirs, &config).await?;
                save_credentials(dirs, &credentials).await?;
            }
        }
        Ok(())
    }
    .await;

    drop(file);
    write_result?;
    Ok(out)
}

/// Exclusive locked read-modify-write that writes only `config.json`.
///
/// Used for mutations that never touch `credentials.json` at all — a
/// pin-only creation, a default-profile repoint, or a server-scoped CA-pin
/// rotation or clearing. Since only one file is ever written, there is no
/// crash window between two writes to reason about.
async fn with_locked_config_only<F, Out>(dirs: &AppDirs, delta: F) -> Result<Out>
where
    F: FnOnce(Config, Credentials) -> Result<(Config, Out)>,
{
    write_preamble(dirs).await?;

    let lock_path = dirs.config_path(LOCK_FILE_NAME).context_to()?;
    let lock_path_display = lock_path.display().to_string();
    let file = open_lock_file(&lock_path).context_to()?;

    acquire_lock(&file, LockKind::Exclusive, &lock_path_display).await?;

    let (config, credentials) = read_store_unlocked(dirs)?;
    let delta_result = delta(config, credentials);

    let (config, out) = match delta_result {
        Ok(v) => v,
        Err(e) => {
            drop(file);
            return Err(e);
        }
    };

    let write_result = save_config(dirs, &config).await;
    drop(file);
    write_result?;
    Ok(out)
}

// ---------------------------------------------------------------------
// Cross-file classification and resolution
// ---------------------------------------------------------------------

/// Five-state cross-file classification of a store entry, per key.
///
/// Distinct from [`ResolvedProfile`]: resolution (used by anything that
/// needs to authenticate as a profile) keys **only** on the config-side
/// `email: None` marker; classification (used by `auth list` and similar
/// display surfaces) additionally splits the same-key case into
/// [`PinOnlyStrayCredential`](ProfileRowState::PinOnlyStrayCredential) so a
/// pin-only-upgrade crash residue is never rendered as plain
/// [`PinOnly`](ProfileRowState::PinOnly).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileRowState {
    /// A full profile (`email: Some`) with a matching credential.
    Ok,
    /// A full profile (`email: Some`) with no matching credential.
    NoToken,
    /// A pin-only entry (`email: None`) with no matching credential — the
    /// ordinary, intended shape of a CA-trust-only record.
    PinOnly,
    /// A pin-only entry (`email: None`) that **also** has a same-key
    /// credential — pin-only-upgrade crash residue. Must always be surfaced
    /// distinctly, never rendered as plain [`PinOnly`](Self::PinOnly).
    PinOnlyStrayCredential,
    /// A `credentials.json` entry with no matching `config.json` entry.
    /// Never auto-deleted; only an explicit, independent removal clears it.
    OrphanedCredential,
}

/// Classify every key present in either store file.
///
/// Iterates `config.profiles` first (classifying each as
/// [`Ok`](ProfileRowState::Ok), [`NoToken`](ProfileRowState::NoToken),
/// [`PinOnly`](ProfileRowState::PinOnly), or
/// [`PinOnlyStrayCredential`](ProfileRowState::PinOnlyStrayCredential) purely
/// from `(email, has_credential)`), then adds every `credentials.tokens` key
/// absent from `config.profiles` as
/// [`OrphanedCredential`](ProfileRowState::OrphanedCredential).
#[must_use]
pub fn classify_rows(
    config: &Config,
    credentials: &Credentials,
) -> BTreeMap<ProfileName, ProfileRowState> {
    let mut rows = BTreeMap::new();

    for (name, profile) in &config.profiles {
        let has_credential = credentials.tokens.contains_key(name);
        let state = match (&profile.email, has_credential) {
            (Some(_), true) => ProfileRowState::Ok,
            (Some(_), false) => ProfileRowState::NoToken,
            (None, true) => ProfileRowState::PinOnlyStrayCredential,
            (None, false) => ProfileRowState::PinOnly,
        };
        rows.insert(name.clone(), state);
    }

    for name in credentials.tokens.keys() {
        if !config.profiles.contains_key(name) {
            rows.insert(name.clone(), ProfileRowState::OrphanedCredential);
        }
    }

    rows
}

/// Outcome of resolving a profile key for authentication purposes.
///
/// No `PartialEq`/`Eq`: [`ProfileCredential`] wraps a [`SecretString`],
/// which deliberately does not implement equality comparison. Tests match
/// on the variant instead of comparing whole values.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub enum ResolvedProfile {
    /// A full profile with a matching credential — ready to authenticate.
    LoggedIn {
        config: ProfileConfig,
        credential: ProfileCredential,
    },
    /// Not usable for authentication, naming the profile key that was
    /// looked up — whether because it does not exist (including a dangling
    /// `default_profile`), is pin-only (`email: None`, regardless of any
    /// same-key credential — resolution keys only on this, never on a
    /// credentials-side lookup), or lacks a matching credential.
    NotLoggedIn { name: ProfileName },
}

/// Resolve `name` against `config`/`credentials` for authentication.
///
/// Resolution rule: keys **only** on the config-side `email: None` marker.
/// A same-key stray credential on a pin-only entry never makes it
/// resolvable — that split is [`classify_rows`]'s concern, not this one's.
/// A missing `config.profiles` entry (including a dangling
/// `default_profile` naming a profile that no longer exists) resolves
/// [`NotLoggedIn`](ResolvedProfile::NotLoggedIn) naming `name` — never a
/// panic, never a silent fallback.
#[must_use]
pub fn resolve_profile(
    config: &Config,
    credentials: &Credentials,
    name: &ProfileName,
) -> ResolvedProfile {
    let Some(profile) = config.profiles.get(name) else {
        return ResolvedProfile::NotLoggedIn { name: name.clone() };
    };
    if profile.email.is_none() {
        return ResolvedProfile::NotLoggedIn { name: name.clone() };
    }
    match credentials.tokens.get(name) {
        Some(credential) => ResolvedProfile::LoggedIn {
            config: profile.clone(),
            credential: credential.clone(),
        },
        None => ResolvedProfile::NotLoggedIn { name: name.clone() },
    }
}

// ---------------------------------------------------------------------
// Mutation operations
// ---------------------------------------------------------------------

/// Outcome of [`upsert_profile`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpsertOutcome {
    /// The credentials-side key this write silently overwrote — an orphan
    /// or a same-key stray entry that already held a credential under the
    /// target key. `None` when no credential existed at that key before
    /// this write. The store prints nothing; the calling command uses
    /// this to print the displaced-token notice before the fact is lost.
    pub displaced_credential: Option<ProfileName>,
}

/// Insert or replace the profile at `name`.
///
/// `credential.is_some()` (creation/refresh/login) writes credentials first,
/// then config ([`WriteOrder::CredentialsFirst`]) — a crash between the two
/// leaves an [orphaned credential](ProfileRowState::OrphanedCredential),
/// never a token-less profile. `credential.is_none()` (a pin-only
/// creation/upgrade) writes only `config.json` — a single-file write with no
/// crash window, the deliberate exception to "never a token-less profile"
/// since a pin-only entry was never a token-holder to begin with.
///
/// `set_default: true` repoints `default_profile` to `name` in the same
/// locked write (used by login's insert-and-repoint).
pub async fn upsert_profile(
    dirs: &AppDirs,
    name: ProfileName,
    profile_config: ProfileConfig,
    credential: Option<ProfileCredential>,
    set_default: bool,
) -> Result<UpsertOutcome> {
    if let Some(credential) = credential {
        with_locked_store(
            dirs,
            WriteOrder::CredentialsFirst,
            move |mut config, mut credentials| {
                let displaced_credential =
                    credentials.tokens.contains_key(&name).then(|| name.clone());
                credentials.tokens.insert(name.clone(), credential);
                config.profiles.insert(name.clone(), profile_config);
                if set_default {
                    config.default_profile = Some(name);
                }
                Ok((
                    config,
                    credentials,
                    UpsertOutcome {
                        displaced_credential,
                    },
                ))
            },
        )
        .await
    } else {
        with_locked_config_only(dirs, move |mut config, _credentials| {
            config.profiles.insert(name.clone(), profile_config);
            if set_default {
                config.default_profile = Some(name);
            }
            Ok((
                config,
                UpsertOutcome {
                    displaced_credential: None,
                },
            ))
        })
        .await
    }
}

/// Repoint `default_profile` to `name`, without touching any profile entry
/// (`auth switch`'s repoint-only write — see [`upsert_profile`]'s
/// `set_default` for login's insert-and-repoint variant).
///
/// Fails with [`CliError::UnknownProfile`] when `name` is in neither store
/// file, [`StoreError::SwitchTargetOrphanedCredential`] when it is only a
/// `credentials.json` key, or [`StoreError::SwitchTargetPinOnly`] when it is
/// pin-only (`email: None`) — neither can become the default. Every decision
/// reads the state re-read under the exclusive lock.
pub async fn switch_default_profile(dirs: &AppDirs, name: ProfileName) -> Result<()> {
    with_locked_config_only(dirs, move |mut config, credentials| {
        match config.profiles.get(&name) {
            Some(profile) if profile.email.is_some() => {
                config.default_profile = Some(name);
                Ok((config, ()))
            }
            Some(_) => bail!(CliError::Store(StoreError::SwitchTargetPinOnly {
                name: name.as_str().to_string(),
            })),
            None if credentials.tokens.contains_key(&name) => {
                bail!(CliError::Store(
                    StoreError::SwitchTargetOrphanedCredential {
                        name: name.as_str().to_string(),
                    }
                ))
            }
            None => Err(unknown_profile_error(&config, &name)),
        }
    })
    .await
}

/// Build the unknown-profile error naming every stored profile (the
/// `config.json` keys, sorted, or `(none)` when empty). Shared by the
/// `--profile` resolver, `auth switch` and `auth remove`.
pub(crate) fn unknown_profile_error(
    config: &Config,
    name: &ProfileName,
) -> rootcause::Report<CliError> {
    let mut known: Vec<String> = config
        .profiles
        .keys()
        .map(|n| n.as_str().to_string())
        .collect();
    known.sort();
    let known = if known.is_empty() {
        "(none)".to_string()
    } else {
        known.join(", ")
    };
    report!(CliError::UnknownProfile {
        name: name.as_str().to_string(),
        known,
    })
}

/// Outcome of [`apply_server_trust`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustOutcome {
    /// Every entry whose server matched got the new pin.
    Rotated { names: Vec<ProfileName> },
    /// No entry matched: a pin-only entry was created.
    CreatedPinOnly { name: ProfileName },
}

/// Pin `pem` on every entry (full and pin-only) whose stored server equals
/// `server`, or create a pin-only entry when none matches. One exclusive,
/// config-only locked write; the match decision is made on the state re-read
/// under the lock, never on any earlier load.
///
/// `server` is a normalized server URL (the `capture_server_url` output).
/// Fails with [`StoreError::PinOnlyNameExhausted`], writing nothing, when the
/// new entry cannot be named.
pub async fn apply_server_trust(
    dirs: &AppDirs,
    server: String,
    pem: String,
) -> Result<TrustOutcome> {
    with_locked_config_only(dirs, move |mut config, credentials| {
        let mut names = Vec::new();
        for (name, profile) in config.profiles.iter_mut() {
            if profile.server == server {
                profile.ca_pem = Some(pem.clone());
                names.push(name.clone());
            }
        }
        if !names.is_empty() {
            return Ok((config, TrustOutcome::Rotated { names }));
        }

        let (host, port) = parse_host_port(&server)?;
        let config_keys: BTreeSet<ProfileName> = config.profiles.keys().cloned().collect();
        let credential_keys: BTreeSet<ProfileName> = credentials.tokens.keys().cloned().collect();
        let name =
            derive_host_form_name(&config_keys, &credential_keys, &host, port, &server, None)
                .map_err(|e| {
                    report!(CliError::Store(StoreError::PinOnlyNameExhausted {
                        reason: e.to_string(),
                    }))
                })?;
        config
            .profiles
            .insert(name.clone(), ProfileConfig::new(server, None, Some(pem)));
        Ok((config, TrustOutcome::CreatedPinOnly { name }))
    })
    .await
}

/// Outcome of [`forget_server_trust`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetOutcome {
    /// Full profiles whose pin was cleared.
    pub cleared: Vec<ProfileName>,
    /// Pin-only entries deleted outright.
    pub deleted: Vec<ProfileName>,
}

/// Whether `profile` holds CA trust that `ca forget` can remove: a pin, or a
/// pin-only entry (`email: None`).
pub(crate) fn holds_forgettable_trust(profile: &ProfileConfig) -> bool {
    profile.ca_pem.is_some() || profile.email.is_none()
}

/// Clear the pin of every full profile on `server` and delete every pin-only
/// entry on it, in one exclusive, config-only locked write. The match set is
/// re-derived from the state re-read under the lock; an empty set fails with
/// [`StoreError::NothingToForget`] and writes nothing. `default_profile`
/// changes only when it names a deleted pin-only entry (a hand-edited store):
/// it is then cleared.
pub async fn forget_server_trust(dirs: &AppDirs, server: String) -> Result<ForgetOutcome> {
    with_locked_config_only(dirs, move |mut config, _credentials| {
        let mut cleared = Vec::new();
        let mut deleted = Vec::new();
        for (name, profile) in config.profiles.iter_mut() {
            if profile.server != server || !holds_forgettable_trust(profile) {
                continue;
            }
            if profile.email.is_none() {
                deleted.push(name.clone());
            } else {
                profile.ca_pem = None;
                cleared.push(name.clone());
            }
        }
        if cleared.is_empty() && deleted.is_empty() {
            bail!(CliError::Store(StoreError::NothingToForget { server }));
        }
        for name in &deleted {
            config.profiles.remove(name);
            if config.default_profile.as_ref() == Some(name) {
                config.default_profile = None;
            }
        }
        Ok((config, ForgetOutcome { cleared, deleted }))
    })
    .await
}

/// Outcome of [`remove_profile`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveOutcome {
    /// A plain removal (including a credential-only orphan removal).
    /// `default_cleared` is `true` when this removal cleared
    /// `default_profile` under the sole-full-profile rule.
    Deleted { default_cleared: bool },
    /// The trust-preserving degradation: `name` was the last (full or
    /// pin-only) entry for its normalized server and carried a pin, so
    /// instead of a plain delete the same locked write degraded it to a
    /// renamed pin-only survivor at `survivor_name`.
    Degraded {
        survivor_name: ProfileName,
        default_cleared: bool,
    },
}

/// Parse `server` (an already-normalized server URL) into `(host, port)` for
/// [`derive_host_form_name`].
///
/// `pub(crate)`: also reused by `commands::auth`'s post-grant identity-derived
/// naming (`derive_default_profile_name` needs the same `(host, port)` split).
pub(crate) fn parse_host_port(server: &str) -> Result<(String, Option<u16>)> {
    let parsed = url::Url::parse(server).map_err(|e| {
        report!(CliError::Other(format!(
            "invalid server URL '{server}': {e}"
        )))
    })?;
    let host = parsed
        .host_str()
        .ok_or_else(|| {
            report!(CliError::Other(format!(
                "server URL '{server}' has no host"
            )))
        })?
        .to_string();
    Ok((host, parsed.port()))
}

/// Remove the profile at `name`.
///
/// Three cases, all in one locked, config-first write
/// ([`WriteOrder::ConfigFirst`]):
///
/// - `name` is a `credentials.json`-only orphan (no `config.json` entry):
///   removes only the credentials entry.
/// - `name` is a full or pin-only profile that is **not** the last (full or
///   pin-only) entry for its normalized server (or has no CA pin): a plain
///   delete — removes the config entry, then the credentials entry.
/// - `name` is a **full, pinned** profile that **is** the last entry for its
///   server: the trust-preserving degradation-rename. The survivor's name is
///   derived via the [`derive_host_form_name`] naming helper (passing `Some(&name)` as
///   `extra_collision` to avoid landing on the key being freed); its
///   [`PinOnlyNamingError::Exhausted`] failure is threaded as
///   [`StoreError::DegradationRenameExhausted`], a typed mutation failure
///   distinct from [`CliError::UnknownProfile`] — when it fires, neither
///   file is written (the delta closure returns before any write happens).
///   The write order is the same config-first deletion order used by a
///   plain delete: a crash between the config rewrite and the credentials
///   deletion surfaces an independently-removable
///   [`OrphanedCredential`](ProfileRowState::OrphanedCredential) under the
///   **old** key.
///
/// `default_profile` follows the sole-full-profile rule: removing
/// the current default while it is the only full profile in the store
/// clears it; removing the current default while another full profile
/// remains fails with [`StoreError::DefaultProfileRemovalBlocked`] instead
/// (the caller must switch first); removing a pin-only entry that a
/// hand-edited store names as the default also clears it; removing a
/// non-default profile — pinned,
/// last-of-server or not — never touches `default_profile`.
pub async fn remove_profile(dirs: &AppDirs, name: ProfileName) -> Result<RemoveOutcome> {
    with_locked_store(
        dirs,
        WriteOrder::ConfigFirst,
        move |mut config, mut credentials| {
            let Some(profile) = config.profiles.get(&name).cloned() else {
                // Credential-only orphan removal: no config.json entry at all.
                if credentials.tokens.remove(&name).is_none() {
                    return Err(unknown_profile_error(&config, &name));
                }
                return Ok((
                    config,
                    credentials,
                    RemoveOutcome::Deleted {
                        default_cleared: false,
                    },
                ));
            };

            let full_profile_count = config
                .profiles
                .values()
                .filter(|p| p.email.is_some())
                .count();
            let is_full = profile.email.is_some();
            let is_sole_full_profile = is_full && full_profile_count == 1;
            let was_default = config.default_profile.as_ref() == Some(&name);

            if was_default && is_full && !is_sole_full_profile {
                bail!(CliError::Store(StoreError::DefaultProfileRemovalBlocked {
                    name: name.as_str().to_string(),
                }));
            }
            // Past the check above, a removed default is the only full profile
            // or a pin-only entry. Neither may leave a dangling default.
            let default_cleared = was_default;

            let has_pin = profile.ca_pem.is_some();
            let is_last_for_server = !config
                .profiles
                .iter()
                .any(|(other_name, other)| other_name != &name && other.server == profile.server);

            if is_full && has_pin && is_last_for_server {
                let (host, port) = parse_host_port(&profile.server)?;
                let config_keys: BTreeSet<ProfileName> = config
                    .profiles
                    .keys()
                    .filter(|k| *k != &name)
                    .cloned()
                    .collect();
                let credential_keys: BTreeSet<ProfileName> =
                    credentials.tokens.keys().cloned().collect();

                let survivor_name = derive_host_form_name(
                    &config_keys,
                    &credential_keys,
                    &host,
                    port,
                    &profile.server,
                    Some(&name),
                )
                .map_err(|e| {
                    report!(CliError::Store(StoreError::DegradationRenameExhausted {
                        reason: e.to_string(),
                    }))
                })?;

                config.profiles.remove(&name);
                config.profiles.insert(
                    survivor_name.clone(),
                    ProfileConfig::new(profile.server.clone(), None, profile.ca_pem.clone()),
                );
                if default_cleared {
                    config.default_profile = None;
                }
                credentials.tokens.remove(&name);

                return Ok((
                    config,
                    credentials,
                    RemoveOutcome::Degraded {
                        survivor_name,
                        default_cleared,
                    },
                ));
            }

            config.profiles.remove(&name);
            if default_cleared {
                config.default_profile = None;
            }
            credentials.tokens.remove(&name);

            Ok((
                config,
                credentials,
                RemoveOutcome::Deleted { default_cleared },
            ))
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dirs() -> (tempfile::TempDir, tempfile::TempDir, AppDirs) {
        let config_dir = tempfile::tempdir().expect("temp config dir");
        let state_dir = tempfile::tempdir().expect("temp state dir");
        let dirs = AppDirs::resolve("cli", Some(config_dir.path()), Some(state_dir.path()))
            .expect("resolve AppDirs");
        (config_dir, state_dir, dirs)
    }

    fn sample_config() -> Config {
        let a: ProfileName = "prod".parse().expect("valid name");
        let b: ProfileName = "staging".parse().expect("valid name");
        let mut profiles = BTreeMap::new();
        profiles.insert(
            a.clone(),
            ProfileConfig::new(
                "https://prod.example.com".into(),
                Some("a@example.com".into()),
                None,
            ),
        );
        profiles.insert(
            b,
            ProfileConfig::new(
                "https://staging.example.com".into(),
                None,
                Some("-----BEGIN CERTIFICATE-----\nABC\n-----END CERTIFICATE-----\n".into()),
            ),
        );
        Config {
            profiles,
            default_profile: Some(a),
        }
    }

    fn sample_credentials() -> Credentials {
        let a: ProfileName = "prod".parse().expect("valid name");
        let mut tokens = BTreeMap::new();
        tokens.insert(a, ProfileCredential::new(SecretString::new("tok-value")));
        Credentials { tokens }
    }

    #[test]
    fn keyed_config_roundtrip_preserves_default_profile_and_entries() {
        let original = sample_config();
        let json = serde_json::to_string(&original).expect("serialize");
        let parsed: Config = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.default_profile, original.default_profile);
        assert_eq!(parsed.profiles.len(), original.profiles.len());
        for (name, cfg) in &original.profiles {
            assert_eq!(parsed.profiles.get(name), Some(cfg));
        }
    }

    #[test]
    fn keyed_credentials_roundtrip() {
        let original = sample_credentials();
        let json = serde_json::to_string(&original).expect("serialize");
        let parsed: Credentials = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.tokens.len(), original.tokens.len());
        for (name, cred) in &original.tokens {
            let parsed_cred = parsed.tokens.get(name).expect("present");
            assert_eq!(
                parsed_cred.token.expose_secret(),
                cred.token.expose_secret()
            );
        }
    }

    /// Real-deserialization proof: a legacy scalar `config.json` (pre-profile
    /// shape) must load as an *empty* profile set, not error and not silently
    /// resurrect a phantom profile.
    #[test]
    fn legacy_scalar_config_deserializes_as_empty_profile_set() {
        let legacy = r#"{"server":"https://example.com","ca_pem":"-----BEGIN CERTIFICATE-----\nX\n-----END CERTIFICATE-----\n"}"#;
        let parsed: Config =
            serde_json::from_str(legacy).expect("deserialize legacy scalar config");
        assert!(parsed.profiles.is_empty());
        assert_eq!(parsed.default_profile, None);
    }

    /// Real-deserialization proof: a legacy scalar `credentials.json` must
    /// load as an empty token map.
    #[test]
    fn legacy_scalar_credentials_deserializes_as_empty_token_set() {
        let legacy = r#"{"token":"some-old-token"}"#;
        let parsed: Credentials =
            serde_json::from_str(legacy).expect("deserialize legacy scalar credentials");
        assert!(parsed.tokens.is_empty());
    }

    #[test]
    fn secret_string_never_appears_in_debug_output() {
        let creds = sample_credentials();
        let debug = format!("{creds:?}");
        assert!(
            !debug.contains("tok-value"),
            "raw token leaked into Debug output: {debug}"
        );

        let cred = ProfileCredential::new(SecretString::new("another-secret"));
        let debug = format!("{cred:?}");
        assert!(
            !debug.contains("another-secret"),
            "raw token leaked into Debug output: {debug}"
        );
    }

    #[tokio::test]
    async fn missing_files_load_as_default() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let config = load_config(&dirs).await.expect("load missing config");
        assert!(config.profiles.is_empty());
        assert_eq!(config.default_profile, None);

        let creds = load_credentials(&dirs)
            .await
            .expect("load missing credentials");
        assert!(creds.tokens.is_empty());
    }

    #[tokio::test]
    async fn save_then_load_config_roundtrips_through_disk() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let original = sample_config();
        save_config(&dirs, &original).await.expect("save config");
        let loaded = load_config(&dirs).await.expect("load config");
        assert_eq!(loaded.default_profile, original.default_profile);
        assert_eq!(loaded.profiles.len(), original.profiles.len());
    }

    #[tokio::test]
    async fn save_then_load_credentials_roundtrips_through_disk() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let original = sample_credentials();
        save_credentials(&dirs, &original)
            .await
            .expect("save credentials");
        let loaded = load_credentials(&dirs).await.expect("load credentials");
        assert_eq!(loaded.tokens.len(), original.tokens.len());
    }

    /// Seam isolation: two distinct temp `AppDirs` handles must never observe
    /// each other's on-disk state.
    #[tokio::test]
    async fn two_temp_handles_are_fully_isolated() {
        let (_cfg_dir_a, _state_dir_a, dirs_a) = test_dirs();
        let (_cfg_dir_b, _state_dir_b, dirs_b) = test_dirs();

        let mut config_a = Config::default();
        let name_a: ProfileName = "handle-a".parse().expect("valid name");
        config_a.profiles.insert(
            name_a.clone(),
            ProfileConfig::new("https://a.example.com".into(), None, None),
        );
        config_a.default_profile = Some(name_a);
        save_config(&dirs_a, &config_a).await.expect("save a");

        // dirs_b never had anything written to it — must still load empty.
        let loaded_b = load_config(&dirs_b).await.expect("load b");
        assert!(
            loaded_b.profiles.is_empty(),
            "handle b observed handle a's on-disk state"
        );

        let loaded_a = load_config(&dirs_a).await.expect("load a");
        assert_eq!(loaded_a.profiles.len(), 1);
    }

    // -- fail-closed unlocked read primitive --------------------------------

    fn write_raw_config(dirs: &AppDirs, raw: &str) {
        let path = dirs.config_path("config.json").expect("config path");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, raw).expect("write raw config");
    }

    fn write_raw_credentials(dirs: &AppDirs, raw: &str) {
        let path = dirs.state_path("credentials.json").expect("state path");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, raw).expect("write raw credentials");
    }

    #[tokio::test]
    async fn invalid_profile_name_key_in_config_names_path_and_key() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let bad_key = format!("alice{}bob", '\u{200B}');
        write_raw_config(
            &dirs,
            &format!(r#"{{"profiles":{{"{bad_key}":{{"server":"https://x"}}}}}}"#),
        );

        let err = load_config(&dirs).await.expect_err("must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("config.json"), "got: {msg}");
        assert!(msg.contains(&bad_key), "got: {msg}");
    }

    #[tokio::test]
    async fn invalid_profile_name_key_in_credentials_names_path_and_key_no_token_leak() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let bad_key = format!("alice{}bob", '\u{200B}');
        write_raw_credentials(
            &dirs,
            &format!(r#"{{"tokens":{{"{bad_key}":{{"token":"super-secret-token"}}}}}}"#),
        );

        let err = load_credentials(&dirs).await.expect_err("must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("credentials.json"), "got: {msg}");
        assert!(msg.contains(&bad_key), "got: {msg}");
        assert!(
            !msg.contains("super-secret-token"),
            "token material leaked into error: {msg}"
        );
    }

    #[tokio::test]
    async fn malformed_default_profile_name_names_path_and_reason() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let bad_name = format!("alice{}bob", '\u{200B}');
        write_raw_config(&dirs, &format!(r#"{{"default_profile":"{bad_name}"}}"#));

        let err = load_config(&dirs).await.expect_err("must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("config.json"), "got: {msg}");
        assert!(msg.contains("default_profile"), "got: {msg}");
    }

    #[tokio::test]
    async fn top_level_array_in_config_is_rejected_not_empty_store() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_config(&dirs, "[]");

        let err = load_config(&dirs)
            .await
            .expect_err("a top-level array must not load as empty store");
        assert!(err.to_string().contains("config.json"));
    }

    #[tokio::test]
    async fn top_level_array_in_credentials_is_rejected_not_empty_store() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_credentials(&dirs, "[]");

        let err = load_credentials(&dirs)
            .await
            .expect_err("a top-level array must not load as empty store");
        assert!(err.to_string().contains("credentials.json"));
    }

    #[tokio::test]
    async fn populated_top_level_array_in_config_is_rejected() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_config(&dirs, r#"[{"server":"https://x"}, "name"]"#);

        let err = load_config(&dirs).await.expect_err("must fail closed");
        assert!(err.to_string().contains("config.json"));
    }

    #[tokio::test]
    async fn non_object_profile_value_names_path_shape_reason_and_key() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_config(&dirs, r#"{"profiles":{"k":["https://x"]}}"#);

        let err = load_config(&dirs).await.expect_err("must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("config.json"), "got: {msg}");
        assert!(msg.contains('k'), "got: {msg}");
    }

    #[tokio::test]
    async fn plain_string_profile_value_is_rejected() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_config(&dirs, r#"{"profiles":{"k":"https://x"}}"#);

        let err = load_config(&dirs).await.expect_err("must fail closed");
        assert!(err.to_string().contains("config.json"));
    }

    #[tokio::test]
    async fn non_object_token_value_names_path_shape_reason_key_no_token_leak() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_credentials(&dirs, r#"{"tokens":{"k":["opaquetoken"]}}"#);

        let err = load_credentials(&dirs).await.expect_err("must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("credentials.json"), "got: {msg}");
        assert!(msg.contains('k'), "got: {msg}");
        assert!(
            !msg.contains("opaquetoken"),
            "token material leaked into error: {msg}"
        );
    }

    #[tokio::test]
    async fn wrong_typed_default_profile_fails_at_shape_gate() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        for raw_value in ["[]", "{}", "42"] {
            write_raw_config(&dirs, &format!(r#"{{"default_profile":{raw_value}}}"#));
            let err = load_config(&dirs)
                .await
                .expect_err("wrong-typed default_profile must fail at the shape gate");
            assert!(err.to_string().contains("config.json"), "got: {err}");
        }
    }

    #[test]
    fn legacy_scalar_files_still_load_empty_through_primitive() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_config(
            &dirs,
            r#"{"server":"https://example.com","ca_pem":"-----BEGIN CERTIFICATE-----\nX\n-----END CERTIFICATE-----\n"}"#,
        );
        write_raw_credentials(&dirs, r#"{"token":"some-old-token"}"#);

        let (config, credentials) = read_store_unlocked(&dirs).expect("loads through primitive");
        assert!(config.profiles.is_empty());
        assert_eq!(config.default_profile, None);
        assert!(credentials.tokens.is_empty());
    }

    #[tokio::test]
    async fn valid_files_roundtrip_through_read_store_unlocked() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let original_config = sample_config();
        let original_credentials = sample_credentials();
        save_config(&dirs, &original_config)
            .await
            .expect("save config");
        save_credentials(&dirs, &original_credentials)
            .await
            .expect("save credentials");

        let (config, credentials) = read_store_unlocked(&dirs).expect("read via primitive");
        assert_eq!(config.default_profile, original_config.default_profile);
        assert_eq!(config.profiles.len(), original_config.profiles.len());
        assert_eq!(credentials.tokens.len(), original_credentials.tokens.len());
        for (name, cred) in &original_credentials.tokens {
            let loaded_cred = credentials.tokens.get(name).expect("present");
            assert_eq!(
                loaded_cred.token.expose_secret(),
                cred.token.expose_secret()
            );
        }
    }

    // -- advisory locking: bounded acquisition, locked RMW, degradation -----

    /// Spawns a dedicated OS thread — outside the Tokio runtime, never
    /// `spawn_blocking` — that opens `lock_path` and takes `kind` via the
    /// *blocking* `File::lock`/`lock_shared`, to simulate a wedged holder.
    /// Blocks (via a real channel `recv`, not a Tokio timer) until the
    /// thread has actually acquired the lock before returning, so the caller
    /// never probes contention before it genuinely exists. Returns a sender
    /// to signal release and the thread's `JoinHandle`.
    fn spawn_wedged_holder(
        lock_path: std::path::PathBuf,
        kind: LockKind,
    ) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let join = std::thread::spawn(move || {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&lock_path)
                .expect("open lock file for wedged holder");
            match kind {
                LockKind::Exclusive => file.lock().expect("blocking exclusive lock"),
                LockKind::Shared => file.lock_shared().expect("blocking shared lock"),
            }
            ready_tx.send(()).expect("signal holder ready");
            match release_rx.recv() {
                Ok(()) | Err(_) => {}
            }
            drop(file);
        });
        ready_rx.recv().expect("wait for wedged holder to acquire");
        (release_tx, join)
    }

    #[tokio::test(start_paused = true)]
    async fn bounded_shared_acquisition_against_wedged_exclusive_holder_times_out() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        dirs.ensure_dirs().await.expect("ensure dirs");
        let lock_path = dirs.config_path(LOCK_FILE_NAME).expect("lock path");

        let (release_tx, join) = spawn_wedged_holder(lock_path, LockKind::Exclusive);

        let err = load_store_locked(&dirs)
            .await
            .expect_err("bounded shared acquisition against a wedged exclusive holder must fail");
        let msg = err.to_string();
        assert!(msg.contains(LOCK_FILE_NAME), "got: {msg}");

        release_tx.send(()).expect("release wedged holder");
        join.join().expect("holder thread panicked");
    }

    #[tokio::test(start_paused = true)]
    async fn bounded_exclusive_acquisition_against_wedged_holder_times_out() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        dirs.ensure_dirs().await.expect("ensure dirs");
        let lock_path = dirs.config_path(LOCK_FILE_NAME).expect("lock path");

        let (release_tx, join) = spawn_wedged_holder(lock_path, LockKind::Exclusive);

        let err = with_locked_store(&dirs, WriteOrder::ConfigFirst, |config, creds| {
            Ok((config, creds, ()))
        })
        .await
        .expect_err("bounded exclusive acquisition against a wedged holder must fail");
        let msg = err.to_string();
        assert!(msg.contains(LOCK_FILE_NAME), "got: {msg}");

        release_tx.send(()).expect("release wedged holder");
        join.join().expect("holder thread panicked");
    }

    #[tokio::test(start_paused = true)]
    async fn first_run_write_creates_missing_dirs_before_locking() {
        // `tempfile::tempdir()` itself creates its directory, so nest one
        // level further to get genuinely-absent config/state directories —
        // proving the write preamble creates them, not merely that they
        // pre-exist as empty temp dirs.
        let (cfg_root, state_root, _dirs) = test_dirs();
        let config_dir = cfg_root.path().join("fresh-config");
        let state_dir = state_root.path().join("fresh-state");
        let dirs = AppDirs::resolve("cli", Some(&config_dir), Some(&state_dir))
            .expect("resolve AppDirs over not-yet-created dirs");
        assert!(!dirs.config_dir().exists());
        assert!(!dirs.state_dir().exists());

        with_locked_store(&dirs, WriteOrder::ConfigFirst, |mut config, creds| {
            let name: ProfileName = "fresh".parse().expect("valid name");
            config.profiles.insert(
                name.clone(),
                ProfileConfig::new("https://fresh.example.com".into(), None, None),
            );
            config.default_profile = Some(name);
            Ok((config, creds, ()))
        })
        .await
        .expect("locked rmw on fresh home");

        assert!(dirs.config_dir().is_dir());
        assert!(dirs.state_dir().is_dir());
        let loaded = load_config(&dirs)
            .await
            .expect("load after first-run write");
        assert_eq!(loaded.profiles.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_write_before_locked_rmw_survives_via_reread() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();

        // The caller's "initial load", taken before it decided to write —
        // deliberately stale by the time the locked RMW below re-reads.
        let stale = load_config(&dirs).await.expect("initial load");
        assert!(stale.profiles.is_empty());

        // A racing writer lands a profile directly, unlocked, in between.
        let existing: ProfileName = "existing".parse().expect("valid name");
        let mut concurrent_config = Config::default();
        concurrent_config.profiles.insert(
            existing.clone(),
            ProfileConfig::new("https://existing.example.com".into(), None, None),
        );
        save_config(&dirs, &concurrent_config)
            .await
            .expect("concurrent save");

        let new_name: ProfileName = "new".parse().expect("valid name");
        let existing_for_delta = existing.clone();
        with_locked_store(&dirs, WriteOrder::ConfigFirst, move |mut config, creds| {
            assert!(
                config.profiles.contains_key(&existing_for_delta),
                "delta must observe the fresh re-read, not the caller's stale initial load"
            );
            config.profiles.insert(
                new_name,
                ProfileConfig::new("https://new.example.com".into(), None, None),
            );
            Ok((config, creds, ()))
        })
        .await
        .expect("locked rmw");

        let final_config = load_config(&dirs).await.expect("final load");
        assert_eq!(final_config.profiles.len(), 2);
        assert!(final_config.profiles.contains_key(&existing));
    }

    #[tokio::test(start_paused = true)]
    async fn locked_write_and_shared_load_do_not_deadlock() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        dirs.ensure_dirs().await.expect("ensure dirs");

        let write_fut = with_locked_store(&dirs, WriteOrder::ConfigFirst, |config, creds| {
            Ok((config, creds, ()))
        });
        let read_fut = load_store_locked(&dirs);
        let (write_res, read_res) = tokio::join!(write_fut, read_fut);
        write_res.expect("locked write must complete");
        read_res.expect("shared load must complete");
    }

    #[tokio::test(start_paused = true)]
    async fn shared_load_never_observes_torn_write() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        dirs.ensure_dirs().await.expect("ensure dirs");
        let lock_path = dirs.config_path(LOCK_FILE_NAME).expect("lock path");
        let config_path = dirs.config_path("config.json").expect("config path");
        let creds_path = dirs.state_path("credentials.json").expect("state path");

        let name: ProfileName = "torn".parse().expect("valid name");
        let mut config = Config::default();
        config.profiles.insert(
            name.clone(),
            ProfileConfig::new("https://torn.example.com".into(), None, None),
        );
        let config_json = serde_json::to_string_pretty(&config).expect("serialize config");

        let mut creds = Credentials::default();
        creds.tokens.insert(
            name.clone(),
            ProfileCredential::new(SecretString::new("torn-token")),
        );
        let creds_json = serde_json::to_string_pretty(&creds).expect("serialize credentials");

        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let join = std::thread::spawn(move || {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&lock_path)
                .expect("open lock file");
            file.lock().expect("blocking exclusive lock");
            // Write only `config.json` first: on disk, right now, the store
            // is genuinely torn (a profile with no matching credential).
            std::fs::write(&config_path, &config_json).expect("write config (torn state)");
            ready_tx.send(()).expect("signal torn state is on disk");
            release_rx.recv().expect("wait for release");
            std::fs::write(&creds_path, &creds_json).expect("write credentials");
            drop(file);
        });

        ready_rx
            .recv()
            .expect("wait for torn write to land on disk");

        let dirs_for_read = dirs.clone();
        let read_handle = tokio::spawn(async move { load_store_locked(&dirs_for_read).await });

        release_tx.send(()).expect("release wedged holder");
        tokio::task::spawn_blocking(move || join.join().expect("holder thread panicked"))
            .await
            .expect("join task");

        let (config, credentials) = read_handle
            .await
            .expect("read task")
            .expect("locked read must succeed");
        assert!(config.profiles.contains_key(&name));
        assert!(
            credentials.tokens.contains_key(&name),
            "shared-locked load must never observe a token-less profile mid-write"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn read_over_read_only_home_degrades_to_unlocked_read() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        dirs.ensure_dirs().await.expect("ensure dirs");
        let original = sample_config();
        save_config(&dirs, &original).await.expect("save config");

        let config_dir = dirs.config_dir().to_path_buf();
        let probe_path = config_dir.join(".rootcheck");

        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config_dir, std::fs::Permissions::from_mode(0o500))
            .expect("chmod config dir to 0o500");

        // Root ignores directory permissions; skip gracefully when so.
        if std::fs::File::create(&probe_path).is_ok() {
            match std::fs::remove_file(&probe_path) {
                Ok(()) | Err(_) => {}
            }
            std::fs::set_permissions(&config_dir, std::fs::Permissions::from_mode(0o700))
                .expect("restore config dir permissions");
            eprintln!(
                "skipping read_over_read_only_home_degrades_to_unlocked_read: \
                 running as root, directory permissions are not enforced"
            );
            return;
        }

        let result = load_store_locked(&dirs).await;
        std::fs::set_permissions(&config_dir, std::fs::Permissions::from_mode(0o700))
            .expect("restore config dir permissions");

        let (config, _credentials) = result.expect("read-only HOME must degrade, not fail");
        assert_eq!(config.default_profile, original.default_profile);
        assert_eq!(config.profiles.len(), original.profiles.len());
    }

    #[tokio::test(start_paused = true)]
    async fn load_over_preexisting_dirs_never_changes_their_permissions() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        dirs.ensure_dirs().await.expect("ensure dirs");

        use std::os::unix::fs::PermissionsExt;
        let mode_before = std::fs::metadata(dirs.config_dir())
            .expect("config dir metadata")
            .permissions()
            .mode();

        load_store_locked(&dirs)
            .await
            .expect("load over pre-existing dirs");

        let mode_after = std::fs::metadata(dirs.config_dir())
            .expect("config dir metadata")
            .permissions()
            .mode();
        assert_eq!(
            mode_before, mode_after,
            "a load over pre-existing dirs must never change their permissions"
        );
    }

    // -- cross-file classification and resolution ---------------------------

    fn full_profile(server: &str, email: &str) -> ProfileConfig {
        ProfileConfig::new(server.to_string(), Some(email.to_string()), None)
    }

    fn pin_only_profile(server: &str) -> ProfileConfig {
        ProfileConfig::new(server.to_string(), None, Some("pem-data".to_string()))
    }

    fn cred(token: &str) -> ProfileCredential {
        ProfileCredential::new(SecretString::new(token.to_string()))
    }

    #[test]
    fn classify_full_profile_without_credential_is_no_token() {
        let name: ProfileName = "no-token".parse().expect("valid name");
        let mut config = Config::default();
        config.profiles.insert(
            name.clone(),
            full_profile("https://a.example.com", "a@example.com"),
        );
        let credentials = Credentials::default();

        let rows = classify_rows(&config, &credentials);
        assert_eq!(rows.get(&name), Some(&ProfileRowState::NoToken));

        match resolve_profile(&config, &credentials, &name) {
            ResolvedProfile::NotLoggedIn { name: n } => assert_eq!(n, name),
            other => panic!("expected NotLoggedIn, got {other:?}"),
        }
    }

    #[test]
    fn classify_orphaned_credential_is_kept_and_classified() {
        let name: ProfileName = "orphan".parse().expect("valid name");
        let config = Config::default();
        let mut credentials = Credentials::default();
        credentials
            .tokens
            .insert(name.clone(), cred("orphan-token"));

        let rows = classify_rows(&config, &credentials);
        assert_eq!(rows.get(&name), Some(&ProfileRowState::OrphanedCredential));

        match resolve_profile(&config, &credentials, &name) {
            ResolvedProfile::NotLoggedIn { name: n } => assert_eq!(n, name),
            other => panic!("expected NotLoggedIn, got {other:?}"),
        }
    }

    #[test]
    fn classify_same_key_stray_is_pin_only_stray_never_plain_pin_only() {
        let name: ProfileName = "stray".parse().expect("valid name");
        let mut config = Config::default();
        config
            .profiles
            .insert(name.clone(), pin_only_profile("https://b.example.com"));
        let mut credentials = Credentials::default();
        credentials.tokens.insert(name.clone(), cred("stray-token"));

        let rows = classify_rows(&config, &credentials);
        assert_eq!(
            rows.get(&name),
            Some(&ProfileRowState::PinOnlyStrayCredential),
            "a same-key stray must never classify as plain PinOnly"
        );

        // Resolution keys only on config-side `email: None` — never on the
        // credentials-side lookup — so this still resolves NotLoggedIn.
        match resolve_profile(&config, &credentials, &name) {
            ResolvedProfile::NotLoggedIn { name: n } => assert_eq!(n, name),
            other => panic!("expected NotLoggedIn, got {other:?}"),
        }
    }

    #[test]
    fn dangling_default_profile_resolves_not_logged_in_naming_it() {
        let missing: ProfileName = "ghost".parse().expect("valid name");
        let config = Config {
            default_profile: Some(missing.clone()),
            ..Config::default()
        };
        let credentials = Credentials::default();

        match resolve_profile(&config, &credentials, &missing) {
            ResolvedProfile::NotLoggedIn { name } => assert_eq!(name, missing),
            other => panic!("expected NotLoggedIn naming the dangling default, got {other:?}"),
        }
    }

    // -- directional write order: crash simulations --------------------------

    #[tokio::test]
    async fn creation_crash_after_credentials_write_yields_orphan_not_token_less_profile() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let name: ProfileName = "created".parse().expect("valid name");

        // Creation writes credentials.json first; simulate a crash right
        // after that write by never writing config.json at all.
        let mut credentials = Credentials::default();
        credentials.tokens.insert(name.clone(), cred("fresh-token"));
        save_credentials(&dirs, &credentials)
            .await
            .expect("save credentials (simulated first half of creation)");

        let (config, credentials) = read_store_unlocked(&dirs).expect("read after crash");
        assert!(
            !config.profiles.contains_key(&name),
            "config.json must never have observed the entry"
        );
        let rows = classify_rows(&config, &credentials);
        assert_eq!(
            rows.get(&name),
            Some(&ProfileRowState::OrphanedCredential),
            "a creation crash must yield an orphaned credential, never a token-less profile"
        );
    }

    #[tokio::test]
    async fn deletion_crash_after_config_write_yields_orphan_under_removed_key() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let name: ProfileName = "deleted".parse().expect("valid name");

        let mut config = Config::default();
        config.profiles.insert(
            name.clone(),
            full_profile("https://c.example.com", "c@example.com"),
        );
        let mut credentials = Credentials::default();
        credentials
            .tokens
            .insert(name.clone(), cred("about-to-be-deleted"));
        save_config(&dirs, &config)
            .await
            .expect("save initial config");
        save_credentials(&dirs, &credentials)
            .await
            .expect("save initial credentials");

        // Deletion writes config.json first (entry removed); simulate a
        // crash right after that write by never removing the credential.
        config.profiles.remove(&name);
        save_config(&dirs, &config)
            .await
            .expect("save config (simulated first half of deletion)");

        let (config, credentials) = read_store_unlocked(&dirs).expect("read after crash");
        assert!(!config.profiles.contains_key(&name));
        let rows = classify_rows(&config, &credentials);
        assert_eq!(
            rows.get(&name),
            Some(&ProfileRowState::OrphanedCredential),
            "a deletion crash must surface the residue as an orphaned credential under the removed key"
        );
    }

    #[tokio::test]
    async fn refresh_crash_after_credentials_write_yields_fresh_token_and_stale_config() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let name: ProfileName = "refreshed".parse().expect("valid name");

        let mut config = Config::default();
        config.profiles.insert(
            name.clone(),
            full_profile("https://d.example.com", "old@example.com"),
        );
        let mut credentials = Credentials::default();
        credentials.tokens.insert(name.clone(), cred("old-token"));
        save_config(&dirs, &config)
            .await
            .expect("save initial config");
        save_credentials(&dirs, &credentials)
            .await
            .expect("save initial credentials");

        // Refresh writes credentials.json first (fresh token) then would
        // rewrite config.json (e.g. a re-confirmed email); simulate a crash
        // right after the credentials write by never touching config.json.
        let mut refreshed_credentials = Credentials::default();
        refreshed_credentials
            .tokens
            .insert(name.clone(), cred("fresh-token"));
        save_credentials(&dirs, &refreshed_credentials)
            .await
            .expect("save refreshed credentials (simulated first half of refresh)");

        let (config, credentials) = read_store_unlocked(&dirs).expect("read after crash");
        let rows = classify_rows(&config, &credentials);
        assert_eq!(rows.get(&name), Some(&ProfileRowState::Ok));

        match resolve_profile(&config, &credentials, &name) {
            ResolvedProfile::LoggedIn {
                config: c,
                credential,
            } => {
                assert_eq!(
                    credential.token.expose_secret(),
                    "fresh-token",
                    "credential must carry the fresh token"
                );
                assert_eq!(
                    c.email.as_deref(),
                    Some("old@example.com"),
                    "config entry must remain stale — the crash never let the config rewrite land"
                );
            }
            other => panic!("expected LoggedIn, got {other:?}"),
        }
    }

    // -- mutation ops: upsert, switch, bulk update ---------------------------

    #[tokio::test(start_paused = true)]
    async fn upsert_profile_overwrite_reports_displaced_credential() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let name: ProfileName = "reused".parse().expect("valid name");

        // Pre-existing orphan credential occupying the target key.
        let mut credentials = Credentials::default();
        credentials
            .tokens
            .insert(name.clone(), cred("stale-orphan-token"));
        save_credentials(&dirs, &credentials)
            .await
            .expect("seed orphan credential");

        let outcome = upsert_profile(
            &dirs,
            name.clone(),
            full_profile("https://e.example.com", "e@example.com"),
            Some(cred("new-token")),
            false,
        )
        .await
        .expect("upsert must succeed");

        assert_eq!(
            outcome.displaced_credential,
            Some(name.clone()),
            "overwriting an existing credentials-side key must report the displaced key"
        );

        let (config, credentials) = read_store_unlocked(&dirs).expect("read after upsert");
        assert_eq!(
            classify_rows(&config, &credentials).get(&name),
            Some(&ProfileRowState::Ok)
        );
        assert_eq!(
            credentials
                .tokens
                .get(&name)
                .expect("present")
                .token
                .expose_secret(),
            "new-token"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn upsert_profile_pin_only_is_single_file_config_only_write() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let name: ProfileName = "pinned".parse().expect("valid name");

        let outcome = upsert_profile(
            &dirs,
            name.clone(),
            pin_only_profile("https://f.example.com"),
            None,
            false,
        )
        .await
        .expect("pin-only upsert must succeed");
        assert_eq!(outcome.displaced_credential, None);

        let (config, credentials) = read_store_unlocked(&dirs).expect("read after upsert");
        assert_eq!(
            classify_rows(&config, &credentials).get(&name),
            Some(&ProfileRowState::PinOnly)
        );
        assert!(
            credentials.tokens.is_empty(),
            "pin-only creation must never touch credentials.json"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn switch_default_profile_repoints_without_touching_entries() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let a: ProfileName = "switch-a".parse().expect("valid name");
        let b: ProfileName = "switch-b".parse().expect("valid name");
        let mut config = Config::default();
        config.profiles.insert(
            a.clone(),
            full_profile("https://g.example.com", "a@example.com"),
        );
        config.profiles.insert(
            b.clone(),
            full_profile("https://h.example.com", "b@example.com"),
        );
        config.default_profile = Some(a);
        save_config(&dirs, &config).await.expect("save config");

        switch_default_profile(&dirs, b.clone())
            .await
            .expect("switch must succeed");

        let loaded = load_config(&dirs).await.expect("load config");
        assert_eq!(loaded.default_profile, Some(b));
        assert_eq!(loaded.profiles.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn switch_default_profile_rejects_pin_only_target() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let name: ProfileName = "pin-target".parse().expect("valid name");
        let mut config = Config::default();
        config
            .profiles
            .insert(name.clone(), pin_only_profile("https://i.example.com"));
        save_config(&dirs, &config).await.expect("save config");

        let err = switch_default_profile(&dirs, name)
            .await
            .expect_err("switching to a pin-only profile must fail");
        match err.current_context() {
            CliError::Store(StoreError::SwitchTargetPinOnly { name }) => {
                assert_eq!(name, "pin-target");
            }
            other => panic!("expected SwitchTargetPinOnly, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn switch_default_profile_rejects_unknown_target() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let name: ProfileName = "nope".parse().expect("valid name");

        let err = switch_default_profile(&dirs, name)
            .await
            .expect_err("switching to an unknown profile must fail");
        match err.current_context() {
            CliError::UnknownProfile { name, known } => {
                assert_eq!(name, "nope");
                assert_eq!(known, "(none)");
            }
            other => panic!("expected UnknownProfile, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn switch_default_profile_unknown_lists_stored_names() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let mut config = Config::default();
        for n in ["zeta", "alpha"] {
            config.profiles.insert(
                n.parse().expect("valid name"),
                full_profile("https://j.example.com", "x@example.com"),
            );
        }
        save_config(&dirs, &config).await.expect("save config");

        let err = switch_default_profile(&dirs, "nope".parse().expect("valid name"))
            .await
            .expect_err("unknown target must fail");
        match err.current_context() {
            CliError::UnknownProfile { name, known } => {
                assert_eq!(name, "nope");
                assert_eq!(known, "alpha, zeta");
            }
            other => panic!("expected UnknownProfile, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn switch_default_profile_rejects_orphan_target_and_keeps_default() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let alice: ProfileName = "alice".parse().expect("valid name");
        let ghost: ProfileName = "ghost".parse().expect("valid name");
        let mut config = Config::default();
        config.profiles.insert(
            alice.clone(),
            full_profile("https://k.example.com", "a@example.com"),
        );
        config.default_profile = Some(alice.clone());
        save_config(&dirs, &config).await.expect("save config");
        let mut creds = Credentials::default();
        creds.tokens.insert(alice.clone(), cred("tok-a"));
        creds.tokens.insert(ghost.clone(), cred("tok-g"));
        save_credentials(&dirs, &creds).await.expect("save creds");

        let err = switch_default_profile(&dirs, ghost)
            .await
            .expect_err("orphan target must fail");
        assert!(matches!(
            err.current_context(),
            CliError::Store(StoreError::SwitchTargetOrphanedCredential { .. })
        ));
        let text = err.to_string();
        assert!(text.contains("orphaned credential"), "{text}");
        assert!(text.contains("`uptrakit auth remove ghost`"), "{text}");
        assert!(
            text.contains("`uptrakit auth login --profile ghost`"),
            "{text}"
        );
        assert!(!text.contains("tok-g"));
        let loaded = load_config(&dirs).await.expect("load config");
        assert_eq!(loaded.default_profile, Some(alice));
    }

    #[tokio::test(start_paused = true)]
    async fn switch_default_profile_pin_only_text_names_marker_and_login_remedy() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let name: ProfileName = "pin-text".parse().expect("valid name");
        let mut config = Config::default();
        config
            .profiles
            .insert(name.clone(), pin_only_profile("https://l.example.com"));
        save_config(&dirs, &config).await.expect("save config");

        let err = switch_default_profile(&dirs, name)
            .await
            .expect_err("pin-only target must fail");
        let text = err.to_string();
        assert!(text.contains("(pin only)"), "{text}");
        assert!(
            text.contains("`uptrakit auth login --profile pin-text`"),
            "{text}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn switch_default_profile_racing_a_removal_fails_and_keeps_default() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let keeper: ProfileName = "keeper".parse().expect("valid name");
        let target: ProfileName = "target".parse().expect("valid name");
        let mut config = Config::default();
        config.profiles.insert(
            keeper.clone(),
            full_profile("https://m.example.com", "k@example.com"),
        );
        config.profiles.insert(
            target.clone(),
            full_profile("https://n.example.com", "t@example.com"),
        );
        config.default_profile = Some(keeper.clone());
        save_config(&dirs, &config).await.expect("save config");

        // A shared holder blocks the exclusive lock of the switch. It does not
        // block a shared load, so a switch that decides on a load from before
        // the lock still sees the target.
        let lock_path = dirs.config_path(LOCK_FILE_NAME).expect("lock path");
        let (release_tx, join) = spawn_wedged_holder(lock_path, LockKind::Shared);
        let mut switch = std::pin::pin!(switch_default_profile(&dirs, target.clone()));
        assert!(
            tokio::time::timeout(LOCK_RETRY_INTERVAL * 5, switch.as_mut())
                .await
                .is_err(),
            "the switch must wait for the store lock"
        );

        // The removal lands while the switch waits.
        config.profiles.remove(&target);
        save_config(&dirs, &config).await.expect("remove target");
        release_tx.send(()).expect("release lock holder");
        join.join().expect("holder thread panicked");

        let err = switch
            .await
            .expect_err("a switch to a removed profile must fail");
        match err.current_context() {
            CliError::UnknownProfile { name, known } => {
                assert_eq!(name, "target");
                assert_eq!(known, "keeper");
            }
            other => panic!("expected UnknownProfile, got {other:?}"),
        }
        let loaded = load_config(&dirs).await.expect("load config");
        assert_eq!(loaded.default_profile, Some(keeper));
        assert!(!loaded.profiles.contains_key(&target));
    }

    // -- remove_profile: plain delete, orphan removal, defaults --------------

    #[tokio::test(start_paused = true)]
    async fn remove_profile_unknown_key_fails() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let name: ProfileName = "absent".parse().expect("valid name");
        let mut config = Config::default();
        for key in ["bob", "alice"] {
            config.profiles.insert(
                key.parse().expect("valid name"),
                full_profile("https://m.example.com", "u@example.com"),
            );
        }
        save_config(&dirs, &config).await.expect("save config");

        let err = remove_profile(&dirs, name)
            .await
            .expect_err("removing an absent key must fail");
        match err.current_context() {
            CliError::UnknownProfile { name, known } => {
                assert_eq!(name, "absent");
                assert_eq!(known, "alice, bob");
            }
            other => panic!("expected UnknownProfile, got {other:?}"),
        }
        let loaded = load_config(&dirs).await.expect("load config");
        assert_eq!(loaded.profiles.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn remove_profile_orphan_only_removes_credential() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let name: ProfileName = "orphan-only".parse().expect("valid name");
        let mut credentials = Credentials::default();
        credentials.tokens.insert(name.clone(), cred("orphan"));
        save_credentials(&dirs, &credentials)
            .await
            .expect("save credentials");

        let outcome = remove_profile(&dirs, name.clone())
            .await
            .expect("orphan-only removal must succeed");
        assert_eq!(
            outcome,
            RemoveOutcome::Deleted {
                default_cleared: false
            }
        );

        let loaded = load_credentials(&dirs).await.expect("load credentials");
        assert!(!loaded.tokens.contains_key(&name));
    }

    #[tokio::test(start_paused = true)]
    async fn remove_profile_plain_delete_not_last_of_server() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let a: ProfileName = "shared-a".parse().expect("valid name");
        let b: ProfileName = "shared-b".parse().expect("valid name");
        let mut config = Config::default();
        config.profiles.insert(
            a.clone(),
            full_profile("https://shared.example.com", "a@example.com"),
        );
        config
            .profiles
            .insert(b.clone(), pin_only_profile("https://shared.example.com"));
        let mut credentials = Credentials::default();
        credentials.tokens.insert(a.clone(), cred("tok-a"));
        save_config(&dirs, &config).await.expect("save config");
        save_credentials(&dirs, &credentials)
            .await
            .expect("save credentials");

        let outcome = remove_profile(&dirs, a.clone())
            .await
            .expect("plain delete must succeed");
        assert_eq!(
            outcome,
            RemoveOutcome::Deleted {
                default_cleared: false
            }
        );

        let (config, credentials) = read_store_unlocked(&dirs).expect("read after removal");
        assert!(!config.profiles.contains_key(&a));
        assert!(!credentials.tokens.contains_key(&a));
        assert!(
            config.profiles.contains_key(&b),
            "the sibling pin-only entry for the same server must survive untouched"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn remove_profile_blocked_when_default_and_other_full_profiles_remain() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let a: ProfileName = "default-a".parse().expect("valid name");
        let b: ProfileName = "other-full-b".parse().expect("valid name");
        let mut config = Config::default();
        config.profiles.insert(
            a.clone(),
            full_profile("https://j.example.com", "a@example.com"),
        );
        config.profiles.insert(
            b.clone(),
            full_profile("https://k.example.com", "b@example.com"),
        );
        config.default_profile = Some(a.clone());
        save_config(&dirs, &config).await.expect("save config");

        let err = remove_profile(&dirs, a)
            .await
            .expect_err("removing the default while another full profile remains must fail");
        match err.current_context() {
            CliError::Store(StoreError::DefaultProfileRemovalBlocked { .. }) => {}
            other => panic!("expected DefaultProfileRemovalBlocked, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn remove_profile_blocks_a_pinned_default_while_another_full_profile_remains() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let a: ProfileName = "default-a".parse().expect("valid name");
        let b: ProfileName = "other-full-b".parse().expect("valid name");
        let mut config = Config::default();
        // `a` also meets the rule that keeps the pin of a last entry. The
        // default check comes first.
        config.profiles.insert(
            a.clone(),
            ProfileConfig::new(
                "https://j.example.com".to_string(),
                Some("a@example.com".to_string()),
                Some("pem-data".to_string()),
            ),
        );
        config.profiles.insert(
            b.clone(),
            full_profile("https://k.example.com", "b@example.com"),
        );
        config.default_profile = Some(a.clone());
        let mut credentials = Credentials::default();
        credentials.tokens.insert(a.clone(), cred("tok-a"));
        credentials.tokens.insert(b, cred("tok-b"));
        save_config(&dirs, &config).await.expect("save config");
        save_credentials(&dirs, &credentials)
            .await
            .expect("save credentials");
        let files = [
            dirs.config_path("config.json").expect("config path"),
            dirs.state_path("credentials.json").expect("state path"),
        ];
        let before = files
            .each_ref()
            .map(|f| std::fs::read(f).expect("read store"));

        let err = remove_profile(&dirs, a)
            .await
            .expect_err("a pin must not lift the default check");
        match err.current_context() {
            CliError::Store(StoreError::DefaultProfileRemovalBlocked { name }) => {
                assert_eq!(name, "default-a");
            }
            other => panic!("expected DefaultProfileRemovalBlocked, got {other:?}"),
        }
        let after = files
            .each_ref()
            .map(|f| std::fs::read(f).expect("read store"));
        assert_eq!(after, before, "both files are byte-for-byte the same");
    }

    // -- degradation-rename mutation ------------------------------------------

    #[tokio::test(start_paused = true)]
    async fn remove_profile_degrades_last_pinned_of_server_instead_of_deleting() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let name: ProfileName = "victim".parse().expect("valid name");
        let server = "https://victim.example.com";
        let mut config = Config::default();
        config.profiles.insert(
            name.clone(),
            ProfileConfig::new(
                server.to_string(),
                Some("victim@example.com".to_string()),
                Some("pem-data".to_string()),
            ),
        );
        config.default_profile = Some(name.clone());
        let mut credentials = Credentials::default();
        credentials
            .tokens
            .insert(name.clone(), cred("victim-token"));
        save_config(&dirs, &config).await.expect("save config");
        save_credentials(&dirs, &credentials)
            .await
            .expect("save credentials");

        let outcome = remove_profile(&dirs, name.clone())
            .await
            .expect("degradation-rename must succeed");
        let RemoveOutcome::Degraded {
            survivor_name,
            default_cleared,
        } = outcome
        else {
            panic!("expected Degraded outcome, got {outcome:?}");
        };
        assert!(
            default_cleared,
            "removing the sole full profile must clear default_profile"
        );
        assert_ne!(survivor_name, name);

        let (config, credentials) = read_store_unlocked(&dirs).expect("read after degradation");
        assert!(
            !config.profiles.contains_key(&name),
            "old key must be gone from config"
        );
        assert!(
            !credentials.tokens.contains_key(&name),
            "old key's credential must be gone"
        );
        assert_eq!(config.default_profile, None);
        let survivor = config
            .profiles
            .get(&survivor_name)
            .expect("survivor present");
        assert_eq!(survivor.email, None, "survivor must be pin-only");
        assert_eq!(survivor.ca_pem.as_deref(), Some("pem-data"));
        assert_eq!(survivor.server, server);
    }

    /// Runs the real mutation and fails only its credentials write: a directory
    /// sits at the temp path of the atomic `credentials.json` replacement.
    #[tokio::test(start_paused = true)]
    async fn remove_profile_failed_credentials_write_leaves_orphan_under_old_key() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let name: ProfileName = "victim".parse().expect("valid name");
        let server = "https://victim.example.com";
        let mut config = Config::default();
        config.profiles.insert(
            name.clone(),
            ProfileConfig::new(
                server.to_string(),
                Some("victim@example.com".to_string()),
                Some("pem-data".to_string()),
            ),
        );
        let mut credentials = Credentials::default();
        credentials
            .tokens
            .insert(name.clone(), cred("victim-token"));
        save_config(&dirs, &config).await.expect("save config");
        save_credentials(&dirs, &credentials)
            .await
            .expect("save credentials");
        let blocker = dirs
            .state_path(".credentials.json.tmp")
            .expect("state path");
        std::fs::create_dir(&blocker).expect("block the credentials write");

        remove_profile(&dirs, name.clone())
            .await
            .expect_err("the blocked credentials write must fail the removal");

        let (config, credentials) = read_store_unlocked(&dirs).expect("read after failure");
        let rows = classify_rows(&config, &credentials);
        let survivor: ProfileName = "victim.example.com".parse().expect("valid name");
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(
            rows.get(&name),
            Some(&ProfileRowState::OrphanedCredential),
            "config.json is written first, so the residue is the old key's credential"
        );
        assert_eq!(rows.get(&survivor), Some(&ProfileRowState::PinOnly));
    }

    #[tokio::test]
    async fn degradation_order_crash_surfaces_orphan_under_old_key() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let name: ProfileName = "degrading".parse().expect("valid name");
        let server = "https://degrading.example.com";
        let mut config = Config::default();
        config.profiles.insert(
            name.clone(),
            ProfileConfig::new(
                server.to_string(),
                Some("degrading@example.com".to_string()),
                Some("pem-data".to_string()),
            ),
        );
        let mut credentials = Credentials::default();
        credentials
            .tokens
            .insert(name.clone(), cred("degrading-token"));
        save_config(&dirs, &config).await.expect("save config");
        save_credentials(&dirs, &credentials)
            .await
            .expect("save credentials");

        // Compute the same survivor name the real degradation mutation would
        // derive, then simulate the crash: write config.json with the
        // degradation already applied (old key gone, survivor present), but
        // never remove the old key's credential.
        let config_keys: BTreeSet<ProfileName> = BTreeSet::new();
        let credential_keys: BTreeSet<ProfileName> = credentials.tokens.keys().cloned().collect();
        let survivor_name = derive_host_form_name(
            &config_keys,
            &credential_keys,
            "degrading.example.com",
            None,
            server,
            Some(&name),
        )
        .expect("naming must succeed for a fresh host");

        let mut degraded_config = config.clone();
        degraded_config.profiles.remove(&name);
        degraded_config.profiles.insert(
            survivor_name.clone(),
            ProfileConfig::new(server.to_string(), None, Some("pem-data".to_string())),
        );
        save_config(&dirs, &degraded_config)
            .await
            .expect("save config (simulated first half of degradation)");

        let (config, credentials) = read_store_unlocked(&dirs).expect("read after crash");
        let rows = classify_rows(&config, &credentials);
        assert_eq!(
            rows.get(&name),
            Some(&ProfileRowState::OrphanedCredential),
            "the old key's credential must survive as an independently-removable orphan"
        );
        assert_eq!(rows.get(&survivor_name), Some(&ProfileRowState::PinOnly));
    }

    #[tokio::test(start_paused = true)]
    async fn degradation_rename_exhaustion_is_typed_and_leaves_both_files_unchanged() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let host = "exhausted.example.com";
        let server = "https://exhausted.example.com";
        let victim: ProfileName = "victim-exhausted".parse().expect("valid name");

        // Occupy every candidate name derive_host_form_name would ever try
        // for this host/server, using the real helper so the occupying set
        // matches production behavior exactly.
        let mut occupying: BTreeSet<ProfileName> = BTreeSet::new();
        let empty: BTreeSet<ProfileName> = BTreeSet::new();
        while let Ok(candidate) =
            derive_host_form_name(&occupying, &empty, host, None, server, None)
        {
            occupying.insert(candidate);
        }
        assert!(
            occupying.len() > 1,
            "sanity: must have generated more than just the unsuffixed candidate"
        );

        let mut config = Config::default();
        for (i, occupied_name) in occupying.iter().enumerate() {
            config.profiles.insert(
                occupied_name.clone(),
                pin_only_profile(&format!("https://unrelated-{i}.example.com")),
            );
        }
        config.profiles.insert(
            victim.clone(),
            ProfileConfig::new(
                server.to_string(),
                Some("victim@example.com".to_string()),
                Some("pem-data".to_string()),
            ),
        );
        let mut credentials = Credentials::default();
        credentials
            .tokens
            .insert(victim.clone(), cred("victim-token"));
        save_config(&dirs, &config).await.expect("save config");
        save_credentials(&dirs, &credentials)
            .await
            .expect("save credentials");

        let config_path = dirs.config_path("config.json").expect("config path");
        let creds_path = dirs.state_path("credentials.json").expect("creds path");
        let config_bytes_before = std::fs::read(&config_path).expect("read config bytes");
        let creds_bytes_before = std::fs::read(&creds_path).expect("read creds bytes");

        let err = remove_profile(&dirs, victim)
            .await
            .expect_err("degradation-rename must exhaust and fail");
        match err.current_context() {
            CliError::Store(StoreError::DegradationRenameExhausted { .. }) => {}
            other => panic!("expected DegradationRenameExhausted, got {other:?}"),
        }

        let config_bytes_after = std::fs::read(&config_path).expect("read config bytes");
        let creds_bytes_after = std::fs::read(&creds_path).expect("read creds bytes");
        assert_eq!(
            config_bytes_before, config_bytes_after,
            "config.json must be byte-unchanged when the naming helper exhausts"
        );
        assert_eq!(
            creds_bytes_before, creds_bytes_after,
            "credentials.json must be byte-unchanged when the naming helper exhausts"
        );
    }

    // -- apply_server_trust / forget_server_trust ----------------------------

    const SRV_A: &str = "https://a.example.com";

    fn pname(s: &str) -> ProfileName {
        s.parse().expect("valid name")
    }

    fn full(server: &str, pem: Option<&str>) -> ProfileConfig {
        ProfileConfig::new(
            server.to_string(),
            Some("u@e.com".to_string()),
            pem.map(str::to_string),
        )
    }

    fn pinned_only(server: &str, pem: &str) -> ProfileConfig {
        ProfileConfig::new(server.to_string(), None, Some(pem.to_string()))
    }

    #[tokio::test(start_paused = true)]
    async fn apply_server_trust_rotates_every_match_and_only_matches() {
        let (_c, _s, dirs) = test_dirs();
        let mut config = Config::default();
        config
            .profiles
            .insert(pname("alice"), full(SRV_A, Some("PEM-OLD")));
        config.profiles.insert(pname("bob"), full(SRV_A, None));
        config
            .profiles
            .insert(pname("a.example.com"), pinned_only(SRV_A, "PEM-OLD"));
        config
            .profiles
            .insert(pname("carol"), full("https://c.example.com", Some("PEM-C")));
        config.default_profile = Some(pname("carol"));
        save_config(&dirs, &config).await.expect("save");

        let outcome = apply_server_trust(&dirs, SRV_A.to_string(), "PEM-NEW".to_string())
            .await
            .expect("rotate");
        assert_eq!(
            outcome,
            TrustOutcome::Rotated {
                names: vec![pname("a.example.com"), pname("alice"), pname("bob")]
            }
        );
        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(loaded.profiles.len(), 4);
        for key in ["alice", "bob", "a.example.com"] {
            assert_eq!(
                loaded.profiles[&pname(key)].ca_pem.as_deref(),
                Some("PEM-NEW"),
                "{key}"
            );
        }
        assert_eq!(
            loaded.profiles[&pname("carol")].ca_pem.as_deref(),
            Some("PEM-C")
        );
        assert_eq!(
            loaded.profiles[&pname("bob")].email.as_deref(),
            Some("u@e.com")
        );
        assert_eq!(loaded.profiles[&pname("a.example.com")].email, None);
        assert_eq!(loaded.default_profile, Some(pname("carol")));
    }

    async fn trust_new_entry(
        config: Config,
        credentials: Option<Credentials>,
    ) -> (tempfile::TempDir, tempfile::TempDir, AppDirs, ProfileName) {
        let (c, s, dirs) = test_dirs();
        save_config(&dirs, &config).await.expect("save");
        if let Some(creds) = credentials {
            save_credentials(&dirs, &creds).await.expect("save creds");
        }
        let outcome = apply_server_trust(
            &dirs,
            "https://ctl.example.com".to_string(),
            "PEM-C".to_string(),
        )
        .await
        .expect("create pin-only");
        match outcome {
            TrustOutcome::CreatedPinOnly { name } => (c, s, dirs, name),
            other => panic!("expected CreatedPinOnly, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn apply_server_trust_creates_bare_host_form_pin_only_entry() {
        let (_c, _s, dirs, name) = trust_new_entry(Config::default(), None).await;
        assert_eq!(name, pname("ctl.example.com"));
        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(loaded.profiles.len(), 1);
        let entry = &loaded.profiles[&name];
        assert_eq!(entry.server, "https://ctl.example.com");
        assert_eq!(entry.email, None);
        assert_eq!(entry.ca_pem.as_deref(), Some("PEM-C"));
        assert_eq!(loaded.default_profile, None);
    }

    #[tokio::test(start_paused = true)]
    async fn apply_server_trust_suffixes_against_a_config_holder_of_the_bare_name() {
        let mut config = Config::default();
        config.profiles.insert(
            pname("ctl.example.com"),
            full("https://other.example.com", None),
        );
        let (_c, _s, dirs, name) = trust_new_entry(config, None).await;
        assert_eq!(name, pname("ctl.example.com-a73286"));
        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(loaded.profiles.len(), 2);
        assert_eq!(
            loaded.profiles[&pname("ctl.example.com")].server,
            "https://other.example.com"
        );
        assert_eq!(loaded.profiles[&name].ca_pem.as_deref(), Some("PEM-C"));
    }

    #[tokio::test(start_paused = true)]
    async fn apply_server_trust_suffixes_against_an_orphan_credentials_key() {
        let mut creds = Credentials::default();
        creds
            .tokens
            .insert(pname("ctl.example.com"), cred("tok-orphan"));
        let (_c, _s, dirs, name) = trust_new_entry(Config::default(), Some(creds)).await;
        assert_eq!(name, pname("ctl.example.com-a73286"));

        let config = load_config(&dirs).await.expect("load");
        assert_eq!(
            config.profiles.keys().collect::<Vec<_>>(),
            vec![&name],
            "config.json holds exactly the suffixed pin-only entry"
        );
        let credentials = load_credentials(&dirs).await.expect("load creds");
        assert_eq!(credentials.tokens.len(), 1, "credentials.json unchanged");
        assert!(credentials.tokens.contains_key(&pname("ctl.example.com")));
        let rows = classify_rows(&config, &credentials);
        assert_eq!(
            rows[&pname("ctl.example.com")],
            ProfileRowState::OrphanedCredential
        );
        assert_eq!(rows[&name], ProfileRowState::PinOnly);
    }

    #[tokio::test(start_paused = true)]
    async fn apply_server_trust_creation_writes_no_credentials() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let mut creds = Credentials::default();
        creds
            .tokens
            .insert(pname("ctl.example.com"), cred("tok-orphan"));
        save_credentials(&dirs, &creds).await.expect("seed creds");
        let credentials_path = dirs
            .state_path("credentials.json")
            .expect("credentials path");
        let before = std::fs::read(&credentials_path).expect("read credentials");
        // Each credentials write goes through this path, so it fails now.
        let blocker = dirs
            .state_path(".credentials.json.tmp")
            .expect("state path");
        std::fs::create_dir(&blocker).expect("block the credentials write");

        let outcome = apply_server_trust(
            &dirs,
            "https://ctl.example.com".to_string(),
            "PEM-C".to_string(),
        )
        .await
        .expect("the creation needs no credentials write");

        let name = pname("ctl.example.com-a73286");
        assert_eq!(outcome, TrustOutcome::CreatedPinOnly { name: name.clone() });
        let config = load_config(&dirs).await.expect("load config");
        assert_eq!(config.profiles[&name].ca_pem.as_deref(), Some("PEM-C"));
        let after = std::fs::read(&credentials_path).expect("read credentials");
        assert_eq!(after, before, "credentials.json is byte-for-byte the same");
    }

    #[tokio::test(start_paused = true)]
    async fn apply_server_trust_names_the_entry_from_keys_read_under_the_lock() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        save_config(&dirs, &Config::default())
            .await
            .expect("seed config");

        // A shared holder blocks the exclusive lock of the write. It does not
        // block a shared load, so a name that comes from a load before the
        // lock does not see the keys that land below.
        let lock_path = dirs.config_path(LOCK_FILE_NAME).expect("lock path");
        let (release_tx, join) = spawn_wedged_holder(lock_path, LockKind::Shared);
        let mut trust = std::pin::pin!(apply_server_trust(
            &dirs,
            "https://ctl.example.com".to_string(),
            "PEM-C".to_string(),
        ));
        assert!(
            tokio::time::timeout(LOCK_RETRY_INTERVAL * 5, trust.as_mut())
                .await
                .is_err(),
            "the trust write must wait for the store lock"
        );

        // The bare name and the short suffixed name are both taken while the
        // write waits, one in each file.
        let holder = pname("ctl.example.com");
        let orphan = pname("ctl.example.com-a73286");
        let mut config = Config::default();
        config
            .profiles
            .insert(holder.clone(), full("https://other.example.com", None));
        save_config(&dirs, &config).await.expect("take bare name");
        let mut creds = Credentials::default();
        creds.tokens.insert(orphan.clone(), cred("tok-orphan"));
        save_credentials(&dirs, &creds)
            .await
            .expect("take short suffix");
        release_tx.send(()).expect("release lock holder");
        join.join().expect("holder thread panicked");

        let outcome = trust.await.expect("the write must succeed");
        let TrustOutcome::CreatedPinOnly { name } = outcome else {
            panic!("expected CreatedPinOnly, got {outcome:?}");
        };
        assert!(
            name.as_str().starts_with(orphan.as_str()) && name != orphan,
            "both keys that landed before the lock must widen the suffix: {name}"
        );
        let config = load_config(&dirs).await.expect("load config");
        assert_eq!(config.profiles.len(), 2);
        assert_eq!(
            config.profiles[&holder].server, "https://other.example.com",
            "the entry that landed before the lock is intact"
        );
        assert_eq!(config.profiles[&name].ca_pem.as_deref(), Some("PEM-C"));
    }

    #[tokio::test(start_paused = true)]
    async fn apply_server_trust_widens_the_suffix_when_the_short_one_is_taken() {
        let mut config = Config::default();
        config.profiles.insert(
            pname("ctl.example.com"),
            full("https://other.example.com", None),
        );
        config.profiles.insert(
            pname("ctl.example.com-a73286"),
            full("https://other2.example.com", None),
        );
        let (_c, _s, _dirs, name) = trust_new_entry(config, None).await;
        let digest = {
            use sha2::{Digest as _, Sha256};
            Sha256::digest(b"https://ctl.example.com")
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        assert_eq!(
            name.as_str(),
            format!(
                "ctl.example.com-{}",
                digest.chars().take(7).collect::<String>()
            )
        );
    }

    #[tokio::test(start_paused = true)]
    async fn apply_server_trust_exhaustion_fails_naming_the_key_and_writes_nothing() {
        let (_c, _s, dirs) = test_dirs();
        let server = "https://ctl.example.com";
        let digest = {
            use sha2::{Digest as _, Sha256};
            Sha256::digest(server.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let mut config = Config::default();
        config.profiles.insert(
            pname("ctl.example.com"),
            full("https://other.example.com", None),
        );
        for width in 6..=64 {
            config.profiles.insert(
                pname(&format!(
                    "ctl.example.com-{}",
                    digest.chars().take(width).collect::<String>()
                )),
                full("https://other.example.com", None),
            );
        }
        save_config(&dirs, &config).await.expect("save");
        let before = std::fs::read(dirs.config_path("config.json").expect("path")).expect("read");

        let err = apply_server_trust(&dirs, server.to_string(), "PEM-C".to_string())
            .await
            .expect_err("exhausted");
        match err.current_context() {
            CliError::Store(StoreError::PinOnlyNameExhausted { reason }) => {
                assert!(
                    reason.contains(&format!("ctl.example.com-{digest}")),
                    "{reason}"
                );
                assert!(reason.contains("uptrakit auth remove"), "{reason}");
            }
            other => panic!("expected PinOnlyNameExhausted, got {other:?}"),
        }
        let after = std::fs::read(dirs.config_path("config.json").expect("path")).expect("read");
        assert_eq!(before, after);
    }

    #[tokio::test(start_paused = true)]
    async fn forget_server_trust_clears_full_deletes_pin_only_and_keeps_others() {
        let (_c, _s, dirs) = test_dirs();
        let ctl = "https://ctl.example.com";
        let mut config = Config::default();
        config
            .profiles
            .insert(pname("alice"), full(ctl, Some("PEM-C")));
        config.profiles.insert(pname("zed"), full(ctl, None));
        config
            .profiles
            .insert(pname("ctl.example.com"), pinned_only(ctl, "PEM-C"));
        config
            .profiles
            .insert(pname("carol"), full("https://c.example.com", Some("PEM-K")));
        config.default_profile = Some(pname("alice"));
        save_config(&dirs, &config).await.expect("save");

        let outcome = forget_server_trust(&dirs, ctl.to_string())
            .await
            .expect("forget");
        assert_eq!(outcome.cleared, vec![pname("alice")]);
        assert_eq!(outcome.deleted, vec![pname("ctl.example.com")]);

        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(loaded.profiles[&pname("alice")].ca_pem, None);
        assert!(loaded.profiles[&pname("alice")].email.is_some());
        assert!(!loaded.profiles.contains_key(&pname("ctl.example.com")));
        assert!(loaded.profiles.contains_key(&pname("zed")));
        assert_eq!(
            loaded.profiles[&pname("carol")].ca_pem.as_deref(),
            Some("PEM-K")
        );
        assert_eq!(loaded.default_profile, Some(pname("alice")));
    }

    #[tokio::test(start_paused = true)]
    async fn forget_server_trust_deletes_a_pin_only_entry_without_a_pin() {
        let (_c, _s, dirs) = test_dirs();
        let mut config = Config::default();
        config.profiles.insert(
            pname("a.example.com"),
            ProfileConfig::new(SRV_A.to_string(), None, None),
        );
        save_config(&dirs, &config).await.expect("save");
        let outcome = forget_server_trust(&dirs, SRV_A.to_string())
            .await
            .expect("forget");
        assert_eq!(outcome.deleted, vec![pname("a.example.com")]);
        assert!(outcome.cleared.is_empty());
        assert!(load_config(&dirs).await.expect("load").profiles.is_empty());
    }

    // -- two Controllers on one host at different subpaths --------------------

    const SUB_A: &str = "https://h.example.com/a";
    const SUB_B: &str = "https://h.example.com/b";

    async fn subpath_store() -> (tempfile::TempDir, tempfile::TempDir, AppDirs) {
        let (c, s, dirs) = test_dirs();
        let mut config = Config::default();
        config
            .profiles
            .insert(pname("alice"), full(SUB_A, Some("PEM-A")));
        config
            .profiles
            .insert(pname("bob"), full(SUB_B, Some("PEM-B")));
        save_config(&dirs, &config).await.expect("save");
        (c, s, dirs)
    }

    #[tokio::test(start_paused = true)]
    async fn apply_server_trust_leaves_another_subpath_of_the_host_alone() {
        let (_c, _s, dirs) = subpath_store().await;
        let outcome = apply_server_trust(&dirs, SUB_B.to_string(), "PEM-NEW".to_string())
            .await
            .expect("rotate");
        assert_eq!(
            outcome,
            TrustOutcome::Rotated {
                names: vec![pname("bob")]
            }
        );
        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(
            loaded.profiles[&pname("alice")].ca_pem.as_deref(),
            Some("PEM-A")
        );
        assert_eq!(
            loaded.profiles[&pname("bob")].ca_pem.as_deref(),
            Some("PEM-NEW")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn forget_server_trust_leaves_another_subpath_of_the_host_alone() {
        let (_c, _s, dirs) = subpath_store().await;
        let outcome = forget_server_trust(&dirs, SUB_B.to_string())
            .await
            .expect("forget");
        assert_eq!(outcome.cleared, vec![pname("bob")]);
        assert!(outcome.deleted.is_empty());
        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(
            loaded.profiles[&pname("alice")].ca_pem.as_deref(),
            Some("PEM-A")
        );
        assert_eq!(loaded.profiles[&pname("bob")].ca_pem, None);
    }

    #[tokio::test(start_paused = true)]
    async fn remove_profile_keeps_the_pin_when_only_another_subpath_of_the_host_remains() {
        let (_c, _s, dirs) = subpath_store().await;
        let outcome = remove_profile(&dirs, pname("alice")).await.expect("remove");
        let RemoveOutcome::Degraded { survivor_name, .. } = outcome else {
            panic!("the last entry of its server must keep the pin, got {outcome:?}");
        };
        let loaded = load_config(&dirs).await.expect("load");
        let survivor = &loaded.profiles[&survivor_name];
        assert_eq!(survivor.server, SUB_A);
        assert_eq!(survivor.email, None);
        assert_eq!(survivor.ca_pem.as_deref(), Some("PEM-A"));
        assert_eq!(loaded.profiles[&pname("bob")].server, SUB_B);
    }

    /// Only a hand-edited store can name a pin-only entry as the default.
    /// Deleting that entry must not leave `default_profile` dangling.
    #[tokio::test(start_paused = true)]
    async fn deleting_a_pin_only_default_clears_default_profile() {
        let mut config = Config::default();
        config
            .profiles
            .insert(pname("a.example.com"), pinned_only(SRV_A, "PEM-A"));
        config
            .profiles
            .insert(pname("bob"), full("https://b.example.com", None));
        config.default_profile = Some(pname("a.example.com"));

        let (_c, _s, dirs) = test_dirs();
        save_config(&dirs, &config).await.expect("save");
        let outcome = remove_profile(&dirs, pname("a.example.com"))
            .await
            .expect("remove");
        assert_eq!(
            outcome,
            RemoveOutcome::Deleted {
                default_cleared: true
            }
        );
        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(loaded.default_profile, None);

        let (_c, _s, dirs) = test_dirs();
        save_config(&dirs, &config).await.expect("save");
        forget_server_trust(&dirs, SRV_A.to_string())
            .await
            .expect("forget");
        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(loaded.default_profile, None);
        assert!(loaded.profiles.contains_key(&pname("bob")));
    }

    #[tokio::test(start_paused = true)]
    async fn forget_server_trust_with_only_unpinned_full_profiles_fails_and_writes_nothing() {
        let (_c, _s, dirs) = test_dirs();
        let mut config = Config::default();
        config.profiles.insert(pname("alice"), full(SRV_A, None));
        config
            .profiles
            .insert(pname("carol"), full("https://c.example.com", Some("PEM-K")));
        save_config(&dirs, &config).await.expect("save");
        let before = std::fs::read(dirs.config_path("config.json").expect("path")).expect("read");

        let err = forget_server_trust(&dirs, SRV_A.to_string())
            .await
            .expect_err("nothing to forget");
        match err.current_context() {
            CliError::Store(StoreError::NothingToForget { server }) => assert_eq!(server, SRV_A),
            other => panic!("expected NothingToForget, got {other:?}"),
        }
        let after = std::fs::read(dirs.config_path("config.json").expect("path")).expect("read");
        assert_eq!(before, after);
    }
}
