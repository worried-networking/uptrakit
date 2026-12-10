use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use rootcause::prelude::*;
use uptrakit_plugin_infrastructure_core::{
    PluginError, Result, UpstreamRelease, read_bytes_capped,
};

use crate::config::NpmConfig;
use crate::plugin::{
    FETCH_BACKOFF_BASE, FETCH_BACKOFF_MAX, FETCH_MAX_RETRIES, NpmPlugin, npm_dist_tags_url,
};

/// Cap for the npm dist-tags response. The body maps each dist-tag to one
/// version, so it stays a few hundred bytes for any package (n8n: 108 bytes),
/// whatever its version count. 64 KiB bounds a hostile registry.
const MAX_DIST_TAGS_BYTES: usize = 64 * 1024;

#[async_trait]
impl uptrakit_plugin_infrastructure_core::ReleaseFetcher for NpmPlugin {
    #[tracing::instrument(skip_all)]
    async fn fetch_releases(&self, package_identifier: &str) -> Result<Vec<UpstreamRelease>> {
        self.require_package_identifier(package_identifier)?;
        tracing::debug!(package = %package_identifier, "fetching npm dist-tags from registry");

        let url = npm_dist_tags_url(package_identifier, self.config.registry_url.as_deref());

        let builder = ExponentialBuilder::default()
            .with_min_delay(FETCH_BACKOFF_BASE)
            .with_max_delay(FETCH_BACKOFF_MAX)
            .with_jitter()
            // 2 retries after the first attempt = 3 total (preserves FETCH_MAX_RETRIES).
            .with_max_times(FETCH_MAX_RETRIES - 1);

        let fetch = || async {
            let response = self
                .client
                .get(&url)
                .send()
                .await
                // Pre-HTTP transport error (TCP/TLS/DNS): retryable → PluginInternal.
                .map_err(|e| {
                    report!(PluginError::PluginInternal(format!(
                        "npm registry request failed: {e}"
                    )))
                })?;

            let status = response.status();

            // 404 is a permanent "no releases" condition — terminal success, never an error.
            // The package does not exist, or a custom registry does not serve the
            // dist-tags endpoint.
            if status == reqwest::StatusCode::NOT_FOUND {
                log_dist_tags_not_found(package_identifier, &self.config);
                return Ok(Vec::new());
            }

            // 5xx: registry overload / rate-limit — retryable → PluginInternal.
            if status.is_server_error() {
                bail!(PluginError::PluginInternal(format!(
                    "npm registry returned HTTP {status}"
                )));
            }

            // Other non-success (4xx) — terminal, do NOT retry → Configuration.
            if !status.is_success() {
                bail!(PluginError::Configuration(format!(
                    "npm registry returned HTTP {status}"
                )));
            }

            // Malformed body / over-cap body on a 2xx — terminal, retrying won't
            // help → Serialization.
            let body = read_bytes_capped(response, MAX_DIST_TAGS_BYTES)
                .await
                .map_err(|e| {
                    report!(PluginError::Serialization(format!(
                        "failed to read npm dist-tags response (cap {MAX_DIST_TAGS_BYTES} bytes): {e}"
                    )))
                })?;
            let json: serde_json::Value = serde_json::from_slice(&body).map_err(|e| {
                report!(PluginError::Serialization(format!(
                    "failed to parse npm dist-tags response: {e}"
                )))
            })?;

            let releases = self.parse_dist_tags(&json, package_identifier);
            tracing::debug!(
                package = %package_identifier,
                count = releases.len(),
                "npm releases fetched"
            );
            Ok(releases)
        };

        fetch
            .retry(builder)
            .when(|e: &rootcause::Report<PluginError>| e.current_context().is_retryable())
            .notify(|e, delay| {
                tracing::warn!(
                    package = %package_identifier,
                    delay_ms = delay.as_millis(),
                    error = %e,
                    "transient npm registry error; retrying"
                );
            })
            .await
    }
}

/// Log a 404 from the dist-tags endpoint. Warn only for a custom registry: on the
/// default registry a 404 is a package that npmjs does not list (a git, tarball or
/// private install), and a warn would repeat every check cycle.
fn log_dist_tags_not_found(package_identifier: &str, config: &NpmConfig) {
    if config.registry_url.is_some() {
        tracing::warn!(
            package = %package_identifier,
            "custom npm registry returned 404 for dist-tags; no releases"
        );
    } else {
        tracing::debug!(package = %package_identifier, "npm dist-tags endpoint returned 404");
    }
}

#[cfg(test)]
mod fetch_branch_tests {
    use std::sync::Arc;

    use httpmock::prelude::*;
    use uptrakit_command::NoopCommandExecutor;
    use uptrakit_plugin_infrastructure_core::ReleaseFetcher;
    use uptrakit_plugin_infrastructure_core::{
        PluginHttpClientConfig, SsrfMode, build_plugin_http_client,
    };

    use crate::config::NpmConfig;
    use crate::plugin::NpmPlugin;

    /// Build an NpmPlugin whose HTTP client uses SsrfSafeResolver::permissive() so it
    /// can reach the httpmock server on 127.0.0.1.
    fn test_plugin_for_mock(server: &MockServer) -> NpmPlugin {
        let client = build_plugin_http_client(PluginHttpClientConfig {
            user_agent: "uptrakit-plugin-package-manager-npm-test",
            ssrf_mode: SsrfMode::Permissive,
            ..PluginHttpClientConfig::default()
        })
        .expect("build test HTTP client");

        NpmPlugin {
            config: NpmConfig {
                include_prereleases: false,
                registry_url: Some(server.base_url()),
            },
            executor: Arc::new(NoopCommandExecutor),
            client,
        }
    }

    /// 404 → Ok(empty vec), server must receive exactly 1 request (no retry).
    #[tokio::test]
    async fn not_found_returns_empty_without_retry() {
        let server = MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method(GET).path("/-/package/lodash/dist-tags");
                then.status(404);
            })
            .await;

        let plugin = test_plugin_for_mock(&server);
        let result = plugin.fetch_releases("lodash").await;

        assert!(result.is_ok(), "expected Ok, got: {result:?}");
        assert!(result.unwrap().is_empty());
        mock.assert_calls_async(1).await;
    }

    /// A custom registry answering 404 yields no releases and a WARN naming the package.
    #[tracing_test::traced_test]
    #[tokio::test]
    async fn custom_registry_not_found_warns() {
        let server = MockServer::start_async().await;
        server
            .mock_async(|when, then| {
                when.method(GET).path("/-/package/lodash/dist-tags");
                then.status(404);
            })
            .await;

        let plugin = test_plugin_for_mock(&server);
        let releases = plugin
            .fetch_releases("lodash")
            .await
            .expect("404 is Ok(empty)");

        assert!(releases.is_empty());
        logs_assert(|lines: &[&str]| {
            if lines.iter().any(|line| {
                line.contains("WARN")
                    && line.contains("custom npm registry returned 404 for dist-tags; no releases")
                    && line.contains("package=lodash")
            }) {
                Ok(())
            } else {
                Err("no WARN record for the custom-registry 404 naming package=lodash".to_owned())
            }
        });
    }

    /// The default registry logs a 404 at DEBUG, never WARN.
    #[tracing_test::traced_test]
    #[test]
    fn not_found_log_default_registry_is_debug_not_warn() {
        let config = NpmConfig {
            include_prereleases: false,
            registry_url: None,
        };
        super::log_dist_tags_not_found("lodash", &config);
        logs_assert(|lines: &[&str]| {
            if lines.iter().any(|l| l.contains("WARN")) {
                return Err("unexpected WARN record on the default registry".to_owned());
            }
            if lines
                .iter()
                .any(|l| l.contains("DEBUG") && l.contains("npm dist-tags endpoint returned 404"))
            {
                Ok(())
            } else {
                Err("no DEBUG record for the default-registry 404".to_owned())
            }
        });
    }

    /// A custom registry logs a 404 at WARN naming the package.
    #[tracing_test::traced_test]
    #[test]
    fn not_found_log_custom_registry_is_warn() {
        let config = NpmConfig {
            include_prereleases: false,
            registry_url: Some("https://registry.example.com".to_owned()),
        };
        super::log_dist_tags_not_found("lodash", &config);
        logs_assert(|lines: &[&str]| {
            if lines.iter().any(|l| {
                l.contains("WARN")
                    && l.contains("custom npm registry returned 404 for dist-tags; no releases")
                    && l.contains("package=lodash")
            }) {
                Ok(())
            } else {
                Err("no WARN record for the custom-registry 404".to_owned())
            }
        });
    }

    /// 403 → Err (non-retryable Configuration error), server must receive exactly 1 request.
    #[tokio::test]
    async fn client_error_is_terminal_no_retry() {
        let server = MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method(GET).path("/-/package/lodash/dist-tags");
                then.status(403);
            })
            .await;

        let plugin = test_plugin_for_mock(&server);
        let result = plugin.fetch_releases("lodash").await;

        assert!(result.is_err(), "expected Err for 403");
        mock.assert_calls_async(1).await;
    }

    /// Always-500 → Err after 3 total attempts (FETCH_MAX_RETRIES = 3).
    /// Does NOT use start_paused — real httpmock server, real backoff (~3s).
    #[tokio::test]
    async fn server_error_retries_three_times() {
        let server = MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method(GET).path("/-/package/lodash/dist-tags");
                then.status(500);
            })
            .await;

        let plugin = test_plugin_for_mock(&server);
        let result = plugin.fetch_releases("lodash").await;

        assert!(result.is_err(), "expected Err after all retries exhausted");
        mock.assert_calls_async(3).await;
    }

    /// An over-cap dist-tags body is terminal (Serialization) with no retry.
    /// The body is valid JSON with a `latest` tag, so only the cap can reject
    /// it: an uncapped read would parse it and return release 1.0.0.
    #[tokio::test]
    async fn dist_tags_over_cap_is_rejected() {
        use uptrakit_plugin_infrastructure_core::PluginError;

        let server = MockServer::start_async().await;
        // Body = `{"latest":"1.0.0","pad":"` (25 bytes) + 65,536 padding bytes
        // + `"}` (2 bytes) = 65,563 bytes, over the 64 KiB (65,536-byte) cap.
        let padding = "x".repeat(65_536);
        let over_cap_body = format!(r#"{{"latest":"1.0.0","pad":"{padding}"}}"#);
        let mock = server
            .mock_async(|when, then| {
                when.method(GET).path("/-/package/lodash/dist-tags");
                then.status(200).body(&over_cap_body);
            })
            .await;

        let plugin = test_plugin_for_mock(&server);
        let result = plugin.fetch_releases("lodash").await;

        let err = result.expect_err("over-cap dist-tags body must be rejected");
        assert!(
            matches!(err.current_context(), PluginError::Serialization(_)),
            "expected Serialization error, got: {err:?}"
        );
        mock.assert_calls_async(1).await;
    }

    /// A dist-tags body of exactly the 64 KiB cap is accepted.
    #[tokio::test]
    async fn dist_tags_at_cap_is_accepted() {
        let server = MockServer::start_async().await;
        // Body = `{"latest":"1.0.0","pad":"` (25 bytes) + 65,509 padding bytes
        // + `"}` (2 bytes) = 65,536 bytes, exactly the 64 KiB cap.
        let padding = "x".repeat(65_509);
        let at_cap_body = format!(r#"{{"latest":"1.0.0","pad":"{padding}"}}"#);
        assert_eq!(at_cap_body.len(), 65_536);
        let mock = server
            .mock_async(|when, then| {
                when.method(GET).path("/-/package/lodash/dist-tags");
                then.status(200).body(&at_cap_body);
            })
            .await;

        let plugin = test_plugin_for_mock(&server);
        let releases = plugin
            .fetch_releases("lodash")
            .await
            .expect("a body of exactly the cap must be accepted");

        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].tag, "1.0.0");
        mock.assert_calls_async(1).await;
    }

    /// The fetch reads the dist-tags endpoint and never the full packument
    /// (regression: the full n8n packument is larger than the old 8 MiB cap).
    #[tokio::test]
    async fn fetch_reads_dist_tags_endpoint_not_packument() {
        let server = MockServer::start_async().await;
        let dist_tags = server
            .mock_async(|when, then| {
                when.method(GET).path("/-/package/n8n/dist-tags");
                then.status(200)
                    .header("content-type", "application/json")
                    .body(r#"{"latest":"2.50.9","next":"2.50.5"}"#);
            })
            .await;
        let packument = server
            .mock_async(|when, then| {
                when.method(GET).path("/n8n");
                then.status(200)
                    .header("content-type", "application/json")
                    .body(r#"{"dist-tags":{"latest":"0.0.1"},"time":{"0.0.1":"2020-01-01T00:00:00.000Z"}}"#);
            })
            .await;

        let plugin = test_plugin_for_mock(&server);
        let releases = plugin
            .fetch_releases("n8n")
            .await
            .expect("dist-tags fetch must succeed");

        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].tag, "2.50.9");
        assert!(!releases[0].is_prerelease);
        assert!(releases[0].published_at.is_none());
        assert_eq!(
            releases[0].release_url,
            "https://www.npmjs.com/package/n8n/v/2.50.9"
        );
        dist_tags.assert_calls_async(1).await;
        packument.assert_calls_async(0).await;
    }
}
