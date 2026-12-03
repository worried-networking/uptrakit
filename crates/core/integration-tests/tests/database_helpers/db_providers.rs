#![expect(
    clippy::expect_used,
    reason = "integration test infrastructure: panics are acceptable in setup helpers"
)]

use std::sync::Arc;

use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection};

/// Set up a file-based SQLite database with all migrations applied.
///
/// Uses `tempfile` for a unique file path — each test gets its own database.
/// The file is automatically cleaned up when the returned `TempDir` is dropped.
pub(crate) async fn setup_sqlite() -> (
    DatabaseConnection,
    Option<Arc<dyn std::any::Any + Send + Sync>>,
) {
    let tmp_dir = tempfile::tempdir().expect("create temp dir for SQLite");
    let db_path = tmp_dir.path().join("test.db");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let opt = ConnectOptions::new(url);
    let db = Database::connect(opt).await.expect("connect to SQLite");

    uptrakit_shared_db::migration::run_migrations(&db)
        .await
        .expect("run SQLite migrations");

    // Keep TempDir alive so the file isn't deleted while tests run.
    let guard: Arc<dyn std::any::Any + Send + Sync> = Arc::new(tmp_dir);
    (db, Some(guard))
}

/// Set up a PostgreSQL database inside a testcontainers instance.
///
/// Each call starts a fresh container and creates a `test_{uuid}` database
/// with all migrations applied. The container is returned as a guard so it
/// is removed when the test function returns.
pub(crate) async fn setup_postgres() -> (
    DatabaseConnection,
    Option<Arc<dyn std::any::Any + Send + Sync>>,
) {
    use testcontainers::core::{IntoContainerPort, WaitFor};
    use testcontainers::runners::AsyncRunner;
    use testcontainers::{GenericImage, ImageExt};

    // Same settings as the former `testcontainers-modules` Postgres module:
    // db, user and password are `postgres`, and `fsync=off` for speed.
    // Wait for the ready message on stderr and on stdout. The temporary
    // initdb server also prints it, and one wait can match before the final
    // server starts.
    const READY: &str = "database system is ready to accept connections";
    let container = GenericImage::new("postgres", "17-alpine")
        .with_exposed_port(5432.tcp())
        .with_wait_for(WaitFor::message_on_stderr(READY))
        .with_wait_for(WaitFor::message_on_stdout(READY))
        .with_env_var("POSTGRES_DB", "postgres")
        .with_env_var("POSTGRES_USER", "postgres")
        .with_env_var("POSTGRES_PASSWORD", "postgres")
        .with_cmd(["-c", "fsync=off"])
        .start()
        .await
        .expect("start PostgreSQL container");
    let host_port = container
        .get_host_port_ipv4(5432)
        .await
        .expect("get PG port");

    let db_name = format!("test_{}", uuid::Uuid::now_v7().simple());
    let admin_url = format!("postgres://postgres:postgres@127.0.0.1:{host_port}/postgres");
    let admin_opt = ConnectOptions::new(admin_url);
    let admin_db = Database::connect(admin_opt)
        .await
        .expect("connect to admin PG db");

    #[expect(
        clippy::disallowed_methods,
        reason = "builder limitation: CREATE DATABASE has no sea_query equivalent"
    )]
    admin_db
        .execute_unprepared(&format!("CREATE DATABASE \"{db_name}\""))
        .await
        .expect("create test database");
    drop(admin_db);

    let url = format!("postgres://postgres:postgres@127.0.0.1:{host_port}/{db_name}");
    let opt = ConnectOptions::new(url);
    let db = Database::connect(opt).await.expect("connect to test PG db");

    uptrakit_shared_db::migration::run_migrations_debug(&db)
        .await
        .expect("run PG migrations");

    // Keep container alive for the duration of the test; Drop removes it.
    let guard: Arc<dyn std::any::Any + Send + Sync> = Arc::new(container);
    (db, Some(guard))
}
