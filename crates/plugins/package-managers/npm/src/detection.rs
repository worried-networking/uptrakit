use std::collections::HashMap;

use async_trait::async_trait;
use uptrakit_plugin_infrastructure_core::command::CommandSpec;
use uptrakit_plugin_infrastructure_core::{
    BatchDetectItem, BatchDetectResult, Result, Version, output_unless_absent,
    output_unless_missing,
};

use crate::plugin::NpmPlugin;

#[async_trait]
impl uptrakit_plugin_infrastructure_core::VersionDetector for NpmPlugin {
    #[tracing::instrument(skip_all)]
    async fn detect_installed_version(&self, package_identifier: &str) -> Result<Option<Version>> {
        self.require_package_identifier(package_identifier)?;
        tracing::debug!(package = %package_identifier, "detecting npm installed version");

        // npm exits 1 when a package is not found.
        let result = self
            .executor
            .execute_quiet(&CommandSpec::exec(
                "npm",
                [
                    "list".to_string(),
                    "-g".to_string(),
                    package_identifier.to_string(),
                    "--depth=0".to_string(),
                    "--json".to_string(),
                ],
            ))
            .await;
        let Some(cmd_output) = output_unless_absent("npm list failed", result)? else {
            tracing::debug!(
                package = %package_identifier,
                "npm list found no package or npm is missing; package not installed"
            );
            return Ok(None);
        };

        NpmPlugin::require_npm_list_json(&cmd_output.output)?;
        let version = NpmPlugin::parse_npm_list_version(&cmd_output.output, package_identifier);
        tracing::debug!(package = %package_identifier, version = ?version, "npm installed version");
        Ok(version.map(|v| Version::new(&v)))
    }

    /// Detect installed versions for multiple packages using a single `npm list -g` call.
    ///
    /// Runs:
    /// ```text
    /// npm list -g --depth=0 --json
    /// ```
    ///
    /// Fetches all globally installed packages in one subprocess call and filters
    /// the results in memory. This is more efficient than per-package calls when
    /// checking many packages.
    ///
    /// If npm is missing, all items are treated as not installed. Every other
    /// failure is an error. The command names no package, so a non-zero exit
    /// does not mean that a package is absent.
    #[tracing::instrument(skip_all)]
    async fn batch_detect(&self, items: &[BatchDetectItem]) -> Result<Vec<BatchDetectResult>> {
        if items.is_empty() {
            return Ok(vec![]);
        }

        // Validate all identifiers up front.
        for item in items {
            self.require_package_identifier(&item.package_identifier)?;
        }

        tracing::debug!(
            count = items.len(),
            "batch detecting npm installed versions"
        );

        // Run a single `npm list -g --depth=0 --json` without a package filter.
        let result = self
            .executor
            .execute_quiet(&CommandSpec::exec(
                "npm",
                [
                    "list".to_string(),
                    "-g".to_string(),
                    "--depth=0".to_string(),
                    "--json".to_string(),
                ],
            ))
            .await;
        let all_packages: HashMap<String, String> =
            match output_unless_missing("npm list -g failed", result)? {
                Some(output) => {
                    NpmPlugin::require_npm_list_json(&output.output)?;
                    NpmPlugin::parse_npm_list_all(&output.output)
                        .into_iter()
                        .collect()
                }
                None => {
                    tracing::debug!("npm is missing; treating all packages as not installed");
                    HashMap::new()
                }
            };

        let results = items
            .iter()
            .map(|item| {
                BatchDetectResult::new(
                    item.package_identifier.clone(),
                    all_packages.get(&item.package_identifier).map(Version::new),
                    None,
                )
            })
            .collect();

        tracing::debug!(count = items.len(), "npm batch version detection complete");
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::assertions_on_result_states,
        reason = "test assertions use assert!(result.is_ok()) pattern"
    )]

    use rootcause::prelude::*;
    use uptrakit_command::CommandError;
    use uptrakit_plugin_infrastructure_core::testing::{
        FixedOutputExecutor, RecordingExecutor, test_runtime, test_runtime_with_executor,
    };
    use uptrakit_plugin_infrastructure_core::{
        BatchDetectItem, PluginError, Version, VersionDetector,
    };

    use crate::config::NpmConfig;
    use crate::plugin::NpmPlugin;

    // ── detect_installed_version ──────────────────────────────────────────────

    #[tokio::test]
    async fn detect_installed_version_found() {
        let json = r#"{"dependencies":{"n8n":{"version":"1.18.0"}}}"#;
        let plugin = NpmPlugin::new(
            NpmConfig::default(),
            test_runtime_with_executor(FixedOutputExecutor::new(json, 0)),
        )
        .expect("create");
        let result = plugin.detect_installed_version("n8n").await.expect("ok");
        assert_eq!(result, Some(Version::new("1.18.0")));
    }

    #[tokio::test]
    async fn detect_installed_version_not_installed() {
        let plugin = NpmPlugin::new(
            NpmConfig::default(),
            test_runtime_with_executor(FixedOutputExecutor::new("", 1)),
        )
        .expect("create");
        let result = plugin.detect_installed_version("n8n").await.expect("ok");
        assert_eq!(result, None);
    }

    fn failing_plugin(error: fn() -> CommandError) -> NpmPlugin {
        let executor = RecordingExecutor::erroring(move || Err(report!(error())));
        NpmPlugin::new(NpmConfig::default(), test_runtime_with_executor(executor)).expect("create")
    }

    /// Only exit 1 or a missing `npm` means "not installed". A command
    /// that did not finish says nothing about the package.
    #[tokio::test]
    async fn detection_reports_an_unfinished_command_as_an_error() {
        let items = [BatchDetectItem::new("n8n")];
        for error in [
            || CommandError::TimedOut,
            || CommandError::TimedOutUnkillable,
            || CommandError::KilledBySignal(9),
            || CommandError::CommandSpawn(std::io::Error::other("ssh transport failed")),
        ] as [fn() -> CommandError; 4]
        {
            let plugin = failing_plugin(error);
            let single = plugin
                .detect_installed_version("n8n")
                .await
                .expect_err("single detection must fail");
            let batch = plugin
                .batch_detect(&items)
                .await
                .expect_err("batch detection must fail");
            for err in [single, batch] {
                assert_eq!(
                    matches!(err.current_context(), PluginError::TimedOutUnkillable),
                    matches!(error(), CommandError::TimedOutUnkillable),
                    "{err}"
                );
            }
        }
    }

    #[tokio::test]
    async fn detection_reports_a_missing_npm_as_not_installed() {
        let plugin = failing_plugin(|| {
            CommandError::CommandSpawn(std::io::Error::from(std::io::ErrorKind::NotFound))
        });
        let result = plugin.detect_installed_version("n8n").await.expect("ok");
        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn detect_installed_version_empty_identifier_fails() {
        let plugin = NpmPlugin::new(NpmConfig::default(), test_runtime()).expect("create");
        let result = plugin.detect_installed_version("").await;
        assert!(result.is_err());
    }

    // ── batch_detect ─────────────────────────────────────────────────────────

    #[tokio::test]
    async fn batch_detect_empty_returns_empty() {
        let plugin = NpmPlugin::new(NpmConfig::default(), test_runtime()).expect("create");
        let result = plugin.batch_detect(&[]).await.expect("ok");
        assert!(result.is_empty());
    }

    #[tokio::test]
    async fn batch_detect_found() {
        let json = r#"{"dependencies":{"n8n":{"version":"1.18.0"},"pm2":{"version":"5.3.0"}}}"#;
        let plugin = NpmPlugin::new(
            NpmConfig::default(),
            test_runtime_with_executor(FixedOutputExecutor::new(json, 0)),
        )
        .expect("create");
        let items = vec![
            BatchDetectItem::new("n8n".to_string()),
            BatchDetectItem::new("pm2".to_string()),
        ];
        let results = plugin.batch_detect(&items).await.expect("ok");
        assert_eq!(results.len(), 2);
        let n8n = results
            .iter()
            .find(|r| r.package_identifier == "n8n")
            .expect("n8n");
        assert_eq!(n8n.installed_version, Some(Version::new("1.18.0")));
        assert!(n8n.error.is_none());
        let pm2 = results
            .iter()
            .find(|r| r.package_identifier == "pm2")
            .expect("pm2");
        assert_eq!(pm2.installed_version, Some(Version::new("5.3.0")));
        assert!(pm2.error.is_none());
    }

    #[tokio::test]
    async fn batch_detect_not_installed_package() {
        // The package "missing" is not in the npm list output.
        let json = r#"{"dependencies":{"n8n":{"version":"1.18.0"}}}"#;
        let plugin = NpmPlugin::new(
            NpmConfig::default(),
            test_runtime_with_executor(FixedOutputExecutor::new(json, 0)),
        )
        .expect("create");
        let items = vec![
            BatchDetectItem::new("n8n".to_string()),
            BatchDetectItem::new("missing".to_string()),
        ];
        let results = plugin.batch_detect(&items).await.expect("ok");
        assert_eq!(results.len(), 2);
        let found = results
            .iter()
            .find(|r| r.package_identifier == "n8n")
            .expect("n8n");
        assert_eq!(found.installed_version, Some(Version::new("1.18.0")));
        assert!(found.error.is_none());
        let missing = results
            .iter()
            .find(|r| r.package_identifier == "missing")
            .expect("missing");
        assert_eq!(missing.installed_version, None);
        assert!(missing.error.is_none());
    }

    /// The batch command names no package, so a non-zero exit says nothing
    /// about one package. It must not read as "not installed".
    #[tokio::test]
    async fn batch_detect_reports_a_failed_npm_as_an_error() {
        let items = [BatchDetectItem::new("n8n"), BatchDetectItem::new("pm2")];
        for exit_code in [1, 236] {
            let plugin = NpmPlugin::new(
                NpmConfig::default(),
                test_runtime_with_executor(FixedOutputExecutor::failure(exit_code)),
            )
            .expect("create");
            plugin
                .batch_detect(&items)
                .await
                .expect_err("a failed npm list must fail");
        }
    }

    /// Over SSH the remote shell reports a missing `npm` as exit 127.
    #[tokio::test]
    async fn detection_reports_exit_127_as_not_installed() {
        let plugin = NpmPlugin::new(
            NpmConfig::default(),
            test_runtime_with_executor(FixedOutputExecutor::failure(127)),
        )
        .expect("create");
        let single = plugin.detect_installed_version("n8n").await.expect("ok");
        assert_eq!(single, None);
        let batch = plugin
            .batch_detect(&[BatchDetectItem::new("n8n")])
            .await
            .expect("ok");
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].installed_version, None);
        assert!(batch[0].error.is_none());
    }

    #[tokio::test]
    async fn detection_reports_unparseable_json_as_an_error() {
        let plugin = NpmPlugin::new(
            NpmConfig::default(),
            test_runtime_with_executor(FixedOutputExecutor::success("npm warn {")),
        )
        .expect("create");
        plugin
            .detect_installed_version("n8n")
            .await
            .expect_err("single detection must fail");
        plugin
            .batch_detect(&[BatchDetectItem::new("n8n")])
            .await
            .expect_err("batch detection must fail");
    }

    #[tokio::test]
    async fn batch_detect_invalid_identifier_fails() {
        let plugin = NpmPlugin::new(NpmConfig::default(), test_runtime()).expect("create");
        let items = vec![
            BatchDetectItem::new("valid".to_string()),
            BatchDetectItem::new("Invalid Package!".to_string()),
        ];
        let result = plugin.batch_detect(&items).await;
        assert!(result.is_err());
    }
}
