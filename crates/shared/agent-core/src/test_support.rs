//! Test-only stubs shared across the agent-core test modules.

use std::time::Duration;

use tokio::sync::mpsc;
use uptrakit_command::{CommandExecutor, CommandOutput, CommandSpec, UpdateOutputLine};

/// `CommandExecutor` stub whose `execute` and `execute_quiet` take `delay`
/// on the (paused) clock, then succeed. Ignores the spec timeout, like a
/// command that outlives its own deadline.
pub(crate) struct SleepingExecutor {
    pub(crate) delay: Duration,
}

#[async_trait::async_trait]
impl CommandExecutor for SleepingExecutor {
    async fn execute(
        &self,
        _spec: &CommandSpec,
        _output_tx: &mpsc::Sender<UpdateOutputLine>,
    ) -> uptrakit_command::Result<CommandOutput> {
        tokio::time::sleep(self.delay).await;
        Ok(CommandOutput {
            output: String::new(),
            exit_code: 0,
        })
    }

    async fn execute_quiet(&self, _spec: &CommandSpec) -> uptrakit_command::Result<CommandOutput> {
        tokio::time::sleep(self.delay).await;
        Ok(CommandOutput {
            output: String::new(),
            exit_code: 0,
        })
    }
}

/// `CommandExecutor` stub that records every spec it gets and succeeds.
#[derive(Default)]
pub(crate) struct SpecRecorder {
    pub(crate) specs: parking_lot::Mutex<Vec<CommandSpec>>,
}

#[async_trait::async_trait]
impl CommandExecutor for SpecRecorder {
    async fn execute(
        &self,
        spec: &CommandSpec,
        _output_tx: &mpsc::Sender<UpdateOutputLine>,
    ) -> uptrakit_command::Result<CommandOutput> {
        self.execute_quiet(spec).await
    }

    async fn execute_quiet(&self, spec: &CommandSpec) -> uptrakit_command::Result<CommandOutput> {
        self.specs.lock().push(spec.clone());
        Ok(CommandOutput {
            output: String::new(),
            exit_code: 0,
        })
    }
}
