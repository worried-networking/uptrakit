//! Database data migration — `uptrakit-controller db-migrate`.
//!
//! Reads all rows from a source database and bulk-inserts them into a target
//! database. The target schema is created via the normal `run_migrations` path
//! before any data is written.
//!
//! See [`run`] for the top-level entry point.

mod error;
mod tables;

pub(crate) use error::DbMigrateError;
use error::Result;

use std::io::Write as _;
use std::path::Path;
use std::time::Instant;

use rootcause::prelude::*;
use sea_orm::{EntityTrait, PaginatorTrait};

use crate::cli::{Args, DbMigrateArgs};

/// Run the `db-migrate` subcommand.
///
/// This function:
/// 1. Initializes the master encryption key (same as `serve` mode).
/// 2. Connects to `source_db` and `target_db`.
///    Then verifies the master key and checks the source users table for
///    canonical-email collisions, before any target write.
/// 3. Runs schema migrations on the target.
/// 4. Checks that the target has no user data (unless `--force`).
/// 5. Prompts for confirmation (unless `--yes`).
/// 6. Deletes all seeded rows from the target.
/// 7. Copies every application table from source to target.
/// 8. Verifies row counts match on both sides.
/// 9. Prints a summary.
pub(crate) async fn run(args: &Args, migrate_args: &DbMigrateArgs) -> Result<()> {
    let started = Instant::now();

    // ── 1. Master key ────────────────────────────────────────────────────────
    crate::boot::init::init_master_key(args.master_key_from.as_deref())
        .map_err(|e| report!(DbMigrateError::Connection(format!("master key: {e}"))))?;

    // ── 2. Connect ───────────────────────────────────────────────────────────
    let src_url = &migrate_args.source_db;
    let dst_url = &migrate_args.target_db;

    // Validate URL schemes against enabled features before attempting connection.
    validate_url(src_url)
        .map_err(|e| report!(DbMigrateError::Connection(format!("source URL: {e}"))))?;
    validate_url(dst_url)
        .map_err(|e| report!(DbMigrateError::Connection(format!("target URL: {e}"))))?;

    eprintln!(
        "Connecting to source:  {}",
        crate::db::sanitize_url(src_url)
    );
    let src = crate::db::connect(&crate::db::DbConfig {
        url: src_url.to_string(),
        max_connections: crate::db::DEFAULT_MAX_CONNECTIONS,
    })
    .await
    .map_err(|e| report!(DbMigrateError::Connection(format!("source: {e}"))))?;

    eprintln!(
        "Connecting to target:  {}",
        crate::db::sanitize_url(dst_url)
    );
    let dst = crate::db::connect(&crate::db::DbConfig {
        url: dst_url.to_string(),
        max_connections: crate::db::DEFAULT_MAX_CONNECTIONS,
    })
    .await
    .map_err(|e| report!(DbMigrateError::Connection(format!("target: {e}"))))?;

    // ── 2b. Crypto read-init (read-enabling subset of boot's verify_and_migrate) ──
    // Verify the operator's master key can decrypt what is being migrated,
    // then enable ENC:v2/v3 entity reads. Deliberately NOT reencrypt_to_v3 —
    // it writes, and the source must stay untouched (recovery model).
    // Runs before clean_all so a wrong-key run rejects upfront while the target
    // is still intact.
    crate::boot::init::verify_master_key(&src)
        .await
        .map_err(|e| {
            report!(DbMigrateError::Connection(format!(
                "master key verify: {e}"
            )))
        })?;
    crate::reencrypt::register_column_aad_mappings();
    crate::boot::init::init_data_key_ring(&src)
        .await
        .map_err(|e| report!(DbMigrateError::Connection(format!("data key ring: {e}"))))?;

    // ── 2c + 3. Source email collision pre-check, then target schema ─────────
    precheck_then_migrate_target(&src, &dst).await?;

    // ── 4. Safety check ──────────────────────────────────────────────────────
    let user_count = uptrakit_shared_db::entity::prelude::User::find()
        .count(&dst)
        .await
        .map_err(|e| {
            report!(DbMigrateError::Connection(format!(
                "counting target users: {e}"
            )))
        })?;

    if user_count > 0 && !migrate_args.force {
        bail!(DbMigrateError::TargetNotEmpty);
    }

    // ── 5. Confirmation prompt ───────────────────────────────────────────────
    if !migrate_args.yes {
        eprintln!();
        eprintln!("WARNING: This will ERASE ALL DATA in the target database and replace it");
        eprintln!("with data from the source database.");
        eprintln!();
        eprintln!("  Source: {}", crate::db::sanitize_url(src_url));
        eprintln!("  Target: {}", crate::db::sanitize_url(dst_url));
        eprintln!();
        eprint!("Type \"yes\" to continue: ");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort flush before reading user input; failure here cannot be acted on and the read_line below still proceeds"
        )]
        let _ = std::io::stderr().flush();

        let mut line = String::new();
        std::io::stdin().read_line(&mut line).map_err(|e| {
            report!(DbMigrateError::Connection(format!(
                "reading confirmation: {e}"
            )))
        })?;

        if line.trim() != "yes" {
            bail!(DbMigrateError::MigrationAborted);
        }
    }

    // ── 6. Clean target ──────────────────────────────────────────────────────
    eprintln!("Cleaning target database…");
    tables::clean_all(&dst).await?;

    // ── 7. Copy tables ───────────────────────────────────────────────────────
    eprintln!("Copying tables…");
    let total_rows = tables::copy_all(&src, &dst, migrate_args.batch_size).await?;

    // ── 8. Verify ────────────────────────────────────────────────────────────
    eprintln!("Verifying row counts…");
    let verified = tables::verify_all(&src, &dst).await?;

    // Sanity-check: copy_all and verify_all should agree on totals.
    debug_assert_eq!(
        total_rows, verified,
        "copy total ({total_rows}) and verify total ({verified}) disagree"
    );

    // ── 9. Summary ───────────────────────────────────────────────────────────
    let elapsed = started.elapsed();
    eprintln!();
    eprintln!("Migration complete.");
    eprintln!("  Rows migrated : {total_rows}");
    eprintln!("  Elapsed       : {elapsed:.1?}");

    Ok(())
}

/// Check the source for canonical-email collisions, then migrate the target
/// schema.
///
/// The pre-check runs before ANY target write. Step 3 migrates the target and
/// step 6 erases it, so a colliding source must abort while the target is
/// still intact.
async fn precheck_then_migrate_target(
    src: &sea_orm::DatabaseConnection,
    dst: &sea_orm::DatabaseConnection,
) -> Result<()> {
    eprintln!("Checking source user emails for canonical collisions…");
    tables::precheck_source(src, dst).await?;

    eprintln!("Running schema migrations on target…");
    crate::migration::run_migrations(dst)
        .await
        .map_err(|e| report!(DbMigrateError::TargetMigration(e.to_string())))?;
    Ok(())
}

/// Validate that the URL scheme is supported by enabled features.
fn validate_url(url: &str) -> std::result::Result<(), String> {
    crate::db::DbConfig::from_args(
        Some(url.to_owned()),
        Path::new("/"),
        crate::db::DEFAULT_MAX_CONNECTIONS,
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::let_underscore_must_use,
        reason = "test code: discarding `init_master_key` return is idiomatic — it is a no-op on subsequent calls"
    )]

    use crate::cli::{Args, ControllerCommand};
    use clap::Parser;

    #[test]
    fn db_migrate_args_parse() {
        let args = Args::try_parse_from([
            "uptrakit-controller",
            "db-migrate",
            "--source-db",
            "sqlite::memory:",
            "--target-db",
            "sqlite::memory:",
        ])
        .expect("should parse db-migrate subcommand");

        let Some(ControllerCommand::DbMigrate(ref db_args)) = args.command else {
            panic!("expected DbMigrate command, got {:?}", args.command);
        };
        assert_eq!(db_args.source_db, "sqlite::memory:");
        assert_eq!(db_args.target_db, "sqlite::memory:");
        assert_eq!(db_args.batch_size, 500);
        assert!(!db_args.force);
        assert!(!db_args.yes);
    }

    /// Integration test: migrate all seeded rows from one in-memory SQLite
    /// database to another and verify that row counts match exactly.
    #[tokio::test]
    async fn migrate_sqlite_to_sqlite_roundtrip() {
        use sea_orm::{ConnectOptions, Database};

        // Set up source DB: run migrations so we get the seeded rows
        // (1 tenant, seeded roles, access grants, scheduled tasks).
        let src = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("source db");
            crate::migration::run_migrations(&db)
                .await
                .expect("source migrations");
            db
        };

        // Set up target DB: run migrations to create the schema (which also
        // inserts seed data), then clean it so we start with a blank slate.
        let dst = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("target db");
            crate::migration::run_migrations(&db)
                .await
                .expect("target migrations");
            db
        };

        // Wipe the seeded rows from the target so `copy_all` starts clean.
        super::tables::clean_all(&dst).await.expect("clean_all");

        // Copy every table from source to target.
        let copied = super::tables::copy_all(&src, &dst, 500)
            .await
            .expect("copy_all");

        // Verify row counts agree on both sides.
        let verified = super::tables::verify_all(&src, &dst)
            .await
            .expect("verify_all");

        assert_eq!(
            copied, verified,
            "copy_all and verify_all must agree on the total row count"
        );
        assert!(
            copied > 0,
            "at least the migration-seeded rows should have been migrated"
        );
    }

    /// Roundtrip for the tables added by the 2026-07 coverage fix, pinning:
    /// FK-safe insert order actually works (not just names listed), and
    /// `user_totp.secret` is decryptable at the destination (verify() is
    /// count-only by design and cannot catch ciphertext problems; copy moves
    /// ciphertext bytes verbatim under the same master key).
    ///
    /// Master-key note: `init_master_key` is set-once per process; whichever
    /// test initializes it first wins and `let _ =` swallows the
    /// already-initialized error. The assertion is self-consistent under any
    /// winner: encrypt and expose both use the live process-global key.
    #[tokio::test]
    async fn migrate_roundtrip_preserves_sensitive_tables() {
        use sea_orm::{ActiveModelTrait, ConnectOptions, Database, EntityTrait, Set};
        use time::OffsetDateTime;
        use uptrakit_shared_db::entity::prelude::Tenant;
        use uptrakit_shared_db::entity::{
            oauth_authorization_code, oauth_authorization_request, oauth_client, oauth_consent,
            oauth_refresh_token, service, service_merge_redirect, user, user_recovery_code,
            user_totp,
        };
        use uuid::Uuid;

        let _ = uptrakit_crypto::init_master_key(zeroize::Zeroizing::new([0x42u8; 32]));
        // AAD registry: required for the destination read of user_totp.secret.
        // Idempotent across tests — warns on already-initialized, never errors.
        crate::reencrypt::register_column_aad_mappings();

        let src = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("source db");
            crate::migration::run_migrations(&db)
                .await
                .expect("source migrations");
            db
        };
        let now = OffsetDateTime::now_utc();

        let tenant_id = Tenant::find()
            .one(&src)
            .await
            .expect("query tenant")
            .expect("migrations seed a tenant")
            .id;

        let user_id = Uuid::now_v7();
        user::ActiveModel {
            id: Set(user_id),
            email: Set("mfa-user@example.com".parse().expect("valid test email")),
            first_name: Set("Mfa".to_string()),
            last_name: Set("User".to_string()),
            password_hash: Set(None),
            is_active: Set(true),
            deactivated_at: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&src)
        .await
        .expect("insert user");

        let totp_secret = "JBSWY3DPEHPK3PXP";
        user_totp::ActiveModel {
            id: Set(Uuid::now_v7()),
            user_id: Set(user_id),
            secret: Set(uptrakit_crypto::EncryptedString::new(
                totp_secret.to_string(),
                "uptrakit:user_totp:secret",
            )
            .expect("encrypt totp secret")),
            is_active: Set(true),
            enrolled_at: Set(Some(now)),
            last_used_step: Set(None),
            created_at: Set(now),
        }
        .insert(&src)
        .await
        .expect("insert user_totp");

        user_recovery_code::ActiveModel {
            id: Set(Uuid::now_v7()),
            user_id: Set(user_id),
            code_hash: Set("argon2-hash-placeholder".to_string()),
            created_at: Set(now),
            used_at: Set(None),
        }
        .insert(&src)
        .await
        .expect("insert user_recovery_code");

        let client_id = "test-client".to_string();
        oauth_client::ActiveModel {
            id: Set(client_id.clone()),
            client_name: Set("Test Client".to_string()),
            client_uri: Set(None),
            logo_uri: Set(None),
            redirect_uris: Set("[]".to_string()),
            default_scope: Set("mcp:read".to_string()),
            grant_types: Set("[\"authorization_code\"]".to_string()),
            response_types: Set("[\"code\"]".to_string()),
            token_endpoint_auth_method: Set("none".to_string()),
            client_secret_hash: Set(None),
            registration_access_token_hash: Set(None),
            created_via: Set("dcr".to_string()),
            created_at: Set(now),
            last_used_at: Set(None),
            revoked_at: Set(None),
            metadata_cached_at: Set(None),
            metadata_etag: Set(None),
            metadata_content_hash: Set(None),
            metadata_raw: Set(None),
            metadata_parse_error: Set(None),
            metadata_parse_error_at: Set(None),
            trusted_at: Set(None),
        }
        .insert(&src)
        .await
        .expect("insert oauth_client");

        let consent_id = Uuid::now_v7();
        oauth_consent::ActiveModel {
            id: Set(consent_id),
            user_id: Set(user_id),
            client_id: Set(client_id.clone()),
            scopes: Set("mcp:read".to_string()),
            cimd_content_hash_at_grant: Set(None),
            revalidation_required_at: Set(None),
            granted_at: Set(now),
            revoked_at: Set(None),
        }
        .insert(&src)
        .await
        .expect("insert oauth_consent");

        let request_id = Uuid::now_v7();
        oauth_authorization_request::ActiveModel {
            request_id: Set(request_id),
            client_id: Set(client_id.clone()),
            user_id: Set(user_id),
            redirect_uri: Set("https://client.example/cb".to_string()),
            scope: Set("mcp:read".to_string()),
            state: Set("state-placeholder".to_string()),
            code_challenge: Set("challenge-placeholder".to_string()),
            code_challenge_method: Set("S256".to_string()),
            resource: Set(String::new()),
            created_at: Set(now),
            expires_at: Set(now + time::Duration::minutes(10)),
            consumed_at: Set(None),
        }
        .insert(&src)
        .await
        .expect("insert oauth_authorization_request");

        oauth_authorization_code::ActiveModel {
            id: Set(Uuid::now_v7()),
            code_hash: Set("code-hash-placeholder".to_string()),
            request_id: Set(request_id),
            client_id: Set(client_id.clone()),
            user_id: Set(user_id),
            redirect_uri: Set("https://client.example/cb".to_string()),
            scope: Set("mcp:read".to_string()),
            code_challenge: Set("challenge-placeholder".to_string()),
            code_challenge_method: Set("S256".to_string()),
            resource: Set(String::new()),
            issued_at: Set(now),
            expires_at: Set(now + time::Duration::minutes(10)),
            consumed_at: Set(None),
        }
        .insert(&src)
        .await
        .expect("insert oauth_authorization_code");

        oauth_refresh_token::ActiveModel {
            id: Set(Uuid::now_v7()),
            family_id: Set(Uuid::now_v7()),
            parent_id: Set(None),
            token_hash: Set("token-hash-placeholder".to_string()),
            client_id: Set(client_id),
            user_id: Set(user_id),
            consent_id: Set(consent_id),
            scope: Set("mcp:read".to_string()),
            resource: Set(String::new()),
            issued_at: Set(now),
            expires_at: Set(now + time::Duration::hours(1)),
            family_expires_at: Set(now + time::Duration::hours(24)),
            rotated_at: Set(None),
            revoked_at: Set(None),
        }
        .insert(&src)
        .await
        .expect("insert oauth_refresh_token");

        let service_id = Uuid::now_v7();
        service::ActiveModel {
            id: Set(service_id),
            tenant_id: Set(tenant_id),
            capabilities: Set("[]".to_string()),
            hostname: Set("merge-target".to_string()),
            friendly_name: Set("merge-target".to_string()),
            ip_address: Set(None),
            status: Set(uptrakit_shared_types::ServiceStatus::Approved),
            enrollment_secret_hash: Set("hash-placeholder".to_string()),
            client_version: Set(None),
            last_seen_at: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            deactivated_at: Set(None),
            ping_interval_seconds: Set(None),
            enrollment_token_id: Set(None),
            cert_lifetime_hours: Set(None),
            service_app_name: Set(None),
            is_embedded: Set(false),
            embedded_owner_key: Set(None),
        }
        .insert(&src)
        .await
        .expect("insert service");

        service_merge_redirect::ActiveModel {
            source_id: Set(Uuid::now_v7()),
            target_id: Set(service_id),
            redirected_at: Set(now),
        }
        .insert(&src)
        .await
        .expect("insert service_merge_redirect");

        let dst = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("target db");
            crate::migration::run_migrations(&db)
                .await
                .expect("target migrations");
            db
        };
        super::tables::clean_all(&dst).await.expect("clean_all");
        let copied = super::tables::copy_all(&src, &dst, 500)
            .await
            .expect("copy_all");
        let verified = super::tables::verify_all(&src, &dst)
            .await
            .expect("verify_all");
        assert_eq!(copied, verified);

        assert_eq!(
            user_totp::Entity::find().all(&dst).await.expect("q").len(),
            1
        );
        assert_eq!(
            user_recovery_code::Entity::find()
                .all(&dst)
                .await
                .expect("q")
                .len(),
            1
        );
        assert_eq!(
            oauth_refresh_token::Entity::find()
                .all(&dst)
                .await
                .expect("q")
                .len(),
            1
        );
        assert_eq!(
            service_merge_redirect::Entity::find()
                .all(&dst)
                .await
                .expect("q")
                .len(),
            1
        );

        let dst_totp = user_totp::Entity::find()
            .one(&dst)
            .await
            .expect("query dst user_totp")
            .expect("dst user_totp row");
        assert_eq!(
            dst_totp.secret.expose_secret(),
            totp_secret,
            "TOTP secret must decrypt at the destination after copy"
        );
    }

    /// Raw insert on purpose: every typed path canonicalizes, and these
    /// fixtures must create NON-canonical rows (mirrors
    /// `uptrakit_shared_db::email_canonical::tests::insert_raw_user`).
    async fn insert_raw_user(db: &sea_orm::DatabaseConnection, id: uuid::Uuid, email: &str) {
        use sea_orm::ConnectionTrait;
        use sea_orm::sea_query::{Alias, Query};

        let now = time::OffsetDateTime::now_utc();
        let stmt = Query::insert()
            .into_table(Alias::new("users"))
            .columns([
                Alias::new("id"),
                Alias::new("email"),
                Alias::new("first_name"),
                Alias::new("last_name"),
                Alias::new("password_hash"),
                Alias::new("is_active"),
                Alias::new("deactivated_at"),
                Alias::new("created_at"),
                Alias::new("updated_at"),
            ])
            .values_panic([
                id.into(),
                email.into(),
                "Test".into(),
                "User".into(),
                Option::<String>::None.into(),
                true.into(),
                Option::<time::OffsetDateTime>::None.into(),
                now.into(),
                now.into(),
            ])
            .to_owned();
        db.execute(&stmt).await.expect("insert raw user");
    }

    /// One raw row per `clean_only` pending-flow table, FK-anchored to
    /// `user_id` where a constraint requires it (`email_change_requests`).
    ///
    /// Raw insert on purpose: this fixture only exercises `clean_all` /
    /// `copy_all` row-presence bookkeeping, never reads the ciphertext or
    /// hash columns back, so there is no need to route through the typed
    /// `EncryptedString`-validating `ActiveModel` paths.
    async fn insert_raw_pending_rows(db: &sea_orm::DatabaseConnection, user_id: uuid::Uuid) {
        use sea_orm::ConnectionTrait;
        use sea_orm::sea_query::{Alias, Query};

        let now = time::OffsetDateTime::now_utc();

        let email_change_request_stmt = Query::insert()
            .into_table(Alias::new("email_change_requests"))
            .columns([
                Alias::new("id"),
                Alias::new("user_id"),
                Alias::new("new_email"),
                Alias::new("token_hash"),
                Alias::new("expires_at"),
                Alias::new("created_at"),
            ])
            .values_panic([
                uuid::Uuid::now_v7().into(),
                user_id.into(),
                "new-email-ciphertext-placeholder".into(),
                "token-hash-placeholder".into(),
                (now + time::Duration::minutes(30)).into(),
                now.into(),
            ])
            .to_owned();
        db.execute(&email_change_request_stmt)
            .await
            .expect("insert raw email_change_request");

        let pending_account_link_stmt = Query::insert()
            .into_table(Alias::new("pending_account_links"))
            .columns([
                Alias::new("id"),
                Alias::new("link_token_hash"),
                Alias::new("provider_id"),
                Alias::new("oidc_subject"),
                Alias::new("email"),
                Alias::new("user_id"),
                Alias::new("mapped_roles"),
                Alias::new("created_at"),
                Alias::new("expires_at"),
            ])
            .values_panic([
                uuid::Uuid::now_v7().into(),
                format!("link-token-hash-{}", uuid::Uuid::now_v7()).into(),
                uuid::Uuid::now_v7().into(),
                "oidc-subject-placeholder".into(),
                "pending-link@example.com".into(),
                user_id.into(),
                serde_json::json!([]).into(),
                now.into(),
                (now + time::Duration::minutes(30)).into(),
            ])
            .to_owned();
        db.execute(&pending_account_link_stmt)
            .await
            .expect("insert raw pending_account_link");

        let pending_oidc_registration_stmt = Query::insert()
            .into_table(Alias::new("pending_oidc_registrations"))
            .columns([
                Alias::new("id"),
                Alias::new("registration_code_hash"),
                Alias::new("provider_id"),
                Alias::new("oidc_subject"),
                Alias::new("email"),
                Alias::new("mapped_roles"),
                Alias::new("created_at"),
                Alias::new("expires_at"),
            ])
            .values_panic([
                uuid::Uuid::now_v7().into(),
                format!("reg-code-hash-{}", uuid::Uuid::now_v7()).into(),
                uuid::Uuid::now_v7().into(),
                "oidc-subject-placeholder".into(),
                "pending-registration@example.com".into(),
                serde_json::json!([]).into(),
                now.into(),
                (now + time::Duration::minutes(30)).into(),
            ])
            .to_owned();
        db.execute(&pending_oidc_registration_stmt)
            .await
            .expect("insert raw pending_oidc_registration");
    }

    async fn count_rows(db: &sea_orm::DatabaseConnection, table: &str) -> i64 {
        use sea_orm::sea_query::{Alias, Expr, Func, Query};
        use sea_orm::{ConnectionTrait, TryGetable as _};

        let stmt = Query::select()
            .expr(Func::count(Expr::col(Alias::new("id"))))
            .from(Alias::new(table))
            .to_owned();
        let row = db
            .query_one(&stmt)
            .await
            .expect("count query")
            .expect("count row");
        i64::try_get_by_index(&row, 0).expect("count column")
    }

    /// `copy_all` canonicalizes `users.email` as part of the copy: a
    /// non-canonical source row (raw update, bypassing every typed
    /// validating path) lands canonical on the target.
    #[tokio::test]
    async fn copy_canonicalizes_source_emails() {
        use sea_orm::{ConnectOptions, Database, EntityTrait};
        use uptrakit_shared_db::entity::prelude::User;

        let src = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("source db");
            crate::migration::run_migrations(&db)
                .await
                .expect("source migrations");
            db
        };
        let dst = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("target db");
            crate::migration::run_migrations(&db)
                .await
                .expect("target migrations");
            db
        };
        super::tables::clean_all(&dst).await.expect("clean_all");

        let user_id = uuid::Uuid::now_v7();
        insert_raw_user(&src, user_id, "mixed@case.com").await;
        // Rewrite the seeded row NON-canonical with a raw update: every
        // typed write path canonicalizes, so only a raw statement can put
        // a pre-canonicalization email into the source.
        {
            use sea_orm::ConnectionTrait;
            use sea_orm::sea_query::{Alias, Expr, ExprTrait, Query};

            let stmt = Query::update()
                .table(Alias::new("users"))
                .value(Alias::new("email"), "MiXeD@Case.COM")
                .and_where(Expr::col(Alias::new("id")).eq(user_id))
                .to_owned();
            let res = src.execute(&stmt).await.expect("raw email rewrite");
            assert_eq!(
                res.rows_affected(),
                1,
                "raw rewrite must hit the seeded row"
            );
        }

        super::tables::copy_all(&src, &dst, 500)
            .await
            .expect("copy_all");

        let dst_user = User::find_by_id(user_id)
            .one(&dst)
            .await
            .expect("query dst user")
            .expect("dst user row");
        assert_eq!(dst_user.email.expose_email(), "mixed@case.com");

        // The source is never written: `copy_users_canonicalized` only reads
        // from `src` and computes the canonical value in memory before
        // inserting into `dst`.
        let src_user = User::find_by_id(user_id)
            .one(&src)
            .await
            .expect("query src user")
            .expect("src user row");
        assert_eq!(src_user.email.expose_email(), "MiXeD@Case.COM");
    }

    /// `copy_all` tolerates a source row whose email fails `FromStr`
    /// validation (no `@`): `copy_users_canonicalized` uses the infallible
    /// `canonicalized()`, not the validating parse, so the row still lands
    /// on the target — trimmed and ASCII-lowercased — instead of aborting
    /// the whole copy.
    #[tokio::test]
    async fn copy_tolerates_invalid_survivor() {
        use sea_orm::{ConnectOptions, Database, EntityTrait};
        use uptrakit_shared_db::entity::prelude::User;

        let src = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("source db");
            crate::migration::run_migrations(&db)
                .await
                .expect("source migrations");
            db
        };
        let dst = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("target db");
            crate::migration::run_migrations(&db)
                .await
                .expect("target migrations");
            db
        };
        super::tables::clean_all(&dst).await.expect("clean_all");

        let user_id = uuid::Uuid::now_v7();
        insert_raw_user(&src, user_id, "  No-At-Sign ").await;

        super::tables::copy_all(&src, &dst, 500)
            .await
            .expect("copy_all must not abort on an invalid-but-tolerated survivor");

        let dst_user = User::find_by_id(user_id)
            .one(&dst)
            .await
            .expect("query dst user")
            .expect("dst user row");
        assert_eq!(dst_user.email.expose_email(), "no-at-sign");
    }

    /// A colliding source blocks `copy_all` entirely, before any target
    /// write — not a partial copy that dies mid-way on `users`. The
    /// collision pair is whitespace-only (not a case pair): a case pair
    /// (e.g. `Dup@x.com`/`dup@x.com`) would already collide under SQLite's
    /// own `lower(email)` unique index and get rejected by the SECOND raw
    /// insert below, before `copy_all` ever runs — that would not exercise
    /// the pre-check at all. `MaskedEmail::canonical_form` trims but
    /// SQLite's ASCII-only `lower()` does not, so a leading-whitespace pair
    /// passes the raw inserts and is only caught by `precheck_source`.
    #[tokio::test]
    async fn copy_aborts_on_source_collision_before_any_write() {
        use sea_orm::{ConnectOptions, Database, EntityTrait, PaginatorTrait};
        use uptrakit_shared_db::entity::prelude::{Tenant, User};

        let src = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("source db");
            crate::migration::run_migrations(&db)
                .await
                .expect("source migrations");
            db
        };
        let dst = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("target db");
            crate::migration::run_migrations(&db)
                .await
                .expect("target migrations");
            db
        };
        super::tables::clean_all(&dst).await.expect("clean_all");

        insert_raw_user(&src, uuid::Uuid::now_v7(), "dup@x.com").await;
        insert_raw_user(&src, uuid::Uuid::now_v7(), "  dup@x.com").await;

        let err = super::tables::copy_all(&src, &dst, 500)
            .await
            .expect_err("colliding source must abort the copy");
        let rendered = format!("{err:?}");
        assert!(
            rendered.contains("canonical email collision"),
            "error should surface the email collision: {rendered}"
        );
        assert!(
            rendered.contains("table: \"users\""),
            "error should name the `users` table via the explicit \
             EmailCollision -> TableOp{{table: \"users\"}} arm, not the wildcard \
             `<unknown>` arm: {rendered}"
        );

        assert_eq!(
            User::find().count(&dst).await.expect("count dst users"),
            0,
            "target users must stay untouched when the source pre-check aborts"
        );
        assert_eq!(
            Tenant::find().count(&dst).await.expect("count dst tenants"),
            0,
            "target tenants (copied before users in core_tables()) must also stay \
             untouched — this pins the pre-check running before ANY write"
        );
    }

    /// `run()` checks the source for collisions before its first target
    /// write, the target schema migration. The target here is a fresh,
    /// unmigrated database. After the abort, its `users` table must still
    /// not exist, which proves that the pre-check ran before
    /// `run_migrations(&dst)`. A clean source must then migrate the same
    /// kind of target.
    #[tokio::test]
    async fn run_prechecks_source_before_target_migration() {
        use sea_orm::{ConnectOptions, Database, EntityTrait, PaginatorTrait};
        use uptrakit_shared_db::entity::prelude::User;

        let src = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("source db");
            crate::migration::run_migrations(&db)
                .await
                .expect("source migrations");
            db
        };
        let dst = Database::connect(ConnectOptions::new("sqlite::memory:"))
            .await
            .expect("target db");

        insert_raw_user(&src, uuid::Uuid::now_v7(), "dup@x.com").await;
        insert_raw_user(&src, uuid::Uuid::now_v7(), "  dup@x.com").await;

        let err = super::precheck_then_migrate_target(&src, &dst)
            .await
            .expect_err("colliding source must abort before the target migration");
        let rendered = format!("{err:?}");
        assert!(
            rendered.contains("canonical email collision"),
            "error should surface the email collision: {rendered}"
        );
        assert!(
            User::find().count(&dst).await.is_err(),
            "target must stay unmigrated: no `users` table after the abort"
        );

        let clean_src = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("clean source db");
            crate::migration::run_migrations(&db)
                .await
                .expect("clean source migrations");
            db
        };
        super::precheck_then_migrate_target(&clean_src, &dst)
            .await
            .expect("clean source must let the target migrate");
        User::find()
            .count(&dst)
            .await
            .expect("target `users` table exists after the migration");
    }

    /// `precheck_source` keys the collision check on the TARGET's backend
    /// (`dst.get_database_backend()`), not the source's: a pair that only
    /// collides under Postgres' Unicode-aware `lower()` must abort a copy
    /// into a Postgres target even though the SOURCE is SQLite (whose
    /// ASCII-only `lower()` index happily accepted both raw rows). The
    /// target here is a `MockDatabase` so the mock's empty transaction log
    /// after the failed `copy_all` proves the pre-check ran before ANY
    /// statement reached the (would-be) Postgres target.
    #[tokio::test]
    async fn copy_precheck_uses_target_backend() {
        use sea_orm::{ConnectOptions, Database, DbBackend, MockDatabase};

        let src = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("source db");
            crate::migration::run_migrations(&db)
                .await
                .expect("source migrations");
            db
        };
        let dst = MockDatabase::new(DbBackend::Postgres).into_connection();

        // Collide only under Postgres' Unicode-aware lower(); SQLite's own
        // ASCII-only lower() index accepts both raw rows (kept distinct
        // strings), so the source-side raw inserts succeed either way.
        insert_raw_user(&src, uuid::Uuid::now_v7(), "Ä@x.com").await;
        insert_raw_user(&src, uuid::Uuid::now_v7(), " ä@x.com").await;

        let err = super::tables::copy_all(&src, &dst, 500).await.expect_err(
            "copy must abort: keyed by the SOURCE backend (SQLite) the pair would pass",
        );
        let rendered = format!("{err:?}");
        assert!(
            rendered.contains("canonical email collision"),
            "error should surface the email collision: {rendered}"
        );

        assert!(
            dst.into_transaction_log().is_empty(),
            "the mock target must receive zero statements: the pre-check aborts \
             before any dst statement is issued"
        );
    }

    /// `precheck_source` (the `db_migrate::run` step-2c wrapper, distinct
    /// from `copy_all`'s own internal call) also keys the collision check on
    /// the TARGET's backend, not the source's: the `Ä@x.com` / ` ä@x.com`
    /// pair only collides under Postgres' Unicode-aware `lower()`, so it
    /// aborts against a Postgres `dst` (mock: empty transaction log proves no
    /// statement reached it) but succeeds against a SQLite `dst`, whose
    /// ASCII-only `lower()` does not fold `Ä`/`ä`.
    #[tokio::test]
    async fn precheck_source_uses_target_backend() {
        use sea_orm::{ConnectOptions, Database, DbBackend, MockDatabase};

        let src = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("source db");
            crate::migration::run_migrations(&db)
                .await
                .expect("source migrations");
            db
        };
        insert_raw_user(&src, uuid::Uuid::now_v7(), "Ä@x.com").await;
        insert_raw_user(&src, uuid::Uuid::now_v7(), " ä@x.com").await;

        let pg_dst = MockDatabase::new(DbBackend::Postgres).into_connection();
        let err = super::tables::precheck_source(&src, &pg_dst)
            .await
            .expect_err("Postgres target must see the Unicode-folded collision");
        let rendered = format!("{err:?}");
        assert!(
            rendered.contains("canonical email collision"),
            "error should surface the email collision: {rendered}"
        );
        assert!(
            rendered.contains("table: \"users\""),
            "error should name the `users` table: {rendered}"
        );
        assert!(
            pg_dst.into_transaction_log().is_empty(),
            "the mock target must receive zero statements: precheck is read-only"
        );

        let sqlite_dst = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("sqlite target db");
            crate::migration::run_migrations(&db)
                .await
                .expect("sqlite target migrations");
            db
        };
        super::tables::precheck_source(&src, &sqlite_dst)
            .await
            .expect(
                "a SQLite target's ASCII-only lower() does not fold Ä/ä, so the \
                 same pair does not collide — proving the wrapper keys on dst's \
                 backend, not src's",
            );
    }

    /// A source with no `users` table at all (unmigrated) makes the
    /// collision-check select itself fail; that failure must still map to
    /// the explicit `table: "users"` arm (`TableMigrateError::Db`), not the
    /// wildcard `<unknown>` arm.
    #[tokio::test]
    async fn precheck_source_maps_source_select_error_to_users_table() {
        use sea_orm::{ConnectOptions, Database};

        let src = {
            let opt = ConnectOptions::new("sqlite::memory:");
            Database::connect(opt).await.expect("source db")
            // Deliberately no `run_migrations`: no `users` table exists.
        };
        let target = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("target db");
            crate::migration::run_migrations(&db)
                .await
                .expect("target migrations");
            db
        };

        let err = super::tables::precheck_source(&src, &target)
            .await
            .expect_err("select against a missing users table must fail");
        let rendered = format!("{err:?}");
        assert!(
            rendered.contains("table: \"users\""),
            "error should name the `users` table via the explicit \
             TableMigrateError::Db {{ table: \"users\", .. }} arm: {rendered}"
        );
        assert!(
            !rendered.contains("<unknown>"),
            "error must not fall through to the wildcard <unknown> arm: {rendered}"
        );
    }

    /// `clean_only` tables are always emptied by `clean_all` (including the
    /// `--force`-into-populated-target path) and never repopulated by
    /// `copy_all`, even when the source has matching rows.
    #[tokio::test]
    async fn force_copy_empties_clean_only_pending_tables() {
        use sea_orm::{ConnectOptions, Database};

        const PENDING_TABLES: [&str; 3] = [
            "email_change_requests",
            "pending_account_links",
            "pending_oidc_registrations",
        ];

        let src = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("source db");
            crate::migration::run_migrations(&db)
                .await
                .expect("source migrations");
            db
        };
        let dst = {
            let opt = ConnectOptions::new("sqlite::memory:");
            let db = Database::connect(opt).await.expect("target db");
            crate::migration::run_migrations(&db)
                .await
                .expect("target migrations");
            db
        };

        // Raw inserts on purpose (see `insert_raw_user` / `insert_raw_pending_rows`
        // doc comments): every typed path canonicalizes / validates, and these
        // fixtures only need row presence, not typed round-tripping.
        let src_user_id = uuid::Uuid::now_v7();
        insert_raw_user(&src, src_user_id, "pending-owner@x.com").await;
        insert_raw_pending_rows(&src, src_user_id).await;

        // Simulate a populated target (the `--force` scenario): seed the
        // same three tables on `dst` before the migration's clean step.
        let dst_user_id = uuid::Uuid::now_v7();
        insert_raw_user(&dst, dst_user_id, "pending-owner@x.com").await;
        insert_raw_pending_rows(&dst, dst_user_id).await;

        for table in PENDING_TABLES {
            assert_eq!(
                count_rows(&dst, table).await,
                1,
                "seed row missing: {table}"
            );
        }

        // `run()` step 6: clean the target before copying.
        super::tables::clean_all(&dst).await.expect("clean_all");
        for table in PENDING_TABLES {
            assert_eq!(
                count_rows(&dst, table).await,
                0,
                "clean_all must empty {table}"
            );
        }

        // `run()` step 7: copy. The source has matching rows in all three
        // tables; `clean_only` must keep them out of the target.
        let copied = super::tables::copy_all(&src, &dst, 500)
            .await
            .expect("copy_all");

        // `run()` step 8: verify.
        let verified = super::tables::verify_all(&src, &dst)
            .await
            .expect("verify_all");
        assert_eq!(
            copied, verified,
            "copy_all and verify_all must agree on the total row count"
        );

        for table in PENDING_TABLES {
            assert_eq!(
                count_rows(&src, table).await,
                1,
                "source must stay untouched: {table}"
            );
            assert_eq!(
                count_rows(&dst, table).await,
                0,
                "clean_only table must stay empty after copy: {table}"
            );
        }
    }
}
