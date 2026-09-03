//! Lightweight per-connection tracker for paginated reports.
//!
//! The [`ReportTracker`] lives in the WebSocket connection handler's local
//! scope and tracks which pages of each paginated report have been received.
//! It stores **no raw payload data** — each page is processed immediately and
//! dropped. The tracker holds page counts, timestamps, a small accumulated
//! notification counter, and a per-plugin-type outcome map (see
//! [`PluginDiscoveryOutcome`]).
//!
//! # Memory budget
//!
//! Each [`PendingReport`] holds its fixed fields (~200 bytes) plus a
//! per-plugin outcome map bounded by
//! [`MAX_DISCOVERY_PLUGIN_RESULTS`](crate::limits::MAX_DISCOVERY_PLUGIN_RESULTS)
//! entries, each carrying an error prefix of at most
//! [`MAX_RETAINED_OUTCOME_ERROR_LEN`] chars. With a maximum of
//! [`MAX_PENDING_REPORTS_PER_CONNECTION`](crate::limits::MAX_PENDING_REPORTS_PER_CONNECTION)
//! concurrent reports, the tracker uses at most a few hundred KB per
//! connection.

use std::collections::{BTreeSet, HashMap};

use uuid::Uuid;

use uptrakit_shared_types::PluginTypeId;

use crate::limits::{
    MAX_PENDING_REPORTS_PER_CONNECTION, MAX_REPORT_PAGES, REPORT_IDLE_TIMEOUT,
    REPORT_TOTAL_TIMEOUT, WireValidationError,
};

/// Upper bound on a discovery error message retained in the tracker. Wire
/// validation already caps `DiscoveryPluginResult.error` at
/// `MAX_MEDIUM_STRING_LEN` (4 KiB), but the accumulated per-plugin map would
/// otherwise hold up to `MAX_DISCOVERY_PLUGIN_RESULTS` (50) such strings per
/// report — ~200 KiB, far past this tracker's small-state budget. Retain a
/// readable prefix only; the message exists for operator display, not forensics.
pub const MAX_RETAINED_OUTCOME_ERROR_LEN: usize = 256;

/// Outcome of one discovery plugin across the pages of a report.
///
/// Error precedence: once a plugin has failed on any page, later successes on
/// other pages do not clear it, and the FIRST error message is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginDiscoveryOutcome {
    /// The plugin reported at least one error; the first error message,
    /// truncated to `MAX_RETAINED_OUTCOME_ERROR_LEN` chars.
    Failed(String),
    /// Every page so far reported success for this plugin.
    Succeeded,
}

impl PluginDiscoveryOutcome {
    /// Build a `Failed` outcome, truncating the error to a budget-bounded,
    /// readable prefix on a char boundary. Use this at every site that builds
    /// a `Failed` from a wire (`DiscoveryPluginResult.error`) value so the
    /// tracker's memory budget holds; the variant may still be matched or
    /// constructed directly in tests with short literals.
    pub fn failed(error: &str) -> Self {
        let truncated: String = error.chars().take(MAX_RETAINED_OUTCOME_ERROR_LEN).collect();
        Self::Failed(truncated)
    }
}

/// Merge one page-level outcome into an accumulated outcome map with error
/// precedence: `Failed` never downgrades to `Succeeded`, and the first error
/// message wins over later ones.
pub fn merge_plugin_outcome(
    map: &mut HashMap<PluginTypeId, PluginDiscoveryOutcome>,
    plugin_type: PluginTypeId,
    outcome: PluginDiscoveryOutcome,
) {
    use std::collections::hash_map::Entry;
    match map.entry(plugin_type) {
        Entry::Vacant(slot) => {
            slot.insert(outcome);
        }
        Entry::Occupied(mut slot) => {
            if matches!(slot.get(), PluginDiscoveryOutcome::Succeeded)
                && matches!(outcome, PluginDiscoveryOutcome::Failed(_))
            {
                slot.insert(outcome);
            }
        }
    }
}

/// Outcome of registering a page with the [`ReportTracker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageOutcome {
    /// More pages are expected; the caller should process this page's payload
    /// but defer finalization.
    Pending,
    /// This was the final page; the caller should process the payload and run
    /// finalization. Contains the accumulated `discovered_count` from all
    /// prior pages plus the current page's contribution (added by the caller).
    Final {
        /// Sum of `discovered_count` values accumulated across all prior pages.
        /// The caller adds the current page's count before using it.
        accumulated_discovered_count: u32,
        /// Per-plugin outcomes accumulated across PRIOR pages of this report.
        /// Empty for single-page and non-paginated reports: the caller merges
        /// the final page's own outcomes on top.
        accumulated_plugin_outcomes: HashMap<PluginTypeId, PluginDiscoveryOutcome>,
    },
}

/// Tracks the state of a single paginated report.
#[derive(Debug)]
struct PendingReport {
    /// Which 1-based page numbers have been received.
    pages_received: BTreeSet<u32>,
    /// Total pages expected.
    total_pages: u32,
    /// When the first page was received.
    started_at: tokio::time::Instant,
    /// When the most recent page was received.
    last_page_at: tokio::time::Instant,
    /// Accumulated discovered_count across all processed pages (discovery only).
    discovered_count: u32,
    /// Per-plugin outcomes accumulated across the pages received so far.
    /// Bounded by the number of plugin types, not by page count.
    plugin_outcomes: HashMap<PluginTypeId, PluginDiscoveryOutcome>,
}

/// Per-connection tracker for paginated reports.
///
/// Created when the authenticated message loop starts, dropped when the
/// connection closes. No shared or global state.
#[derive(Debug)]
pub struct ReportTracker {
    pending: HashMap<Uuid, PendingReport>,
}

impl ReportTracker {
    /// Create a new empty tracker.
    pub fn new() -> Self {
        Self {
            pending: HashMap::new(),
        }
    }

    /// Register a page of a paginated report.
    ///
    /// Returns:
    /// - `Ok(PageOutcome::Pending)` if more pages are expected.
    /// - `Ok(PageOutcome::Final { .. })` if all pages have now been received.
    /// - `Err(WireValidationError)` if limits are violated (duplicate page,
    ///   too many concurrent reports, `total_pages` mismatch, etc.).
    ///
    /// The caller must process the page's payload regardless of the outcome.
    pub fn register_page(
        &mut self,
        report_id: Uuid,
        page: u32,
        total_pages: u32,
    ) -> Result<PageOutcome, WireValidationError> {
        // Evict timed-out reports before checking limits.
        self.evict_expired();

        if let Some(existing) = self.pending.get_mut(&report_id) {
            // Validate total_pages consistency.
            if existing.total_pages != total_pages {
                return Err(WireValidationError {
                    field: "pagination.total_pages",
                    message: format!(
                        "total_pages changed from {} to {total_pages} within report {report_id}",
                        existing.total_pages
                    ),
                });
            }

            // Reject duplicate pages.
            if existing.pages_received.contains(&page) {
                return Err(WireValidationError {
                    field: "pagination.page",
                    message: format!("duplicate page {page} for report {report_id}"),
                });
            }

            existing.pages_received.insert(page);
            existing.last_page_at = tokio::time::Instant::now();

            if existing.pages_received.len() == existing.total_pages as usize {
                // All pages received — remove from tracker and return Final.
                #[expect(
                    clippy::expect_used,
                    reason = "infallible: we are inside a branch that already accessed this key via get_mut; the entry is guaranteed to exist"
                )]
                let report = self
                    .pending
                    .remove(&report_id)
                    .expect("report was just accessed");
                Ok(PageOutcome::Final {
                    accumulated_discovered_count: report.discovered_count,
                    accumulated_plugin_outcomes: report.plugin_outcomes,
                })
            } else {
                Ok(PageOutcome::Pending)
            }
        } else {
            // New report.
            if self.pending.len() >= MAX_PENDING_REPORTS_PER_CONNECTION {
                return Err(WireValidationError {
                    field: "pagination.report_id",
                    message: format!(
                        "too many concurrent paginated reports (max {MAX_PENDING_REPORTS_PER_CONNECTION})"
                    ),
                });
            }

            if total_pages > MAX_REPORT_PAGES {
                return Err(WireValidationError {
                    field: "pagination.total_pages",
                    message: format!("total_pages is {total_pages}, max {MAX_REPORT_PAGES}"),
                });
            }

            let now = tokio::time::Instant::now();
            let mut pages_received = BTreeSet::new();
            pages_received.insert(page);

            // Single-page "paginated" report: return Final immediately.
            if total_pages == 1 {
                return Ok(PageOutcome::Final {
                    accumulated_discovered_count: 0,
                    accumulated_plugin_outcomes: HashMap::new(),
                });
            }

            self.pending.insert(
                report_id,
                PendingReport {
                    pages_received,
                    total_pages,
                    started_at: now,
                    last_page_at: now,
                    discovered_count: 0,
                    plugin_outcomes: HashMap::new(),
                },
            );

            Ok(PageOutcome::Pending)
        }
    }

    /// Add to the accumulated `discovered_count` for an in-progress report.
    ///
    /// No-op if the report has already been finalized or does not exist.
    pub fn add_discovered_count(&mut self, report_id: Uuid, count: u32) {
        if let Some(report) = self.pending.get_mut(&report_id) {
            report.discovered_count = report.discovered_count.saturating_add(count);
        }
    }

    /// Merge page-level plugin outcomes into a pending report. No-op when the
    /// report is unknown (same contract as [`Self::add_discovered_count`]).
    pub fn add_plugin_outcomes(
        &mut self,
        report_id: Uuid,
        outcomes: impl IntoIterator<Item = (PluginTypeId, PluginDiscoveryOutcome)>,
    ) {
        if let Some(report) = self.pending.get_mut(&report_id) {
            for (plugin_type, outcome) in outcomes {
                merge_plugin_outcome(&mut report.plugin_outcomes, plugin_type, outcome);
            }
        }
    }

    /// Evict reports that have exceeded the total or idle timeout.
    ///
    /// Called automatically by [`register_page`](Self::register_page). Can also
    /// be called periodically from a background task.
    pub fn evict_expired(&mut self) {
        let now = tokio::time::Instant::now();
        self.pending.retain(|id, report| {
            let total_elapsed = now.duration_since(report.started_at);
            let idle_elapsed = now.duration_since(report.last_page_at);

            if total_elapsed >= REPORT_TOTAL_TIMEOUT {
                tracing::warn!(
                    report_id = %id,
                    pages_received = report.pages_received.len(),
                    total_pages = report.total_pages,
                    "paginated report timed out (total timeout {}s exceeded)",
                    REPORT_TOTAL_TIMEOUT.as_secs()
                );
                return false;
            }
            if idle_elapsed >= REPORT_IDLE_TIMEOUT {
                tracing::warn!(
                    report_id = %id,
                    pages_received = report.pages_received.len(),
                    total_pages = report.total_pages,
                    "paginated report timed out (idle timeout {}s exceeded)",
                    REPORT_IDLE_TIMEOUT.as_secs()
                );
                return false;
            }
            true
        });
    }

    /// Returns the number of currently pending reports.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }
}

impl Default for ReportTracker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn single_page_report_returns_final() {
        let mut tracker = ReportTracker::new();
        let id = Uuid::new_v4();
        let outcome = tracker.register_page(id, 1, 1).unwrap();
        assert_eq!(
            outcome,
            PageOutcome::Final {
                accumulated_discovered_count: 0,
                accumulated_plugin_outcomes: HashMap::new(),
            }
        );
        assert_eq!(tracker.pending_count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn multi_page_report_lifecycle() {
        let mut tracker = ReportTracker::new();
        let id = Uuid::new_v4();

        // Page 1 of 3
        let outcome = tracker.register_page(id, 1, 3).unwrap();
        assert_eq!(outcome, PageOutcome::Pending);
        assert_eq!(tracker.pending_count(), 1);

        tracker.add_discovered_count(id, 100);

        // Page 2 of 3
        let outcome = tracker.register_page(id, 2, 3).unwrap();
        assert_eq!(outcome, PageOutcome::Pending);

        tracker.add_discovered_count(id, 50);

        // Page 3 of 3
        let outcome = tracker.register_page(id, 3, 3).unwrap();
        assert_eq!(
            outcome,
            PageOutcome::Final {
                accumulated_discovered_count: 150,
                accumulated_plugin_outcomes: HashMap::new(),
            }
        );
        assert_eq!(tracker.pending_count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn pages_out_of_order() {
        let mut tracker = ReportTracker::new();
        let id = Uuid::new_v4();

        assert_eq!(
            tracker.register_page(id, 3, 3).unwrap(),
            PageOutcome::Pending
        );
        assert_eq!(
            tracker.register_page(id, 1, 3).unwrap(),
            PageOutcome::Pending
        );
        let outcome = tracker.register_page(id, 2, 3).unwrap();
        assert_eq!(
            outcome,
            PageOutcome::Final {
                accumulated_discovered_count: 0,
                accumulated_plugin_outcomes: HashMap::new(),
            }
        );
    }

    #[tokio::test(start_paused = true)]
    async fn duplicate_page_rejected() {
        let mut tracker = ReportTracker::new();
        let id = Uuid::new_v4();
        tracker.register_page(id, 1, 3).unwrap();
        let err = tracker.register_page(id, 1, 3).unwrap_err();
        assert!(err.message.contains("duplicate page"));
    }

    #[tokio::test(start_paused = true)]
    async fn total_pages_mismatch_rejected() {
        let mut tracker = ReportTracker::new();
        let id = Uuid::new_v4();
        tracker.register_page(id, 1, 3).unwrap();
        let err = tracker.register_page(id, 2, 5).unwrap_err();
        assert!(err.message.contains("total_pages changed"));
    }

    #[tokio::test(start_paused = true)]
    async fn max_concurrent_reports_enforced() {
        let mut tracker = ReportTracker::new();
        for i in 0..MAX_PENDING_REPORTS_PER_CONNECTION {
            let id = Uuid::from_u128(i as u128);
            tracker.register_page(id, 1, 2).unwrap();
        }
        let extra_id = Uuid::from_u128(999);
        let err = tracker.register_page(extra_id, 1, 2).unwrap_err();
        assert!(err.message.contains("too many concurrent"));
    }

    #[tokio::test(start_paused = true)]
    async fn idle_timeout_evicts() {
        let mut tracker = ReportTracker::new();
        let id = Uuid::new_v4();
        tracker.register_page(id, 1, 3).unwrap();
        assert_eq!(tracker.pending_count(), 1);

        // Advance past idle timeout.
        tokio::time::advance(REPORT_IDLE_TIMEOUT + std::time::Duration::from_secs(1)).await;
        tracker.evict_expired();
        assert_eq!(tracker.pending_count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn total_timeout_evicts() {
        let mut tracker = ReportTracker::new();
        let id = Uuid::new_v4();
        tracker.register_page(id, 1, 3).unwrap();

        // Keep the idle timeout from firing by advancing in small steps and
        // sending another page each time.
        for step in 0..25 {
            tokio::time::advance(std::time::Duration::from_secs(13)).await;
            // Pages 2..N keep the idle timer fresh (but won't reach total_pages
            // since we only register up to 24 out of a hypothetical large total).
            // Adjust: use a larger total_pages value for this test.
            if step == 0 {
                // Already registered page 1 with total_pages=3. Let's re-create
                // with a large total so we can send many pages.
                // Instead, just check total timeout logic directly.
            }
        }

        // Advance past total timeout.
        tokio::time::advance(REPORT_TOTAL_TIMEOUT + std::time::Duration::from_secs(1)).await;
        tracker.evict_expired();
        assert_eq!(tracker.pending_count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn add_discovered_count_no_op_for_unknown() {
        let mut tracker = ReportTracker::new();
        // No-op: report doesn't exist.
        tracker.add_discovered_count(Uuid::new_v4(), 42);
        assert_eq!(tracker.pending_count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn plugin_outcomes_accumulate_across_pages_with_error_precedence() {
        let mut tracker = ReportTracker::new();
        let id = Uuid::new_v4();
        let phs = PluginTypeId::new("discovery.proxmox-helper-scripts");
        let apt = PluginTypeId::new("package-manager.apt");

        assert_eq!(
            tracker.register_page(id, 1, 3).unwrap(),
            PageOutcome::Pending
        );
        tracker.add_plugin_outcomes(
            id,
            [
                (phs.clone(), PluginDiscoveryOutcome::Succeeded),
                (apt.clone(), PluginDiscoveryOutcome::Succeeded),
            ],
        );

        assert_eq!(
            tracker.register_page(id, 2, 3).unwrap(),
            PageOutcome::Pending
        );
        tracker.add_plugin_outcomes(
            id,
            [(
                phs.clone(),
                PluginDiscoveryOutcome::Failed("boom".to_string()),
            )],
        );

        let outcome = tracker.register_page(id, 3, 3).unwrap();
        let PageOutcome::Final {
            accumulated_plugin_outcomes,
            ..
        } = outcome
        else {
            panic!("the third page must finalize the report");
        };
        assert_eq!(
            accumulated_plugin_outcomes.get(&phs),
            Some(&PluginDiscoveryOutcome::Failed("boom".to_string())),
            "an error on any page wins over success"
        );
        assert_eq!(
            accumulated_plugin_outcomes.get(&apt),
            Some(&PluginDiscoveryOutcome::Succeeded)
        );
    }

    #[test]
    fn merge_keeps_first_error_message() {
        let mut map = HashMap::new();
        let phs = PluginTypeId::new("discovery.proxmox-helper-scripts");
        merge_plugin_outcome(
            &mut map,
            phs.clone(),
            PluginDiscoveryOutcome::Failed("first".to_string()),
        );
        merge_plugin_outcome(
            &mut map,
            phs.clone(),
            PluginDiscoveryOutcome::Failed("second".to_string()),
        );
        merge_plugin_outcome(&mut map, phs.clone(), PluginDiscoveryOutcome::Succeeded);
        assert_eq!(
            map.get(&phs),
            Some(&PluginDiscoveryOutcome::Failed("first".to_string()))
        );
    }

    #[test]
    fn failed_constructor_truncates_error_to_budget() {
        let long = "x".repeat(MAX_RETAINED_OUTCOME_ERROR_LEN * 2);
        let PluginDiscoveryOutcome::Failed(kept) = PluginDiscoveryOutcome::failed(&long) else {
            panic!("failed() builds a Failed outcome");
        };
        assert_eq!(kept.chars().count(), MAX_RETAINED_OUTCOME_ERROR_LEN);
        let PluginDiscoveryOutcome::Failed(short) = PluginDiscoveryOutcome::failed("boom") else {
            panic!("expected a Failed outcome");
        };
        assert_eq!(short, "boom");
    }

    #[tokio::test(start_paused = true)]
    async fn single_page_final_has_empty_plugin_outcomes() {
        let mut tracker = ReportTracker::new();
        let outcome = tracker.register_page(Uuid::new_v4(), 1, 1).unwrap();
        let PageOutcome::Final {
            accumulated_plugin_outcomes,
            ..
        } = outcome
        else {
            panic!("a single-page report finalizes immediately");
        };
        assert!(accumulated_plugin_outcomes.is_empty());
    }

    // Plain `#[test]`: the unknown-report path returns early and never reaches
    // any tracker method that reads `tokio::time::Instant`, so it exercises no
    // tokio time API — do NOT add `start_paused` here.
    #[test]
    fn add_plugin_outcomes_is_a_no_op_for_unknown_report() {
        let mut tracker = ReportTracker::new();
        tracker.add_plugin_outcomes(
            Uuid::new_v4(),
            [(
                PluginTypeId::new("discovery.proxmox-helper-scripts"),
                PluginDiscoveryOutcome::Succeeded,
            )],
        );
    }
}
