use serde::{Deserialize, Serialize};
use uuid::Uuid;

use uptrakit_web_api_types::notifications::NotificationEventType;

/// Channel-agnostic notification event produced by event handlers.
///
/// The `details` variant is the single source of truth for both the
/// event type and event-specific data.
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct NotificationEvent {
    pub tenant_id: Uuid,
    pub host_id: Option<Uuid>,
    pub host_name: Option<String>,
    pub software_item_id: Option<Uuid>,
    pub software_item_name: Option<String>,
    pub plugin_type: Option<String>,
    pub details: NotificationEventDetails,
}

/// Event-specific data. Each variant carries its own typed payload.
#[non_exhaustive]
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NotificationEventDetails {
    UpdateAvailable {
        installed_version: Option<String>,
        latest_version: String,
    },
    UpdateCompleted {
        from_version: Option<String>,
        to_version: String,
        update_history_id: Uuid,
    },
    UpdateFailed {
        from_version: Option<String>,
        to_version: String,
        error: Option<String>,
        update_history_id: Uuid,
    },
    NewSoftwareDiscovered {
        discovered_count: u32,
    },
    /// A discovery plugin reported an error for a host. Deduplicated at the
    /// emit site per `(host, plugin type)` failure episode; the enclosing
    /// event's `plugin_type` field identifies the failing plugin.
    DiscoveryFailed {
        error: String,
    },
    NewServiceEnrolled {
        service_id: Uuid,
        service_label: String,
    },
    CaRotated {
        reason: String,
    },
    BatchUpdateCompleted {
        batch_id: Uuid,
        total_count: i32,
        completed_count: i64,
    },
    BatchUpdatePartiallyCompleted {
        batch_id: Uuid,
        total_count: i32,
        completed_count: i64,
        failed_count: i64,
    },
    StdinAttention {
        update_history_id: Uuid,
        hint: Option<String>,
    },
    /// Software Discovery proposed a config override that conflicts with a
    /// stored `host_software_item_plugins` value (operator-set or set by an
    /// earlier Software Discovery pass); the stored value was kept.
    DiscoveryOverrideConflict {
        /// Plugin role of the conflicting row (e.g. `fetch_releases`).
        role: String,
        /// Conflicting config key, or the literal `plugin_type`.
        key: String,
        /// JSON-encoded proposed value; when `key` is the literal
        /// `plugin_type`, the bare proposed plugin-type id instead.
        proposed_value: String,
        /// JSON-encoded stored value that won; when `key` is the literal
        /// `plugin_type`, the bare stored plugin-type id instead.
        stored_value: String,
    },
}

/// Parameters for actionable notifications (only `UpdateAvailable`).
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct ActionParams {
    pub software_item_id: Uuid,
    pub host_id: Uuid,
    pub to_version: String,
}

impl ActionParams {
    pub fn new(software_item_id: Uuid, host_id: Uuid, to_version: String) -> Self {
        Self {
            host_id,
            software_item_id,
            to_version,
        }
    }
}

impl NotificationEvent {
    pub fn new(tenant_id: Uuid, details: NotificationEventDetails) -> Self {
        Self {
            tenant_id,
            host_id: None,
            host_name: None,
            software_item_id: None,
            software_item_name: None,
            plugin_type: None,
            details,
        }
    }

    /// Derive the event type from the details variant.
    pub fn event_type(&self) -> NotificationEventType {
        match &self.details {
            NotificationEventDetails::UpdateAvailable { .. } => {
                NotificationEventType::UpdateAvailable
            }
            NotificationEventDetails::UpdateCompleted { .. } => {
                NotificationEventType::UpdateCompleted
            }
            NotificationEventDetails::UpdateFailed { .. } => NotificationEventType::UpdateFailed,
            NotificationEventDetails::NewSoftwareDiscovered { .. } => {
                NotificationEventType::NewSoftwareDiscovered
            }
            NotificationEventDetails::DiscoveryFailed { .. } => {
                NotificationEventType::DiscoveryFailed
            }
            NotificationEventDetails::NewServiceEnrolled { .. } => {
                NotificationEventType::NewServiceEnrolled
            }
            NotificationEventDetails::CaRotated { .. } => NotificationEventType::CaRotated,
            NotificationEventDetails::BatchUpdateCompleted { .. } => {
                NotificationEventType::BatchUpdateCompleted
            }
            NotificationEventDetails::BatchUpdatePartiallyCompleted { .. } => {
                NotificationEventType::BatchUpdatePartiallyCompleted
            }
            NotificationEventDetails::StdinAttention { .. } => {
                NotificationEventType::StdinAttention
            }
            NotificationEventDetails::DiscoveryOverrideConflict { .. } => {
                NotificationEventType::DiscoveryOverrideConflict
            }
        }
    }

    /// Derive action parameters from the details variant.
    /// Only `UpdateAvailable` produces actionable notifications.
    pub fn action_params(&self) -> Option<ActionParams> {
        match &self.details {
            NotificationEventDetails::UpdateAvailable { latest_version, .. } => {
                let software_item_id = self.software_item_id?;
                let host_id = self.host_id?;
                Some(ActionParams {
                    software_item_id,
                    host_id,
                    to_version: latest_version.clone(),
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_type_discovery_override_conflict() {
        let event = NotificationEvent::new(
            Uuid::nil(),
            NotificationEventDetails::DiscoveryOverrideConflict {
                role: "fetch_releases".to_string(),
                key: "tag_prefix".to_string(),
                proposed_value: "\"a\"".to_string(),
                stored_value: "\"b\"".to_string(),
            },
        );
        assert_eq!(
            event.event_type(),
            NotificationEventType::DiscoveryOverrideConflict
        );
        assert!(event.action_params().is_none());
    }

    #[test]
    fn event_type_update_available() {
        let event = NotificationEvent {
            tenant_id: Uuid::nil(),
            host_id: Some(Uuid::nil()),
            host_name: Some("test-host".to_string()),
            software_item_id: Some(Uuid::nil()),
            software_item_name: Some("nginx".to_string()),
            plugin_type: None,
            details: NotificationEventDetails::UpdateAvailable {
                installed_version: Some("1.0".to_string()),
                latest_version: "2.0".to_string(),
            },
        };
        assert_eq!(event.event_type(), NotificationEventType::UpdateAvailable);
        assert!(event.action_params().is_some());
    }

    #[test]
    fn event_type_update_completed() {
        let event = NotificationEvent {
            tenant_id: Uuid::nil(),
            host_id: None,
            host_name: None,
            software_item_id: None,
            software_item_name: None,
            plugin_type: None,
            details: NotificationEventDetails::UpdateCompleted {
                from_version: Some("1.0".to_string()),
                to_version: "2.0".to_string(),
                update_history_id: Uuid::nil(),
            },
        };
        assert_eq!(event.event_type(), NotificationEventType::UpdateCompleted);
        assert!(event.action_params().is_none());
    }

    #[test]
    fn event_type_discovery_failed() {
        let event = NotificationEvent {
            tenant_id: Uuid::nil(),
            host_id: None,
            host_name: None,
            software_item_id: None,
            software_item_name: None,
            plugin_type: None,
            details: NotificationEventDetails::DiscoveryFailed {
                error: "boom".to_string(),
            },
        };
        assert_eq!(event.event_type(), NotificationEventType::DiscoveryFailed);
        assert!(event.action_params().is_none());
    }

    #[test]
    fn action_params_requires_host_and_software_item() {
        let event = NotificationEvent {
            tenant_id: Uuid::nil(),
            host_id: None, // Missing host_id
            host_name: None,
            software_item_id: Some(Uuid::nil()),
            software_item_name: None,
            plugin_type: None,
            details: NotificationEventDetails::UpdateAvailable {
                installed_version: None,
                latest_version: "2.0".to_string(),
            },
        };
        assert!(event.action_params().is_none());
    }

    #[test]
    fn event_details_serde_round_trip() {
        let details = NotificationEventDetails::UpdateFailed {
            from_version: Some("1.0".to_string()),
            to_version: "2.0".to_string(),
            error: Some("download failed".to_string()),
            update_history_id: Uuid::nil(),
        };
        let json = serde_json::to_string(&details).expect("serialize");
        let parsed: NotificationEventDetails = serde_json::from_str(&json).expect("deserialize");
        match parsed {
            NotificationEventDetails::UpdateFailed { error, .. } => {
                assert_eq!(error.as_deref(), Some("download failed"));
            }
            _ => panic!("wrong variant"),
        }
    }
}
