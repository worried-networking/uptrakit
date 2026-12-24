//! Shell command execution utilities for update operations.
//!
//! Provides safe command execution with output streaming, shell escaping,
//! and fail-early shell settings.
//!
//! Each public function comes in two flavours:
//! - **streaming** (`run_command_exec`, `run_command_with_shell`, `run_command`)
//!   — requires an `&mpsc::Sender<UpdateOutputLine>` for real-time output.
//! - **quiet** (`run_command_exec_quiet`, `run_command_with_shell_quiet`,
//!   `run_command_quiet`) — no channel needed; output is accumulated and
//!   returned as a `String`.

use std::process::Stdio;

use rootcause::prelude::*;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::error::CommandError;
use uptrakit_shared_types::{HookShell, OutputStreamType};

use crate::types::{AbandonmentPolicy, DEFAULT_COMMAND_TIMEOUT, UpdateOutputLine};

/// Maximum accumulated output size (10 MB) to prevent OOM from runaway commands.
const MAX_OUTPUT_BYTES: usize = 10 * 1024 * 1024;

/// Escape a string for safe embedding in a shell command.
///
/// Wraps the value in single quotes, escaping any embedded single quotes
/// with the `'\''` idiom (end quote, escaped literal quote, reopen quote).
pub fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Log a command that completed above 80% of its budget, so that budgets can
/// be tuned from data.
pub fn warn_slow_command(
    program: &str,
    duration: std::time::Duration,
    budget: std::time::Duration,
) {
    if duration > budget.mul_f64(0.8) {
        tracing::warn!(
            program,
            duration_secs = duration.as_secs(),
            timeout_secs = budget.as_secs(),
            "command completed above 80% of its budget"
        );
    }
}

/// Send an output line to the channel.
#[expect(
    clippy::let_underscore_must_use,
    reason = "channel send failure (receiver dropped) is intentionally ignored — caller cannot do anything useful with it"
)]
pub async fn send_output(
    output_tx: &mpsc::Sender<UpdateOutputLine>,
    text: &str,
    stream: OutputStreamType,
) {
    let _ = output_tx
        .send(UpdateOutputLine {
            text: text.to_string(),
            stream,
        })
        .await;
}

/// Cleans up the spawned pipe-reader tasks when `run_command_exec_impl` is
/// abandoned — its future dropped by external cancellation (an op-level
/// deadline, a dropped update task) or an early `bail!`. Disarmed on the
/// normal completion path by taking `handles` out.
///
/// The policy decides the readers on every abandonment route, including the
/// command's own deadline: `CloseOnAbandon` aborts them, `DrainOnAbandon`
/// drains them within its bound. So a `CloseOnAbandon` command loses the
/// output that the readers have not taken from the pipes yet. The deadline
/// path never aborts readers on the strength of a group probe.
///
/// Known ceiling: a `DrainOnAbandon` child abandoned by external
/// cancellation is **not killed** — nothing bounds the child itself, only
/// the drain. When the drain bound expires the readers abort, the pipes
/// close, and a child that writes afterwards takes `SIGPIPE` (default-fatal
/// for most tools) — an approximate, not guaranteed, backstop. The
/// controller-side stalled-update reaper (Plan 1 Task 3/4) marks the
/// corresponding row. The outer pipeline timeout (`update.rs:241-251`) is
/// NOT retired by this change — no milestone removes it (M1.9 covers the
/// SSH stream-loop deadline only), so external cancellation stays a
/// standing abandonment source and the drain window is load-bearing
/// indefinitely. A sudo-elevated child is also root-owned, so the
/// unprivileged agent's group kill escalation (deadline path) and post-drain
/// reader abort are best-effort against it — SIGPIPE-on-write is the only
/// remaining backstop; the sudoers model accepts this
/// (docs/security/sudoers-management.md).
struct ReaderAbandonGuard {
    handles: Option<(
        tokio::task::JoinHandle<String>,
        tokio::task::JoinHandle<String>,
    )>,
    policy: AbandonmentPolicy,
    /// Bound for `DrainOnAbandon` draining — one full command budget,
    /// measured from the moment of abandonment (a *fresh* window, not the
    /// residual of the command's own deadline). Abandonment routes fire at
    /// or after an op deadline (the outer pipeline wrap `update.rs:241`, the
    /// batch pipeline wrap `client.rs:534`), where the residual is ~0 — a
    /// residual bound would abort the readers immediately and hand the
    /// still-running child `EPIPE` mid-write, exactly what `DrainOnAbandon`
    /// exists to prevent (M1.1 drain assertion: the child does NOT receive
    /// EPIPE).
    // ponytail: the bound is one command budget, not the (larger) op
    // deadline — op constants live in uptrakit-shared-types and importing
    // them here would invert the dependency; the command budget is the
    // tighter bound and is always available locally.
    budget: std::time::Duration,
}

impl Drop for ReaderAbandonGuard {
    fn drop(&mut self) {
        let Some((stdout_handle, stderr_handle)) = self.handles.take() else {
            return;
        };
        match self.policy {
            AbandonmentPolicy::CloseOnAbandon => {
                stdout_handle.abort();
                stderr_handle.abort();
            }
            AbandonmentPolicy::DrainOnAbandon => {
                // Keep draining the pipes so the still-running child never
                // blocks on a full pipe buffer or takes EPIPE mid-write.
                let drain_budget = self.budget;
                let stdout_abort = stdout_handle.abort_handle();
                let stderr_abort = stderr_handle.abort_handle();
                let drain = drain_readers([stdout_handle, stderr_handle]);
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    drop(rt.spawn(async move {
                        if tokio::time::timeout(drain_budget, drain).await.is_err() {
                            stdout_abort.abort();
                            stderr_abort.abort();
                        }
                    }));
                } else {
                    // No runtime to drain on (process shutting down): fall
                    // back to aborting the readers.
                    stdout_abort.abort();
                    stderr_abort.abort();
                }
            }
        }
    }
}

/// Await the readers that still run. The caller may have awaited a reader that
/// has ended, and a second await of its handle would panic.
async fn drain_readers(handles: [tokio::task::JoinHandle<String>; 2]) {
    for handle in handles {
        if !handle.is_finished() {
            drop(handle.await);
        }
    }
}

/// One command execution: what to run and its two bounds.
struct ExecRequest<'a> {
    program: &'a str,
    args: &'a [String],
    working_dir: Option<&'a str>,
    envs: &'a [(String, String)],
    timeout: std::time::Duration,
    abandonment: AbandonmentPolicy,
}

/// Core implementation shared by streaming and quiet variants.
///
/// When `output_tx` is `Some`, each line is sent to the channel.
/// When `None`, lines are still accumulated but not streamed.
pub(crate) async fn run_command_exec_impl(
    program: &str,
    args: &[String],
    working_dir: Option<&str>,
    envs: &[(String, String)],
    output_tx: Option<&mpsc::Sender<UpdateOutputLine>>,
    timeout: std::time::Duration,
    abandonment: AbandonmentPolicy,
) -> crate::Result<(String, i32)> {
    let request = ExecRequest {
        program,
        args,
        working_dir,
        envs,
        timeout,
        abandonment,
    };
    run_command_exec_probed(
        request,
        output_tx,
        crate::signals::probe_group,
        crate::signals::KillBounds::PRODUCTION,
    )
    .await
}

/// [`run_command_exec_impl`] with the group probe and the bounds of the kill
/// escalation injected, so a test can model a group member that survives the
/// kill without a process owned by another user, and need not wait the
/// production grace.
#[expect(
    clippy::let_underscore_must_use,
    reason = "channel send failures inside spawned tasks are intentionally ignored — receiver may have been dropped"
)]
async fn run_command_exec_probed<F: Future<Output = crate::signals::GroupProbe>>(
    request: ExecRequest<'_>,
    output_tx: Option<&mpsc::Sender<UpdateOutputLine>>,
    probe: impl FnMut(i32) -> F,
    bounds: crate::signals::KillBounds,
) -> crate::Result<(String, i32)> {
    let ExecRequest {
        program,
        args,
        working_dir,
        envs,
        timeout,
        abandonment,
    } = request;
    tracing::debug!(program, args = ?args, working_dir = ?working_dir, "spawning command");

    let mut cmd = Command::new(program);
    // CloseOnAbandon: kill_on_drop(true) SIGKILLs the child when its handle
    // drops (external cancellation), and the `GroupKillGuard` below extends
    // that to the whole process group, preventing orphans from holding
    // package-manager locks. DrainOnAbandon: the child must survive external
    // cancellation (mutating update command), so neither the handle drop nor
    // the guard kills it. On deadline expiry both policies run the group
    // escalation (SIGTERM, grace, SIGKILL) explicitly.
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(matches!(abandonment, AbandonmentPolicy::CloseOnAbandon))
        // New process group (pgid = child pid): the timeout kill path
        // signals the whole group, reaching `sh -c` pipeline members and
        // grandchildren that a single-process kill would orphan.
        .process_group(0);

    for (name, value) in envs {
        cmd.env(name, value);
    }

    if let Some(dir) = working_dir {
        cmd.current_dir(dir);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| report!(CommandError::CommandSpawn(e)))?;

    // Outer cancellation (op deadline, hook timeout, aborted task) of a
    // CloseOnAbandon command SIGKILLs the whole group, not only the leader
    // kill_on_drop reaches. DrainOnAbandon commands are abandoned passively.
    let pgid = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .unwrap_or(0);
    let mut group_guard = crate::signals::GroupKillGuard::new(
        pgid,
        matches!(abandonment, AbandonmentPolicy::CloseOnAbandon),
    );

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| report!(CommandError::CaptureFailed("stdout".to_string())))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| report!(CommandError::CaptureFailed("stderr".to_string())))?;

    let stdout_reader = BufReader::new(stdout);
    let stderr_reader = BufReader::new(stderr);

    let stdout_tx = output_tx.cloned();
    let stdout_handle = tokio::spawn(async move {
        let mut lines = stdout_reader.lines();
        let mut output = String::new();
        let mut truncated = false;
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::trace!(line = %line, stream = "stdout", "command output");
            if let Some(ref tx) = stdout_tx {
                let _ = tx
                    .send(UpdateOutputLine {
                        text: format!("{line}\n"),
                        stream: OutputStreamType::Stdout,
                    })
                    .await;
            }
            if output.len() < MAX_OUTPUT_BYTES {
                output.push_str(&line);
                output.push('\n');
            } else if !truncated {
                truncated = true;
                tracing::warn!(
                    "stdout output exceeded {MAX_OUTPUT_BYTES} bytes, truncating accumulation"
                );
                output.push_str("\n[output truncated at 10 MB]\n");
            }
        }
        output
    });

    let stderr_tx = output_tx.cloned();
    let stderr_handle = tokio::spawn(async move {
        let mut lines = stderr_reader.lines();
        let mut output = String::new();
        let mut truncated = false;
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::trace!(line = %line, stream = "stderr", "command output");
            if let Some(ref tx) = stderr_tx {
                let _ = tx
                    .send(UpdateOutputLine {
                        text: format!("{line}\n"),
                        stream: OutputStreamType::Stderr,
                    })
                    .await;
            }
            if output.len() < MAX_OUTPUT_BYTES {
                output.push_str(&line);
                output.push('\n');
            } else if !truncated {
                truncated = true;
                tracing::warn!(
                    "stderr output exceeded {MAX_OUTPUT_BYTES} bytes, truncating accumulation"
                );
                output.push_str("\n[output truncated at 10 MB]\n");
            }
        }
        output
    });

    let started = tokio::time::Instant::now();
    let warn_at = started + timeout.mul_f64(0.8);
    let deadline = started + timeout;

    let mut guard = ReaderAbandonGuard {
        handles: Some((stdout_handle, stderr_handle)),
        policy: abandonment,
        budget: timeout,
    };

    // Bound the whole command by the deadline, warning once at 80% of the
    // budget. The command ends when its leader has exited and both readers
    // have reached EOF: a background child can hold the pipes open after the
    // leader exits. The pinned future borrows `child` and the guards, so the
    // block returns None on deadline expiry and releases them before the kill
    // escalation below.
    let run_result = {
        let Some((stdout_handle, stderr_handle)) = guard.handles.as_mut() else {
            // Unreachable: the guard keeps the handles until the command ends.
            bail!(CommandError::CaptureFailed(
                "reader task handles".to_string()
            ));
        };
        let run = async {
            // Reap the leader last. Until then its process entry keeps the
            // pgid in use, also when the group has no other member left, so
            // the armed guard cannot hit a group that has reused the id.
            let (stdout, stderr) = tokio::join!(stdout_handle, stderr_handle);
            let status = child.wait().await;
            group_guard.disarm();
            status.map(|status| (status, stdout, stderr))
        };
        tokio::pin!(run);
        let before_warn = tokio::select! {
            res = &mut run => Some(res),
            () = tokio::time::sleep_until(warn_at) => {
                tracing::warn!(
                    program,
                    timeout_secs = timeout.as_secs(),
                    "command has consumed 80% of its timeout budget"
                );
                None
            }
        };
        match before_warn {
            Some(res) => Some(res),
            None => tokio::select! {
                res = &mut run => Some(res),
                () = tokio::time::sleep_until(deadline) => None,
            },
        }
    };

    let Some(run_result) = run_result else {
        tracing::warn!(
            program,
            timeout_secs = timeout.as_secs(),
            "command timed out"
        );
        // The budget is the hard bound for both abandonment policies: arm the
        // guard so a cancellation during the escalation still SIGKILLs the
        // group, then escalate (SIGTERM the group, wait the grace, SIGKILL
        // the group, bounded reap + group-empty check). This runs before
        // `child` (and its kill_on_drop) drops, so the group signals go out
        // while the pgid is still anchored by the leader, or by the members
        // that outlived it. The readers are not touched here: `guard` decides
        // them when it drops at the `bail!`, exactly as on outer cancellation.
        // `reaped` covers the leader and its group only. A process that left
        // the group can still hold the pipes.
        group_guard.arm();
        let leader_exited = matches!(child.try_wait(), Ok(Some(_)));
        let reaped = if leader_exited {
            crate::signals::terminate_leaderless_group(pgid, probe, bounds).await
        } else {
            crate::signals::terminate_group_with_escalation(&mut child, probe, bounds).await
        };
        group_guard.disarm();
        if !reaped {
            tracing::warn!(
                program,
                "timed-out command survived the kill escalation; abandoning process group"
            );
        }
        bail!(crate::signals::deadline_error(reaped));
    };
    let (status, stdout_output, stderr_output) =
        run_result.map_err(|e| report!(CommandError::CommandWait(e)))?;
    guard.handles = None;
    warn_slow_command(program, started.elapsed(), timeout);

    let mut accumulated = String::new();
    match stdout_output {
        Ok(out) => accumulated.push_str(&out),
        Err(e) => {
            tracing::error!(error = %e, "stdout reader task failed");
            accumulated.push_str("[stdout reader failed]\n");
        }
    }
    match stderr_output {
        Ok(out) => accumulated.push_str(&out),
        Err(e) => {
            tracing::error!(error = %e, "stderr reader task failed");
            accumulated.push_str("[stderr reader failed]\n");
        }
    }

    let exit_code = match status.code() {
        Some(code) => code,
        None => {
            // On unix, code() is None exactly when a signal terminated the
            // child. Timed-out children never reach this point — the expiry
            // arm bails first — so any signal here is foreign. `0` = unknown.
            use std::os::unix::process::ExitStatusExt;
            bail!(CommandError::KilledBySignal(status.signal().unwrap_or(0)));
        }
    };
    tracing::debug!(exit_code, "command exited");

    if !status.success() {
        bail!(CommandError::CommandFailed(exit_code));
    }

    Ok((accumulated, exit_code))
}

/// Run a program directly with arguments (no shell interpretation).
///
/// Returns the accumulated output and exit code on success. Bounded by
/// [`DEFAULT_COMMAND_TIMEOUT`] with [`AbandonmentPolicy::CloseOnAbandon`] —
/// callers wanting a custom timeout or abandonment policy go through a
/// [`crate::types::CommandSpec`] and an executor instead.
pub async fn run_command_exec(
    program: &str,
    args: &[String],
    working_dir: Option<&str>,
    output_tx: &mpsc::Sender<UpdateOutputLine>,
) -> crate::Result<(String, i32)> {
    run_command_exec_impl(
        program,
        args,
        working_dir,
        &[],
        Some(output_tx),
        DEFAULT_COMMAND_TIMEOUT,
        AbandonmentPolicy::CloseOnAbandon,
    )
    .await
}

/// Run a program directly with arguments, without streaming output.
///
/// Equivalent to [`run_command_exec`] but does not require a channel.
/// Output is still accumulated and returned. Bounded by
/// [`DEFAULT_COMMAND_TIMEOUT`] with [`AbandonmentPolicy::CloseOnAbandon`].
pub async fn run_command_exec_quiet(
    program: &str,
    args: &[String],
    working_dir: Option<&str>,
) -> crate::Result<(String, i32)> {
    run_command_exec_impl(
        program,
        args,
        working_dir,
        &[],
        None,
        DEFAULT_COMMAND_TIMEOUT,
        AbandonmentPolicy::CloseOnAbandon,
    )
    .await
}

/// Wrap a command with fail-early shell settings.
///
/// - **Bash**: `set -euo pipefail` (exit on error, undefined vars, pipe failures)
/// - **Sh**: `set -eu` (exit on error, undefined vars)
/// - **PowerShell**: `$ErrorActionPreference = 'Stop'`
///
/// Returns [`CommandError::UnsupportedShell`] if the shell variant is not
/// recognized by this version of the agent.
pub(crate) fn wrap_command_for_shell(cmd: &str, shell: HookShell) -> crate::Result<String> {
    match shell {
        HookShell::Bash => Ok(format!("set -euo pipefail\n{cmd}")),
        HookShell::Sh => Ok(format!("set -eu\n{cmd}")),
        HookShell::PowerShell => Ok(format!("$ErrorActionPreference = 'Stop'\n{cmd}")),
        _ => bail!(crate::error::CommandError::UnsupportedShell(format!(
            "{shell:?}"
        ))),
    }
}

/// Get the shell executable and arguments for a given shell type.
///
/// Uses [`HookShell::local_executable`] to select the correct binary for the
/// local machine's OS. On Linux/macOS, PowerShell Core (`pwsh`) is used instead
/// of the Windows-only `powershell` binary.
pub(crate) fn get_shell_args(shell: HookShell) -> (&'static str, &'static str) {
    (shell.local_executable(), shell.flag())
}

/// Run a command with the specified shell and fail-early settings.
///
/// Returns the accumulated output and exit code on success. Bounded by
/// [`DEFAULT_COMMAND_TIMEOUT`] (via [`run_command_exec`]).
pub async fn run_command_with_shell(
    cmd: &str,
    shell: HookShell,
    output_tx: &mpsc::Sender<UpdateOutputLine>,
) -> crate::Result<(String, i32)> {
    tracing::trace!(cmd = %cmd, "running shell command");
    let wrapped_cmd = wrap_command_for_shell(cmd, shell)?;
    let (shell_exec, shell_arg) = get_shell_args(shell);

    run_command_exec(
        shell_exec,
        &[shell_arg.to_string(), wrapped_cmd],
        None,
        output_tx,
    )
    .await
}

/// Run a command with the specified shell, without streaming output.
///
/// Equivalent to [`run_command_with_shell`] but does not require a channel.
/// Bounded by [`DEFAULT_COMMAND_TIMEOUT`] (via [`run_command_exec_quiet`]).
pub async fn run_command_with_shell_quiet(
    cmd: &str,
    shell: HookShell,
) -> crate::Result<(String, i32)> {
    tracing::trace!(cmd = %cmd, "running shell command (quiet)");
    let wrapped_cmd = wrap_command_for_shell(cmd, shell)?;
    let (shell_exec, shell_arg) = get_shell_args(shell);

    run_command_exec_quiet(shell_exec, &[shell_arg.to_string(), wrapped_cmd], None).await
}

/// Run a shell command via bash and stream output (convenience wrapper).
///
/// Returns the accumulated output on success. Bounded by
/// [`DEFAULT_COMMAND_TIMEOUT`] (via [`run_command_with_shell`]).
pub async fn run_command(
    cmd: &str,
    output_tx: &mpsc::Sender<UpdateOutputLine>,
) -> crate::Result<String> {
    let (output, _) = run_command_with_shell(cmd, HookShell::Bash, output_tx).await?;
    Ok(output)
}

/// Run a shell command via bash, without streaming output.
///
/// Equivalent to [`run_command`] but does not require a channel.
/// Returns the accumulated output on success. Bounded by
/// [`DEFAULT_COMMAND_TIMEOUT`] (via [`run_command_with_shell_quiet`]).
pub async fn run_command_quiet(cmd: &str) -> crate::Result<String> {
    let (output, _) = run_command_with_shell_quiet(cmd, HookShell::Bash).await?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::assertions_on_result_states,
        reason = "test assertions — assert!(result.is_err()) are idiomatic in tests"
    )]

    use super::*;
    use crate::CommandExecutor;
    use std::time::Duration;

    /// Real process (documented kill-path exception in testing.md); no Tokio
    /// time API, so no `start_paused`.
    #[tokio::test]
    async fn foreign_signal_death_surfaces_killed_by_signal() {
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let err = run_command_exec(
            "sh",
            &["-c".to_string(), "kill -TERM $$".to_string()],
            None,
            &tx,
        )
        .await
        .expect_err("self-signalled child must error");
        assert!(matches!(
            err.current_context(),
            CommandError::KilledBySignal(15)
        ));
    }

    // -- Shell escape tests --

    #[test]
    fn shell_escape_plain_string() {
        assert_eq!(shell_escape("hello"), "'hello'");
    }

    #[test]
    fn shell_escape_with_single_quotes() {
        assert_eq!(shell_escape("it's"), "'it'\\''s'");
    }

    #[test]
    fn shell_escape_with_semicolon() {
        assert_eq!(shell_escape("2.0.0; rm -rf /"), "'2.0.0; rm -rf /'");
    }

    #[test]
    fn shell_escape_with_backticks() {
        assert_eq!(shell_escape("`whoami`"), "'`whoami`'");
    }

    #[test]
    fn shell_escape_with_dollar_subshell() {
        assert_eq!(shell_escape("$(id)"), "'$(id)'");
    }

    #[test]
    fn shell_escape_empty_string() {
        assert_eq!(shell_escape(""), "''");
    }

    /// Verify that shell-escaped values prevent command injection.
    #[tokio::test]
    async fn shell_escape_prevents_injection_in_bash() {
        let (tx, mut rx) = mpsc::channel(100);
        let malicious = "2.0.0'; echo 'MARKER";
        let cmd = format!("printf '%s' {}", shell_escape(malicious));
        let result = run_command(&cmd, &tx).await;
        assert!(result.is_ok());
        let output = result.expect("should succeed");
        assert_eq!(output.trim(), malicious);
        rx.close();
        while rx.recv().await.is_some() {}
    }

    // -- Shell wrapper tests --

    #[test]
    fn wrap_command_for_bash() {
        let wrapped = wrap_command_for_shell("echo hello", HookShell::Bash)
            .expect("Bash is a supported shell");
        assert!(wrapped.starts_with("set -euo pipefail\n"));
        assert!(wrapped.ends_with("echo hello"));
    }

    #[test]
    fn wrap_command_for_sh() {
        let wrapped =
            wrap_command_for_shell("echo hello", HookShell::Sh).expect("Sh is a supported shell");
        assert!(wrapped.starts_with("set -eu\n"));
        assert!(wrapped.ends_with("echo hello"));
    }

    #[test]
    fn wrap_command_for_powershell() {
        let wrapped = wrap_command_for_shell("echo hello", HookShell::PowerShell)
            .expect("PowerShell is a supported shell");
        assert!(wrapped.starts_with("$ErrorActionPreference = 'Stop'\n"));
        assert!(wrapped.ends_with("echo hello"));
    }

    #[test]
    fn get_shell_args_bash() {
        let (exec, arg) = get_shell_args(HookShell::Bash);
        assert_eq!(exec, "bash");
        assert_eq!(arg, "-c");
    }

    #[test]
    fn get_shell_args_sh() {
        let (exec, arg) = get_shell_args(HookShell::Sh);
        assert_eq!(exec, "sh");
        assert_eq!(arg, "-c");
    }

    #[test]
    fn get_shell_args_powershell_local() {
        let (exec, flag) = get_shell_args(HookShell::PowerShell);
        #[cfg(target_os = "windows")]
        assert_eq!(exec, "powershell");
        #[cfg(not(target_os = "windows"))]
        assert_eq!(exec, "pwsh");
        assert_eq!(flag, "-Command");
    }

    // -- Run command tests --

    #[tokio::test]
    async fn test_run_command_success() {
        let (tx, mut rx) = mpsc::channel(100);
        let result = run_command("echo 'hello world'", &tx).await;
        assert!(result.is_ok());
        let output = result.expect("should succeed");
        assert!(output.contains("hello world"));
        rx.close();
        while rx.recv().await.is_some() {}
    }

    #[tokio::test]
    async fn test_run_command_failure() {
        let (tx, mut rx) = mpsc::channel(100);
        let result = run_command("exit 1", &tx).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(err.current_context(), CommandError::CommandFailed(1)),
            "Expected CommandFailed(1), got: {err}"
        );
        rx.close();
        while rx.recv().await.is_some() {}
    }

    #[tokio::test]
    async fn test_run_command_with_shell_success() {
        let (tx, mut rx) = mpsc::channel(100);
        let result = run_command_with_shell("echo 'test'", HookShell::Bash, &tx).await;
        assert!(result.is_ok());
        let (output, exit_code) = result.expect("should succeed");
        assert!(output.contains("test"));
        assert_eq!(exit_code, 0);
        rx.close();
        while rx.recv().await.is_some() {}
    }

    #[tokio::test]
    async fn test_run_command_with_shell_failure() {
        let (tx, mut rx) = mpsc::channel(100);
        let result = run_command_with_shell("exit 42", HookShell::Bash, &tx).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(err.current_context(), CommandError::CommandFailed(42)),
            "Expected CommandFailed(42), got: {err}"
        );
        rx.close();
        while rx.recv().await.is_some() {}
    }

    // -- Direct exec tests --

    #[tokio::test]
    async fn run_command_exec_success() {
        let (tx, mut rx) = mpsc::channel(100);
        let result = run_command_exec("echo", &["hello exec".to_string()], None, &tx).await;
        assert!(result.is_ok());
        let (output, exit_code) = result.expect("should succeed");
        assert!(output.contains("hello exec"));
        assert_eq!(exit_code, 0);
        rx.close();
        while rx.recv().await.is_some() {}
    }

    #[tokio::test]
    async fn run_command_exec_failure() {
        let (tx, mut rx) = mpsc::channel(100);
        let result = run_command_exec("false", &[], None, &tx).await;
        assert!(result.is_err());
        rx.close();
        while rx.recv().await.is_some() {}
    }

    // -- Quiet variant tests --

    #[tokio::test]
    async fn run_command_exec_quiet_success() {
        let result = run_command_exec_quiet("echo", &["hello quiet".to_string()], None).await;
        assert!(result.is_ok());
        let (output, exit_code) = result.expect("should succeed");
        assert!(output.contains("hello quiet"));
        assert_eq!(exit_code, 0);
    }

    #[tokio::test]
    async fn run_command_exec_quiet_failure() {
        let result = run_command_exec_quiet("false", &[], None).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(matches!(
            err.current_context(),
            CommandError::CommandFailed(_)
        ));
    }

    #[tokio::test]
    async fn run_command_with_shell_quiet_success() {
        let result = run_command_with_shell_quiet("echo 'quiet shell'", HookShell::Bash).await;
        assert!(result.is_ok());
        let (output, exit_code) = result.expect("should succeed");
        assert!(output.contains("quiet shell"));
        assert_eq!(exit_code, 0);
    }

    #[tokio::test]
    async fn run_command_with_shell_quiet_failure() {
        let result = run_command_with_shell_quiet("exit 7", HookShell::Bash).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(err.current_context(), CommandError::CommandFailed(7)),
            "Expected CommandFailed(7), got: {err}"
        );
    }

    #[tokio::test]
    async fn run_command_quiet_success() {
        let result = run_command_quiet("echo 'quiet run'").await;
        assert!(result.is_ok());
        let output = result.expect("should succeed");
        assert!(output.contains("quiet run"));
    }

    #[tokio::test]
    async fn run_command_quiet_failure() {
        let result = run_command_quiet("exit 3").await;
        assert!(result.is_err());
    }

    // -- Working directory tests --

    #[tokio::test]
    async fn run_command_exec_with_working_dir() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (tx, mut rx) = mpsc::channel(100);
        let result = run_command_exec("pwd", &[], Some(temp.path().to_str().unwrap()), &tx).await;
        assert!(result.is_ok());
        let (output, _) = result.expect("should succeed");
        // On macOS, /tmp is symlinked to /private/tmp.
        let canonical = temp.path().canonicalize().expect("canonicalize");
        assert!(
            output.trim().contains(canonical.to_str().unwrap()),
            "output should contain the working directory, got: {output}"
        );
        rx.close();
        while rx.recv().await.is_some() {}
    }

    #[tokio::test]
    async fn run_command_exec_invalid_working_dir() {
        let result = run_command_exec_quiet(
            "echo",
            &["hello".to_string()],
            Some("/nonexistent/path/that/does/not/exist"),
        )
        .await;
        assert!(result.is_err());
    }

    // -- Spawn failure tests --

    #[tokio::test]
    async fn run_command_exec_nonexistent_program() {
        let result = run_command_exec_quiet("/nonexistent/binary/xyz123", &[], None).await;
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err().current_context(),
            CommandError::CommandSpawn(_)
        ));
    }

    // -- Stdin null tests --

    /// Verify that spawned commands have stdin closed (null) so interactive
    /// prompts like `read` receive EOF immediately and do not block.
    #[tokio::test]
    async fn run_command_exec_quiet_null_stdin_completes() {
        // `read var` gets EOF from /dev/null and returns non-zero, but `|| true`
        // prevents the shell from failing. The printf should always execute.
        let result = run_command_exec_quiet(
            "bash",
            &[
                "-c".to_string(),
                "read var || true; printf 'eof\n'".to_string(),
            ],
            None,
        )
        .await;
        let (output, _exit_code) = result.expect("command should complete without blocking");
        assert!(
            output.contains("eof"),
            "expected 'eof' in output, got: {output:?}"
        );
    }

    // -- Stderr output tests --

    #[tokio::test]
    async fn run_command_captures_stderr() {
        let (tx, mut rx) = mpsc::channel(100);
        let result = run_command("echo 'stderr msg' >&2", &tx).await;
        // Command with set -euo pipefail: echo to stderr succeeds with exit 0.
        assert!(result.is_ok());
        let output = result.expect("should succeed");
        assert!(
            output.contains("stderr msg"),
            "accumulated output should include stderr"
        );
        rx.close();
        while rx.recv().await.is_some() {}
    }

    // -- Multi-line output test --

    #[tokio::test]
    async fn run_command_multiline_output() {
        let result = run_command_quiet("printf 'line1\\nline2\\nline3'").await;
        assert!(result.is_ok());
        let output = result.expect("should succeed");
        assert!(output.contains("line1"));
        assert!(output.contains("line2"));
        assert!(output.contains("line3"));
    }

    // -- Environment variable tests --

    #[tokio::test]
    async fn run_command_exec_impl_sets_env_vars() {
        let envs = vec![("MY_TEST_VAR".to_string(), "hello_env".to_string())];
        // Use printenv to echo the env var value.
        let result = run_command_exec_impl(
            "printenv",
            &["MY_TEST_VAR".to_string()],
            None,
            &envs,
            None,
            DEFAULT_COMMAND_TIMEOUT,
            AbandonmentPolicy::CloseOnAbandon,
        )
        .await;
        let (output, exit_code) = result.expect("printenv should succeed");
        assert_eq!(exit_code, 0);
        assert!(
            output.trim() == "hello_env",
            "expected 'hello_env', got: {output:?}"
        );
    }

    // -- Deadline / abandonment kill-path tests --
    //
    // All three use real children and real short timeouts (kill-path
    // exception, docs/development/testing.md — a paused clock auto-advances
    // while the runtime waits on real process I/O).

    /// Kill-path test: real child + real short timeout (documented exception
    /// in docs/development/testing.md — a paused clock auto-advances while
    /// the runtime waits on real process I/O). The script's TERM trap reaps
    /// its own `sleep`, so the killed group leaves no orphan zombie that
    /// would delay the escalation.
    #[tokio::test]
    async fn timeout_expiry_kills_child_and_returns_timed_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("marker");
        let script = format!(
            "trap 'kill $! 2>/dev/null; wait; exit 143' TERM; sleep 5 & wait; touch {}",
            marker.display()
        );
        let spec =
            crate::CommandSpec::shell(script).with_timeout(std::time::Duration::from_millis(300));
        let started = std::time::Instant::now();
        let result = crate::LocalCommandExecutor.execute_quiet(&spec).await;
        let err = result.expect_err("command must time out");
        assert!(matches!(
            err.current_context(),
            crate::CommandError::TimedOut
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        // Give a killed child no chance to have finished the script.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!marker.exists(), "child must have been killed before touch");
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// Pins that the non-interactive spawn starts a new process group: the
    /// child's pgid must differ from the test process's pgid.
    #[tokio::test]
    async fn non_interactive_spawn_runs_in_its_own_process_group() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let handle = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let (output, exit_code) = run_command_exec(
            "sh",
            &["-c".to_string(), "ps -o pgid= -p $$".to_string()],
            None,
            &tx,
        )
        .await
        .expect("pgid probe should succeed");
        drop(tx);
        handle.await.expect("drain task");
        assert_eq!(exit_code, 0);
        let child_pgid: i32 = output.trim().parse().expect("pgid parses");
        let own_pgid = rustix::process::getpgid(None)
            .expect("own pgid")
            .as_raw_nonzero()
            .get();
        assert_ne!(
            child_pgid, own_pgid,
            "child must not share the test process's group"
        );
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// Both kill paths get the production bounds. Each escalation logs the
    /// bounds that it waits for, and the literals are the design's values. The
    /// tests in `signals.rs` measure the waits.
    #[tracing_test::traced_test]
    #[tokio::test]
    async fn deadline_expiry_uses_the_production_kill_bounds() {
        for (script, message) in [
            ("exec sleep 30", "terminating process group"),
            ("sleep 30 &", "terminating leaderless process group"),
        ] {
            run_command_exec_impl(
                "sh",
                &["-c".to_owned(), script.to_owned()],
                None,
                &[],
                None,
                Duration::from_millis(500),
                AbandonmentPolicy::CloseOnAbandon,
            )
            .await
            .expect_err("the budget ends the command");
            logs_assert(|lines: &[&str]| {
                match lines
                    .iter()
                    .filter(|line| line.contains(message))
                    .collect::<Vec<_>>()
                    .as_slice()
                {
                    [line] if line.contains("grace_secs=10") && line.contains("reap_secs=5") => {
                        Ok(())
                    }
                    other => Err(format!(
                        "{script}: want one line with both bounds: {other:?}"
                    )),
                }
            });
        }
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// The command has exited, but nobody reads its output, so the readers wait
    /// for the full channel. No process survived.
    #[tokio::test]
    async fn deadline_with_a_stalled_output_consumer_reports_timed_out() {
        let (tx, _unread) = mpsc::channel(4);
        for script in ["seq 1 50", "seq 1 50 >&2", "seq 1 50; seq 1 50 >&2"] {
            let err = run_command_exec_impl(
                "sh",
                &["-c".to_owned(), script.to_owned()],
                None,
                &[],
                Some(&tx),
                Duration::from_millis(500),
                AbandonmentPolicy::CloseOnAbandon,
            )
            .await
            .expect_err("the full channel holds the readers");
            assert!(
                matches!(err.current_context(), crate::CommandError::TimedOut),
                "{script}: {err:?}"
            );
        }
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// The leader exits at once, but a background child keeps the output pipes
    /// open. The deadline still ends the command and kills the child.
    #[tokio::test]
    async fn deadline_covers_a_background_child_that_holds_the_output() {
        for policy in [
            AbandonmentPolicy::CloseOnAbandon,
            AbandonmentPolicy::DrainOnAbandon,
        ] {
            let (tx, mut rx) = mpsc::channel(4);
            let started = std::time::Instant::now();
            let result = run_command_exec_impl(
                "sh",
                &["-c".to_owned(), "sleep 8 & echo $$".to_owned()],
                None,
                &[],
                Some(&tx),
                Duration::from_secs(1),
                policy,
            )
            .await;
            let took = started.elapsed();
            let line = rx.recv().await.expect("the pgid line");
            let pgid: i32 = line.text.trim().parse().expect("pgid parses");
            let err = result.expect_err("the deadline must fire");
            assert!(
                matches!(err.current_context(), crate::CommandError::TimedOut),
                "{policy:?}: {err:?}"
            );
            assert!(took < Duration::from_secs(6), "{policy:?}: took {took:?}");
            assert!(
                crate::signals::wait_real_group_empty(pgid).await,
                "{policy:?}: the background child must be killed"
            );
        }
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// A member that outlived the leader gets the grace after SIGTERM, and
    /// SIGKILL when it ignores SIGTERM.
    #[tokio::test]
    async fn deadline_escalates_against_members_that_outlived_the_leader() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("cleaned");
        let cleans_up = format!(
            "(trap 'sleep 0.3; : > \"{}\"; exit 0' TERM; while :; do sleep 0.05; done) & echo $$",
            marker.display()
        );
        let ignores_term = "(trap '' TERM; exec sleep 30) & echo $$".to_owned();
        for (script, grace) in [
            (cleans_up, Duration::from_secs(5)),
            (ignores_term, Duration::from_millis(200)),
        ] {
            let (tx, mut rx) = mpsc::channel(16);
            let args = ["-c".to_owned(), script];
            let request = ExecRequest {
                program: "sh",
                args: &args,
                working_dir: None,
                envs: &[],
                timeout: Duration::from_secs(1),
                abandonment: AbandonmentPolicy::CloseOnAbandon,
            };
            let bounds = crate::signals::KillBounds {
                grace,
                reap: Duration::from_secs(2),
            };
            let result =
                run_command_exec_probed(request, Some(&tx), crate::signals::probe_group, bounds)
                    .await;
            let line = rx.recv().await.expect("the pgid line");
            let pgid: i32 = line.text.trim().parse().expect("pgid parses");
            crate::signals::kill_process_group(pgid);
            let err = result.expect_err("the deadline must fire");
            assert!(
                matches!(err.current_context(), crate::CommandError::TimedOut),
                "{args:?}: {err:?}"
            );
        }
        assert!(marker.exists(), "SIGKILL came before the end of the grace");
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// The leader has exited, but a member of its group holds the output, so
    /// the command still runs. Its cancellation kills the group.
    #[tokio::test]
    async fn outer_cancellation_after_the_leader_exit_kills_the_group() {
        let (tx, mut rx) = mpsc::channel(4);
        let task = tokio::spawn(async move {
            run_command_exec(
                "sh",
                &["-c".to_owned(), "sleep 30 & echo $$".to_owned()],
                None,
                &tx,
            )
            .await
        });
        let line = rx.recv().await.expect("the pgid line");
        let pgid: i32 = line.text.trim().parse().expect("pgid parses");
        let reserved = crate::signals::exited_leader_keeps_its_id(pgid).await;
        task.abort();
        task.await.expect_err("the command was cancelled");
        let empty = crate::signals::wait_real_group_empty(pgid).await;
        crate::signals::kill_process_group(pgid);
        assert!(empty, "the background child must be killed");
        assert!(
            reserved,
            "the leader must not be reaped before the output ends"
        );
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// The leader exits, then the last member of its group exits, and a process
    /// outside the group holds the output. The group id must stay reserved,
    /// because a cancellation still signals it.
    #[tokio::test]
    async fn the_group_id_stays_reserved_after_the_last_member_exits() {
        let (tx, mut rx) = mpsc::channel(4);
        let task = tokio::spawn(async move {
            run_command_exec(
                "sh",
                &[
                    "-c".to_owned(),
                    "perl -e 'setpgrp(0,0); sleep 4' & sleep 0.5 & echo $$".to_owned(),
                ],
                None,
                &tx,
            )
            .await
        });
        let line = rx.recv().await.expect("the pgid line");
        let pgid: i32 = line.text.trim().parse().expect("pgid parses");
        tokio::time::sleep(Duration::from_secs(1)).await;
        let reserved = crate::signals::exited_leader_keeps_its_id(pgid).await;
        let running = !task.is_finished();
        task.abort();
        task.await.expect_err("the command was cancelled");
        assert!(running, "the output holder must keep the command open");
        assert!(reserved, "the group id was free while the guard was armed");
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// The leader has exited, its group is empty, and a process outside the
    /// group holds the output at the deadline. After the probe that finds the
    /// group empty, its id is not used again: the later answers stand for
    /// another process group that has reused the id.
    #[tokio::test]
    async fn deadline_uses_the_id_of_an_empty_group_only_for_one_probe() {
        let answers = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&answers);
        let args = [
            "-c".to_owned(),
            "perl -e 'setpgrp(0,0); sleep 4' & sleep 0.3".to_owned(),
        ];
        let request = ExecRequest {
            program: "sh",
            args: &args,
            working_dir: None,
            envs: &[],
            timeout: Duration::from_secs(1),
            abandonment: AbandonmentPolicy::CloseOnAbandon,
        };
        let bounds = crate::signals::KillBounds {
            grace: Duration::from_millis(300),
            reap: Duration::from_millis(300),
        };
        let probe = move |pgid| {
            let seen = std::sync::Arc::clone(&seen);
            async move {
                let first = seen.lock().is_empty();
                let answer = if first {
                    crate::signals::probe_group(pgid).await
                } else {
                    crate::signals::GroupProbe::Present
                };
                seen.lock().push(answer);
                answer
            }
        };
        let err = run_command_exec_probed(request, None, probe, bounds)
            .await
            .expect_err("the deadline must fire");
        assert_eq!(*answers.lock(), vec![crate::signals::GroupProbe::Empty]);
        assert!(
            matches!(err.current_context(), crate::CommandError::TimedOut),
            "got {err:?}"
        );
    }

    /// The deadline can end the join after one reader was awaited to its end.
    /// A second await of that handle would panic.
    #[tokio::test]
    async fn drain_skips_a_reader_that_was_already_awaited() {
        let mut ended = tokio::spawn(async { String::new() });
        (&mut ended).await.expect("the first reader ends");
        let running = tokio::spawn(async { String::new() });
        drain_readers([ended, running]).await;
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// The leader has exited and its group is empty, so a process outside the
    /// group holds the output. That process is outside the kill scope: it gets
    /// no signal and does not change the result. The injected probe stands in
    /// for a holder that left the group.
    #[tokio::test]
    async fn deadline_with_an_output_holder_outside_the_group_reports_timed_out() {
        let (tx, mut rx) = mpsc::channel(16);
        // Several lines on both streams: a reader that has sent its lines waits
        // for the pipe again.
        let args = [
            "-c".to_owned(),
            "sleep 30 & echo $$; for n in x y z; do echo $n; echo $n >&2; done".to_owned(),
        ];
        let request = ExecRequest {
            program: "sh",
            args: &args,
            working_dir: None,
            envs: &[],
            timeout: Duration::from_secs(1),
            abandonment: AbandonmentPolicy::CloseOnAbandon,
        };
        let result = run_command_exec_probed(
            request,
            Some(&tx),
            |_| std::future::ready(crate::signals::GroupProbe::Empty),
            crate::signals::KillBounds::PRODUCTION,
        )
        .await;
        let pgid: i32 = loop {
            let line = rx.recv().await.expect("the pgid line");
            if let Ok(pgid) = line.text.trim().parse() {
                break pgid;
            }
        };
        let holder = crate::signals::probe_group(pgid).await;
        crate::signals::kill_process_group(pgid);
        let err = result.expect_err("the deadline must fire");
        assert!(
            matches!(err.current_context(), crate::CommandError::TimedOut),
            "got {err:?}"
        );
        assert_eq!(
            holder,
            crate::signals::GroupProbe::Present,
            "a group that the probe reports as empty must get no signal"
        );
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// The leader still runs at the deadline, and a process that left its group
    /// holds the output. The kill ends the group, so the command timed out. The
    /// holder is outside the kill scope and keeps running.
    #[tokio::test]
    async fn deadline_with_a_live_leader_ignores_an_output_holder_outside_the_group() {
        let (tx, mut rx) = mpsc::channel(4);
        let holder = r#"perl -e 'setpgrp(0,0); $| = 1; print "$$\n"; sleep 30'"#;
        let result = run_command_exec_impl(
            "sh",
            &["-c".to_owned(), format!("{holder} & exec sleep 30")],
            None,
            &[],
            Some(&tx),
            Duration::from_secs(2),
            AbandonmentPolicy::CloseOnAbandon,
        )
        .await;
        let line = rx.recv().await.expect("the pid line of the holder");
        let holder: i32 = line.text.trim().parse().expect("pid parses");
        let holder_state = crate::signals::probe_group(holder).await;
        crate::signals::kill_process_group(holder);
        let err = result.expect_err("the deadline must fire");
        assert!(
            matches!(err.current_context(), crate::CommandError::TimedOut),
            "got {err:?}"
        );
        assert_eq!(holder_state, crate::signals::GroupProbe::Present);
    }

    #[tracing_test::traced_test]
    #[test]
    fn only_a_duration_above_80_percent_of_the_budget_is_logged() {
        let budget = Duration::from_secs(100);
        warn_slow_command("at-the-limit", Duration::from_secs(80), budget);
        assert!(!logs_contain("command completed above 80% of its budget"));

        warn_slow_command("slow", Duration::from_secs(85), budget);
        for part in [
            "WARN",
            "command completed above 80% of its budget",
            "program=\"slow\"",
            "duration_secs=85",
            "timeout_secs=100",
        ] {
            assert!(logs_contain(part), "{part}");
        }
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// The budget leaves the child a second to start and to exit, so a loaded
    /// host does not turn the completion into a timeout.
    #[tracing_test::traced_test]
    #[tokio::test]
    async fn a_command_that_completes_above_80_percent_is_logged_with_its_duration() {
        run_command_exec_impl(
            "sleep",
            &["5".to_owned()],
            None,
            &[],
            None,
            Duration::from_secs(6),
            AbandonmentPolicy::CloseOnAbandon,
        )
        .await
        .expect("the command succeeds");
        logs_assert(|lines: &[&str]| {
            match lines
                .iter()
                .filter(|line| line.contains("command completed above 80% of its budget"))
                .collect::<Vec<_>>()
                .as_slice()
            {
                [line]
                    if line.contains("program=\"sleep\"")
                        && line.contains("duration_secs=5")
                        && line.contains("timeout_secs=6") =>
                {
                    Ok(())
                }
                other => Err(format!("expected one WARN with the duration: {other:?}")),
            }
        });
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// A command that uses 80% of its budget is logged with its identity.
    #[tracing_test::traced_test]
    #[tokio::test]
    async fn a_command_past_80_percent_of_its_budget_is_warned_about() {
        let run = |program: &'static str, args: Vec<String>, budget| async move {
            run_command_exec_impl(
                program,
                &args,
                None,
                &[],
                None,
                budget,
                AbandonmentPolicy::CloseOnAbandon,
            )
            .await
        };
        run("true", vec![], Duration::from_secs(60))
            .await
            .expect("true succeeds");
        assert!(!logs_contain("80% of its timeout budget"));

        run("sleep", vec!["30".to_owned()], Duration::from_millis(300))
            .await
            .expect_err("the budget ends the command");
        logs_assert(|lines: &[&str]| {
            let hits = lines
                .iter()
                .filter(|line| line.contains("80% of its timeout budget"))
                .collect::<Vec<_>>();
            match hits.as_slice() {
                [line] if line.contains("WARN") && line.contains("sleep") => Ok(()),
                _ => Err(format!(
                    "expected one WARN that names the program: {hits:?}"
                )),
            }
        });
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// Pins the expiry-arm wiring end to end: on deadline expiry
    /// the command runs the group escalation, so a member that ignores SIGTERM
    /// is SIGKILLed although the leader exits on the SIGTERM. The grace is
    /// shortened, because such a member always uses all of it.
    /// The old expiry arm (`child.start_kill()`, leader only) leaves the
    /// member alive and fails the group-empty assertion.
    #[tokio::test]
    async fn deadline_expiry_kills_a_term_ignoring_group_member() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let task = tokio::spawn(async move {
            let args = [
                "-c".to_string(),
                "echo $$; (trap '' TERM; exec sleep 30) & sleep 30".to_string(),
            ];
            let request = ExecRequest {
                program: "sh",
                args: &args,
                working_dir: None,
                envs: &[],
                timeout: std::time::Duration::from_millis(300),
                abandonment: AbandonmentPolicy::DrainOnAbandon,
            };
            run_command_exec_probed(
                request,
                Some(&tx),
                crate::signals::probe_group,
                crate::signals::KillBounds {
                    grace: std::time::Duration::from_millis(300),
                    reap: crate::signals::KILL_REAP_GRACE,
                },
            )
            .await
        });
        let line = rx.recv().await.expect("pid line");
        let pgid: i32 = line.text.trim().parse().expect("pid parses");
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let err = task
            .await
            .expect("task joins")
            .expect_err("the deadline must fire");
        assert!(matches!(
            err.current_context(),
            crate::CommandError::TimedOut
        ));
        let empty = crate::signals::wait_real_group_empty(pgid).await;
        // A surviving member keeps the stdout pipe open, so abort, not await.
        drain.abort();
        assert!(empty, "a SIGTERM-ignoring member survived the deadline");
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// Pins the outcome wiring of the expiry arm: a member that survives the
    /// kill makes the command report `TimedOutUnkillable`, not `TimedOut`.
    #[tokio::test]
    async fn deadline_expiry_with_a_surviving_member_reports_unkillable() {
        let args = ["-c".to_string(), "sleep 30".to_string()];
        let request = ExecRequest {
            program: "sh",
            args: &args,
            working_dir: None,
            envs: &[],
            timeout: std::time::Duration::from_millis(200),
            abandonment: AbandonmentPolicy::CloseOnAbandon,
        };
        let err = run_command_exec_probed(
            request,
            None,
            |_| std::future::ready(crate::signals::GroupProbe::Present),
            crate::signals::KillBounds {
                grace: std::time::Duration::from_millis(200),
                reap: std::time::Duration::from_millis(200),
            },
        )
        .await
        .expect_err("the deadline must fire");
        assert!(
            matches!(
                err.current_context(),
                crate::CommandError::TimedOutUnkillable
            ),
            "got {err:?}"
        );
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// Pins the GroupKillGuard wiring: cancelling a running CloseOnAbandon
    /// command (run_command_exec's policy) SIGKILLs its whole group, not only
    /// the leader that kill_on_drop reaches.
    #[tokio::test]
    async fn outer_cancellation_kills_close_on_abandon_group() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let task = tokio::spawn(async move {
            run_command_exec(
                "sh",
                &["-c".to_string(), "sleep 30 & echo $!; sleep 30".to_string()],
                None,
                &tx,
            )
            .await
        });
        let line = rx.recv().await.expect("member pid line");
        let member_pid = line.text.trim().to_string();
        task.abort();
        task.await.expect_err("task was aborted");
        // Probe the background member by pid: the leader is reaped lazily by
        // tokio's orphan queue, so a group-wide probe can see its zombie.
        // `ps` prints nothing for a reaped pid, `Z...` for a zombie.
        let mut dead = false;
        for _ in 0..40 {
            let out = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &member_pid])
                .output()
                .expect("run ps");
            let stat = String::from_utf8_lossy(&out.stdout);
            if stat.trim().is_empty() || stat.trim().starts_with('Z') {
                dead = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(dead, "background member survived outer cancellation");
    }

    /// Kill-path test: real child + real time (documented exception).
    #[tokio::test]
    async fn close_on_abandon_kills_child_when_future_is_dropped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("marker");
        let script = format!("sleep 1; touch {}", marker.display());
        let spec =
            crate::CommandSpec::shell(script).with_timeout(std::time::Duration::from_secs(30));
        {
            let fut = crate::LocalCommandExecutor.execute_quiet(&spec);
            // Poll once so the child is spawned, then drop the future.
            let mut fut = Box::pin(fut);
            let poll = futures::poll!(fut.as_mut());
            assert!(poll.is_pending());
        } // future dropped here → kill_on_drop SIGKILLs the child
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        assert!(!marker.exists(), "abandoned child must have been killed");
    }

    /// Kill-path test: real child + real time (documented exception).
    #[tokio::test]
    async fn drain_on_abandon_lets_child_finish_when_future_is_dropped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("marker");
        // The child emits output before and after the drop point; DrainOnAbandon
        // must keep the pipes drained so it never takes EPIPE, and must not
        // kill it — the marker file proves it ran to completion.
        let script = format!(
            "echo before; sleep 1; echo after; touch {}",
            marker.display()
        );
        let spec = crate::CommandSpec::shell(script)
            .with_timeout(std::time::Duration::from_secs(30))
            .drain_on_abandon();
        {
            let fut = crate::LocalCommandExecutor.execute_quiet(&spec);
            let mut fut = Box::pin(fut);
            let poll = futures::poll!(fut.as_mut());
            assert!(poll.is_pending());
        } // future dropped here → child survives, readers drain detached
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        assert!(
            marker.exists(),
            "drain-on-abandon child must run to completion"
        );
    }

    /// Script for the escaped-writer tests: two perl writers leave the group,
    /// ignore TERM and PIPE, write one line to stdout / stderr about 3 s after
    /// spawn, and record a positive outcome marker (`<name>-ok` when the write
    /// succeeded, `<name>-fail` when it took EPIPE). The leader is `exec sleep`
    /// so no zombie member delays the escalation.
    fn escaped_writers_script(dir: &std::path::Path) -> String {
        let writer = |stream: &str, name: &str| {
            let ok = dir.join(format!("{name}-ok"));
            let fail = dir.join(format!("{name}-fail"));
            format!(
                "perl -e '$SIG{{TERM}}=\"IGNORE\"; $SIG{{PIPE}}=\"IGNORE\"; setpgrp(0,0); $|=1; \
                 select(undef,undef,undef,3.0); \
                 $m = (print {stream} \"late\\n\") ? \"{ok}\" : \"{fail}\"; \
                 open F, \">\", $m; close F' &",
                ok = ok.display(),
                fail = fail.display()
            )
        };
        format!(
            "{} {} exec sleep 30",
            writer("STDOUT", "out"),
            writer("STDERR", "err")
        )
    }

    /// Wait up to 5 s for either outcome marker of `name` and return whether
    /// it was the "write succeeded" one. `None` when neither appeared.
    async fn escaped_write_outcome(dir: &std::path::Path, name: &str) -> Option<bool> {
        let ok = dir.join(format!("{name}-ok"));
        let fail = dir.join(format!("{name}-fail"));
        for _ in 0..100 {
            if ok.exists() {
                return Some(true);
            }
            if fail.exists() {
                return Some(false);
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        None
    }

    async fn run_escaped_writers(dir: &std::path::Path, policy: AbandonmentPolicy) {
        let err = run_command_exec_impl(
            "sh",
            &["-c".to_string(), escaped_writers_script(dir)],
            None,
            &[],
            None,
            std::time::Duration::from_secs(2),
            policy,
        )
        .await
        .expect_err("the deadline must fire");
        assert!(matches!(
            err.current_context(),
            crate::CommandError::TimedOut
        ));
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// A `DrainOnAbandon` command that hits its own deadline never has its
    /// readers aborted: a writer that left the group still holds the pipes and
    /// its write, inside the drain window, succeeds.
    #[tokio::test]
    async fn drain_on_abandon_deadline_never_aborts_readers() {
        let dir = tempfile::tempdir().expect("tempdir");
        run_escaped_writers(dir.path(), AbandonmentPolicy::DrainOnAbandon).await;
        for name in ["out", "err"] {
            assert_eq!(
                escaped_write_outcome(dir.path(), name).await,
                Some(true),
                "{name}: the escaped writer's write must succeed under DrainOnAbandon"
            );
        }
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// The `CloseOnAbandon` twin: the guard aborts the readers at the
    /// deadline, so the escaped writer's write takes EPIPE.
    #[tokio::test]
    async fn close_on_abandon_deadline_aborts_readers() {
        let dir = tempfile::tempdir().expect("tempdir");
        run_escaped_writers(dir.path(), AbandonmentPolicy::CloseOnAbandon).await;
        for name in ["out", "err"] {
            assert_eq!(
                escaped_write_outcome(dir.path(), name).await,
                Some(false),
                "{name}: the escaped writer's write must fail under CloseOnAbandon"
            );
        }
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// A normal exit disarms the guard: a background process the command
    /// started on purpose outlives a CloseOnAbandon run.
    #[tokio::test]
    async fn normal_exit_leaves_background_process_alive() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let (output, exit_code) = run_command_exec(
            "sh",
            &[
                "-c".to_string(),
                "sleep 30 >/dev/null 2>&1 & echo $!".to_string(),
            ],
            None,
            &tx,
        )
        .await
        .expect("command succeeds");
        drop(tx);
        drain.await.expect("drain task");
        assert_eq!(exit_code, 0);
        let bg_pid = output.trim().to_string();
        // Give a (wrongly) delivered SIGKILL time to take effect.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &bg_pid])
            .output()
            .expect("run ps");
        let stat = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let alive = !stat.is_empty() && !stat.starts_with('Z');
        std::process::Command::new("kill")
            .args(["-9", &bg_pid])
            .status()
            .expect("run kill");
        assert!(alive, "background process was killed by a normal exit");
    }

    /// Real process + real time: documented kill-path exception (testing.md).
    /// A cancellation during the escalation (the group ignores SIGTERM, so the
    /// escalation sits in its grace wait) still ends in the group SIGKILL for
    /// a DrainOnAbandon command.
    #[tokio::test]
    async fn cancellation_during_escalation_kills_drain_on_abandon_group() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let task = tokio::spawn(async move {
            run_command_exec_impl(
                "sh",
                &[
                    "-c".to_string(),
                    "echo $$; trap \"\" TERM; sleep 30".to_string(),
                ],
                None,
                &[],
                Some(&tx),
                std::time::Duration::from_millis(300),
                AbandonmentPolicy::DrainOnAbandon,
            )
            .await
        });
        let line = rx.recv().await.expect("pid line");
        let pgid: i32 = line.text.trim().parse().expect("pid parses");
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        // Deadline (300 ms) plus 1 s: well inside the 10 s SIGKILL grace.
        tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
        task.abort();
        task.await.expect_err("task was aborted");
        let empty = crate::signals::wait_real_group_empty(pgid).await;
        drain.abort();
        if !empty {
            crate::signals::kill_process_group(pgid);
        }
        assert!(empty, "cancelled escalation must still SIGKILL the group");
    }
}
