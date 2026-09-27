//! `--migrate-and-exit`: run the boot phases up to and including database
//! migrations, then exit.
//!
//! Reuses boot's own phases VERBATIM (`config::load` → `directories::resolve`
//! → `persistence::open`) — a hand-rolled config/DB resolution that diverged
//! from boot (e.g. a different derived SQLite path when `runtime.db.url` is
//! empty) would migrate a DIFFERENT database, report success, and leave the
//! server to hit the collision abort anyway. Scope is DB migration only:
//! boot runs `crypto::verify_and_migrate` AFTER `persistence::open`, so
//! migrations need no key ring and the documented flag description ("Run
//! database migrations and exit") stays accurate.

use std::path::Path;

use uptrakit_build_info::BuildInfo;

/// Run migrations via the boot phases and return. The caller maps `Ok`/`Err`
/// to the process exit code.
pub(crate) async fn run(args: crate::cli::Args, info: &BuildInfo) -> crate::Result<()> {
    run_in(args, info, None).await
}

/// [`run`] with an optional root for the config/state directories
/// (`<root>/config`, `<root>/state`); `None` is the platform default that
/// boot uses. Tests pass a tempdir.
async fn run_in(
    args: crate::cli::Args,
    info: &BuildInfo,
    dirs_root: Option<&Path>,
) -> crate::Result<()> {
    let cfg = crate::boot::config::load(args, info).await?;
    let (config_dir, state_dir) = dirs_root
        .map(|root| (root.join("config"), root.join("state")))
        .unzip();
    let layout =
        crate::boot::directories::resolve_with(config_dir.as_deref(), state_dir.as_deref()).await?;
    let persistence = crate::boot::persistence::open(&cfg, &layout).await?;
    tracing::info!(
        default_tenant_id = %persistence.default_tenant_id,
        "database migrations complete; exiting (--migrate-and-exit)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use sea_orm::sea_query::{Alias, Expr, ExprTrait, Query};
    use sea_orm::{ConnectOptions, ConnectionTrait as _, Database};
    use sea_orm_migration::MigratorTrait as _;
    use uptrakit_shared_db::migration::Migrator;

    fn test_info() -> uptrakit_build_info::BuildInfo {
        uptrakit_build_info::BuildInfo::current("uptrakit-controller", "0.0.0-test", None)
    }

    /// Smallest config that `TomlConfigLoader::load` accepts: `network` has
    /// no serde default (`addr` is required), and `validate_master_key`
    /// rejects an empty key. An `env:` source passes validation and skips the
    /// 0600 permission check; migrations never resolve the key (the key ring
    /// is opened after `persistence::open`), so the variable need not exist.
    fn write_config(dir: &std::path::Path, db_path: &std::path::Path) -> std::path::PathBuf {
        let config_path = dir.join("controller.toml");
        std::fs::write(
            &config_path,
            format!(
                "master_key = \"env:UPTRAKIT_TEST_UNUSED_MASTER_KEY\"\n\n\
                 [db]\nurl = \"sqlite://{}?mode=rwc\"\n\n\
                 [network]\naddr = \"127.0.0.1:0\"\n",
                db_path.display()
            ),
        )
        .expect("write config");
        config_path
    }

    #[tokio::test]
    async fn clean_db_migrates_and_returns_ok() {
        let dir = tempfile::tempdir().expect("tmp dir");
        let db_path = dir.path().join("clean.db");
        let config_path = write_config(dir.path(), &db_path);
        let args = crate::cli::Args::try_parse_from([
            "uptrakit-controller",
            "--migrate-and-exit",
            "--config",
            config_path.to_str().expect("utf8 path"),
        ])
        .expect("parse args");

        Box::pin(super::run_in(args, &test_info(), Some(dir.path())))
            .await
            .expect("clean DB must migrate");

        // `Ok` alone cannot tell "migrated this DB" from "migrated another
        // DB": the file named by db.url must record the canonicalize
        // migration. Query the row directly — `Migrator::get_pending_migrations`
        // would fail on the plugin rows the boot runner also records.
        let opt = ConnectOptions::new(format!("sqlite://{}?mode=rwc", db_path.display()));
        let db = Database::connect(opt).await.expect("connect");
        let applied = db
            .query_one(
                &Query::select()
                    .column(Alias::new("version"))
                    .from(Alias::new("seaql_migrations"))
                    .and_where(
                        Expr::col(Alias::new("version"))
                            .eq("m20260926_000001_canonicalize_user_emails"),
                    )
                    .to_owned(),
            )
            .await
            .expect("seaql_migrations query");
        assert!(
            applied.is_some(),
            "the db.url database must carry the canonicalize migration"
        );
        assert!(
            dir.path().join("state").is_dir(),
            "Phase 2 must resolve its directories under dirs_root"
        );
    }

    #[tokio::test]
    async fn collision_db_returns_collision_error() {
        let dir = tempfile::tempdir().expect("tmp dir");
        let db_path = dir.path().join("collide.db");
        let config_path = write_config(dir.path(), &db_path);

        // Pre-seed: every migration registered BEFORE the canonicalize one,
        // plus a raw colliding pair (typed inserts would canonicalize).
        {
            // Single-connection pool: a bare `Migrator::up` on a
            // multi-connection file-SQLite pool can send successive DDL to
            // different connections (see the `run_migrations` doc comment).
            let mut opt = ConnectOptions::new(format!("sqlite://{}?mode=rwc", db_path.display()));
            opt.max_connections(1);
            let db = Database::connect(opt).await.expect("connect");
            let idx = Migrator::migrations()
                .iter()
                .position(|m| m.name() == "m20260926_000001_canonicalize_user_emails")
                .expect("canonicalize migration must be registered");
            let steps = u32::try_from(idx).expect("migration index fits u32");
            Migrator::up(&db, Some(steps))
                .await
                .expect("prefix migrations");
            insert_raw_user(&db, uuid::Uuid::now_v7(), "Duplicate@x.com").await;
            insert_raw_user(&db, uuid::Uuid::now_v7(), "duplicate@x.com").await;
            db.close().await.expect("close seed pool");
        }

        let args = crate::cli::Args::try_parse_from([
            "uptrakit-controller",
            "--migrate-and-exit",
            "--config",
            config_path.to_str().expect("utf8 path"),
        ])
        .expect("parse args");

        let err = Box::pin(super::run_in(args, &test_info(), Some(dir.path())))
            .await
            .expect_err("collision DB must fail");
        let rendered = format!("{err:?}");
        assert!(
            rendered.contains("canonical email collision"),
            "diagnosable collision message expected, got: {rendered}"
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
}
