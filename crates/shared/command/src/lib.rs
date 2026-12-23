pub mod command;
pub mod error;
pub mod executor;
#[cfg(feature = "interactive")]
pub mod interactive;
pub mod remote_executor;
pub mod signals;
pub mod sudo;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod types;

pub use command::{
    run_command, run_command_exec, run_command_exec_quiet, run_command_quiet,
    run_command_with_shell, run_command_with_shell_quiet, send_output, shell_escape,
    warn_slow_command,
};
pub use error::{CommandError, Result};
#[cfg(feature = "interactive")]
pub use executor::InteractiveHandle;
pub use executor::{
    CommandExecutor, CommandMode, CommandOutput, CommandSpec, LocalCommandExecutor,
    NoopCommandExecutor, RemoteTimeoutWrapper, StdioTunnel, build_remote_command_string,
    build_remote_command_string_wrapped,
};
pub use remote_executor::{LocalRemoteExecutor, RemoteCommandResult, RemoteExecutor};
pub use signals::{KILL_GRACE, KILL_REAP_GRACE, kill_process_group};
pub use sudo::{ParseSudoPolicyError, SudoAwareCommandExecutor, SudoContext, SudoPolicy};
pub use types::{AbandonmentPolicy, DEFAULT_COMMAND_TIMEOUT, UpdateOutputLine};
