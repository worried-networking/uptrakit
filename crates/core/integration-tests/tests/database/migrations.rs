#![expect(
    clippy::expect_used,
    reason = "integration test code: panics are acceptable in test helpers (db_test! macro means functions are not annotated #[test])"
)]

use crate::database_helpers::harness::TestHarness;
use crate::database_helpers::macros::db_test;

use sea_orm::sea_query::{Alias, Order, Query};
use sea_orm::{ConnectionTrait as _, EntityTrait};

async fn test_migrations_run_and_tables_exist(harness: &TestHarness) {
    // If we get here, migrations ran successfully during harness setup.
    // Verify key tables are queryable.
    let tenants = uptrakit_shared_db::entity::tenant::Entity::find()
        .all(&harness.db)
        .await
        .expect("query tenants");
    assert!(!tenants.is_empty(), "default tenant should exist");

    let roles = uptrakit_shared_db::entity::role::Entity::find()
        .all(&harness.db)
        .await
        .expect("query roles");
    assert!(
        !roles.is_empty(),
        "built-in roles should exist after migrations"
    );
}

db_test!(
    migrations_run_and_tables_exist,
    test_migrations_run_and_tables_exist
);

async fn test_all_core_entities_queryable(harness: &TestHarness) {
    // Verify that all major entity types can be queried without errors.
    // This catches schema mismatches between entity definitions and migrations.
    macro_rules! assert_queryable {
        ($entity:ty) => {
            <$entity>::find()
                .all(&harness.db)
                .await
                .unwrap_or_else(|e| panic!("failed to query {}: {e}", stringify!($entity)));
        };
    }

    use uptrakit_shared_db::entity::*;

    assert_queryable!(tenant::Entity);
    assert_queryable!(user::Entity);
    assert_queryable!(role::Entity);
    assert_queryable!(service::Entity);
    assert_queryable!(host::Entity);
    assert_queryable!(service_host::Entity);
    assert_queryable!(software_item::Entity);
    assert_queryable!(host_software_item::Entity);
    assert_queryable!(enrollment_token::Entity);
    assert_queryable!(system_enrollment_token::Entity);
    assert_queryable!(api_token::Entity);
    assert_queryable!(notification_channel::Entity);
    assert_queryable!(notification_rule::Entity);
    assert_queryable!(plugin_config::Entity);
    assert_queryable!(plugin_type_setting::Entity);
    assert_queryable!(instance_plugin_setting::Entity);
    assert_queryable!(setting::Entity);
    assert_queryable!(global_setting::Entity);
    assert_queryable!(update_history::Entity);
    assert_queryable!(update_batch::Entity);
    assert_queryable!(audit_log::Entity);
    assert_queryable!(system_audit_log::Entity);
    assert_queryable!(scheduled_task::Entity);
    assert_queryable!(host_tag::Entity);
    assert_queryable!(host_tag_assignment::Entity);
    assert_queryable!(ca_certificate::Entity);
    assert_queryable!(system_service::Entity);
    assert_queryable!(global_service_config::Entity);
    assert_queryable!(tenant_service_config::Entity);
}

db_test!(
    all_core_entities_queryable,
    test_all_core_entities_queryable
);

async fn test_access_grant_storage_migrated(harness: &TestHarness) {
    use sea_orm::sea_query::{Alias, Expr, ExprTrait, Query};
    use sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set};

    // Seed grants present: exactly eight role-subject rows from the M1.2 seed
    // migration (content equality is covered by the shared-db suite; the
    // engine-owned entity must not be used here — builders only). Scoped to
    // `description IS NULL`, the same discriminator the seed migration's own
    // test uses: later additive backfills mark their rows (the M1.5 `mcp:use`
    // backfill adds one marked row per access_mcp role), so an unscoped count
    // grows with every backfill and this assertion stops meaning "the M1.2
    // seed landed".
    let rows = harness
        .db
        .query_all(
            &Query::select()
                .column(Alias::new("id"))
                .from(Alias::new("access_grants"))
                .and_where(Expr::col(Alias::new("subject_type")).eq("role"))
                .and_where(Expr::col(Alias::new("created_by")).is_null())
                .and_where(Expr::col(Alias::new("description")).is_null())
                .to_owned(),
        )
        .await
        .expect("query access_grants");
    assert_eq!(rows.len(), 8, "eight M1.2 seed grants must exist");

    // Per-scope role-name uniqueness on the live backend.
    let tenants = uptrakit_shared_db::entity::tenant::Entity::find()
        .all(&harness.db)
        .await
        .expect("query tenants");
    let tenant_id = tenants.first().expect("default tenant exists").id;
    let now = time::OffsetDateTime::now_utc();
    let dup = uptrakit_shared_db::entity::role::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        name: Set("viewer".to_string()),
        description: Set(None),
        is_built_in: Set(false),
        created_at: Set(now),
        tenant_id: Set(None),
    }
    .insert(&harness.db)
    .await;
    assert!(
        dup.is_err(),
        "duplicate global role name must violate uix_roles_global_name"
    );
    uptrakit_shared_db::entity::role::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        name: Set("viewer".to_string()),
        description: Set(None),
        is_built_in: Set(false),
        created_at: Set(now),
        tenant_id: Set(Some(tenant_id)),
    }
    .insert(&harness.db)
    .await
    .expect("tenant scope may reuse a global role name");
}

db_test!(
    access_grant_storage_migrated,
    test_access_grant_storage_migrated
);

/// The M1.8 drop migration's `down()` recreates the legacy permission
/// tables schema-only. PostgreSQL validates FK targets at creation time,
/// so a wrong parent/child creation order in `down()` fails only on the
/// Postgres leg — the shared-db in-memory tests cannot catch it.
async fn test_drop_permissions_down_recreates_schema(harness: &TestHarness) {
    use sea_orm::ConnectionTrait;
    use sea_orm::sea_query::{Alias, Query};
    use sea_orm_migration::MigratorTrait as _;
    use uptrakit_shared_db::migration::Migrator;

    let probe = |table: &str, col: &str| {
        Query::select()
            .column(Alias::new(col))
            .from(Alias::new(table))
            .to_owned()
    };
    const TABLES: [(&str, &str); 2] = [("permissions", "id"), ("role_permissions", "role_id")];

    // Tip state: both tables dropped by the M1.8 migration.
    for (table, col) in TABLES {
        assert!(
            harness.db.query_all(&probe(table, col)).await.is_err(),
            "{table} must not exist at tip"
        );
    }

    // down(): schema-only recreation — parent (`permissions`) before FK
    // child (`role_permissions`); PostgreSQL enforces the order here.
    //
    // Migrator::down(&db, Some(1)) would revert whichever migration is
    // LAST-APPLIED, not necessarily the M1.8 drop migration — compute the
    // step count from this migration's registered index to the tip so
    // appending a later migration cannot silently retarget this call.
    // `Migration` itself is `pub(super)` in the db crate and unreachable
    // from this crate, so unlike the in-crate down-test this cannot call
    // its down() directly and must go through `Migrator::down`.
    let total = Migrator::migrations().len();
    let idx = Migrator::migrations()
        .iter()
        .position(|m| m.name() == "m20260807_000001_drop_permissions_tables")
        .expect("drop migration must be registered");
    let steps =
        <u32 as std::convert::TryFrom<usize>>::try_from(total - idx).expect("steps fit u32");
    Migrator::down(&harness.db, Some(steps))
        .await
        .expect("drop migration down() must succeed");
    for (table, col) in TABLES {
        let rows = harness
            .db
            .query_all(&probe(table, col))
            .await
            .expect("recreated table must be queryable");
        assert!(rows.is_empty(), "{table} must be recreated empty");
    }

    // Re-applying the migration drops them again.
    Migrator::up(&harness.db, None)
        .await
        .expect("re-apply drop migration");
    for (table, col) in TABLES {
        assert!(
            harness.db.query_all(&probe(table, col)).await.is_err(),
            "{table} must be dropped again after re-up"
        );
    }
}

db_test!(
    drop_permissions_down_recreates_schema,
    test_drop_permissions_down_recreates_schema
);

/// Combined down-refuse coverage for all three `ENC:`-column migrations
/// (`plugin_configs`, `plugin_type_settings`, `instance_plugin_setting`).
///
/// This test intentionally lives in the LAST of the three per-entity
/// sub-passes: writing it after only one or two of the migrations existed
/// would silently exercise `Migrator::down(&db, Some(1))` against whatever
/// migration happened to be the tip at the time, not necessarily the
/// intended target — and a later migration appended after it would then
/// retarget the same call without the test noticing. All three migrations
/// must already be registered (tip-most, in landing order) for the
/// step-counted `Migrator::down` calls below to hit their intended targets.
///
/// Each `Migration` type is `pub(super)` in `uptrakit-shared-db` and
/// unreachable from this crate (unlike the in-crate per-migration tests),
/// so this test drives reverts through `Migrator::down`/`Migrator::up`
/// rather than calling `.down()` directly.
async fn test_encrypt_config_columns_down(harness: &TestHarness) {
    use sea_orm::ConnectionTrait;
    use sea_orm::sea_query::{Alias, Expr, ExprTrait, Query};
    use sea_orm_migration::MigratorTrait as _;
    use uptrakit_shared_db::migration::Migrator;
    use uuid::Uuid;

    const MIGRATION_NAMES: [&str; 3] = [
        "m20260812_000001_encrypt_plugin_configs_config",
        "m20260812_000002_encrypt_plugin_type_settings_config",
        "m20260812_000003_encrypt_instance_plugin_setting_config",
    ];
    let all_migrations = Migrator::migrations();
    let total = all_migrations.len();
    let idx1 = all_migrations
        .iter()
        .position(|m| m.name() == MIGRATION_NAMES[0])
        .expect("plugin_configs encryption migration must be registered");
    let block: Vec<&str> = all_migrations
        .iter()
        .skip(idx1)
        .take(MIGRATION_NAMES.len())
        .map(|m| m.name())
        .collect();
    assert_eq!(
        block, MIGRATION_NAMES,
        "the three ENC: migrations must be consecutive and in this exact order in \
         Migrator::migrations() — this test drives them with step-counted Migrator::down/up \
         calls computed relative to idx1 (not the absolute tip), so migrations appended after \
         them (e.g. m20260811_000001_materialize_mcp_enabled, which lands last in the vec \
         despite its earlier filename date) are tolerated as long as this block stays intact"
    );
    // Number of migrations registered after the three-migration ENC block (0 originally;
    // trailing migrations, appended per the "new migrations always go last" rule, add to this).
    let after_block =
        u32::try_from(total - (idx1 + MIGRATION_NAMES.len())).expect("after_block fits u32");

    // Every timestamp column below is `timestamptz` on Postgres, which rejects a bare string
    // literal (unlike SQLite, which accepts it via type affinity) — always pass a typed
    // `OffsetDateTime`, as a real `ActiveModel` would.
    let now = time::OffsetDateTime::now_utc();

    async fn seed_plugin_config(
        db: &sea_orm::DatabaseConnection,
        tenant_id: Uuid,
        name: &str,
        config: &str,
        now: time::OffsetDateTime,
    ) {
        db.execute(
            &Query::insert()
                .into_table(Alias::new("plugin_configs"))
                .columns([
                    Alias::new("id"),
                    Alias::new("tenant_id"),
                    Alias::new("name"),
                    Alias::new("plugin_type"),
                    Alias::new("config"),
                    Alias::new("created_at"),
                    Alias::new("updated_at"),
                ])
                .values_panic([
                    Uuid::now_v7().into(),
                    tenant_id.into(),
                    name.into(),
                    "releases_docker".into(),
                    config.into(),
                    now.into(),
                    now.into(),
                ])
                .to_owned(),
        )
        .await
        .expect("seed plugin_configs row");
    }

    async fn seed_plugin_type_setting(
        db: &sea_orm::DatabaseConnection,
        tenant_id: Uuid,
        plugin_type: &str,
        config: &str,
        now: time::OffsetDateTime,
    ) {
        db.execute(
            &Query::insert()
                .into_table(Alias::new("plugin_type_settings"))
                .columns([
                    Alias::new("id"),
                    Alias::new("tenant_id"),
                    Alias::new("plugin_type"),
                    Alias::new("config"),
                    Alias::new("created_at"),
                    Alias::new("updated_at"),
                ])
                .values_panic([
                    Uuid::now_v7().into(),
                    tenant_id.into(),
                    plugin_type.into(),
                    config.into(),
                    now.into(),
                    now.into(),
                ])
                .to_owned(),
        )
        .await
        .expect("seed plugin_type_settings row");
    }

    async fn seed_instance_plugin_setting(
        db: &sea_orm::DatabaseConnection,
        plugin_type_id: &str,
        config: &str,
        now: time::OffsetDateTime,
    ) {
        db.execute(
            &Query::insert()
                .into_table(Alias::new("instance_plugin_setting"))
                .columns([
                    Alias::new("plugin_type_id"),
                    Alias::new("enabled"),
                    Alias::new("config"),
                    Alias::new("updated_at"),
                ])
                .values_panic([
                    plugin_type_id.into(),
                    true.into(),
                    config.into(),
                    now.into(),
                ])
                .to_owned(),
        )
        .await
        .expect("seed instance_plugin_setting row");
    }

    // Phase 1: at tip, seed one plaintext row per table, then revert all
    // three encryption migrations in one shot — proves a clean three-step
    // down over plaintext data on both backends.
    //
    // `plugin_configs.name` is unique per (tenant_id, name) among
    // non-deactivated rows, and `plugin_type_settings.plugin_type` is unique
    // per (tenant_id, plugin_type); the down/up round trip only changes
    // column TYPES, so these rows survive into phase 2 below — phase 2 must
    // use distinct key values or it collides with these unique indexes.
    seed_plugin_config(
        &harness.db,
        harness.tenant_id,
        "subpass3-combined-test-plain",
        r#"{"foo":"bar"}"#,
        now,
    )
    .await;
    seed_plugin_type_setting(
        &harness.db,
        harness.tenant_id,
        "subpass3-combined-test-plain",
        r#"{"foo":"bar"}"#,
        now,
    )
    .await;
    seed_instance_plugin_setting(&harness.db, "subpass3.plain", r#"{"foo":"bar"}"#, now).await;

    // Revert the ENC block plus any migrations registered after it (e.g. a later,
    // unrelated data-migration appended to the tip), landing right before idx1.
    Migrator::down(
        &harness.db,
        Some(u32::try_from(MIGRATION_NAMES.len()).expect("fits u32") + after_block),
    )
    .await
    .expect("down over plaintext rows must succeed on both backends");

    // Re-apply exactly the three ENC migrations so the tip is back at
    // m20260812_000003 for phase 2 — not `up(&db, None)`, which would also
    // re-apply any migrations registered after the block.
    Migrator::up(
        &harness.db,
        Some(u32::try_from(MIGRATION_NAMES.len()).expect("fits u32")),
    )
    .await
    .expect("re-apply the three encryption migrations");

    // Phase 2: seed an ENC:-prefixed row per table, using key values distinct
    // from phase 1's (still-present) rows, and confirm each migration's
    // single-step down refuses, one at a time, walking the tip backward:
    // instance_plugin_setting -> plugin_type_settings -> plugin_configs.
    seed_instance_plugin_setting(&harness.db, "subpass3.enc", "ENC:v3:deadbeef", now).await;
    seed_plugin_type_setting(
        &harness.db,
        harness.tenant_id,
        "subpass3-combined-test-enc",
        "ENC:v3:deadbeef",
        now,
    )
    .await;
    seed_plugin_config(
        &harness.db,
        harness.tenant_id,
        "subpass3-combined-test-enc",
        "ENC:v3:deadbeef",
        now,
    )
    .await;

    // instance_plugin_setting (tip: m20260812_000003).
    let err = Migrator::down(&harness.db, Some(1))
        .await
        .expect_err("down must refuse while instance_plugin_setting holds an ENC: row");
    let msg = err.to_string();
    assert!(
        msg.contains("instance_plugin_setting"),
        "error must name instance_plugin_setting; got: {msg}"
    );
    harness
        .db
        .execute(
            &Query::delete()
                .from_table(Alias::new("instance_plugin_setting"))
                .and_where(Expr::col(Alias::new("plugin_type_id")).eq("subpass3.enc"))
                .to_owned(),
        )
        .await
        .expect("delete the ENC: instance_plugin_setting row");
    Migrator::down(&harness.db, Some(1))
        .await
        .expect("instance_plugin_setting down must succeed once no ENC: rows remain");

    // plugin_type_settings (tip: m20260812_000002).
    let err = Migrator::down(&harness.db, Some(1))
        .await
        .expect_err("down must refuse while plugin_type_settings holds an ENC: row");
    let msg = err.to_string();
    assert!(
        msg.contains("plugin_type_settings"),
        "error must name plugin_type_settings; got: {msg}"
    );
    harness
        .db
        .execute(
            &Query::delete()
                .from_table(Alias::new("plugin_type_settings"))
                .and_where(Expr::col(Alias::new("config")).eq("ENC:v3:deadbeef"))
                .to_owned(),
        )
        .await
        .expect("delete the ENC: plugin_type_settings row");
    Migrator::down(&harness.db, Some(1))
        .await
        .expect("plugin_type_settings down must succeed once no ENC: rows remain");

    // plugin_configs (tip: m20260812_000001).
    let err = Migrator::down(&harness.db, Some(1))
        .await
        .expect_err("down must refuse while plugin_configs holds an ENC: row");
    let msg = err.to_string();
    assert!(
        msg.contains("plugin_configs"),
        "error must name plugin_configs; got: {msg}"
    );
    // No cleanup needed: the refused down() returns its error before
    // performing any schema change. By this point m20260812_000003 and
    // m20260812_000002 were already reverted (and left reverted) above;
    // only m20260812_000001 (plugin_configs) is still applied. The harness
    // is torn down (dropped SQLite file / discarded testcontainer) right
    // after this test, so no re-migration to full tip is needed here.
}

db_test!(
    encrypt_config_columns_down,
    test_encrypt_config_columns_down
);

/// Revert the canonicalize migration and every later one. Computed steps,
/// never `Some(1)` (that reverts whichever migration is LAST-applied) —
/// mirrors `test_drop_permissions_down_recreates_schema` in this file.
async fn rewind_canonicalize(db: &sea_orm::DatabaseConnection) {
    use sea_orm_migration::MigratorTrait as _;
    use uptrakit_shared_db::migration::Migrator;

    let total = Migrator::migrations().len();
    let idx = Migrator::migrations()
        .iter()
        .position(|m| m.name() == "m20260926_000001_canonicalize_user_emails")
        .expect("canonicalize migration must be registered");
    let steps =
        <u32 as std::convert::TryFrom<usize>>::try_from(total - idx).expect("steps fit u32");
    Migrator::down(db, Some(steps))
        .await
        .expect("rewind canonicalize migration");
}

async fn insert_raw_user(db: &sea_orm::DatabaseConnection, id: uuid::Uuid, email: &str) {
    raw_user_insert(db, id, email)
        .await
        .expect("insert raw user");
}

async fn try_insert_raw_user(
    db: &sea_orm::DatabaseConnection,
    email: &str,
) -> Result<sea_orm::ExecResult, sea_orm::DbErr> {
    raw_user_insert(db, uuid::Uuid::now_v7(), email).await
}

async fn raw_user_insert(
    db: &sea_orm::DatabaseConnection,
    id: uuid::Uuid,
    email: &str,
) -> Result<sea_orm::ExecResult, sea_orm::DbErr> {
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

async fn insert_raw_email_change_request(db: &sea_orm::DatabaseConnection, user_id: uuid::Uuid) {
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
                uuid::Uuid::now_v7().into(),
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

async fn insert_raw_pending_oidc_registration(db: &sea_orm::DatabaseConnection) {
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
                uuid::Uuid::now_v7().into(),
                "reg-code-hash".into(),
                uuid::Uuid::now_v7().into(),
                "subject-1".into(),
                "Pending-Reg@X.com".into(),
                serde_json::json!([]).into(),
                now.into(),
                expires.into(),
            ])
            .to_owned(),
    )
    .await
    .expect("insert pending_oidc_registrations row");
}

async fn insert_raw_pending_account_link(db: &sea_orm::DatabaseConnection, user_id: uuid::Uuid) {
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
                uuid::Uuid::now_v7().into(),
                "link-token-hash".into(),
                uuid::Uuid::now_v7().into(),
                "subject-2".into(),
                "Pending-Link@X.com".into(),
                user_id.into(),
                serde_json::json!([]).into(),
                now.into(),
                expires.into(),
            ])
            .to_owned(),
    )
    .await
    .expect("insert pending_account_links row");
}

async fn select_email_by_id(db: &sea_orm::DatabaseConnection, id: uuid::Uuid) -> String {
    use sea_orm::sea_query::{Expr, ExprTrait as _};

    db.query_one(
        &Query::select()
            .column(Alias::new("email"))
            .from(Alias::new("users"))
            .and_where(Expr::col(Alias::new("id")).eq(id))
            .to_owned(),
    )
    .await
    .expect("select email by id")
    .expect("user row must exist")
    .try_get::<String>("", "email")
    .expect("email column")
}

async fn select_all_emails(db: &sea_orm::DatabaseConnection) -> Vec<String> {
    db.query_all(
        &Query::select()
            .column(Alias::new("email"))
            .from(Alias::new("users"))
            .order_by(Alias::new("email"), Order::Asc)
            .to_owned(),
    )
    .await
    .expect("select all emails")
    .into_iter()
    .map(|row| row.try_get::<String>("", "email").expect("email column"))
    .collect()
}

async fn count_rows(db: &sea_orm::DatabaseConnection, table: &str) -> usize {
    db.query_all(
        &Query::select()
            .column(Alias::new("id"))
            .from(Alias::new(table))
            .to_owned(),
    )
    .await
    .expect("count query")
    .len()
}

/// Success path on both backends. Rewind the canonicalize migration, seed a
/// mixed-case user and one row in each pending table, and re-run the
/// production runner. The user email must be canonical, the pending tables
/// must be empty, and the `lower(email)` index must reject a case variant.
async fn test_email_canonicalize_up_normalizes(harness: &TestHarness) {
    use uptrakit_shared_db::migration::run_migrations;

    rewind_canonicalize(&harness.db).await;
    let user_id = uuid::Uuid::now_v7();
    insert_raw_user(&harness.db, user_id, " MiXeD@Case.COM ").await;
    insert_raw_pending_oidc_registration(&harness.db).await;
    insert_raw_pending_account_link(&harness.db, user_id).await;
    insert_raw_email_change_request(&harness.db, user_id).await;
    for table in [
        "pending_oidc_registrations",
        "pending_account_links",
        "email_change_requests",
    ] {
        assert_eq!(
            count_rows(&harness.db, table).await,
            1,
            "fixture must seed one {table} row"
        );
    }

    run_migrations(&harness.db)
        .await
        .expect("canonicalize migration must succeed");

    assert_eq!(
        select_email_by_id(&harness.db, user_id).await,
        "mixed@case.com"
    );
    for table in [
        "pending_oidc_registrations",
        "pending_account_links",
        "email_change_requests",
    ] {
        assert_eq!(
            count_rows(&harness.db, table).await,
            0,
            "{table} must be emptied by up()"
        );
    }
    // The BINARY unique constraint on `email` accepts this variant. Only the
    // backstop index can reject it.
    let err = try_insert_raw_user(&harness.db, "MIXED@case.com")
        .await
        .expect_err("uix_users_lower_email must reject a case variant");
    assert!(
        err.to_string().contains("uix_users_lower_email"),
        "rejection must come from the backstop index, got: {err}"
    );
}

/// Collision abort and rollback on both backends. The harness DB is fully
/// migrated; rewind the canonicalize migration and any later ones (its
/// down() drops only the index), seed a colliding pair raw, and re-run the
/// production runner.
async fn test_email_canonicalize_collision_aborts(harness: &TestHarness) {
    use uptrakit_shared_db::migration::run_migrations;

    rewind_canonicalize(&harness.db).await;
    let first = uuid::Uuid::now_v7();
    insert_raw_user(&harness.db, first, "Duplicate@x.com").await;
    insert_raw_user(&harness.db, uuid::Uuid::now_v7(), "duplicate@x.com").await;
    // Deleted by the migration before its collision check: survives only
    // when the whole run rolls back (see the file-backed SQLite test).
    insert_raw_email_change_request(&harness.db, first).await;

    let err = run_migrations(&harness.db)
        .await
        .expect_err("collision must abort");
    let msg = err.to_string();
    assert!(
        msg.contains("canonical email collision"),
        "unexpected error: {msg}"
    );
    // One group of two rows: a Postgres checker that ran two grouping passes
    // would name each row twice.
    assert_eq!(
        msg.matches("user_id=").count(),
        2,
        "pair must be reported once: {msg}"
    );
    assert_eq!(count_rows(&harness.db, "email_change_requests").await, 1);
    let emails = select_all_emails(&harness.db).await;
    assert!(
        emails.contains(&"Duplicate@x.com".to_string()),
        "rolled-back rows must be unchanged"
    );
}

/// Happy path + the Postgres-only Unicode pre-check divergence. On Postgres a
/// pair distinct under the ASCII invariant (`Ä@x` / ` ä@x`) must abort via the
/// FRIENDLY Postgres grouping key (ids named) — never via a raw duplicate-key
/// from CREATE UNIQUE INDEX. The leading space matters: `normalize` trims it
/// before the index sees the value, so a key without trimming misses the pair.
/// On SQLite (ASCII lower()) the pair is index-distinct after the trim and
/// the migration must SUCCEED, keeping both rows.
async fn test_email_canonicalize_unicode_pair(harness: &TestHarness) {
    use sea_orm::DbBackend;
    use uptrakit_shared_db::migration::run_migrations;

    rewind_canonicalize(&harness.db).await;
    insert_raw_user(&harness.db, uuid::Uuid::now_v7(), "Ä@x.com").await;
    insert_raw_user(&harness.db, uuid::Uuid::now_v7(), " ä@x.com").await;

    let result = run_migrations(&harness.db).await;
    match harness.db.get_database_backend() {
        DbBackend::Postgres => {
            let err = result.expect_err("unicode pair must abort on Postgres");
            let msg = err.to_string();
            assert!(
                msg.contains("canonical email collision"),
                "must be the friendly abort: {msg}"
            );
            assert!(
                !msg.contains("duplicate key"),
                "must not be the raw index error: {msg}"
            );
        }
        _ => {
            result.expect("unicode pair is legal on SQLite");
            assert_eq!(select_all_emails(&harness.db).await.len(), 2);
        }
    }
}

/// `down()` drops only the backstop index, on both backends. Before the
/// rewind, the `lower(email)` index rejects a case-only variant. After it,
/// the same insert succeeds and the pre-existing row is still there.
async fn test_email_canonicalize_down_drops_index_only(harness: &TestHarness) {
    let keep = uuid::Uuid::now_v7();
    insert_raw_user(&harness.db, keep, "keep@x.com").await;
    insert_raw_user(&harness.db, uuid::Uuid::now_v7(), "variant@x.com").await;

    let rejected = try_insert_raw_user(&harness.db, "Variant@x.com").await;
    assert!(
        rejected.is_err(),
        "the lower(email) index must reject a case-only variant before down()"
    );

    rewind_canonicalize(&harness.db).await;

    try_insert_raw_user(&harness.db, "Variant@x.com")
        .await
        .expect("down() must drop the lower(email) index");
    let emails = select_all_emails(&harness.db).await;
    for expected in ["keep@x.com", "variant@x.com", "Variant@x.com"] {
        assert!(
            emails.contains(&expected.to_owned()),
            "down() must keep the users table and its rows: missing {expected} in {emails:?}"
        );
    }
}

db_test!(
    email_canonicalize_up_normalizes,
    test_email_canonicalize_up_normalizes
);
db_test!(
    email_canonicalize_down_drops_index_only,
    test_email_canonicalize_down_drops_index_only
);
db_test!(
    email_canonicalize_collision_aborts,
    test_email_canonicalize_collision_aborts
);
db_test!(
    email_canonicalize_unicode_pair,
    test_email_canonicalize_unicode_pair
);
