//! Remote command execution abstraction.
//!
//! Defines [`RemoteExecutor`] for running commands on remote machines without
//! assuming a specific transport. Both the SSH agent (`SshSession`) and the
//! Proxmox guest executor (`PveGuestExecutor`) implement this trait, allowing
//! bootstrap and sudoers logic to be transport-agnostic.

use async_trait::async_trait;
use rootcause::prelude::*;
use tokio::io::AsyncReadExt;

use crate::error::CommandError;

/// Result of executing a command on a remote machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCommandResult {
    /// Standard output (may be empty).
    pub stdout: String,
    /// Standard error (may be empty).
    pub stderr: String,
    /// Process exit code (`0` typically means success).
    pub exit_code: u32,
}

/// Trait for executing commands on a remote machine.
///
/// Implementors wrap transport-specific mechanisms (SSH sessions,
/// `pct exec`, `qm guest exec`, etc.) and expose a uniform interface.
///
/// All implementations must be `Send + Sync` to allow use behind `Arc<dyn RemoteExecutor>`.
///
/// # Invariant
///
/// Implementations enforce a per-command execution deadline — no
/// `exec_command` call is unbounded. The SSH-backed implementation bounds
/// every command at `DEFAULT_COMMAND_TIMEOUT`; adapters that delegate to
/// another `RemoteExecutor` (e.g. Proxmox guest exec) inherit the bound
/// transitively.
#[async_trait]
pub trait RemoteExecutor: Send + Sync {
    /// Execute a shell command on the remote machine and return the result.
    ///
    /// The `command` string is passed to the remote shell (typically `bash -c`
    /// or the default login shell). The caller is responsible for escaping.
    async fn exec_command(&self, command: &str) -> crate::Result<RemoteCommandResult>;
}

/// FHS binary directories prepended to the child's `PATH` so `command -v`
/// resolution is deterministic (`/usr/bin` ahead of `/bin` on merged-`/usr`
/// systems), regardless of whether the caller runs from a console, cron, or
/// a systemd unit.
const FHS_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

fn fhs_first_path() -> String {
    // Prepend, don't replace: the inherited tail keeps non-FHS hosts (NixOS)
    // and version-manager shims resolvable, and never introduces an empty
    // PATH entry (which would mean the current directory).
    match std::env::var("PATH") {
        Ok(inherited) if !inherited.is_empty() => format!("{FHS_PATH}:{inherited}"),
        _ => FHS_PATH.to_string(),
    }
}

/// [`RemoteExecutor`] that runs commands on the local host via `sh -c`.
///
/// Lets host-provisioning logic written against the SSH executor seam
/// (sudoers, helper scripts) run unchanged on the machine itself.
///
/// Commands run with stdin closed and with the FHS directories prepended to
/// `PATH` — output of `command -v` here feeds sudoers grant paths, which must
/// not vary with the caller's environment. Not a general-purpose local shell:
/// reuse for anything env-sensitive should account for both. Each command runs
/// under `DEFAULT_COMMAND_TIMEOUT`.
#[derive(Debug, Default)]
pub struct LocalRemoteExecutor;

#[async_trait]
impl RemoteExecutor for LocalRemoteExecutor {
    async fn exec_command(&self, command: &str) -> crate::Result<RemoteCommandResult> {
        exec_local(command, crate::DEFAULT_COMMAND_TIMEOUT).await
    }
}

/// Run `command` under `sh -c` with a deadline. The child leads its own
/// process group. On expiry the armed `GroupKillGuard` SIGKILLs that group,
/// and the call fails with `CommandError::TimedOut`. The guard also covers a
/// caller that drops the call (for example the connect-time drift-check
/// budget).
async fn exec_local(
    command: &str,
    deadline: std::time::Duration,
) -> crate::Result<RemoteCommandResult> {
    exec_with_shell("sh", command, deadline).await
}

/// [`exec_local`] with the shell program injected, so the spawn-failure path
/// is reachable without removing `sh` from the host.
async fn exec_with_shell(
    shell: &str,
    command: &str,
    deadline: std::time::Duration,
) -> crate::Result<RemoteCommandResult> {
    // Not the command itself: it can hold operator input.
    tracing::debug!(timeout_secs = deadline.as_secs(), "running local command");
    let mut child = tokio::process::Command::new(shell)
        .arg("-c")
        .arg(command)
        // Provisioning runs unattended (PVEHS `/usr/bin/update` calls it);
        // an inherited stdin would let a prompting child block forever.
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env("PATH", fhs_first_path())
        .kill_on_drop(true)
        .process_group(0)
        .spawn()
        .map_err(|e| report!(CommandError::CommandSpawn(e)))?;
    let mut group_guard = crate::signals::GroupKillGuard::new(
        child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .unwrap_or(0),
        true,
    );
    let mut stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| report!(CommandError::CaptureFailed("stdout".to_string())))?;
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| report!(CommandError::CaptureFailed("stderr".to_string())))?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    // Reap the leader last, not with `wait_with_output`: until then its process
    // entry keeps the group id in use, so the armed guard cannot hit a group
    // that has reused the id.
    let run = async {
        tokio::try_join!(
            stdout_pipe.read_to_end(&mut stdout),
            stderr_pipe.read_to_end(&mut stderr),
        )?;
        let status = child.wait().await;
        group_guard.disarm();
        status
    };
    let status = match tokio::time::timeout(deadline, run).await {
        Ok(result) => result.map_err(|e| report!(CommandError::CommandWait(e)))?,
        Err(_elapsed) => bail!(CommandError::TimedOut),
    };
    Ok(RemoteCommandResult {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        exit_code: status
            .code()
            .and_then(|c| u32::try_from(c).ok())
            .unwrap_or(u32::MAX),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real child + real time: documented kill-path exception (testing.md).
    /// The deadline kills the whole group: a background member of the shell
    /// does not outlive the call.
    #[tokio::test]
    async fn local_exec_deadline_kills_a_background_member() {
        let dir = tempfile::tempdir().expect("tempdir");
        let started = dir.path().join("started");
        let finished = dir.path().join("finished");
        let script = format!(
            "(touch '{}'; sleep 2; touch '{}') & sleep 30",
            started.display(),
            finished.display()
        );
        let err = exec_local(&script, std::time::Duration::from_millis(1000))
            .await
            .expect_err("deadline must fire");
        assert!(matches!(err.current_context(), CommandError::TimedOut));
        assert!(started.exists(), "the member must run before the deadline");
        tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
        assert!(
            !finished.exists(),
            "a background member survived the deadline"
        );
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// The shell has exited and a process outside its group holds the output.
    /// The group id must stay reserved until the deadline kill, so that the
    /// kill cannot hit another process group.
    #[tokio::test]
    async fn local_exec_keeps_the_group_id_reserved_until_the_deadline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("pid");
        let script = format!(
            "perl -e 'setpgrp(0,0); sleep 5' & echo $$ > '{}'",
            pid_file.display()
        );
        let task =
            tokio::spawn(
                async move { exec_local(&script, std::time::Duration::from_secs(3)).await },
            );
        let pid: i32 = loop {
            let text = std::fs::read_to_string(&pid_file).unwrap_or_default();
            if let Ok(pid) = text.trim().parse() {
                break pid;
            }
            assert!(!task.is_finished(), "the shell must write its id");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        let reserved = crate::signals::exited_leader_keeps_its_id(pid).await;
        let err = task
            .await
            .expect("the task joins")
            .expect_err("deadline must fire");
        assert!(matches!(err.current_context(), CommandError::TimedOut));
        assert!(reserved, "the group id was free while the guard was armed");
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// A command that ends in time leaves a background process of its group
    /// alive.
    #[tokio::test]
    async fn local_exec_normal_exit_leaves_a_background_process_alive() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("finished");
        let script = format!(
            "(sleep 0.5; touch '{}') >/dev/null 2>&1 &",
            marker.display()
        );
        let result = exec_local(&script, std::time::Duration::from_secs(20))
            .await
            .expect("the child ran");
        assert_eq!(result.exit_code, 0);
        for _ in 0..100 {
            if marker.exists() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("a normal exit killed the background process");
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    #[tokio::test]
    async fn local_exec_times_out_and_kills_the_child() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("finished");
        let script = format!("sleep 1; touch '{}'", marker.display());
        let err = exec_local(&script, std::time::Duration::from_millis(200))
            .await
            .expect_err("deadline must fire");
        assert!(matches!(err.current_context(), CommandError::TimedOut));
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert!(
            !marker.exists(),
            "the timed-out child must be killed, not left running"
        );
    }

    const STDIN_PROBE_ENV: &str = "UPTRAKIT_TEST_STDIN_PROBE";

    /// Child half of [`local_exec_gives_the_child_dev_null_as_stdin`]: inert
    /// unless the parent sets the env flag. It prints whether the stdin of
    /// the child that `exec_local` spawned is /dev/null.
    #[tokio::test]
    async fn stdin_probe_child() {
        if std::env::var_os(STDIN_PROBE_ENV).is_none() {
            return;
        }
        let result = exec_local(
            "[ /dev/stdin -ef /dev/null ] && echo null || echo other",
            std::time::Duration::from_secs(20),
        )
        .await
        .expect("the child ran");
        println!("STDIN_PROBE={}", result.stdout.trim());
    }

    /// Real child: `exec_local` gives its child /dev/null as stdin, so a child
    /// that reads stdin sees EOF at once and never waits on (or steals from)
    /// the caller's stdin. Deterministic under any runner: this test re-runs
    /// the test binary with a piped stdin that stays open, so an inherited
    /// stdin would be that pipe, never /dev/null.
    #[tokio::test]
    async fn local_exec_gives_the_child_dev_null_as_stdin() {
        let exe = std::env::current_exe().expect("test binary path");
        let mut child = tokio::process::Command::new(exe)
            .args(["stdin_probe_child", "--nocapture", "--test-threads=1"])
            .env(STDIN_PROBE_ENV, "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn the test binary");
        // Keep the write end open until the child has finished.
        let _open_stdin = child.stdin.take();
        let output = tokio::time::timeout(std::time::Duration::from_secs(60), async {
            let mut stdout = child.stdout.take().expect("piped stdout");
            let mut text = String::new();
            tokio::io::AsyncReadExt::read_to_string(&mut stdout, &mut text)
                .await
                .expect("read child output");
            text
        })
        .await
        .expect("the probe finishes within its deadline");
        assert!(
            output.contains("STDIN_PROBE=null"),
            "child stdin was not /dev/null: {output}"
        );
    }

    #[tokio::test]
    async fn spawn_failure_maps_to_command_spawn() {
        let err = exec_with_shell(
            "/nonexistent/uptrakit-test-shell",
            "true",
            std::time::Duration::from_secs(20),
        )
        .await
        .expect_err("spawn must fail");
        assert!(
            matches!(err.current_context(), CommandError::CommandSpawn(_)),
            "{err:?}"
        );
    }

    /// A child killed by a signal has no exit code; it reports `u32::MAX`,
    /// never a success-looking `0`.
    #[tokio::test]
    async fn signal_killed_child_reports_u32_max_exit_code() {
        let result = exec_local("kill -9 $$", std::time::Duration::from_secs(20))
            .await
            .expect("the child ran");
        assert_eq!(result.exit_code, u32::MAX);
    }

    /// `exec_command` runs its command under the default command deadline.
    #[tracing_test::traced_test]
    #[tokio::test]
    async fn exec_command_applies_the_default_command_deadline() {
        LocalRemoteExecutor
            .exec_command("true")
            .await
            .expect("true runs");
        let deadline = format!("timeout_secs={}", crate::DEFAULT_COMMAND_TIMEOUT.as_secs());
        logs_assert(|lines: &[&str]| {
            match lines
                .iter()
                .filter(|line| line.contains("running local command"))
                .collect::<Vec<_>>()
                .as_slice()
            {
                [line] if line.contains(&deadline) => Ok(()),
                other => Err(format!("expected one line with {deadline}: {other:?}")),
            }
        });
    }

    #[tokio::test]
    async fn local_executor_captures_stdout_and_exit_zero() {
        let result = LocalRemoteExecutor
            .exec_command("echo hello")
            .await
            .expect("exec");
        assert_eq!(result.stdout.trim(), "hello");
        assert_eq!(result.exit_code, 0);
    }

    #[tokio::test]
    async fn local_executor_captures_stderr_and_nonzero_exit() {
        let result = LocalRemoteExecutor
            .exec_command("echo oops >&2; exit 3")
            .await
            .expect("exec");
        assert_eq!(result.stderr.trim(), "oops");
        assert_eq!(result.exit_code, 3);
    }

    #[tokio::test]
    async fn local_executor_prepends_fhs_path() {
        let result = LocalRemoteExecutor
            .exec_command("printf '%s' \"$PATH\"")
            .await
            .expect("exec");
        assert!(
            result.stdout.starts_with("/usr/local/sbin:"),
            "{}",
            result.stdout
        );
    }
}
