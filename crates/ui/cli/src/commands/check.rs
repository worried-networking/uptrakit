use crate::client::authenticated_client_with;
use crate::commands::CliContext;
use crate::error::Result;
use crate::output::HumanOutput;
use clap::Subcommand;
use rootcause::prelude::*;
use uptrakit_openapi_client::Uuid;

#[derive(Debug, Subcommand)]
pub enum CheckCommands {
    /// Trigger bulk version check (all items, all hosts)
    All,
    /// Trigger version check for a software item
    Item {
        /// Software item UUID
        item_id: Uuid,
        /// Optionally scope to a specific host
        #[arg(long)]
        host: Option<Uuid>,
    },
}

pub async fn dispatch(command: CheckCommands, ctx: &CliContext) -> Result<()> {
    match command {
        CheckCommands::All => {
            let resp = all(AllParams {
                dirs: &ctx.dirs,
                server: ctx.server.as_deref(),
                token: ctx.token.as_deref(),
                profile: ctx.profile.as_deref(),
                origins: ctx.origins,
                insecure: ctx.insecure,
                request_timeout: ctx.request_timeout,
            })
            .await?;
            crate::output::print_output(ctx.format, &resp)?;
        }
        CheckCommands::Item { item_id, host } => {
            let resp = item(ItemParams {
                item_id: &item_id,
                host_id: host.as_ref(),
                dirs: &ctx.dirs,
                server: ctx.server.as_deref(),
                token: ctx.token.as_deref(),
                profile: ctx.profile.as_deref(),
                origins: ctx.origins,
                insecure: ctx.insecure,
                request_timeout: ctx.request_timeout,
            })
            .await?;
            crate::output::print_output(ctx.format, &resp)?;
        }
    }
    Ok(())
}
use uptrakit_openapi_client::types::scheduler::{
    TASK_TYPE_FETCH_RELEASES, TriggerScheduledTaskResponse,
};
use uptrakit_openapi_client::types::software_items::TriggerVersionCheckResponse;

// ── Human output ────────────────────────────────────────────────────────────

impl HumanOutput for TriggerVersionCheckResponse {
    fn to_human_string(&self) -> String {
        let mut lines = vec![format!("Agents notified: {}", self.agents_notified)];
        if self.controller_checks_run > 0 {
            lines.push(format!(
                "Controller-side checks run: {}",
                self.controller_checks_run
            ));
        }
        lines.push(self.message.clone());
        lines.push(String::new());
        lines.join("\n")
    }
}

// ── Params ───────────────────────────────────────────────────────────────────

/// Parameters for triggering a bulk version check.
pub struct AllParams<'a> {
    pub dirs: &'a uptrakit_directories::AppDirs,
    pub server: Option<&'a str>,
    pub token: Option<&'a str>,
    pub profile: Option<&'a str>,
    pub origins: crate::commands::GlobalOrigins,
    pub insecure: bool,
    pub request_timeout: Option<std::time::Duration>,
}

/// Parameters for triggering a version check on a specific software item.
pub struct ItemParams<'a> {
    pub item_id: &'a Uuid,
    pub host_id: Option<&'a Uuid>,
    pub dirs: &'a uptrakit_directories::AppDirs,
    pub server: Option<&'a str>,
    pub token: Option<&'a str>,
    pub profile: Option<&'a str>,
    pub origins: crate::commands::GlobalOrigins,
    pub insecure: bool,
    pub request_timeout: Option<std::time::Duration>,
}

// ── Commands ─────────────────────────────────────────────────────────────────

/// Trigger a bulk release fetch by finding and triggering the `fetch_releases` scheduler task.
pub async fn all(params: AllParams<'_>) -> Result<TriggerScheduledTaskResponse> {
    let client = authenticated_client_with(
        params.dirs,
        params.server,
        params.token,
        params.profile,
        params.origins,
        params.insecure,
        params.request_timeout,
    )
    .await?;

    // Find the fetch_releases scheduler task.
    let tasks = client.list_scheduled_tasks().await.context_to()?;
    let task = tasks
        .iter()
        .find(|t| t.task_type == TASK_TYPE_FETCH_RELEASES);

    let task = match task {
        Some(t) => t,
        None => {
            return Ok(TriggerScheduledTaskResponse {
                triggered: false,
                message: format!("No {TASK_TYPE_FETCH_RELEASES} scheduler task found"),
            });
        }
    };

    client.trigger_scheduled_task(&task.id).await.context_to()
}

/// Trigger a version check for a specific software item.
pub async fn item(params: ItemParams<'_>) -> Result<TriggerVersionCheckResponse> {
    let client = authenticated_client_with(
        params.dirs,
        params.server,
        params.token,
        params.profile,
        params.origins,
        params.insecure,
        params.request_timeout,
    )
    .await?;

    match params.host_id {
        Some(hid) => client
            .check_versions_host(params.item_id, hid)
            .await
            .context_to(),
        None => client.check_versions(params.item_id).await.context_to(),
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_version_check_human_output_agents_only() {
        let resp = TriggerVersionCheckResponse {
            agents_notified: 3,
            controller_checks_run: 0,
            message: "Check dispatched".to_string(),
        };
        let s = resp.to_human_string();
        assert!(s.contains("3"), "agents_notified missing");
        assert!(s.contains("Check dispatched"), "message missing");
        assert!(
            !s.contains("Controller-side"),
            "controller section should be hidden when zero"
        );
    }

    #[test]
    fn trigger_version_check_human_output_controller_only() {
        let resp = TriggerVersionCheckResponse {
            agents_notified: 0,
            controller_checks_run: 2,
            message: "Version check completed (controller-side)".to_string(),
        };
        let s = resp.to_human_string();
        assert!(s.contains("0"), "agents_notified missing");
        assert!(s.contains("2"), "controller_checks_run missing");
        assert!(s.contains("Controller-side checks run"), "label missing");
        assert!(s.contains("controller-side"), "message missing");
    }
}
