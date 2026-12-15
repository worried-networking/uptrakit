#![expect(
    clippy::assertions_on_result_states,
    reason = "test assertions use assert!(result.is_ok()) pattern"
)]

use super::*;
use clap::Parser;
use uptrakit_openapi_client::Uuid;

// Sub-enum re-imports for tests that destructure into nested variants.
use commands::auth::{AuthCommands, CaCommands};
use commands::autodiscovery::IgnoresCommands;
use commands::settings::{
    AccessCommands, CertificateCommands, NatsCommands, NetworkCommands, OidcCommands,
    ProviderGithubCommands,
};

/// Test UUID constants for readability.
const HOST_UUID: &str = "a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6";
const ITEM_UUID: &str = "b1b2b3b4-c1c2-d1d2-e1e2-f1f2f3f4f5f6";
const SVC_UUID: &str = "c1c2c3c4-d1d2-e1e2-f1f2-a1a2a3a4a5a6";
const TASK_UUID: &str = "d1d2d3d4-e1e2-f1f2-a1a2-b1b2b3b4b5b6";
const HIST_UUID: &str = "e1e2e3e4-f1f2-a1a2-b1b2-c1c2c3c4c5c6";
const OIDC_UUID: &str = "11121314-1516-1718-191a-1b1c1d1e1f20";
const TARGET_UUID: &str = "aa000000-bb00-cc00-dd00-ee0000000001";
const SOURCE_UUID: &str = "aa000000-bb00-cc00-dd00-ee0000000002";
const PC_UUID: &str = "aa100000-bb00-cc00-dd00-ee0000000001";
const IGNORE_UUID: &str = "aa200000-bb00-cc00-dd00-ee0000000001";
const ET_UUID: &str = "aa300000-bb00-cc00-dd00-ee0000000001";
const SYS_ET_UUID: &str = "aa500000-bb00-cc00-dd00-ee0000000001";

/// Parse a UUID constant (safe in tests).
fn uuid(s: &str) -> Uuid {
    s.parse().expect("test UUID constant should be valid")
}

#[test]
fn verbose_flag_parses() {
    let args = parse_cli(["uptrakit", "-v", "-v", "-v"]).expect("should parse -v flags");
    assert_eq!(args.verbose, 3);
}

#[test]
fn version_parses_without_subcommand() {
    let args = parse_cli(["uptrakit", "--version"]).expect("should parse");
    assert!(args.version);
    assert!(args.command.is_none());
}

#[test]
fn hosts_list_parses() {
    let args = parse_cli(["uptrakit", "hosts", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Hosts {
            command: HostsCommands::List { .. }
        })
    ));
}

#[test]
fn hosts_list_with_pagination() {
    let args = parse_cli([
        "uptrakit",
        "hosts",
        "list",
        "--page",
        "2",
        "--per-page",
        "50",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Hosts {
            command: HostsCommands::List { page, per_page },
        }) => {
            assert_eq!(page, Some(2));
            assert_eq!(per_page, Some(50));
        }
        _ => panic!("expected Hosts List"),
    }
}

#[test]
fn hosts_show_parses() {
    let args = parse_cli(["uptrakit", "hosts", "show", HOST_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Hosts {
            command: HostsCommands::Show { id },
        }) => {
            assert_eq!(id, uuid(HOST_UUID));
        }
        _ => panic!("expected Hosts Show"),
    }
}

#[test]
fn software_items_list_parses() {
    let args = parse_cli(["uptrakit", "software-items", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::SoftwareItems {
            command: SoftwareItemsCommands::List { .. }
        })
    ));
}

#[test]
fn software_items_show_parses() {
    let args = parse_cli(["uptrakit", "software-items", "show", ITEM_UUID]).expect("should parse");
    match args.command {
        Some(Commands::SoftwareItems {
            command: SoftwareItemsCommands::Show { id },
        }) => {
            assert_eq!(id, uuid(ITEM_UUID));
        }
        _ => panic!("expected SoftwareItems Show"),
    }
}

#[test]
fn check_all_parses() {
    let args = parse_cli(["uptrakit", "check", "all"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Check {
            command: CheckCommands::All
        })
    ));
}

#[test]
fn check_item_parses() {
    let args = parse_cli(["uptrakit", "check", "item", ITEM_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Check {
            command: CheckCommands::Item { item_id, host },
        }) => {
            assert_eq!(item_id, uuid(ITEM_UUID));
            assert!(host.is_none());
        }
        _ => panic!("expected Check Item"),
    }
}

#[test]
fn check_item_with_host_parses() {
    let args = parse_cli(["uptrakit", "check", "item", ITEM_UUID, "--host", HOST_UUID])
        .expect("should parse");
    match args.command {
        Some(Commands::Check {
            command: CheckCommands::Item { item_id, host },
        }) => {
            assert_eq!(item_id, uuid(ITEM_UUID));
            assert_eq!(host, Some(uuid(HOST_UUID)));
        }
        _ => panic!("expected Check Item"),
    }
}

#[test]
fn update_trigger_parses() {
    let args = parse_cli([
        "uptrakit",
        "update",
        "trigger",
        ITEM_UUID,
        HOST_UUID,
        "--to-version",
        "2.0.0",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Update {
            command:
                UpdateCommands::Trigger {
                    item_id,
                    host_id,
                    to_version,
                    release_tag,
                    release_url,
                    follow,
                    interactive,
                },
        }) => {
            assert_eq!(item_id, uuid(ITEM_UUID));
            assert_eq!(host_id, uuid(HOST_UUID));
            assert_eq!(to_version, "2.0.0");
            assert!(release_tag.is_none());
            assert!(release_url.is_none());
            assert!(!follow);
            assert!(!interactive);
        }
        _ => panic!("expected Update Trigger"),
    }
}

#[test]
fn update_trigger_with_release_info_parses() {
    let args = parse_cli([
        "uptrakit",
        "update",
        "trigger",
        ITEM_UUID,
        HOST_UUID,
        "--to-version",
        "2.0.0",
        "--release-tag",
        "v2.0.0",
        "--release-url",
        "https://example.com/releases/v2.0.0",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Update {
            command:
                UpdateCommands::Trigger {
                    release_tag,
                    release_url,
                    ..
                },
        }) => {
            assert_eq!(release_tag.as_deref(), Some("v2.0.0"));
            assert_eq!(
                release_url.as_deref(),
                Some("https://example.com/releases/v2.0.0")
            );
        }
        _ => panic!("expected Update Trigger"),
    }
}

#[test]
fn history_list_parses() {
    let args = parse_cli(["uptrakit", "history", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::History {
            command: HistoryCommands::List { .. }
        })
    ));
}

#[test]
fn history_list_with_filters() {
    let args = parse_cli([
        "uptrakit",
        "history",
        "list",
        "--host",
        HOST_UUID,
        "--software-item",
        ITEM_UUID,
        "--status",
        "completed",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::History {
            command:
                HistoryCommands::List {
                    host,
                    software_item,
                    status,
                    ..
                },
        }) => {
            assert_eq!(host, Some(uuid(HOST_UUID)));
            assert_eq!(software_item, Some(uuid(ITEM_UUID)));
            assert_eq!(status.as_deref(), Some("completed"));
        }
        _ => panic!("expected History List"),
    }
}

#[test]
fn history_show_parses() {
    let args = parse_cli(["uptrakit", "history", "show", HIST_UUID]).expect("should parse");
    match args.command {
        Some(Commands::History {
            command: HistoryCommands::Show { id },
        }) => {
            assert_eq!(id, uuid(HIST_UUID));
        }
        _ => panic!("expected History Show"),
    }
}

#[test]
fn history_tail_parses() {
    let args = parse_cli(["uptrakit", "history", "tail", HIST_UUID]).expect("should parse");
    match args.command {
        Some(Commands::History {
            command: HistoryCommands::Tail { id },
        }) => {
            assert_eq!(id, uuid(HIST_UUID));
        }
        _ => panic!("expected History Tail"),
    }
}

#[test]
fn update_trigger_follow_flag_parses() {
    let args = parse_cli([
        "uptrakit",
        "update",
        "trigger",
        ITEM_UUID,
        HOST_UUID,
        "--to-version",
        "2.0.0",
        "--follow",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Update {
            command: UpdateCommands::Trigger { follow, .. },
        }) => {
            assert!(follow);
        }
        _ => panic!("expected Update Trigger with follow"),
    }
}

#[test]
fn update_trigger_interactive_flag_parses() {
    let args = parse_cli([
        "uptrakit",
        "update",
        "trigger",
        ITEM_UUID,
        HOST_UUID,
        "--to-version",
        "2.0.0",
        "--interactive",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Update {
            command: UpdateCommands::Trigger { interactive, .. },
        }) => {
            assert!(interactive);
        }
        _ => panic!("expected Update Trigger with interactive"),
    }
}

#[test]
fn update_batch_host_parses() {
    let args = parse_cli(["uptrakit", "update", "batch-host", HOST_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Update {
            command:
                UpdateCommands::BatchHost {
                    host_id,
                    category,
                    exclude,
                    follow,
                },
        }) => {
            assert_eq!(host_id, uuid(HOST_UUID));
            assert!(category.is_none());
            assert!(exclude.is_empty());
            assert!(!follow);
        }
        _ => panic!("expected Update BatchHost"),
    }
}

#[test]
fn update_batch_host_with_options_parses() {
    let args = parse_cli([
        "uptrakit",
        "update",
        "batch-host",
        HOST_UUID,
        "--category",
        "security",
        "--exclude",
        ITEM_UUID,
        "--follow",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Update {
            command:
                UpdateCommands::BatchHost {
                    category,
                    exclude,
                    follow,
                    ..
                },
        }) => {
            assert_eq!(category.as_deref(), Some("security"));
            assert_eq!(exclude.len(), 1);
            assert_eq!(exclude[0], uuid(ITEM_UUID));
            assert!(follow);
        }
        _ => panic!("expected Update BatchHost"),
    }
}

#[test]
fn update_batch_item_parses() {
    let args = parse_cli([
        "uptrakit",
        "update",
        "batch-item",
        ITEM_UUID,
        "--to-version",
        "3.0.0",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Update {
            command:
                UpdateCommands::BatchItem {
                    item_id,
                    to_version,
                    host,
                    follow,
                },
        }) => {
            assert_eq!(item_id, uuid(ITEM_UUID));
            assert_eq!(to_version, "3.0.0");
            assert!(host.is_empty());
            assert!(!follow);
        }
        _ => panic!("expected Update BatchItem"),
    }
}

#[test]
fn update_batch_item_with_hosts_parses() {
    let args = parse_cli([
        "uptrakit",
        "update",
        "batch-item",
        ITEM_UUID,
        "--to-version",
        "3.0.0",
        "--host",
        HOST_UUID,
        "--follow",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Update {
            command: UpdateCommands::BatchItem { host, follow, .. },
        }) => {
            assert_eq!(host.len(), 1);
            assert_eq!(host[0], uuid(HOST_UUID));
            assert!(follow);
        }
        _ => panic!("expected Update BatchItem"),
    }
}

// -- update-batches --

#[test]
fn update_batches_list_parses() {
    let args = parse_cli(["uptrakit", "update-batches", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::UpdateBatches {
            command: UpdateBatchesCommands::List { .. }
        })
    ));
}

#[test]
fn update_batches_list_with_filters() {
    let args = parse_cli([
        "uptrakit",
        "update-batches",
        "list",
        "--status",
        "in_progress",
        "--page",
        "2",
        "--per-page",
        "10",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::UpdateBatches {
            command:
                UpdateBatchesCommands::List {
                    status,
                    page,
                    per_page,
                },
        }) => {
            assert_eq!(status.as_deref(), Some("in_progress"));
            assert_eq!(page, Some(2));
            assert_eq!(per_page, Some(10));
        }
        _ => panic!("expected UpdateBatches List"),
    }
}

#[test]
fn update_batches_show_parses() {
    let args = parse_cli(["uptrakit", "update-batches", "show", HIST_UUID]).expect("should parse");
    match args.command {
        Some(Commands::UpdateBatches {
            command: UpdateBatchesCommands::Show { id },
        }) => {
            assert_eq!(id, uuid(HIST_UUID));
        }
        _ => panic!("expected UpdateBatches Show"),
    }
}

#[test]
fn update_batches_follow_parses() {
    let args =
        parse_cli(["uptrakit", "update-batches", "follow", HIST_UUID]).expect("should parse");
    match args.command {
        Some(Commands::UpdateBatches {
            command: UpdateBatchesCommands::Follow { id },
        }) => {
            assert_eq!(id, uuid(HIST_UUID));
        }
        _ => panic!("expected UpdateBatches Follow"),
    }
}

#[test]
fn scheduler_list_parses() {
    let args = parse_cli(["uptrakit", "scheduler", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Scheduler {
            command: SchedulerCommands::List
        })
    ));
}

#[test]
fn scheduler_show_parses() {
    let args = parse_cli(["uptrakit", "scheduler", "show", TASK_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Scheduler {
            command: SchedulerCommands::Show { id },
        }) => {
            assert_eq!(id, uuid(TASK_UUID));
        }
        _ => panic!("expected Scheduler Show"),
    }
}

#[test]
fn scheduler_trigger_parses() {
    let args = parse_cli(["uptrakit", "scheduler", "trigger", TASK_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Scheduler {
            command: SchedulerCommands::Trigger { id },
        }) => {
            assert_eq!(id, uuid(TASK_UUID));
        }
        _ => panic!("expected Scheduler Trigger"),
    }
}

#[test]
fn services_list_parses() {
    let args = parse_cli(["uptrakit", "services", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Services {
            command: ServicesCommands::List { .. }
        })
    ));
}

#[test]
fn services_list_with_filters() {
    let args = parse_cli([
        "uptrakit",
        "services",
        "list",
        "--capability",
        "software_discovery",
        "--status",
        "pending",
        "--page",
        "2",
        "--per-page",
        "50",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Services {
            command:
                ServicesCommands::List {
                    capability,
                    status,
                    page,
                    per_page,
                },
        }) => {
            assert_eq!(capability.as_deref(), Some("software_discovery"));
            assert_eq!(status.as_deref(), Some("pending"));
            assert_eq!(page, Some(2));
            assert_eq!(per_page, Some(50));
        }
        _ => panic!("expected Services List"),
    }
}

#[test]
fn services_show_parses() {
    let args = parse_cli(["uptrakit", "services", "show", SVC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Services {
            command: ServicesCommands::Show { id },
        }) => {
            assert_eq!(id, uuid(SVC_UUID));
        }
        _ => panic!("expected Services Show"),
    }
}

#[test]
fn services_approve_parses() {
    let args = parse_cli(["uptrakit", "services", "approve", SVC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Services {
            command: ServicesCommands::Approve { id },
        }) => {
            assert_eq!(id, uuid(SVC_UUID));
        }
        _ => panic!("expected Services Approve"),
    }
}

#[test]
fn services_reject_parses() {
    let args = parse_cli(["uptrakit", "services", "reject", SVC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Services {
            command: ServicesCommands::Reject { id },
        }) => {
            assert_eq!(id, uuid(SVC_UUID));
        }
        _ => panic!("expected Services Reject"),
    }
}

#[test]
fn services_remove_parses() {
    let args = parse_cli(["uptrakit", "services", "remove", SVC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Services {
            command: ServicesCommands::Remove { id },
        }) => {
            assert_eq!(id, uuid(SVC_UUID));
        }
        _ => panic!("expected Services Remove"),
    }
}

#[test]
fn services_merge_parses() {
    let args = parse_cli(["uptrakit", "services", "merge", TARGET_UUID, SOURCE_UUID])
        .expect("should parse");
    match args.command {
        Some(Commands::Services {
            command:
                ServicesCommands::Merge {
                    target_id,
                    source_id,
                },
        }) => {
            assert_eq!(target_id, uuid(TARGET_UUID));
            assert_eq!(source_id, uuid(SOURCE_UUID));
        }
        _ => panic!("expected Services Merge"),
    }
}

#[test]
fn global_options_parse_with_commands() {
    let args = parse_cli([
        "uptrakit",
        "--server",
        "https://example.com",
        "--token",
        "my-token",
        "--insecure",
        "--output",
        "json",
        "hosts",
        "list",
    ])
    .expect("should parse");
    assert_eq!(args.server.as_deref(), Some("https://example.com"));
    assert_eq!(args.token.as_deref(), Some("my-token"));
    assert!(args.insecure);
    assert_eq!(args.output, OutputFormat::Json);
}

// -- Settings tests --

#[test]
fn settings_show_parses() {
    let args = parse_cli(["uptrakit", "settings", "show"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::Show
        })
    ));
}

#[test]
fn settings_access_show_parses() {
    let args = parse_cli(["uptrakit", "settings", "access", "show"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::Access {
                command: AccessCommands::Show
            }
        })
    ));
}

#[test]
fn settings_access_update_parses() {
    let args = parse_cli([
        "uptrakit",
        "settings",
        "access",
        "update",
        "--mode",
        "invite",
        "--token",
        "my-token",
        "--require-token-for-oidc",
        "true",
        "--password-auth-enabled",
        "false",
        "--two-factor-required",
        "true",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Settings {
            command:
                SettingsCommands::Access {
                    command:
                        AccessCommands::Update {
                            mode,
                            token,
                            require_token_for_oidc,
                            password_auth_enabled,
                            two_factor_required,
                        },
                },
        }) => {
            assert_eq!(
                mode,
                uptrakit_openapi_client::types::registration::RegistrationMode::Invite
            );
            assert_eq!(token.as_deref(), Some("my-token"));
            assert_eq!(require_token_for_oidc, Some(true));
            assert_eq!(password_auth_enabled, Some(false));
            assert_eq!(two_factor_required, Some(true));
        }
        _ => panic!("expected Settings Access Update"),
    }
}

#[test]
fn settings_certificates_show_parses() {
    let args = parse_cli(["uptrakit", "settings", "certificates", "show"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::Certificates {
                command: CertificateCommands::Show
            }
        })
    ));
}

#[test]
fn settings_certificates_update_parses() {
    let args = parse_cli([
        "uptrakit",
        "settings",
        "certificates",
        "update",
        "--lifetime-hours",
        "8760",
        "--renewal-window-hours",
        "72",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Settings {
            command:
                SettingsCommands::Certificates {
                    command:
                        CertificateCommands::Update {
                            lifetime_hours,
                            renewal_window_hours,
                        },
                },
        }) => {
            assert_eq!(lifetime_hours, Some(8760));
            assert_eq!(renewal_window_hours, Some(72));
        }
        _ => panic!("expected Settings Certificates Update"),
    }
}

#[test]
fn settings_network_show_parses() {
    let args = parse_cli(["uptrakit", "settings", "network", "show"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::Network {
                command: NetworkCommands::Show
            }
        })
    ));
}

#[test]
fn settings_network_update_parses() {
    let args = parse_cli([
        "uptrakit",
        "settings",
        "network",
        "update",
        "--trusted-proxies",
        "10.0.0.0/8,172.16.0.0/12",
        "--real-ip-header",
        "X-Real-IP",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Settings {
            command:
                SettingsCommands::Network {
                    command:
                        NetworkCommands::Update {
                            trusted_proxies,
                            real_ip_header,
                            ..
                        },
                },
        }) => {
            assert_eq!(trusted_proxies.as_deref(), Some("10.0.0.0/8,172.16.0.0/12"));
            assert_eq!(real_ip_header.as_deref(), Some("X-Real-IP"));
        }
        _ => panic!("expected Settings Network Update"),
    }
}

#[test]
fn settings_rotate_ca_parses() {
    let args = parse_cli(["uptrakit", "settings", "rotate-ca"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::RotateCa
        })
    ));
}

#[test]
fn settings_renew_server_cert_parses() {
    let args = parse_cli(["uptrakit", "settings", "renew-server-cert"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::RenewServerCert
        })
    ));
}

#[test]
fn settings_oidc_list_parses() {
    let args = parse_cli(["uptrakit", "settings", "oidc", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::Oidc {
                command: OidcCommands::List
            }
        })
    ));
}

#[test]
fn settings_oidc_show_parses() {
    let args =
        parse_cli(["uptrakit", "settings", "oidc", "show", OIDC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Settings {
            command:
                SettingsCommands::Oidc {
                    command: OidcCommands::Show { id },
                },
        }) => {
            assert_eq!(id, uuid(OIDC_UUID));
        }
        _ => panic!("expected Settings Oidc Show"),
    }
}

#[test]
fn settings_oidc_create_parses() {
    let args = parse_cli([
        "uptrakit",
        "settings",
        "oidc",
        "create",
        "--name",
        "Google",
        "--slug",
        "google",
        "--issuer-url",
        "https://accounts.google.com",
        "--client-id",
        "cid-123",
        "--client-secret",
        "cs-456",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Settings {
            command:
                SettingsCommands::Oidc {
                    command:
                        OidcCommands::Create {
                            name,
                            slug,
                            issuer_url,
                            client_id,
                            client_secret,
                            ..
                        },
                },
        }) => {
            assert_eq!(name, "Google");
            assert_eq!(slug, "google");
            assert_eq!(issuer_url, "https://accounts.google.com");
            assert_eq!(client_id, "cid-123");
            assert_eq!(client_secret, "cs-456");
        }
        _ => panic!("expected Settings Oidc Create"),
    }
}

#[test]
fn settings_oidc_update_parses() {
    let args = parse_cli([
        "uptrakit",
        "settings",
        "oidc",
        "update",
        OIDC_UUID,
        "--name",
        "Google Workspace",
        "--auto-create-users",
        "false",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Settings {
            command:
                SettingsCommands::Oidc {
                    command:
                        OidcCommands::Update {
                            id,
                            name,
                            auto_create_users,
                            ..
                        },
                },
        }) => {
            assert_eq!(id, uuid(OIDC_UUID));
            assert_eq!(name.as_deref(), Some("Google Workspace"));
            assert_eq!(auto_create_users, Some(false));
        }
        _ => panic!("expected Settings Oidc Update"),
    }
}

#[test]
fn settings_oidc_delete_parses() {
    let args =
        parse_cli(["uptrakit", "settings", "oidc", "delete", OIDC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Settings {
            command:
                SettingsCommands::Oidc {
                    command: OidcCommands::Delete { id },
                },
        }) => {
            assert_eq!(id, uuid(OIDC_UUID));
        }
        _ => panic!("expected Settings Oidc Delete"),
    }
}

#[test]
fn settings_oidc_activate_parses() {
    let args =
        parse_cli(["uptrakit", "settings", "oidc", "activate", OIDC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Settings {
            command:
                SettingsCommands::Oidc {
                    command: OidcCommands::Activate { id },
                },
        }) => {
            assert_eq!(id, uuid(OIDC_UUID));
        }
        _ => panic!("expected Settings Oidc Activate"),
    }
}

#[test]
fn settings_oidc_deactivate_parses() {
    let args =
        parse_cli(["uptrakit", "settings", "oidc", "deactivate", OIDC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Settings {
            command:
                SettingsCommands::Oidc {
                    command: OidcCommands::Deactivate { id },
                },
        }) => {
            assert_eq!(id, uuid(OIDC_UUID));
        }
        _ => panic!("expected Settings Oidc Deactivate"),
    }
}

#[test]
fn settings_alerts_parses() {
    let args = parse_cli(["uptrakit", "settings", "alerts"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::Alerts
        })
    ));
}

#[test]
fn settings_nats_show_parses() {
    let args = parse_cli(["uptrakit", "settings", "nats", "show"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::Nats {
                command: NatsCommands::Show
            }
        })
    ));
}

#[test]
fn settings_nats_set_parses() {
    let args = parse_cli([
        "uptrakit",
        "settings",
        "nats",
        "set",
        "--url",
        "nats://host:4222",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Settings {
            command:
                SettingsCommands::Nats {
                    command: NatsCommands::Set { url },
                },
        }) => {
            assert_eq!(url, "nats://host:4222");
        }
        _ => panic!("expected Settings Nats Set"),
    }
}

#[test]
fn settings_nats_clear_parses() {
    let args = parse_cli(["uptrakit", "settings", "nats", "clear"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::Nats {
                command: NatsCommands::Clear
            }
        })
    ));
}

#[test]
fn settings_provider_github_show_parses() {
    let args =
        parse_cli(["uptrakit", "settings", "provider-github", "show"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::ProviderGithub {
                command: ProviderGithubCommands::Show
            }
        })
    ));
}

#[test]
fn settings_provider_github_set_parses() {
    let args = parse_cli([
        "uptrakit",
        "settings",
        "provider-github",
        "set",
        "--auth-token",
        "ghp_abc123",
        "--api-base-url",
        "https://ghe.example.com/api/v3",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Settings {
            command:
                SettingsCommands::ProviderGithub {
                    command:
                        ProviderGithubCommands::Set {
                            auth_token,
                            api_base_url,
                        },
                },
        }) => {
            assert_eq!(auth_token.as_deref(), Some("ghp_abc123"));
            assert_eq!(
                api_base_url.as_deref(),
                Some("https://ghe.example.com/api/v3")
            );
        }
        _ => panic!("expected Settings ProviderGithub Set"),
    }
}

#[test]
fn settings_provider_github_clear_parses() {
    let args =
        parse_cli(["uptrakit", "settings", "provider-github", "clear"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::ProviderGithub {
                command: ProviderGithubCommands::Clear
            }
        })
    ));
}

#[test]
fn settings_reset_data_parses() {
    let args =
        parse_cli(["uptrakit", "settings", "reset-data", "--confirm"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::ResetData { confirm: true }
        })
    ));
}

#[test]
fn settings_reset_data_without_confirm_parses() {
    let args = parse_cli(["uptrakit", "settings", "reset-data"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Settings {
            command: SettingsCommands::ResetData { confirm: false }
        })
    ));
}

#[test]
fn hosts_update_parses() {
    let args = parse_cli([
        "uptrakit",
        "hosts",
        "update",
        HOST_UUID,
        "--friendly-name",
        "My Server",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Hosts {
            command: HostsCommands::Update { id, friendly_name },
        }) => {
            assert_eq!(id, uuid(HOST_UUID));
            assert_eq!(friendly_name.as_deref(), Some("My Server"));
        }
        _ => panic!("expected Hosts Update"),
    }
}

#[test]
fn hosts_deactivate_parses() {
    let args = parse_cli(["uptrakit", "hosts", "deactivate", HOST_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Hosts {
            command: HostsCommands::Deactivate { id },
        }) => {
            assert_eq!(id, uuid(HOST_UUID));
        }
        _ => panic!("expected Hosts Deactivate"),
    }
}

#[test]
fn hosts_discover_parses() {
    let args = parse_cli(["uptrakit", "hosts", "discover", HOST_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Hosts {
            command: HostsCommands::Discover { id },
        }) => {
            assert_eq!(id, uuid(HOST_UUID));
        }
        _ => panic!("expected Hosts Discover"),
    }
}

#[test]
fn software_items_create_parses() {
    let args = parse_cli(["uptrakit", "software-items", "create", "--name", "My App"])
        .expect("should parse");
    match args.command {
        Some(Commands::SoftwareItems {
            command: SoftwareItemsCommands::Create { name, featured, .. },
        }) => {
            assert_eq!(name, "My App");
            assert!(featured.is_none());
        }
        _ => panic!("expected SoftwareItems Create"),
    }
}

#[test]
fn software_items_update_parses() {
    let args = parse_cli([
        "uptrakit",
        "software-items",
        "update",
        ITEM_UUID,
        "--name",
        "Updated App",
        "--featured",
        "false",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::SoftwareItems {
            command:
                SoftwareItemsCommands::Update {
                    id, name, featured, ..
                },
        }) => {
            assert_eq!(id, uuid(ITEM_UUID));
            assert_eq!(name.as_deref(), Some("Updated App"));
            assert_eq!(featured, Some(false));
        }
        _ => panic!("expected SoftwareItems Update"),
    }
}

#[test]
fn software_items_delete_parses() {
    let args =
        parse_cli(["uptrakit", "software-items", "delete", ITEM_UUID]).expect("should parse");
    match args.command {
        Some(Commands::SoftwareItems {
            command: SoftwareItemsCommands::Delete { id },
        }) => {
            assert_eq!(id, uuid(ITEM_UUID));
        }
        _ => panic!("expected SoftwareItems Delete"),
    }
}

#[test]
fn software_items_approve_parses() {
    let args =
        parse_cli(["uptrakit", "software-items", "approve", ITEM_UUID]).expect("should parse");
    match args.command {
        Some(Commands::SoftwareItems {
            command: SoftwareItemsCommands::Approve { id },
        }) => {
            assert_eq!(id, uuid(ITEM_UUID));
        }
        _ => panic!("expected SoftwareItems Approve"),
    }
}

#[test]
fn software_items_assign_parses() {
    let args = parse_cli([
        "uptrakit",
        "software-items",
        "assign",
        ITEM_UUID,
        "--host",
        HOST_UUID,
        "--plugin-config",
        PC_UUID,
        "--package",
        "org/app",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::SoftwareItems {
            command:
                SoftwareItemsCommands::Assign {
                    id,
                    host,
                    plugin_config,
                    package,
                },
        }) => {
            assert_eq!(id, uuid(ITEM_UUID));
            assert_eq!(host, uuid(HOST_UUID));
            assert_eq!(plugin_config, Some(uuid(PC_UUID)));
            assert_eq!(package.as_deref(), Some("org/app"));
        }
        _ => panic!("expected SoftwareItems Assign"),
    }
}

#[test]
fn software_items_unassign_parses() {
    let args = parse_cli([
        "uptrakit",
        "software-items",
        "unassign",
        ITEM_UUID,
        "--host",
        HOST_UUID,
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::SoftwareItems {
            command: SoftwareItemsCommands::Unassign { id, host, ignore },
        }) => {
            assert_eq!(id, uuid(ITEM_UUID));
            assert_eq!(host, uuid(HOST_UUID));
            assert!(!ignore);
        }
        _ => panic!("expected SoftwareItems Unassign"),
    }
}

#[test]
fn software_items_unassign_with_ignore_parses() {
    let args = parse_cli([
        "uptrakit",
        "software-items",
        "unassign",
        ITEM_UUID,
        "--host",
        HOST_UUID,
        "--ignore",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::SoftwareItems {
            command: SoftwareItemsCommands::Unassign { ignore, .. },
        }) => {
            assert!(ignore);
        }
        _ => panic!("expected SoftwareItems Unassign"),
    }
}

#[test]
fn plugin_configs_list_parses() {
    let args = parse_cli(["uptrakit", "plugin-configs", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::PluginConfigs {
            command: PluginConfigsCommands::List { .. }
        })
    ));
}

#[test]
fn plugin_configs_show_parses() {
    let args = parse_cli(["uptrakit", "plugin-configs", "show", PC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::PluginConfigs {
            command: PluginConfigsCommands::Show { id },
        }) => {
            assert_eq!(id, uuid(PC_UUID));
        }
        _ => panic!("expected PluginConfigs Show"),
    }
}

#[test]
fn plugin_configs_create_parses() {
    let args = parse_cli([
        "uptrakit",
        "plugin-configs",
        "create",
        "--name",
        "My GitHub",
        "--plugin-type",
        "releases.github",
        "--config",
        r#"{"tag_strip_prefix":"v"}"#,
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::PluginConfigs {
            command:
                PluginConfigsCommands::Create {
                    name, plugin_type, ..
                },
        }) => {
            assert_eq!(name, "My GitHub");
            assert_eq!(plugin_type, "releases.github");
        }
        _ => panic!("expected PluginConfigs Create"),
    }
}

#[test]
fn plugin_configs_delete_parses() {
    let args = parse_cli(["uptrakit", "plugin-configs", "delete", PC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::PluginConfigs {
            command: PluginConfigsCommands::Delete { id },
        }) => {
            assert_eq!(id, uuid(PC_UUID));
        }
        _ => panic!("expected PluginConfigs Delete"),
    }
}

#[test]
fn plugin_configs_discover_parses() {
    let args =
        parse_cli(["uptrakit", "plugin-configs", "discover", PC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::PluginConfigs {
            command: PluginConfigsCommands::Discover { id },
        }) => {
            assert_eq!(id, uuid(PC_UUID));
        }
        _ => panic!("expected PluginConfigs Discover"),
    }
}

#[test]
fn parse_plugin_type_settings_list() {
    let args = parse_cli(["uptrakit", "plugin-type-settings", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::PluginTypeSettings {
            command: PluginTypeSettingsCommands::List
        })
    ));
}

#[test]
fn parse_plugin_type_settings_show() {
    let args = parse_cli([
        "uptrakit",
        "plugin-type-settings",
        "show",
        "releases.github",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::PluginTypeSettings {
            command: PluginTypeSettingsCommands::Show { plugin_type },
        }) => {
            assert_eq!(plugin_type, "releases.github");
        }
        _ => panic!("expected PluginTypeSettings Show"),
    }
}

#[test]
fn parse_plugin_type_settings_set() {
    let args = parse_cli([
        "uptrakit",
        "plugin-type-settings",
        "set",
        "releases.github",
        "--config",
        r#"{"poll_interval_secs":300}"#,
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::PluginTypeSettings {
            command:
                PluginTypeSettingsCommands::Set {
                    plugin_type,
                    config,
                },
        }) => {
            assert_eq!(plugin_type, "releases.github");
            assert_eq!(config, r#"{"poll_interval_secs":300}"#);
        }
        _ => panic!("expected PluginTypeSettings Set"),
    }
}

#[test]
fn parse_plugin_type_settings_reset() {
    let args = parse_cli([
        "uptrakit",
        "plugin-type-settings",
        "reset",
        "releases.github",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::PluginTypeSettings {
            command: PluginTypeSettingsCommands::Reset { plugin_type },
        }) => {
            assert_eq!(plugin_type, "releases.github");
        }
        _ => panic!("expected PluginTypeSettings Reset"),
    }
}

#[test]
fn enrollment_tokens_list_parses() {
    let args = parse_cli(["uptrakit", "enrollment-tokens", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::EnrollmentTokens {
            command: EnrollmentTokensCommands::List {
                page: None,
                per_page: None
            }
        })
    ));
}

#[test]
fn enrollment_tokens_list_with_pagination() {
    let args = parse_cli([
        "uptrakit",
        "enrollment-tokens",
        "list",
        "--page",
        "2",
        "--per-page",
        "50",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::EnrollmentTokens {
            command: EnrollmentTokensCommands::List { page, per_page },
        }) => {
            assert_eq!(page, Some(2));
            assert_eq!(per_page, Some(50));
        }
        _ => panic!("expected EnrollmentTokens List"),
    }
}

#[test]
fn enrollment_tokens_create_parses() {
    let args = parse_cli([
        "uptrakit",
        "enrollment-tokens",
        "create",
        "--name",
        "CI Token",
        "--capabilities",
        "software_discovery,update_tracking",
        "--max-uses",
        "10",
        "--expires-in",
        "86400",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::EnrollmentTokens {
            command:
                EnrollmentTokensCommands::Create {
                    name,
                    capabilities,
                    max_uses,
                    expires_in,
                },
        }) => {
            assert_eq!(name, "CI Token");
            assert_eq!(
                capabilities.as_deref(),
                Some("software_discovery,update_tracking")
            );
            assert_eq!(max_uses, Some(10));
            assert_eq!(expires_in, Some(86400));
        }
        _ => panic!("expected EnrollmentTokens Create"),
    }
}

#[test]
fn enrollment_tokens_create_minimal() {
    let args = parse_cli([
        "uptrakit",
        "enrollment-tokens",
        "create",
        "--name",
        "Wildcard",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::EnrollmentTokens {
            command:
                EnrollmentTokensCommands::Create {
                    name,
                    capabilities,
                    max_uses,
                    expires_in,
                },
        }) => {
            assert_eq!(name, "Wildcard");
            assert!(capabilities.is_none());
            assert!(max_uses.is_none());
            assert!(expires_in.is_none());
        }
        _ => panic!("expected EnrollmentTokens Create"),
    }
}

#[test]
fn enrollment_tokens_show_parses() {
    let args = parse_cli(["uptrakit", "enrollment-tokens", "show", ET_UUID]).expect("should parse");
    match args.command {
        Some(Commands::EnrollmentTokens {
            command: EnrollmentTokensCommands::Show { id },
        }) => {
            assert_eq!(id, uuid(ET_UUID));
        }
        _ => panic!("expected EnrollmentTokens Show"),
    }
}

#[test]
fn enrollment_tokens_revoke_parses() {
    let args =
        parse_cli(["uptrakit", "enrollment-tokens", "revoke", ET_UUID]).expect("should parse");
    match args.command {
        Some(Commands::EnrollmentTokens {
            command: EnrollmentTokensCommands::Revoke { id },
        }) => {
            assert_eq!(id, uuid(ET_UUID));
        }
        _ => panic!("expected EnrollmentTokens Revoke"),
    }
}

#[test]
fn system_enrollment_tokens_list_parses() {
    let args = parse_cli(["uptrakit", "system-enrollment-tokens", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::SystemEnrollmentTokens {
            command: SystemEnrollmentTokensCommands::List {
                page: None,
                per_page: None
            }
        })
    ));
}

#[test]
fn system_enrollment_tokens_create_parses() {
    let args = parse_cli([
        "uptrakit",
        "system-enrollment-tokens",
        "create",
        "--name",
        "MQTT Bridge Token",
        "--max-uses",
        "5",
        "--expires-in",
        "86400",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::SystemEnrollmentTokens {
            command:
                SystemEnrollmentTokensCommands::Create {
                    name,
                    max_uses,
                    expires_in,
                },
        }) => {
            assert_eq!(name, "MQTT Bridge Token");
            assert_eq!(max_uses, Some(5));
            assert_eq!(expires_in, Some(86400));
        }
        _ => panic!("expected SystemEnrollmentTokens Create"),
    }
}

#[test]
fn system_enrollment_tokens_create_minimal() {
    let args = parse_cli([
        "uptrakit",
        "system-enrollment-tokens",
        "create",
        "--name",
        "Unlimited",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::SystemEnrollmentTokens {
            command:
                SystemEnrollmentTokensCommands::Create {
                    name,
                    max_uses,
                    expires_in,
                },
        }) => {
            assert_eq!(name, "Unlimited");
            assert!(max_uses.is_none());
            assert!(expires_in.is_none());
        }
        _ => panic!("expected SystemEnrollmentTokens Create"),
    }
}

#[test]
fn system_enrollment_tokens_show_parses() {
    let args = parse_cli(["uptrakit", "system-enrollment-tokens", "show", SYS_ET_UUID])
        .expect("should parse");
    match args.command {
        Some(Commands::SystemEnrollmentTokens {
            command: SystemEnrollmentTokensCommands::Show { id },
        }) => {
            assert_eq!(id, uuid(SYS_ET_UUID));
        }
        _ => panic!("expected SystemEnrollmentTokens Show"),
    }
}

#[test]
fn system_enrollment_tokens_revoke_parses() {
    let args = parse_cli([
        "uptrakit",
        "system-enrollment-tokens",
        "revoke",
        SYS_ET_UUID,
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::SystemEnrollmentTokens {
            command: SystemEnrollmentTokensCommands::Revoke { id },
        }) => {
            assert_eq!(id, uuid(SYS_ET_UUID));
        }
        _ => panic!("expected SystemEnrollmentTokens Revoke"),
    }
}

#[test]
fn autodiscovery_ignores_list_parses() {
    let args = parse_cli(["uptrakit", "autodiscovery", "ignores", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Autodiscovery {
            command: AutodiscoveryCommands::Ignores {
                command: IgnoresCommands::List { .. }
            }
        })
    ));
}

#[test]
fn autodiscovery_ignores_create_parses() {
    let args = parse_cli([
        "uptrakit",
        "autodiscovery",
        "ignores",
        "create",
        "--name",
        "FreshRSS",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Autodiscovery {
            command:
                AutodiscoveryCommands::Ignores {
                    command: IgnoresCommands::Create { name },
                },
        }) => {
            assert_eq!(name, "FreshRSS");
        }
        _ => panic!("expected Autodiscovery Ignores Create"),
    }
}

#[test]
fn autodiscovery_ignores_delete_parses() {
    let args = parse_cli([
        "uptrakit",
        "autodiscovery",
        "ignores",
        "delete",
        IGNORE_UUID,
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Autodiscovery {
            command:
                AutodiscoveryCommands::Ignores {
                    command: IgnoresCommands::Delete { id },
                },
        }) => {
            assert_eq!(id, uuid(IGNORE_UUID));
        }
        _ => panic!("expected Autodiscovery Ignores Delete"),
    }
}

#[test]
fn settings_registration_update_rejects_invalid_mode() {
    let result = parse_cli([
        "uptrakit",
        "settings",
        "registration",
        "update",
        "--mode",
        "invalid",
    ]);
    assert!(result.is_err());
}

#[test]
fn rejects_invalid_uuid_for_id_arguments() {
    let result = parse_cli(["uptrakit", "hosts", "show", "not-a-uuid"]);
    assert!(result.is_err());
}

#[test]
fn global_timeout_parses() {
    let args = parse_cli(["uptrakit", "--timeout", "60", "hosts", "list"]).expect("should parse");
    assert_eq!(args.timeout, Some(60));
}

#[test]
fn global_timeout_defaults_to_none() {
    let args = parse_cli(["uptrakit", "hosts", "list"]).expect("should parse");
    assert!(args.timeout.is_none());
}

// -- Users commands --

#[test]
fn users_list_parses() {
    let args = parse_cli(["uptrakit", "users", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Users {
            command: UsersCommands::List
        })
    ));
}

#[test]
fn users_show_parses() {
    let args = parse_cli(["uptrakit", "users", "show", SVC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Users {
            command: UsersCommands::Show { id },
        }) => assert_eq!(id, uuid(SVC_UUID)),
        _ => panic!("expected Users Show"),
    }
}

#[test]
fn users_set_roles_parses() {
    let args = parse_cli([
        "uptrakit",
        "users",
        "set-roles",
        SVC_UUID,
        HOST_UUID,
        ITEM_UUID,
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Users {
            command:
                UsersCommands::SetRoles {
                    id,
                    role_ids,
                    names,
                },
        }) => {
            assert_eq!(id, uuid(SVC_UUID));
            assert_eq!(role_ids.len(), 2);
            assert_eq!(role_ids[0], uuid(HOST_UUID));
            assert_eq!(role_ids[1], uuid(ITEM_UUID));
            assert!(names.is_none());
        }
        _ => panic!("expected Users SetRoles"),
    }
}

#[test]
fn users_set_roles_parses_uuid_form() {
    let args =
        parse_cli(["uptrakit", "users", "set-roles", SVC_UUID, SVC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Users {
            command: UsersCommands::SetRoles {
                role_ids, names, ..
            },
        }) => {
            assert_eq!(role_ids.len(), 1);
            assert!(names.is_none());
        }
        _ => panic!("wrong command"),
    }
}

#[test]
fn users_set_roles_parses_names_form() {
    let args = parse_cli([
        "uptrakit",
        "users",
        "set-roles",
        SVC_UUID,
        "--names",
        "viewer,operator",
    ])
    .expect("should parse");
    match args.command {
        Some(Commands::Users {
            command: UsersCommands::SetRoles {
                role_ids, names, ..
            },
        }) => {
            assert!(role_ids.is_empty());
            assert_eq!(
                names.as_deref(),
                Some(&["viewer".to_string(), "operator".to_string()][..])
            );
        }
        _ => panic!("wrong command"),
    }
}

#[test]
fn users_set_roles_rejects_neither_form() {
    // Sibling idiom: assert!(…is_err()), not expect_err.
    assert!(
        parse_cli(["uptrakit", "users", "set-roles", SVC_UUID]).is_err(),
        "the roles_input group is required"
    );
}

#[test]
fn users_set_roles_rejects_both_forms() {
    assert!(
        parse_cli([
            "uptrakit",
            "users",
            "set-roles",
            SVC_UUID,
            SVC_UUID,
            "--names",
            "viewer",
        ])
        .is_err(),
        "the two forms conflict"
    );
}

#[test]
fn users_activate_parses() {
    let args = parse_cli(["uptrakit", "users", "activate", SVC_UUID]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Users {
            command: UsersCommands::Activate { .. }
        })
    ));
}

#[test]
fn users_deactivate_parses() {
    let args = parse_cli(["uptrakit", "users", "deactivate", SVC_UUID]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Users {
            command: UsersCommands::Deactivate { .. }
        })
    ));
}

// -- Roles commands --

#[test]
fn roles_list_parses() {
    let args = parse_cli(["uptrakit", "roles", "list"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Roles {
            command: RolesCommands::List
        })
    ));
}

#[test]
fn roles_show_parses() {
    let args = parse_cli(["uptrakit", "roles", "show", SVC_UUID]).expect("should parse");
    match args.command {
        Some(Commands::Roles {
            command: RolesCommands::Show { id },
        }) => assert_eq!(id, uuid(SVC_UUID)),
        _ => panic!("expected Roles Show"),
    }
}

// -- auth login --tofu tests --

#[test]
fn auth_login_tofu_bare_parses() {
    let args = parse_cli(["uptrakit", "auth", "login", "--tofu"]).expect("should parse");
    match args.command {
        Some(Commands::Auth {
            command: AuthCommands::Login { tofu },
        }) => {
            assert!(tofu.is_some());
            assert_eq!(tofu.as_deref(), Some(""));
        }
        _ => panic!("expected Auth Login"),
    }
}

#[test]
fn auth_login_tofu_with_fingerprint_parses() {
    let fp = "a".repeat(64);
    let args =
        parse_cli(["uptrakit", "auth", "login", &format!("--tofu={fp}")]).expect("should parse");
    match args.command {
        Some(Commands::Auth {
            command: AuthCommands::Login { tofu },
        }) => {
            assert_eq!(tofu.as_deref(), Some(fp.as_str()));
        }
        _ => panic!("expected Auth Login"),
    }
}

#[test]
fn auth_login_without_tofu_parses() {
    let args = parse_cli(["uptrakit", "auth", "login"]).expect("should parse");
    match args.command {
        Some(Commands::Auth {
            command: AuthCommands::Login { tofu },
        }) => {
            assert!(tofu.is_none());
        }
        _ => panic!("expected Auth Login"),
    }
}

#[test]
fn auth_login_insecure_and_tofu_together_are_rejected() {
    // --insecure + --tofu mutual exclusion is enforced at runtime in dispatch
    // (clap-level enforcement is not possible because --insecure is a global flag
    // at the Cli level while --tofu lives inside a nested subcommand).
    let args = parse_cli(["uptrakit", "--insecure", "auth", "login", "--tofu"])
        .expect("clap accepts both flags — runtime dispatch rejects them");
    let insecure = args.insecure;
    assert!(insecure, "insecure flag should be set");
    match args.command {
        Some(Commands::Auth {
            command: AuthCommands::Login { tofu },
        }) => {
            assert!(tofu.is_some(), "tofu flag should be present");
        }
        _ => panic!("expected Auth Login"),
    }
}

// -- auth ca subcommand tests --

#[test]
fn auth_ca_trust_bare_parses() {
    let args = parse_cli(["uptrakit", "auth", "ca", "trust"]).expect("should parse");
    match args.command {
        Some(Commands::Auth {
            command:
                AuthCommands::Ca {
                    command: CaCommands::Trust { tofu },
                },
        }) => {
            assert!(tofu.is_none());
        }
        _ => panic!("expected Auth Ca Trust"),
    }
}

#[test]
fn auth_ca_trust_with_tofu_parses() {
    let fp = "a".repeat(64);
    let args = parse_cli(["uptrakit", "auth", "ca", "trust", &format!("--tofu={fp}")])
        .expect("should parse");
    match args.command {
        Some(Commands::Auth {
            command:
                AuthCommands::Ca {
                    command: CaCommands::Trust { tofu },
                },
        }) => {
            assert_eq!(tofu.as_deref(), Some(fp.as_str()));
        }
        _ => panic!("expected Auth Ca Trust"),
    }
}

#[test]
fn auth_ca_status_parses() {
    let args = parse_cli(["uptrakit", "auth", "ca", "status"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Auth {
            command: AuthCommands::Ca {
                command: CaCommands::Status
            }
        })
    ));
}

#[test]
fn auth_ca_forget_parses() {
    let args = parse_cli(["uptrakit", "auth", "ca", "forget"]).expect("should parse");
    assert!(matches!(
        args.command,
        Some(Commands::Auth {
            command: AuthCommands::Ca {
                command: CaCommands::Forget
            }
        })
    ));
}

// -- global --profile flag + ArgOrigin provenance ---------------------------
//
// These probe real clap parsing through the actual `Cli` -> `Commands` ->
// sub-enum nesting via `Cli::command().get_matches_from(...)`, never
// `Command::debug_assert()` — the latter proves nothing about runtime
// `ValueSource` behavior.
//
// `UPTRAKIT_PROFILE` (like the other `env = ...` globals) is global process
// state, and `cargo test` runs tests as parallel threads within one process.
// Mutating it via `std::env::set_var` concurrently with any clap parse that
// reads it is exactly the getenv/setenv data race Rust 2024 made `set_var`
// `unsafe` to flag — undefined behavior. To make the env-var cases sound,
// EVERY environment-reading clap parse in this binary goes through
// [`parse_cli`] / [`matches_from`], which take a shared read lock on
// [`ENV_LOCK`]; [`with_profile_env`] takes the exclusive write lock across
// its whole set -> parse -> restore window. Concurrent reads are not UB, so
// the read lock never serializes ordinary parses against each other — only
// against an in-flight env mutation.

/// Guards `UPTRAKIT_PROFILE` mutation against every environment-reading clap
/// parse in this test binary. Parses take the read lock; the sole mutator,
/// [`with_profile_env`], takes the write lock.
static ENV_LOCK: parking_lot::RwLock<()> = parking_lot::RwLock::new(());

/// Parse `Cli` under a shared read lock, so a parse can never observe a
/// half-updated environment mid-mutation by [`with_profile_env`].
fn parse_cli<I, T>(args: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let _guard = ENV_LOCK.read();
    Cli::try_parse_from(args)
}

/// Top-level `ArgMatches` under a shared read lock (see [`parse_cli`]).
fn matches_from(args: &[&str]) -> clap::ArgMatches {
    let _guard = ENV_LOCK.read();
    Cli::command().get_matches_from(args)
}

/// Top-level `ArgMatches` WITHOUT taking [`ENV_LOCK`]. Only for callers that
/// already hold the exclusive write lock — i.e. code running inside
/// [`with_profile_env`]'s closure — where re-taking the non-reentrant lock
/// would deadlock.
fn matches_from_env_held(args: &[&str]) -> clap::ArgMatches {
    Cli::command().get_matches_from(args)
}

/// Run `f` with `UPTRAKIT_PROFILE` set to `value` (`None` removes it) for the
/// duration of the call, restoring whatever value was present beforehand.
/// Holds [`ENV_LOCK`]'s exclusive write lock across the whole
/// set -> `f` -> restore window, so no environment-reading parse (all of
/// which take the read lock via [`parse_cli`] / [`matches_from`]) runs
/// concurrently with the mutation. Parses INSIDE `f` must use the raw
/// [`matches_from_env_held`] / `Cli::try_parse_from` variants — [`ENV_LOCK`]
/// is not reentrant.
fn with_profile_env<T>(value: Option<&str>, f: impl FnOnce() -> T) -> T {
    const VAR: &str = "UPTRAKIT_PROFILE";
    let _guard = ENV_LOCK.write();
    let prev = std::env::var(VAR).ok();

    match value {
        // SAFETY: `ENV_LOCK`'s write lock is held for this whole function and
        // every environment-reading parse in this binary takes its read lock,
        // so no other thread reads or writes the environment concurrently
        // with this mutation.
        Some(v) => unsafe { std::env::set_var(VAR, v) },
        // SAFETY: see above.
        None => unsafe { std::env::remove_var(VAR) },
    }

    let result = f();

    match prev {
        // SAFETY: see above.
        Some(v) => unsafe { std::env::set_var(VAR, v) },
        // SAFETY: see above.
        None => unsafe { std::env::remove_var(VAR) },
    }

    result
}

#[test]
fn origin_server_flag_when_given() {
    let m = matches_from(&["uptrakit", "--server", "https://x", "hosts", "list"]);
    assert_eq!(arg_origin(&m, "server"), commands::ArgOrigin::Flag);
}

#[test]
fn origin_server_absent_when_not_given() {
    let m = matches_from(&["uptrakit", "hosts", "list"]);
    assert_eq!(arg_origin(&m, "server"), commands::ArgOrigin::Absent);
}

#[test]
fn origin_token_flag_when_given() {
    let m = matches_from(&["uptrakit", "--token", "abc", "hosts", "list"]);
    assert_eq!(arg_origin(&m, "token"), commands::ArgOrigin::Flag);
}

#[test]
fn origin_token_absent_when_not_given() {
    let m = matches_from(&["uptrakit", "hosts", "list"]);
    assert_eq!(arg_origin(&m, "token"), commands::ArgOrigin::Absent);
}

#[test]
fn origin_profile_flag_pre_subcommand() {
    let m = matches_from(&["uptrakit", "--profile", "prod", "hosts", "list"]);
    assert_eq!(arg_origin(&m, "profile"), commands::ArgOrigin::Flag);
    let cli = Cli::from_arg_matches(&m).expect("parses");
    assert_eq!(cli.profile.as_deref(), Some("prod"));
}

#[test]
fn origin_profile_flag_post_subcommand() {
    // Known clap footgun: a `global = true` arg given AFTER the subcommand
    // must still surface `Flag` on the retained TOP-LEVEL `ArgMatches` —
    // exactly the shape `uptrakit auth login --profile prod` uses.
    let m = matches_from(&["uptrakit", "auth", "login", "--profile", "prod"]);
    assert_eq!(arg_origin(&m, "profile"), commands::ArgOrigin::Flag);
    let cli = Cli::from_arg_matches(&m).expect("parses");
    assert_eq!(cli.profile.as_deref(), Some("prod"));
    assert!(matches!(
        cli.command,
        Some(Commands::Auth {
            command: AuthCommands::Login { .. }
        })
    ));
}

#[test]
fn origin_profile_absent_when_not_given() {
    let m = matches_from(&["uptrakit", "auth", "login"]);
    assert_eq!(arg_origin(&m, "profile"), commands::ArgOrigin::Absent);
    assert_eq!(arg_origin(&m, "server"), commands::ArgOrigin::Absent);
    assert_eq!(arg_origin(&m, "token"), commands::ArgOrigin::Absent);
}

#[test]
fn origin_profile_env_when_exported() {
    with_profile_env(Some("prod"), || {
        let m = matches_from_env_held(&["uptrakit", "hosts", "list"]);
        assert_eq!(arg_origin(&m, "profile"), commands::ArgOrigin::Env);
        let cli = Cli::from_arg_matches(&m).expect("parses");
        assert_eq!(cli.profile.as_deref(), Some("prod"));
    });
}

#[test]
fn origin_profile_empty_env_is_env_not_absent() {
    // clap treats an exported empty string as present, not absent.
    with_profile_env(Some(""), || {
        let m = matches_from_env_held(&["uptrakit", "hosts", "list"]);
        assert_eq!(arg_origin(&m, "profile"), commands::ArgOrigin::Env);
        let cli = Cli::from_arg_matches(&m).expect("parses");
        assert_eq!(cli.profile.as_deref(), Some(""));
    });
}

#[test]
fn origin_profile_flag_wins_over_env_source() {
    with_profile_env(Some("from-env"), || {
        let m = matches_from_env_held(&["uptrakit", "--profile", "from-flag", "hosts", "list"]);
        assert_eq!(arg_origin(&m, "profile"), commands::ArgOrigin::Flag);
        let cli = Cli::from_arg_matches(&m).expect("parses");
        assert_eq!(cli.profile.as_deref(), Some("from-flag"));
    });
}

#[test]
fn origin_profile_malformed_env_does_not_fail_clap_parsing() {
    // Whitespace is invalid for `ProfileName`, but clap parse-time never
    // runs `ProfileName::from_str` — validation is deferred to
    // `profile::parse_profile_selection` at consumption sites, so a
    // malformed exported value must still parse successfully here.
    with_profile_env(Some("has whitespace"), || {
        // Raw parse: this runs inside `with_profile_env`, which already holds
        // `ENV_LOCK`'s write lock; `parse_cli` would re-take the read lock and
        // deadlock the non-reentrant lock.
        let cli = Cli::try_parse_from(["uptrakit", "hosts", "list"])
            .expect("malformed env value must not fail clap parsing");
        assert_eq!(cli.profile.as_deref(), Some("has whitespace"));
    });
}

#[test]
fn origin_unrelated_globals_unaffected_by_profile_env() {
    with_profile_env(Some("prod"), || {
        let m = matches_from_env_held(&["uptrakit", "--server", "https://x", "hosts", "list"]);
        assert_eq!(arg_origin(&m, "server"), commands::ArgOrigin::Flag);
        assert_eq!(arg_origin(&m, "token"), commands::ArgOrigin::Absent);
        assert_eq!(arg_origin(&m, "profile"), commands::ArgOrigin::Env);
    });
}

#[test]
fn auth_switch_keeps_pre_subcommand_global_profile_separate() {
    let m = matches_from(&["uptrakit", "--profile", "a", "auth", "switch", "b"]);
    assert_eq!(arg_origin(&m, "profile"), commands::ArgOrigin::Flag);
    let cli = Cli::from_arg_matches(&m).expect("parses");
    assert_eq!(cli.profile.as_deref(), Some("a"));
    match cli.command {
        Some(Commands::Auth {
            command: AuthCommands::Switch { name },
        }) => assert_eq!(name.as_str(), "b"),
        other => panic!("expected auth switch, got {other:?}"),
    }
}

#[test]
fn auth_switch_keeps_post_subcommand_global_profile_separate() {
    let m = matches_from(&["uptrakit", "auth", "switch", "b", "--profile", "a"]);
    assert_eq!(arg_origin(&m, "profile"), commands::ArgOrigin::Flag);
    let cli = Cli::from_arg_matches(&m).expect("parses");
    assert_eq!(cli.profile.as_deref(), Some("a"));
    match cli.command {
        Some(Commands::Auth {
            command: AuthCommands::Switch { name },
        }) => assert_eq!(name.as_str(), "b"),
        other => panic!("expected auth switch, got {other:?}"),
    }
}

#[test]
fn auth_remove_keeps_pre_subcommand_global_profile_separate() {
    let m = matches_from(&["uptrakit", "--profile", "a", "auth", "remove", "b"]);
    assert_eq!(arg_origin(&m, "profile"), commands::ArgOrigin::Flag);
    let cli = Cli::from_arg_matches(&m).expect("parses");
    assert_eq!(cli.profile.as_deref(), Some("a"));
    match cli.command {
        Some(Commands::Auth {
            command: AuthCommands::Remove { name },
        }) => assert_eq!(name.as_str(), "b"),
        other => panic!("expected auth remove, got {other:?}"),
    }
}

#[test]
fn auth_remove_keeps_post_subcommand_global_profile_separate() {
    let m = matches_from(&["uptrakit", "auth", "remove", "b", "--profile", "a"]);
    assert_eq!(arg_origin(&m, "profile"), commands::ArgOrigin::Flag);
    let cli = Cli::from_arg_matches(&m).expect("parses");
    assert_eq!(cli.profile.as_deref(), Some("a"));
    match cli.command {
        Some(Commands::Auth {
            command: AuthCommands::Remove { name },
        }) => assert_eq!(name.as_str(), "b"),
        other => panic!("expected auth remove, got {other:?}"),
    }
}

#[test]
fn auth_list_parses() {
    let m = matches_from(&["uptrakit", "auth", "list"]);
    let cli = Cli::from_arg_matches(&m).expect("parses");
    assert!(matches!(
        cli.command,
        Some(Commands::Auth {
            command: AuthCommands::List
        })
    ));
}
