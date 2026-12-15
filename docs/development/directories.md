# Directory Management

This document covers cross-platform directory resolution, the config/state separation, CLI
overrides, and secure file/directory permissions provided by the `uptrakit-directories` crate.

## Cross-Platform Directory Resolution

All binaries (controller, agent, MQTT service, scheduler, CLI) use the
`uptrakit-directories` crate for cross-platform directory resolution. The crate
uses the `directories` crate (`ProjectDirs`) to follow platform conventions:

| Platform | Config directory                                    | State directory                                     |
| -------- | --------------------------------------------------- | --------------------------------------------------- |
| Linux    | `~/.config/{app}/` (XDG)                            | `~/.local/state/{app}/` (XDG)                       |
| macOS    | `~/Library/Application Support/org.uptrakit.{app}/` | `~/Library/Application Support/org.uptrakit.{app}/` |
| Windows  | `{FOLDERID_RoamingAppData}\uptrakit\{app}\`         | `{FOLDERID_LocalAppData}\uptrakit\{app}\`           |

Where `{app}` is one of: `controller`, `agent`, `agent-ssh`, `mqtt`,
`scheduler`, `cli`.

## Config vs State Separation

| Directory  | Contents                                  | Characteristics                                                          |
| ---------- | ----------------------------------------- | ------------------------------------------------------------------------ |
| **Config** | Rarely-changing, persistent configuration | External CA certificates, user-provided TLS certs                        |
| **State**  | Runtime state that may change frequently  | SQLite DB, JWT keys, service identity, private keys, issued certificates |

**Controller:**

- Config: External CA certificate/key (if configured), server TLS certificate/key
- State: SQLite database (includes managed CA history, JWT signing key)

**Agent/MQTT Service:**

- Config: Controller's CA certificate
- State: Service ID, private key, issued certificate

**SSH Agent:**

- Config: Controller's CA certificate
- State: Service ID, private key, issued certificate, local SQLite DB (`agent-ssh.db` with encrypted SSH credentials)
- Runtime: `SshAgentHandler` holds `in_flight_update: Option<InFlightUpdate>` to enforce one-update-at-a-time; the SSH
  agent is feature-complete for version checks and updates over SSH (delegates to `uptrakit-agent-core`)

## Daemon Directory Flags

The daemon binaries (controller, agent, agent-ssh, MQTT, scheduler) support
`--config-dir` and `--state-dir` flags to override the platform defaults. The
corresponding environment variables are `UPTRAKIT_CONFIG_DIR` and
`UPTRAKIT_STATE_DIR`. Both support `~` expansion for home directory paths.

The `uptrakit` CLI does **not** honor these flags or variables. `main.rs` calls
`AppDirs::resolve("cli", None, None)`. Its `config.json` (profiles and CA pins)
and `credentials.json` (tokens) therefore always live in the platform default
config and state directories. The store functions take an `AppDirs` handle as a
parameter. That seam exists so that tests can point the store at temporary
directories. It is not a user-facing override.

## CLI Authentication Environment Variables

The `uptrakit` CLI binary also supports:

| Variable           | Description                                                                                                                                                                                                                                                                                                                   |
| ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `UPTRAKIT_SERVER`  | Controller URL (equivalent to `--server`)                                                                                                                                                                                                                                                                                     |
| `UPTRAKIT_TOKEN`   | API token (equivalent to `--token`)                                                                                                                                                                                                                                                                                           |
| `UPTRAKIT_PROFILE` | Auth profile name (equivalent to `--profile`). Exceptions: `auth login` takes its create/refresh target from the `--profile` flag only and prints a notice when only the variable is set. For `auth ca trust\|status\|forget`, an unknown name from the variable is ignored with a notice when `--server` is given as a flag. |
| `UPTRAKIT_TIMEOUT` | API request timeout in seconds (equivalent to `--timeout`; default: 30). Useful for CI pipelines or operations that may take longer than 30 s.                                                                                                                                                                                |

**Resolution** applies to commands that send a token. A flag and the variable
for the same setting are equivalent, and the flag wins over the variable:

1. `--token` together with `--profile` is rejected.
2. With `--token`, the server is `--server`, else the default profile's server.
   Without a default profile, or when the default is a pin-only entry, the
   command fails with `Not logged in`. When the default profile supplies the
   server and has its own CA pin, that pin applies. Otherwise the CA pin is the
   one stored for that server, and profiles with different pins for it are an
   error.
3. With `--profile`, that profile supplies server, token, and pin. `--server`
   alongside is rejected, and an unknown name is an error.
4. Otherwise the default profile supplies all three. `--server` alongside is
   rejected. No default means `Not logged in`.

A stored profile and `--server` are never merged, so a stored token cannot be
sent to a different server. **Migration:** a shell startup file that exports
`UPTRAKIT_SERVER` breaks every token-bearing command that relies on a stored
profile (rules 3 and 4). Remove the export, or export `UPTRAKIT_TOKEN` as well
to use a raw token. Using `UPTRAKIT_TOKEN` is preferred over `--token` in
automation to avoid exposing tokens in process listings. `UPTRAKIT_PROFILE`
together with `--token` or `UPTRAKIT_TOKEN` is rejected the same way as the
flags.

## Secure Permissions

All created files and directories use secure permissions:

- **Directories**: 0o700 (owner read/write/execute only)
- **Files**: 0o600 (owner read/write only)

The `uptrakit-directories` crate provides helper functions (permissions are set **atomically at
creation time** on Unix, eliminating TOCTOU windows):

- `create_secure_dir(path)` — async; creates directory with 0o700 permissions using `tokio::fs`
- `write_secure_file(path, data)` / `write_secure_file_str(path, str)` — async; atomically writes
  file with 0o600 permissions (write-to-temp-then-rename on same filesystem)
- `AppDirs::resolve(app_kind, config_override, state_override)` — resolves directories for an
  application
- `AppDirs::config_path(name)` / `AppDirs::state_path(name)` — returns `Result<PathBuf>` after
  validating `name` against path traversal (rejects path separators, `..`, `.`, empty strings,
  absolute paths)
- `AppDirs::ensure_config_dir()` — async; creates config directory with secure permissions
- `AppDirs::ensure_state_dir()` — async; creates state directory with secure permissions
- `AppDirs::ensure_dirs()` — async; creates both directories with secure permissions

All crates writing sensitive files (private keys, certificates, CA bundles) **must** use these
helpers instead of raw `fs::write` / `tokio::fs::write`.

Permission hardening (0o700 directories, 0o600 files) is Unix-only. On non-Unix platforms
(Windows), directories and files are created with default OS permissions — the non-Unix code paths
exist for developer convenience and are not security-hardened.

## Cross-References

- [Coding Standards](coding-standards.md) — general Rust coding rules and quality constraints
- [Security — Filesystem and Dependency Security](../security/filesystem-dependency-security.md) —
  secure creation guarantees for `uptrakit-directories`
- [Security — SSH Agent Secrets](../security/ssh-agent-secrets.md) — `agent-ssh.db` encrypted
  credential storage
