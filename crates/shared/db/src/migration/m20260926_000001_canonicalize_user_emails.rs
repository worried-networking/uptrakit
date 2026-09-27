use sea_orm::EntityTrait;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    /// Canonicalize `users.email` (trim + ASCII-lowercase, the
    /// `MaskedEmail::canonical_form` rule). Runs inside the runner's wrapping
    /// transaction: an abort rolls back the entire migration run.
    ///
    /// Index-vs-Rust semantics:
    /// Postgres `lower()` is Unicode-aware while the Rust invariant is
    /// ASCII-only, so the backstop index is strictly STRICTER than the
    /// application invariant on Postgres — two stored emails differing only by
    /// non-ASCII case would collide in the index at insert time and surface as
    /// a raw unique-violation 500. Deliberate, documented property of a
    /// defense-in-depth backstop; the application-level canonical comparison
    /// (find_by_canonical_email) is the enforcement path and returns 409.
    /// SQLite `lower()` is ASCII-only and matches the invariant exactly.
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();

        // 1. Delete all pending short-TTL artifacts (re-requestable within
        //    minutes). email_change_requests.new_email is EncryptedString
        //    ciphertext and cannot be normalized in place; the two pending
        //    tables hold plaintext claim emails captured pre-deploy that would
        //    (a) be inserted non-canonically by the completion path and
        //    (b) defeat the OIDC completion race guard. Unfiltered typed
        //    deletes emit no column list, so this entity use cannot drift
        //    against replayed schema (unlike any SELECT/UPDATE would).
        crate::entity::email_change_request::Entity::delete_many()
            .exec(db)
            .await?;
        crate::entity::pending_oidc_registration::Entity::delete_many()
            .exec(db)
            .await?;
        crate::entity::pending_account_link::Entity::delete_many()
            .exec(db)
            .await?;

        // 2. Collision pre-check + normalization (entity-free shared helper;
        //    aborts with DbErr::Custom naming user IDs + masked emails).
        crate::email_canonical::normalize(db).await?;

        // 3. Backstop index, created AFTER normalization so it cannot fire on
        //    pre-existing case variants. The BINARY unique constraint on email
        //    stays. The raw-SQL #[expect] sits on this statement, never on
        //    up() (ci/verify_raw_sql_expect_taxonomy.sh check (e)).
        #[expect(
            clippy::disallowed_methods,
            reason = "builder limitation: sea-query 1.0.2 SqliteQueryBuilder panics on IndexColumn::Expr (trait-default prepare_index_columns in index_builder.rs) while PostgresQueryBuilder supports it; one raw statement serves both backends"
        )]
        db.execute_unprepared("CREATE UNIQUE INDEX uix_users_lower_email ON users (lower(email))")
            .await?;
        Ok(())
    }

    /// Drops the index only. The data normalization is an irreversible no-op
    /// by design — original casing is gone (rollback past this release is
    /// only possible by restoring a pre-upgrade backup).
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_index(
                Index::drop()
                    .name("uix_users_lower_email")
                    .table(Alias::new("users"))
                    .to_owned(),
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection, TryGetable};
    use sea_orm_migration::prelude::*;
    use uuid::Uuid;

    use super::Migration;
    use crate::migration::Migrator;

    async fn test_db() -> DatabaseConnection {
        let opt = ConnectOptions::new("sqlite::memory:");
        Database::connect(opt).await.expect("test db")
    }

    async fn migrated_before_this() -> DatabaseConnection {
        let db = test_db().await;
        let idx = Migrator::migrations()
            .iter()
            .position(|m| m.name() == "m20260926_000001_canonicalize_user_emails")
            .expect("canonicalize migration must be registered");
        // `u32::try_from` is ambiguous here: the `sea_orm_migration::prelude`
        // glob brings `ValueType::try_from` into scope for `u32`.
        let steps: u32 = idx.try_into().expect("migration index fits u32");
        Migrator::up(&db, Some(steps))
            .await
            .expect("prefix migrations");
        db
    }

    async fn insert_raw_user(db: &DatabaseConnection, id: Uuid, email: &str) {
        try_insert_raw_user(db, id, email)
            .await
            .expect("insert raw user");
    }

    async fn try_insert_raw_user(
        db: &DatabaseConnection,
        id: Uuid,
        email: &str,
    ) -> Result<sea_orm::ExecResult, DbErr> {
        // Raw insert on purpose: every typed path canonicalizes, and these
        // fixtures must create NON-canonical rows.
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
        db.execute(&stmt).await
    }

    async fn select_email(db: &DatabaseConnection, id: Uuid) -> String {
        let row = db
            .query_one(
                &Query::select()
                    .column(Alias::new("email"))
                    .from(Alias::new("users"))
                    .and_where(Expr::col(Alias::new("id")).eq(id))
                    .to_owned(),
            )
            .await
            .expect("select query")
            .expect("row exists");
        row.try_get::<String>("", "email").expect("email column")
    }

    async fn count_rows(db: &DatabaseConnection, table: &str) -> i64 {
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

    async fn has_sqlite_index(db: &DatabaseConnection, name: &str) -> bool {
        db.query_one(
            &Query::select()
                .column(Alias::new("name"))
                .from(Alias::new("sqlite_master"))
                .and_where(Expr::col(Alias::new("type")).eq("index"))
                .and_where(Expr::col(Alias::new("name")).eq(name))
                .to_owned(),
        )
        .await
        .expect("sqlite_master query")
        .is_some()
    }

    async fn table_exists(db: &DatabaseConnection, name: &str) -> bool {
        db.query_one(
            &Query::select()
                .column(Alias::new("name"))
                .from(Alias::new("sqlite_master"))
                .and_where(Expr::col(Alias::new("type")).eq("table"))
                .and_where(Expr::col(Alias::new("name")).eq(name))
                .to_owned(),
        )
        .await
        .expect("sqlite_master query")
        .is_some()
    }

    async fn insert_pending_oidc_registration(db: &DatabaseConnection) {
        let now = time::OffsetDateTime::now_utc();
        // Unexpired on purpose: an expired-only delete filter must fail the test.
        let expires = now + time::Duration::hours(1);
        db.execute(
            &Query::insert()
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
                    Uuid::now_v7().into(),
                    "reg-code-hash".into(),
                    Uuid::now_v7().into(),
                    "subject-1".into(),
                    "pending-reg@x.com".into(),
                    "[]".into(),
                    now.into(),
                    expires.into(),
                ])
                .to_owned(),
        )
        .await
        .expect("insert pending_oidc_registrations row");
    }

    async fn insert_pending_account_link(db: &DatabaseConnection, user_id: Uuid) {
        let now = time::OffsetDateTime::now_utc();
        // Unexpired on purpose: an expired-only delete filter must fail the test.
        let expires = now + time::Duration::hours(1);
        db.execute(
            &Query::insert()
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
                    Uuid::now_v7().into(),
                    "link-token-hash".into(),
                    Uuid::now_v7().into(),
                    "subject-2".into(),
                    "pending-link@x.com".into(),
                    user_id.into(),
                    "[]".into(),
                    now.into(),
                    expires.into(),
                ])
                .to_owned(),
        )
        .await
        .expect("insert pending_account_links row");
    }

    async fn insert_email_change_request(db: &DatabaseConnection, user_id: Uuid) {
        let now = time::OffsetDateTime::now_utc();
        let expires = now + time::Duration::hours(1);
        db.execute(
            &Query::insert()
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
                    Uuid::now_v7().into(),
                    user_id.into(),
                    "not-a-real-ciphertext".into(),
                    "change-token-hash".into(),
                    expires.into(),
                    now.into(),
                ])
                .to_owned(),
        )
        .await
        .expect("insert email_change_requests row");
    }

    #[tokio::test]
    async fn up_normalizes_and_creates_index() {
        let db = migrated_before_this().await;
        let user_id = Uuid::now_v7();
        insert_raw_user(&db, user_id, "MiXeD@Case.COM").await;
        insert_pending_oidc_registration(&db).await;
        insert_pending_account_link(&db, user_id).await;
        insert_email_change_request(&db, user_id).await;

        assert_eq!(
            count_rows(&db, "pending_oidc_registrations").await,
            1,
            "fixture must seed one pending_oidc_registrations row"
        );
        assert_eq!(
            count_rows(&db, "pending_account_links").await,
            1,
            "fixture must seed one pending_account_links row"
        );
        assert_eq!(
            count_rows(&db, "email_change_requests").await,
            1,
            "fixture must seed one email_change_requests row"
        );

        Migrator::up(&db, None).await.expect("up");

        assert_eq!(select_email(&db, user_id).await, "mixed@case.com");
        assert_eq!(
            count_rows(&db, "pending_oidc_registrations").await,
            0,
            "pending_oidc_registrations must be emptied by up()"
        );
        assert_eq!(
            count_rows(&db, "pending_account_links").await,
            0,
            "pending_account_links must be emptied by up()"
        );
        assert_eq!(
            count_rows(&db, "email_change_requests").await,
            0,
            "email_change_requests must be emptied by up()"
        );
        assert!(
            has_sqlite_index(&db, "uix_users_lower_email").await,
            "backstop index must exist after up()"
        );
        // The index must key on lower(email): a case variant of the
        // normalized row is rejected even though the BINARY unique
        // constraint on `email` alone would accept it.
        let err = try_insert_raw_user(&db, Uuid::now_v7(), "MIXED@case.com")
            .await
            .expect_err("uix_users_lower_email must reject a case variant of an existing email");
        assert!(
            err.to_string().contains("uix_users_lower_email"),
            "rejection must come from the backstop index, got: {err}"
        );
    }

    #[tokio::test]
    async fn up_aborts_on_collision_naming_rows_masked() {
        let db = migrated_before_this().await;
        let id_a = Uuid::now_v7();
        let id_b = Uuid::now_v7();
        insert_raw_user(&db, id_a, "Duplicate@x.com").await;
        insert_raw_user(&db, id_b, "duplicate@x.com").await;

        let err = Migrator::up(&db, None)
            .await
            .expect_err("must abort on collision");
        let message = err.to_string();
        assert!(message.contains(&id_a.to_string()));
        assert!(message.contains(&id_b.to_string()));
        assert!(message.contains("dup***@x.com"));
        assert!(message.contains("Dup***@x.com"));
        assert!(!message.contains("duplicate@x.com"));
        assert!(!message.contains("Duplicate@x.com"));
    }

    #[tokio::test]
    async fn down_drops_index_only() {
        let db = test_db().await;
        Migrator::up(&db, None).await.expect("full up");
        assert!(
            has_sqlite_index(&db, "uix_users_lower_email").await,
            "index must exist at tip"
        );

        let schema_manager = SchemaManager::new(&db);
        Migration.down(&schema_manager).await.expect("down");

        assert!(
            !has_sqlite_index(&db, "uix_users_lower_email").await,
            "down must drop the index"
        );
        assert!(
            table_exists(&db, "users").await,
            "down must not drop the users table"
        );
    }
}
