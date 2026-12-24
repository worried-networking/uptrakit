//! Process-group signalling and kill escalation.
//!
//! Non-interactive children are spawned into their own process group
//! (`process_group(0)` in `run_command_exec_impl`), so a timeout kill can
//! reach pipeline members and grandchildren, not just the direct child.

use std::time::Duration;

use rustix::process::{Pid, Signal};

/// Grace period between the SIGTERM and SIGKILL steps of
/// [`terminate_group_with_escalation`]: long enough for a package manager to
/// roll back a transaction, short enough that a wedged command does not stall
/// the report deadline noticeably.
pub const KILL_GRACE: Duration = Duration::from_secs(10);

/// Bound on the post-SIGKILL wait: the leader's reap plus the check that the
/// group is empty. At this bound a group with only zombie members is accepted
/// (counted as killed); any other remaining member (owned by another user,
/// unkillable D-state) is abandoned and reported. Also used by the interactive
/// path's bounded reap.
pub const KILL_REAP_GRACE: Duration = Duration::from_secs(5);

/// The two waits of the kill escalation. Production uses
/// [`KillBounds::PRODUCTION`]; tests shorten them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct KillBounds {
    /// From the group SIGTERM to the group SIGKILL.
    pub(crate) grace: Duration,
    /// From the group SIGKILL to the "not reaped" verdict.
    pub(crate) reap: Duration,
}

impl KillBounds {
    pub(crate) const PRODUCTION: Self = Self {
        grace: KILL_GRACE,
        reap: KILL_REAP_GRACE,
    };
}

/// Poll interval of the group-empty check.
const GROUP_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Result of one group signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupSignal {
    Delivered,
    /// EPERM: no member could be signalled — all remaining members belong to
    /// another user (for example the root child of `sudo`).
    PermissionDenied,
    /// ESRCH: the group has no members left.
    Gone,
    /// Invalid pid, or another errno.
    Failed,
}

/// Send `sig` to the process group led by `pid`. `pid <= 0` is never
/// signalled: `0` would mean the caller's own group at the OS level.
fn signal_group(pid: i32, sig: Signal) -> GroupSignal {
    // Guard BEFORE Pid::from_raw: rustix 1.1.6 `from_raw` has
    // `debug_assert!(raw >= 0)`, so a negative pid panics in debug builds.
    if pid <= 0 {
        tracing::debug!(pid, "not signalling invalid process group");
        return GroupSignal::Failed;
    }
    let Some(pid_typed) = Pid::from_raw(pid) else {
        tracing::debug!(pid, "not signalling invalid process group");
        return GroupSignal::Failed;
    };
    match rustix::process::kill_process_group(pid_typed, sig) {
        Ok(()) => GroupSignal::Delivered,
        Err(err) if err == rustix::io::Errno::PERM => {
            tracing::warn!(pid, signal = ?sig, "permission denied signalling process group");
            GroupSignal::PermissionDenied
        }
        // Normal after the leader and its group exited on SIGTERM.
        Err(err) if err == rustix::io::Errno::SRCH => GroupSignal::Gone,
        Err(err) => {
            tracing::warn!(pid, signal = ?sig, error = %err, "failed to signal process group");
            GroupSignal::Failed
        }
    }
}

/// Liveness of a process group, from a signal-0 probe plus a /proc scan.
///
/// Diagnostic only: the result feeds the warn log and the timed-out label.
/// It is not proof that nobody holds the command's pipes, and no reader or
/// kill action depends on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GroupProbe {
    /// ESRCH: no members left.
    Empty,
    /// Members exist, or the probe could not tell (EPERM, another errno, no
    /// procfs, or a signallable member that procfs does not show). Procfs is
    /// not asked after an error: a scan cannot see members of another user
    /// (`hidepid`).
    Present,
    /// Signal-0 succeeded and every member procfs shows is a zombie: not yet
    /// empty. A reaping init clears them; an init-less container never does.
    OnlyZombies,
}

/// What a /proc scan saw of a process group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupScan {
    /// At least one visible member is not a zombie.
    LiveMember,
    /// At least one member is visible and every visible member is a zombie
    /// (state `Z` or `X`).
    OnlyZombies,
    /// No member is visible.
    NoMember,
}

/// Probe the group led by `pid` with signal 0, then a /proc scan.
///
/// A successful signal-0 proves that at least one member is signallable by
/// the agent; the scan then tells live members from zombies. A member that
/// procfs hides (`hidepid`) or a member that left the group is not seen: the
/// result is diagnostic only and never gates a reader abort.
///
/// The scan reads every `/proc/<pid>/stat` and the reap wait repeats it, so it
/// runs on the blocking pool. A failed scan task reads as `Present`.
pub(crate) async fn probe_group(pid: i32) -> GroupProbe {
    if pid <= 0 {
        return GroupProbe::Empty;
    }
    let Some(pid_typed) = Pid::from_raw(pid) else {
        return GroupProbe::Empty;
    };
    let signal0 = rustix::process::test_kill_process_group(pid_typed);
    let scan = if signal0.is_ok() {
        tokio::task::spawn_blocking(move || scan_group(pid))
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    classify_group_probe(signal0, || scan)
}

/// Decide the probe result from the signal-0 result. `scan` runs only after
/// a successful signal-0. `Ok` with no visible member is `Present`: a
/// signallable member that procfs does not show is hidden, not absent.
fn classify_group_probe(
    signal0: rustix::io::Result<()>,
    scan: impl FnOnce() -> Option<GroupScan>,
) -> GroupProbe {
    match signal0 {
        Err(err) if err == rustix::io::Errno::SRCH => GroupProbe::Empty,
        // EPERM or another errno: members exist or the probe cannot tell.
        Err(_) => GroupProbe::Present,
        Ok(()) => match scan() {
            Some(GroupScan::OnlyZombies) => GroupProbe::OnlyZombies,
            Some(GroupScan::LiveMember | GroupScan::NoMember) | None => GroupProbe::Present,
        },
    }
}

/// Scan procfs for members of group `pgid`. `None` when procfs is not
/// available (macOS): the caller then relies on signal-0 alone. Processes
/// that procfs hides are not seen.
fn scan_group(pgid: i32) -> Option<GroupScan> {
    let entries = std::fs::read_dir("/proc").ok()?;
    let members = entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
        })
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("stat")).ok())
        .filter_map(|stat| parse_stat_state_and_pgrp(&stat));
    Some(classify_members(members, pgid))
}

/// Classify the members of group `pgid` from `(state, pgrp)` pairs: none in
/// the group is `NoMember`, only `Z`/`X` states is `OnlyZombies`, anything
/// else is `LiveMember`.
fn classify_members(members: impl IntoIterator<Item = (char, i32)>, pgid: i32) -> GroupScan {
    let mut seen = false;
    let mut live = false;
    for (state, _) in members.into_iter().filter(|&(_, pgrp)| pgrp == pgid) {
        seen = true;
        live |= !matches!(state, 'Z' | 'X');
    }
    match (seen, live) {
        (false, _) => GroupScan::NoMember,
        (true, true) => GroupScan::LiveMember,
        (true, false) => GroupScan::OnlyZombies,
    }
}

/// State and process group from a `/proc/<pid>/stat` line. The command
/// name (field 2) is in parentheses and can contain spaces and `)`, so the
/// fields are read after the LAST `)`: state, ppid, pgrp.
fn parse_stat_state_and_pgrp(stat: &str) -> Option<(char, i32)> {
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let pgrp = fields.nth(1)?.parse().ok()?;
    Some((state, pgrp))
}

/// Poll `probe` until the group is empty or `deadline` passes. `Empty`
/// returns `true` at once. At the deadline the result is `true` only when the
/// last probe was `OnlyZombies`, else `false`. A reaping init clears zombies
/// within the window, and the probe then turns `Empty` (truly empty) or
/// `Present` (a hidden survivor, EPERM); an init-less container never reaps
/// them, so zombie-only members count as killed after the full window.
///
/// On Linux a group signal succeeds when it reached at least one member, so a
/// mixed group (agent-owned plus root-owned members) passes the SIGTERM and
/// SIGKILL steps without EPERM; the probe answering EPERM (`Present`) is what
/// reveals the root members. The result is diagnostic only.
async fn wait_group_empty<F: Future<Output = GroupProbe>>(
    mut probe: impl FnMut() -> F,
    deadline: tokio::time::Instant,
) -> bool {
    loop {
        let last = probe().await;
        if last == GroupProbe::Empty {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return last == GroupProbe::OnlyZombies;
        }
        tokio::time::sleep(GROUP_POLL_INTERVAL).await;
    }
}

/// Wait until no live member of the group is left, or until `deadline`. This
/// is the SIGTERM grace for the members that outlive the leader. Zombies end
/// the wait, because they have no work left to finish.
async fn wait_no_live_member<F: Future<Output = GroupProbe>>(
    mut probe: impl FnMut() -> F,
    deadline: tokio::time::Instant,
) {
    while probe().await == GroupProbe::Present && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(GROUP_POLL_INTERVAL).await;
    }
}

/// Wait until `reap_deadline` for the process group led by `pid` to be empty
/// (or to hold only zombies), after a group SIGKILL. Warns when members
/// survive. Shared by the interactive deadline arm and the non-interactive
/// escalation. Production passes [`probe_group`].
pub(crate) async fn group_empty_by<F: Future<Output = GroupProbe>>(
    pid: i32,
    mut probe: impl FnMut(i32) -> F,
    reap_deadline: tokio::time::Instant,
) -> bool {
    let empty = wait_group_empty(|| probe(pid), reap_deadline).await;
    if !empty {
        tracing::warn!(pid, "process group members survived SIGKILL");
    }
    empty
}

/// Send a raw signal number to the process group led by `pid` (interactive
/// signal forwarding).
#[cfg(feature = "interactive")]
pub(crate) fn send_signal(pid: i32, signal: i32) {
    let Some(sig) = Signal::from_named_raw(signal) else {
        tracing::warn!(pid, signal, "cannot send signal: not a named signal number");
        return;
    };
    signal_group(pid, sig);
}

/// Kill the process group with `SIGKILL`.
///
/// Sends `SIGKILL` to every process in `pid`'s process group, not just `pid`
/// itself — this reaches grandchildren and subshells spawned by the update
/// command (e.g. a shell wrapper forking a package manager), which a
/// single-process kill would leave orphaned. `pid <= 0` is a silent no-op
/// (the SSH interactive guard passes `0` as its sentinel).
///
/// PID-reuse TOCTOU is accepted: on a freshly-vacated pgid, the brief window
/// between the child's normal exit and this call could in theory hit an
/// unrelated process that reused the pid.
pub fn kill_process_group(pid: i32) {
    if pid <= 0 {
        return;
    }
    signal_group(pid, Signal::KILL);
}

/// SIGKILLs a command's process group when dropped while armed.
///
/// Held by `run_command_exec_impl` from spawn to completion. Armed at spawn
/// for `CloseOnAbandon` specs, so an outer cancellation (an op deadline, a
/// hook timeout, an aborted task) kills the whole group, not only the leader
/// that `kill_on_drop` reaches. Never armed at spawn for `DrainOnAbandon`
/// specs: outer cancellation abandons them passively. Armed for every spec
/// when the command's own deadline fires, so a cancellation during the
/// escalation still ends in the group SIGKILL. Disarmed once the leader is
/// reaped on its own, and after the escalation: a later signal could hit a
/// reused pgid or a background process the command started on purpose.
///
/// While the command runs, the holder must reap the leader last, after the
/// output has ended. An unreaped leader keeps the pgid in use, so the armed
/// guard signals only the command's own group. The deadline kill reaps the
/// leader earlier. Then the remaining members keep the pgid in use, and the kill
/// ends within one poll interval after the last one exits.
pub(crate) struct GroupKillGuard {
    pid: i32,
    armed: bool,
}

impl GroupKillGuard {
    pub(crate) fn new(pid: i32, armed: bool) -> Self {
        Self { pid, armed }
    }

    pub(crate) fn arm(&mut self) {
        self.armed = true;
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for GroupKillGuard {
    fn drop(&mut self) {
        if self.armed {
            kill_process_group(self.pid);
        }
    }
}

/// Terminate the child's process group with escalation:
/// SIGTERM → wait up to `bounds.grace` for the leader and every other group
/// member to exit → SIGKILL the group (always) → wait up to `bounds.reap` for
/// the leader's reap and for the group to be empty.
///
/// The grace covers the whole group, not only the leader. A shell leader dies
/// on SIGTERM at once, while the package manager it started can still need
/// time to roll back.
///
/// The group SIGKILL is always sent: a pipeline member or grandchild can
/// ignore SIGTERM (ESRCH on an already-empty group is harmless). Group signals
/// go out while the `Child` handle is alive, before `kill_on_drop` runs.
///
/// Returns `true` when the leader was reaped and the group is empty or holds
/// only zombies. This includes a SIGTERM that hit EPERM for a group that is
/// dead (see [`group_is_dead_after_eperm`]). A process that left the group is
/// outside the kill scope and does not change the result.
///
/// Returns `false` in two cases, and the caller then reports an unkillable
/// timeout:
/// - Within one [`GROUP_POLL_INTERVAL`], when the SIGTERM hit EPERM and the
///   leader or a member is still there.
/// - After `bounds.reap`, when the leader or a member survived the SIGKILL.
///   Such a member belongs to another user, and the sudoers `TIMEOUT=`
///   backstop owns it.
///
/// The group state only ends the grace early and feeds the warn log and the
/// timed-out label. Both signals go out whatever it says, and no reader
/// depends on it. Production passes [`probe_group`] and
/// [`KillBounds::PRODUCTION`]. Tests inject survivors, which an unprivileged
/// test cannot create for real, and short bounds.
pub(crate) async fn terminate_group_with_escalation<F: Future<Output = GroupProbe>>(
    child: &mut tokio::process::Child,
    probe: impl FnMut(i32) -> F,
    bounds: KillBounds,
) -> bool {
    escalate_with_probe(child, probe, signal_group, bounds).await
}

/// The escalation with an injectable group probe (tests inject survivors,
/// which an unprivileged test cannot create for real), an injectable group
/// signaller (tests inject EPERM, which an unprivileged test cannot create
/// for real) and injectable bounds.
async fn escalate_with_probe<F: Future<Output = GroupProbe>>(
    child: &mut tokio::process::Child,
    mut probe: impl FnMut(i32) -> F,
    mut signal: impl FnMut(i32, Signal) -> GroupSignal,
    bounds: KillBounds,
) -> bool {
    let Some(pid) = child.id().and_then(|id| i32::try_from(id).ok()) else {
        // id() is None once the child has been reaped — nothing left to kill.
        return true;
    };
    tracing::debug!(
        pid,
        grace_secs = bounds.grace.as_secs(),
        reap_secs = bounds.reap.as_secs(),
        "terminating process group"
    );
    if signal(pid, Signal::TERM) == GroupSignal::PermissionDenied {
        return group_is_dead_after_eperm(Some(child), pid, probe).await;
    }
    // Ok(_) covers Ok(Err(_)) too: a wait() error means the handle is spent
    // and the child is gone as far as this process can observe.
    let grace_deadline = tokio::time::Instant::now() + bounds.grace;
    let leader_exited = tokio::time::timeout_at(grace_deadline, child.wait())
        .await
        .is_ok();
    if leader_exited {
        wait_no_live_member(|| probe(pid), grace_deadline).await;
    }
    signal(pid, Signal::KILL);
    let reap_deadline = tokio::time::Instant::now() + bounds.reap;
    if !leader_exited
        && tokio::time::timeout_at(reap_deadline, child.wait())
            .await
            .is_err()
    {
        return false;
    }
    group_empty_by(pid, &mut probe, reap_deadline).await
}

/// Decide whether the group is dead after its SIGTERM hit EPERM.
///
/// EPERM normally means that every remaining member belongs to another user.
/// But macOS also answers EPERM, not ESRCH, while the group holds only exited
/// members that nobody has reaped yet. So this waits one
/// [`GROUP_POLL_INTERVAL`]. In that time it reaps the `leader`, if the caller
/// has not done so, and init reaps the other members. Then one probe decides,
/// and only an empty group is dead. A leader that still runs needs no probe.
async fn group_is_dead_after_eperm<F: Future<Output = GroupProbe>>(
    leader: Option<&mut tokio::process::Child>,
    pid: i32,
    mut probe: impl FnMut(i32) -> F,
) -> bool {
    let settled = tokio::time::Instant::now() + GROUP_POLL_INTERVAL;
    let leader_exited = match leader {
        Some(leader) => tokio::time::timeout_at(settled, leader.wait())
            .await
            .is_ok(),
        None => true,
    };
    if leader_exited {
        tokio::time::sleep_until(settled).await;
        if probe(pid).await == GroupProbe::Empty {
            return true;
        }
    }
    tracing::warn!(
        pid,
        "process group has members the agent cannot signal; abandoning it to the sudoers backstop"
    );
    false
}

/// Terminate the members of a process group that outlived its leader, with the
/// steps and the result of [`terminate_group_with_escalation`]. The leader is
/// already reaped, so only the members keep `pgid` in use.
///
/// Sends no signal when no live member is left, because the id of an empty group
/// can belong to another process by now. The command is then dead, and the
/// result is `true`. A process that left the group can still hold the output of
/// the command. It is outside the kill scope and does not change the result.
pub(crate) async fn terminate_leaderless_group<F: Future<Output = GroupProbe>>(
    pgid: i32,
    probe: impl FnMut(i32) -> F,
    bounds: KillBounds,
) -> bool {
    escalate_leaderless_with_probe(pgid, probe, signal_group, bounds).await
}

/// The leaderless escalation with an injectable group signaller, as in
/// [`escalate_with_probe`]: an unprivileged test cannot create EPERM for real.
async fn escalate_leaderless_with_probe<F: Future<Output = GroupProbe>>(
    pgid: i32,
    mut probe: impl FnMut(i32) -> F,
    mut signal: impl FnMut(i32, Signal) -> GroupSignal,
    bounds: KillBounds,
) -> bool {
    if probe(pgid).await != GroupProbe::Present {
        return true;
    }
    tracing::debug!(
        pid = pgid,
        grace_secs = bounds.grace.as_secs(),
        reap_secs = bounds.reap.as_secs(),
        "terminating leaderless process group"
    );
    if signal(pgid, Signal::TERM) == GroupSignal::PermissionDenied {
        return group_is_dead_after_eperm(None, pgid, probe).await;
    }
    let grace_deadline = tokio::time::Instant::now() + bounds.grace;
    wait_no_live_member(|| probe(pgid), grace_deadline).await;
    signal(pgid, Signal::KILL);
    group_empty_by(pgid, probe, tokio::time::Instant::now() + bounds.reap).await
}

/// Map the result of a deadline kill to its error. `reaped` is true when the
/// leader was reaped and the process group is empty (or holds only zombies)
/// within the reap bound → `TimedOut`. It is false when the leader or a member
/// of its group survived the kill, or when the group could not be signalled →
/// `TimedOutUnkillable`. A process that left the group is outside the kill
/// scope and changes neither result. The non-interactive and the interactive
/// deadline arm share this mapping, so both report a deadline the same way.
pub(crate) fn deadline_error(reaped: bool) -> crate::CommandError {
    if reaped {
        crate::CommandError::TimedOut
    } else {
        crate::CommandError::TimedOutUnkillable
    }
}

/// Test helper: wait up to 5 s for the group leader to exit, and return
/// whether it stays a zombie after that. An unreaped leader keeps its id in
/// use, so no other process group can get the same id.
#[cfg(test)]
pub(crate) async fn exited_leader_keeps_its_id(pid: i32) -> bool {
    let state = || {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .expect("run ps");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !state().is_empty() && !state().starts_with('Z') {
        assert!(
            std::time::Instant::now() < deadline,
            "the leader did not exit within 5 s"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    state().starts_with('Z')
}

/// Test helper: wait up to 2 s for the process group to be empty, under the
/// same zombie-aware probe the escalation uses (a raw signal-0 check counts
/// unreaped zombie members as alive). Used by the `signals.rs` and
/// `command.rs` kill-path tests.
#[cfg(test)]
pub(crate) async fn wait_real_group_empty(pid: i32) -> bool {
    wait_group_empty(
        || probe_group(pid),
        tokio::time::Instant::now() + Duration::from_secs(2),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use tokio::io::AsyncBufReadExt;

    /// Adapt a scripted, synchronous probe to the async probe seam.
    fn sync_probe(
        mut probe: impl FnMut() -> GroupProbe,
    ) -> impl FnMut() -> std::future::Ready<GroupProbe> {
        move || std::future::ready(probe())
    }

    #[test]
    fn deadline_error_distinguishes_reaped_from_unkillable() {
        assert!(matches!(
            deadline_error(true),
            crate::CommandError::TimedOut
        ));
        assert!(matches!(
            deadline_error(false),
            crate::CommandError::TimedOutUnkillable
        ));
    }

    #[test]
    fn classify_members_table() {
        let g = 100;
        let other = 200;
        let cases = [
            ("no member", vec![], GroupScan::NoMember),
            ("zombie", vec![('Z', g)], GroupScan::OnlyZombies),
            ("dead", vec![('X', g)], GroupScan::OnlyZombies),
            (
                "zombie and live",
                vec![('Z', g), ('S', g)],
                GroupScan::LiveMember,
            ),
            (
                "live in other group",
                vec![('S', other)],
                GroupScan::NoMember,
            ),
            (
                "zombie plus other group's live",
                vec![('Z', g), ('S', other)],
                GroupScan::OnlyZombies,
            ),
        ];
        for (name, members, want) in cases {
            assert_eq!(classify_members(members, g), want, "{name}");
        }
    }

    fn group_spawn(script: &str) -> tokio::process::Child {
        tokio::process::Command::new("sh")
            .args(["-c", script])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("spawn test child")
    }

    /// Spawn with piped stdout and wait for the script's `ready` line, so a
    /// TERM trap is installed before the test starts the escalation.
    async fn group_spawn_ready(script: &str) -> tokio::process::Child {
        let mut child = tokio::process::Command::new("sh")
            .args(["-c", script])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("spawn test child");
        let stdout = child.stdout.take().expect("piped stdout");
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        let line = lines.next_line().await.expect("read ready line");
        assert_eq!(line.as_deref(), Some("ready"));
        // Keep reading in the background so the child never blocks on a
        // full pipe and never sees EPIPE.
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        child
    }

    /// Every row of the classification table. The scan runs only after a
    /// successful signal-0; `Ok` with no visible member is `Present`.
    #[test]
    fn group_probe_classification_table() {
        use rustix::io::Errno;
        use std::cell::Cell;
        let called = Cell::new(false);
        let run = |signal0: rustix::io::Result<()>, scan: Option<GroupScan>| {
            called.set(false);
            let probe = classify_group_probe(signal0, || {
                called.set(true);
                scan
            });
            (probe, called.get())
        };
        for scan in [
            Some(GroupScan::LiveMember),
            Some(GroupScan::OnlyZombies),
            Some(GroupScan::NoMember),
            None,
        ] {
            assert_eq!(run(Err(Errno::SRCH), scan), (GroupProbe::Empty, false));
            assert_eq!(run(Err(Errno::PERM), scan), (GroupProbe::Present, false));
            assert_eq!(run(Err(Errno::INVAL), scan), (GroupProbe::Present, false));
        }
        assert_eq!(run(Ok(()), None), (GroupProbe::Present, true));
        assert_eq!(
            run(Ok(()), Some(GroupScan::LiveMember)),
            (GroupProbe::Present, true)
        );
        assert_eq!(
            run(Ok(()), Some(GroupScan::NoMember)),
            (GroupProbe::Present, true)
        );
        assert_eq!(
            run(Ok(()), Some(GroupScan::OnlyZombies)),
            (GroupProbe::OnlyZombies, true)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn wait_group_empty_zombie_only_groups_are_not_empty_yet() {
        let window = Duration::from_secs(1);
        // (a) zombies, then a hidden survivor (EPERM after init reaped them).
        let started = tokio::time::Instant::now();
        let mut first = true;
        let probe = || {
            if std::mem::take(&mut first) {
                GroupProbe::OnlyZombies
            } else {
                GroupProbe::Present
            }
        };
        assert!(!wait_group_empty(sync_probe(probe), started + window).await);
        assert!(started.elapsed() >= window);

        // (b) init-less container: zombies on every poll count as killed.
        let started = tokio::time::Instant::now();
        assert!(wait_group_empty(sync_probe(|| GroupProbe::OnlyZombies), started + window).await);
        assert!(started.elapsed() >= window);

        // (c) init reaps the zombies: empty before the deadline.
        let started = tokio::time::Instant::now();
        let mut seq = [GroupProbe::OnlyZombies, GroupProbe::Empty].into_iter();
        let probe = || seq.next().unwrap_or(GroupProbe::Empty);
        assert!(wait_group_empty(sync_probe(probe), started + window).await);
        assert!(started.elapsed() < window);
    }

    #[tokio::test(start_paused = true)]
    async fn wait_group_empty_reports_survivors_until_the_deadline() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let mut seq = [GroupProbe::Present, GroupProbe::Present, GroupProbe::Empty].into_iter();
        assert!(
            wait_group_empty(
                sync_probe(|| seq.next().unwrap_or(GroupProbe::Empty)),
                deadline
            )
            .await
        );

        let started = tokio::time::Instant::now();
        let deadline = started + Duration::from_secs(1);
        assert!(!wait_group_empty(sync_probe(|| GroupProbe::Present), deadline).await);
        assert!(
            started.elapsed() >= Duration::from_secs(1),
            "survivors get the full window"
        );
    }

    /// Real child + real time: a paused clock auto-advances while the runtime
    /// waits on real process exits, firing timers spuriously — the documented
    /// kill-path exception in docs/development/testing.md.
    #[tokio::test]
    async fn escalation_reaps_cooperative_child_via_sigterm() {
        let mut child = group_spawn("sleep 30");
        let started = std::time::Instant::now();
        assert!(
            terminate_group_with_escalation(&mut child, probe_group, KillBounds::PRODUCTION).await
        );
        // SIGTERM path: must return well before the SIGKILL step would.
        assert!(started.elapsed() < KILL_GRACE);
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// Pins that pipeline members / grandchildren land in the child's group.
    #[tokio::test]
    async fn escalation_kills_pipeline_members_and_grandchildren() {
        let mut child = group_spawn("sleep 30 | sleep 30 & sleep 30");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        assert!(
            terminate_group_with_escalation(&mut child, probe_group, KillBounds::PRODUCTION).await
        );
        assert!(
            wait_real_group_empty(pid).await,
            "process group still has surviving members after escalation"
        );
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// Pins the ALWAYS-SIGKILL rule: the leader dies on SIGTERM within the
    /// grace, but a background member ignores SIGTERM. The member gets the
    /// whole grace and then the SIGKILL.
    #[tokio::test]
    async fn escalation_kills_term_ignoring_member_after_leader_exits() {
        let mut child =
            group_spawn_ready("(trap '' TERM; echo ready; exec sleep 30) & sleep 30").await;
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        let grace = Duration::from_millis(500);
        let started = std::time::Instant::now();
        assert!(
            terminate_group_with_escalation(
                &mut child,
                probe_group,
                KillBounds {
                    grace,
                    reap: KILL_REAP_GRACE
                }
            )
            .await
        );
        assert!(
            started.elapsed() >= grace,
            "the leader exit must not cut the grace of a live member"
        );
        assert!(
            wait_real_group_empty(pid).await,
            "TERM-ignoring member survived: the group SIGKILL was skipped"
        );
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// The leader dies on SIGTERM at once, but a member needs time to handle
    /// the signal. Its handler must finish before the group SIGKILL, and the
    /// escalation then returns without waiting for the rest of the grace.
    ///
    /// The member polls with short sleeps. A long background `sleep` can lose
    /// a SIGTERM that arrives between its fork and its exec, and then it uses
    /// the whole grace.
    #[tokio::test]
    async fn member_handler_finishes_after_the_leader_exits() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("member-marker");
        let script = format!(
            "(trap 'sleep 0.5; echo done > {}; exit 0' TERM; echo ready; while :; do sleep 0.05; done) & \
             exec sleep 30",
            marker.display()
        );
        let mut child = group_spawn_ready(&script).await;
        let started = std::time::Instant::now();
        assert!(
            terminate_group_with_escalation(&mut child, probe_group, KillBounds::PRODUCTION).await
        );
        assert!(
            marker.exists(),
            "the member was killed before its TERM handler finished"
        );
        assert!(
            started.elapsed() < KILL_GRACE,
            "an empty group must end the grace early"
        );
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// A member that never goes away gets SIGKILL after the grace and is
    /// reported as "not reaped" after the reap bound. The test with a group
    /// without a leader pins the production values of both bounds.
    #[tokio::test]
    async fn escalation_reports_surviving_member_as_not_reaped() {
        let mut leader = group_spawn("sleep 30");
        let bounds = KillBounds {
            grace: Duration::from_millis(300),
            reap: Duration::from_millis(400),
        };
        let started = std::time::Instant::now();
        let mut kill_after = None;
        let reaped = escalate_with_probe(
            &mut leader,
            |_| std::future::ready(GroupProbe::Present),
            |pid, sig| {
                if sig == Signal::KILL {
                    kill_after = Some(started.elapsed());
                }
                signal_group(pid, sig)
            },
            bounds,
        )
        .await;
        let total = started.elapsed();
        assert!(!reaped);
        let kill_after = kill_after.expect("the group SIGKILL is always sent");
        assert!(kill_after >= bounds.grace, "{kill_after:?}");
        assert!(total >= kill_after + bounds.reap, "{total:?}");
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// A killed member that nobody reaps stays a zombie in the group, as
    /// under a container PID 1 without an init. The test process holds the
    /// member's handle unreaped to create that state. Zombies are dead, so
    /// the escalation must report the group as killed.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn zombie_members_count_as_killed() {
        let mut leader = group_spawn("sleep 30");
        let pid = i32::try_from(leader.id().expect("leader pid")).expect("pid fits i32");
        let mut member = tokio::process::Command::new("sleep")
            .arg("30")
            .process_group(pid)
            .spawn()
            .expect("spawn member into the leader's group");
        assert!(
            terminate_group_with_escalation(&mut leader, probe_group, KillBounds::PRODUCTION).await
        );
        member.wait().await.expect("reap member");
    }

    #[test]
    fn parse_stat_reads_state_and_pgrp_after_the_last_paren() {
        assert_eq!(
            parse_stat_state_and_pgrp("1234 (sleep) S 1 1200 1200 0"),
            Some(('S', 1200))
        );
        assert_eq!(
            parse_stat_state_and_pgrp("77 (a) b) c) Z 1 4242 4242 0"),
            Some(('Z', 4242))
        );
        assert_eq!(parse_stat_state_and_pgrp("garbage"), None);
        assert_eq!(parse_stat_state_and_pgrp("5 (x) R"), None);
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// A leader that traps SIGTERM survives the grace, then gets the group
    /// SIGKILL and is reaped. The grace is shortened through the seam.
    #[tokio::test]
    async fn group_kill_escalates_to_sigkill_when_term_is_trapped() {
        let grace = Duration::from_millis(300);
        let mut child = group_spawn_ready("trap '' TERM; echo ready; sleep 30").await;
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        let started = std::time::Instant::now();
        assert!(
            escalate_with_probe(
                &mut child,
                probe_group,
                signal_group,
                KillBounds {
                    grace,
                    reap: KILL_REAP_GRACE
                }
            )
            .await
        );
        assert!(started.elapsed() >= grace);
        assert!(
            wait_real_group_empty(pid).await,
            "trapped leader group must be empty after the SIGKILL"
        );
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// SIGTERM goes first and the group gets the grace to handle it: the TERM
    /// handler (slower than a bare signal round trip) must finish and leave
    /// its marker before the group SIGKILL.
    #[tokio::test]
    async fn sigterm_handler_runs_before_group_sigkill() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("term-marker");
        let script = format!(
            "trap 'sleep 0.2; echo term > {}; exit 0' TERM; echo ready; while :; do sleep 0.05; done",
            marker.display()
        );
        let mut child = group_spawn_ready(&script).await;
        assert!(
            terminate_group_with_escalation(&mut child, probe_group, KillBounds::PRODUCTION).await
        );
        assert!(marker.exists(), "TERM handler must run before the SIGKILL");
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// A child that was already reaped has nothing left to kill.
    #[tokio::test]
    async fn already_reaped_child_counts_as_killed() {
        let mut child = group_spawn("true");
        child.wait().await.expect("reap child");
        assert!(
            terminate_group_with_escalation(&mut child, probe_group, KillBounds::PRODUCTION).await
        );
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    #[tokio::test]
    async fn armed_guard_kills_group_on_drop_and_disarmed_guard_does_not() {
        let mut child = group_spawn("sleep 30 & sleep 30");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        let mut guard = GroupKillGuard::new(pid, false);
        guard.arm();
        drop(guard);
        // Reap the SIGKILLed leader: an unreaped zombie still counts as a
        // group member for the signal-0 probe.
        child.wait().await.expect("reap leader");
        assert!(
            wait_real_group_empty(pid).await,
            "armed guard must SIGKILL the group"
        );

        let mut child = group_spawn("sleep 30");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        let mut guard = GroupKillGuard::new(pid, true);
        guard.disarm();
        drop(guard);
        // Give a wrong SIGKILL time to land. The leader's own state is the
        // evidence: a killed leader still answers the group probe as a zombie.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            matches!(child.try_wait(), Ok(None)),
            "disarmed guard must not signal"
        );
        kill_process_group(pid);
        child.wait().await.expect("reap");
    }

    /// Poll `ps` until the process shows a zombie state, bounded at 2 s.
    async fn wait_until_zombie(pid: i32) {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let out = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .expect("run ps");
            if String::from_utf8_lossy(&out.stdout).trim().starts_with('Z') {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "child did not become a zombie within 2 s"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// EPERM on the group SIGTERM (every remaining member owned by another
    /// user) gives "not reaped" after one poll interval at most: no grace wait
    /// and no SIGKILL.
    #[tracing_test::traced_test]
    #[tokio::test]
    async fn eperm_on_sigterm_returns_not_reaped_at_once_without_sigkill() {
        let mut child = group_spawn("sleep 30");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        let mut calls = Vec::new();
        let started = std::time::Instant::now();
        let reaped = escalate_with_probe(
            &mut child,
            |_| std::future::ready(GroupProbe::Present),
            |p, sig| {
                calls.push((p, sig));
                if sig == Signal::TERM {
                    GroupSignal::PermissionDenied
                } else {
                    GroupSignal::Delivered
                }
            },
            KillBounds::PRODUCTION,
        )
        .await;
        assert!(!reaped);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(calls, vec![(pid, Signal::TERM)]);
        assert!(logs_contain(
            "process group has members the agent cannot signal; abandoning it to the sudoers backstop"
        ));
        assert!(logs_contain("WARN"));
        kill_process_group(pid);
        child.wait().await.expect("reap child");
    }

    /// EPERM on the group SIGTERM of a group without a leader gives "not
    /// reaped" after one poll interval: no grace wait and no SIGKILL. Both seams
    /// are injected, so no process gets a signal.
    #[tracing_test::traced_test]
    #[tokio::test(start_paused = true)]
    async fn leaderless_eperm_on_sigterm_returns_not_reaped_at_once_without_sigkill() {
        let pgid = 4242;
        let mut calls = Vec::new();
        let started = tokio::time::Instant::now();
        let reaped = escalate_leaderless_with_probe(
            pgid,
            |_| std::future::ready(GroupProbe::Present),
            |p, sig| {
                calls.push((p, sig));
                GroupSignal::PermissionDenied
            },
            KillBounds::PRODUCTION,
        )
        .await;
        assert!(!reaped);
        assert_eq!(started.elapsed(), GROUP_POLL_INTERVAL);
        assert_eq!(calls, vec![(pgid, Signal::TERM)]);
        assert!(logs_contain(
            "process group has members the agent cannot signal; abandoning it to the sudoers backstop"
        ));
        assert!(logs_contain("WARN"));
    }

    /// macOS answers EPERM while the last member has exited and init has not
    /// reaped it yet. The group is empty one poll interval later, so it is dead:
    /// one SIGTERM, no SIGKILL, no warning, and one probe after the EPERM.
    #[tracing_test::traced_test]
    #[tokio::test(start_paused = true)]
    async fn leaderless_eperm_for_a_member_that_init_reaps_late_counts_as_killed() {
        let pgid = 4242;
        let mut calls = Vec::new();
        let mut probes = 0;
        let started = tokio::time::Instant::now();
        let reaped = escalate_leaderless_with_probe(
            pgid,
            |_| {
                probes += 1;
                std::future::ready(if started.elapsed() < GROUP_POLL_INTERVAL {
                    GroupProbe::Present
                } else {
                    GroupProbe::Empty
                })
            },
            |p, sig| {
                calls.push((p, sig));
                GroupSignal::PermissionDenied
            },
            KillBounds::PRODUCTION,
        )
        .await;
        assert!(reaped);
        assert_eq!(calls, vec![(pgid, Signal::TERM)]);
        assert_eq!(probes, 2);
        assert!(!logs_contain("the agent cannot signal"));
    }

    /// A group without a live member is dead, and it gets no signal.
    #[tokio::test]
    async fn leaderless_group_without_a_live_member_gets_no_signal() {
        for answer in [GroupProbe::Empty, GroupProbe::OnlyZombies] {
            let mut calls = Vec::new();
            let reaped = escalate_leaderless_with_probe(
                4242,
                |_| std::future::ready(answer),
                |p, sig| {
                    calls.push((p, sig));
                    GroupSignal::Delivered
                },
                KillBounds::PRODUCTION,
            )
            .await;
            assert!(reaped, "{answer:?}");
            assert_eq!(calls, vec![], "{answer:?}");
        }
    }

    /// A member that outlives the leader and never goes away gets SIGKILL
    /// after 10 s and is reported as "not reaped" 5 s later. Only EPERM ends
    /// the escalation early, so a SIGTERM that failed for another reason takes
    /// the same path. The literals are the design's values, so a change of
    /// either bound fails here.
    #[tokio::test(start_paused = true)]
    async fn leaderless_surviving_member_gets_sigkill_and_is_not_reaped() {
        let pgid = 4242;
        let slack = Duration::from_secs(1);
        for term_answer in [GroupSignal::Delivered, GroupSignal::Failed] {
            let mut calls = Vec::new();
            let started = tokio::time::Instant::now();
            let reaped = escalate_leaderless_with_probe(
                pgid,
                |_| std::future::ready(GroupProbe::Present),
                |p, sig| {
                    calls.push((p, sig, started.elapsed()));
                    if sig == Signal::TERM {
                        term_answer
                    } else {
                        GroupSignal::Delivered
                    }
                },
                KillBounds::PRODUCTION,
            )
            .await;
            let total = started.elapsed();
            assert!(!reaped, "{term_answer:?}");
            let [(term_pgid, term, _), (kill_pgid, kill, kill_after)] = calls[..] else {
                panic!("{term_answer:?}: want SIGTERM then SIGKILL, got {calls:?}");
            };
            assert_eq!((term_pgid, term), (pgid, Signal::TERM), "{term_answer:?}");
            assert_eq!((kill_pgid, kill), (pgid, Signal::KILL), "{term_answer:?}");
            assert!(kill_after >= Duration::from_secs(10), "{kill_after:?}");
            assert!(
                kill_after < Duration::from_secs(10) + slack,
                "{kill_after:?}"
            );
            assert!(total >= Duration::from_secs(15), "{total:?}");
            assert!(total < Duration::from_secs(15) + slack, "{total:?}");
        }
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// Pins that a leader still alive after the TERM grace and the reap bound
    /// gives "not reaped", even when the group probe reports the group empty.
    #[tokio::test]
    async fn escalation_reports_surviving_leader_as_not_reaped() {
        let mut child = group_spawn("sleep 30");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        let grace = Duration::from_millis(300);
        let reap_grace = Duration::from_millis(400);
        let started = std::time::Instant::now();
        let reaped = escalate_with_probe(
            &mut child,
            |_| std::future::ready(GroupProbe::Empty),
            |_, _| GroupSignal::Delivered,
            KillBounds {
                grace,
                reap: reap_grace,
            },
        )
        .await;
        let elapsed = started.elapsed();
        kill_process_group(pid);
        child.wait().await.expect("reap child");
        assert!(!reaped);
        assert!(elapsed >= grace + reap_grace);
        assert!(elapsed < KILL_REAP_GRACE, "the injected bound must apply");
    }

    /// Real child: signalling a group that is gone maps ESRCH to `Gone`.
    #[tokio::test]
    async fn signal_group_maps_a_gone_group_to_gone() {
        let mut child = group_spawn("true");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        child.wait().await.expect("reap child");
        assert_eq!(signal_group(pid, Signal::TERM), GroupSignal::Gone);
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// macOS answers EPERM for a group whose only member is an unreaped zombie.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn signal_group_maps_a_zombie_only_group_to_permission_denied() {
        let mut child = group_spawn("exit 0");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        wait_until_zombie(pid).await;
        assert_eq!(
            signal_group(pid, Signal::TERM),
            GroupSignal::PermissionDenied
        );
        child.wait().await.expect("reap child");
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// A group whose leader exited unreaped is dead: on macOS the SIGTERM
    /// answers EPERM, on Linux it takes the normal path.
    #[tokio::test]
    async fn dead_group_with_unreaped_leader_counts_as_killed() {
        let mut child = group_spawn("exit 0");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        wait_until_zombie(pid).await;
        let started = std::time::Instant::now();
        assert!(
            terminate_group_with_escalation(&mut child, probe_group, KillBounds::PRODUCTION).await
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// An EPERM on SIGTERM with a live member the agent cannot signal is not
    /// a kill: an exited leader alone does not make the group dead.
    #[tokio::test]
    async fn eperm_with_a_live_foreign_member_is_not_reported_as_killed() {
        let mut child = group_spawn("exit 0");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        wait_until_zombie(pid).await;
        let mut calls = Vec::new();
        let started = std::time::Instant::now();
        let reaped = escalate_with_probe(
            &mut child,
            |_| std::future::ready(GroupProbe::Present),
            |p, sig| {
                calls.push((p, sig));
                GroupSignal::PermissionDenied
            },
            KillBounds::PRODUCTION,
        )
        .await;
        assert!(!reaped);
        assert_eq!(calls, vec![(pid, Signal::TERM)]);
        assert!(started.elapsed() < Duration::from_secs(1));
        // The escalation itself polled the leader to completion: tokio clears
        // id() only then, and this test has not called try_wait or wait.
        assert!(child.id().is_none());
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// An EPERM on SIGTERM for a group holding only an exited, unreaped
    /// leader counts as killed on every platform, under the real probe.
    #[tokio::test]
    async fn eperm_with_only_a_dead_unreaped_leader_is_reported_as_killed() {
        let mut child = group_spawn("exit 0");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        wait_until_zombie(pid).await;
        let started = std::time::Instant::now();
        let reaped = escalate_with_probe(
            &mut child,
            probe_group,
            |_, _| GroupSignal::PermissionDenied,
            KillBounds::PRODUCTION,
        )
        .await;
        assert!(reaped);
        assert!(started.elapsed() < Duration::from_secs(1));
        // The escalation itself reaped the leader (tokio clears id() then).
        assert!(child.id().is_none());
    }

    /// A leader that still runs when the SIGTERM answers EPERM, and exits within
    /// the wait, leaves an empty group: killed, with one SIGTERM and no SIGKILL.
    ///
    /// The paused clock makes the short wait safe on a loaded host. Tokio does
    /// not advance it while a blocking task runs, and that task ends only after
    /// the leader has exited.
    #[tokio::test(start_paused = true)]
    async fn eperm_with_a_leader_that_exits_within_the_wait_counts_as_killed() {
        let mut child = group_spawn("exec sleep 30");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        let mut calls = Vec::new();
        let reaped = escalate_with_probe(
            &mut child,
            probe_group,
            |p, sig| {
                calls.push((p, sig));
                drop(tokio::task::spawn_blocking(move || {
                    std::thread::sleep(Duration::from_millis(100));
                    kill_process_group(p);
                    std::thread::sleep(Duration::from_millis(400));
                }));
                GroupSignal::PermissionDenied
            },
            KillBounds::PRODUCTION,
        )
        .await;
        assert_eq!(calls, vec![(pid, Signal::TERM)]);
        assert!(reaped);
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// A signal number without a name is skipped: nothing reaches the group.
    #[cfg(feature = "interactive")]
    #[tokio::test]
    async fn send_signal_skips_a_number_without_a_name() {
        const UNNAMED: i32 = 1000;
        assert!(Signal::from_named_raw(UNNAMED).is_none());
        let mut child = group_spawn("sleep 30");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        send_signal(pid, UNNAMED);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let alive =
            probe_group(pid).await == GroupProbe::Present && matches!(child.try_wait(), Ok(None));
        kill_process_group(pid);
        child.wait().await.expect("reap child");
        assert!(alive, "the group must survive an unnamed signal number");
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// A group whose leader is gone and reaped is empty at once.
    #[cfg(feature = "interactive")]
    #[tokio::test]
    async fn group_empty_by_reports_a_gone_group_as_empty() {
        let mut child = group_spawn("true");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        child.wait().await.expect("reap child");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        assert!(group_empty_by(pid, probe_group, deadline).await);
    }

    /// Real child + real time: documented kill-path exception (testing.md).
    /// A live group is reported as not empty, and only after the short reap
    /// bound, not a longer one.
    #[cfg(feature = "interactive")]
    #[tokio::test]
    async fn group_empty_by_reports_a_live_group_as_not_empty() {
        let mut child = group_spawn("sleep 30");
        let pid = i32::try_from(child.id().expect("child pid")).expect("pid fits i32");
        let started = std::time::Instant::now();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
        let empty = group_empty_by(pid, probe_group, deadline).await;
        let elapsed = started.elapsed();
        kill_process_group(pid);
        child.wait().await.expect("reap child");
        assert!(!empty, "a live group must not be reported empty");
        assert!(
            elapsed >= Duration::from_millis(300),
            "returned before the reap deadline, after {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "returned after {elapsed:?}"
        );
    }
}
