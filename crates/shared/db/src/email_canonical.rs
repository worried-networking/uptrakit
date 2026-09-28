//! Canonical-email collision checking and normalization for `users.email`.
//!
//! Entity-free by design (the migration replay rule): operates on `(id, email)`
//! via `Alias` idents and raw `QueryResult` rows, never `user::Model` — a
//! migration referencing the live entity breaks fresh installs as soon as a
//! later migration adds a `users` column. Shared by the canonicalize migration
//! (`check_collisions` + `normalize`) and the `db-migrate` copy tool's
//! source-side pre-check (`check_collisions` only: the source may be a
//! read-only backup).

use sea_orm::sea_query::{Alias, CaseStatement, Expr, ExprTrait, Query};
use sea_orm::{ConnectionTrait, DbBackend, DbErr};
use uptrakit_shared_types::MaskedEmail;
use uuid::Uuid;

/// One group of user rows whose emails collide under a lowercasing form.
pub struct EmailCollisionGroup {
    /// Colliding rows as `(user id, masked email)` pairs.
    pub rows: Vec<(Uuid, String)>,
}

/// Render collision groups as the operator-facing abort message.
///
/// Emails are masked (workspace policy: emails are maskable PII in logs);
/// user IDs are sufficient for the operator runbook.
pub fn format_collision_message(groups: &[EmailCollisionGroup]) -> String {
    let rendered: Vec<String> = groups
        .iter()
        .map(|g| {
            let rows: Vec<String> = g
                .rows
                .iter()
                .map(|(id, masked)| format!("user_id={id} email={masked}"))
                .collect();
            format!("[{}]", rows.join("; "))
        })
        .collect();
    format!(
        "canonical email collision: {}; resolve duplicates manually (delete one row or change \
         its email), then re-run migrations via --migrate-and-exit",
        rendered.join(", ")
    )
}

/// Load all `(id, email)` pairs and report groups that collide under
/// [`MaskedEmail::canonical_form`]. On PostgreSQL the grouping key is the
/// canonical form lowercased per character (`char::to_lowercase`, no
/// context rule such as the final-sigma rule of `str::to_lowercase`, like
/// Postgres `lower()`): the backstop
/// index's `lower()` is Unicode-aware there and sees each value AFTER
/// `normalize` trims it, so a pair distinct under the ASCII invariant
/// (`Ä@x` / ` ä@x`) would pass a canonical-only pre-check yet kill
/// `CREATE UNIQUE INDEX` with a raw duplicate-key error naming no rows —
/// this friendly check must catch it first. That key groups every pair the
/// canonical key groups, so Postgres uses it INSTEAD of the canonical key:
/// running both would report each ASCII-case pair twice. SQLite's `lower()`
/// is ASCII-only and cannot diverge, so it keeps the canonical key. Zero
/// extra queries either way.
///
/// `index_backend` selects the key, not `db`'s own backend: the `db-migrate`
/// copy reads a SQLite source whose rows land in a Postgres target index.
/// Residual gap, accepted: Postgres `lower()` follows the database's
/// `LC_CTYPE`. Under the `C` locale it is ASCII-only and this key
/// over-reports (a safe false abort that names the rows); a libc/ICU locale
/// whose case mapping differs from Rust's for a rare code point can still
/// reach the raw index error. Conversely, under an ICU or PG18
/// `PG_UNICODE_FAST` provider, context rules (final sigma) can make this key
/// over-report, which is also a safe false abort that names the rows.
///
/// # Errors
///
/// Returns any database error from the underlying select.
pub async fn check_collisions<C: ConnectionTrait>(
    db: &C,
    index_backend: DbBackend,
) -> Result<Vec<EmailCollisionGroup>, DbErr> {
    let select = Query::select()
        .columns([Alias::new("id"), Alias::new("email")])
        .from(Alias::new("users"))
        .to_owned();
    let rows = db.query_all(&select).await?;

    let mut loaded: Vec<(Uuid, MaskedEmail)> = Vec::with_capacity(rows.len());
    for row in &rows {
        let id: Uuid = row.try_get("", "id")?;
        let email: MaskedEmail = row.try_get("", "email")?;
        loaded.push((id, email));
    }

    let groups = if index_backend == DbBackend::Postgres {
        group_by_key(&loaded, |e| {
            MaskedEmail::canonical_form(e.expose_email())
                .chars()
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
    } else {
        group_by_key(&loaded, |e| MaskedEmail::canonical_form(e.expose_email()))
    };
    Ok(groups)
}

fn group_by_key(
    loaded: &[(Uuid, MaskedEmail)],
    key: impl Fn(&MaskedEmail) -> String,
) -> Vec<EmailCollisionGroup> {
    let mut by_key: std::collections::BTreeMap<String, Vec<(Uuid, String)>> =
        std::collections::BTreeMap::new();
    for (id, email) in loaded {
        by_key
            .entry(key(email))
            .or_default()
            .push((*id, format!("{email}")));
    }
    by_key
        .into_values()
        .filter(|rows| rows.len() > 1)
        .map(|rows| EmailCollisionGroup { rows })
        .collect()
}

/// Maximum rows per CASE-batched UPDATE issued by [`normalize`]. Each row
/// binds 3 parameters (the `id` equality check, the canonical value, and the
/// row's `id` in the `IN (...)` list); SQLite's default bound-parameter limit
/// is 32766 and Postgres's is 65535, so 1000 rows (3000 binds) stays well
/// under both.
const NORMALIZE_UPDATE_CHUNK_SIZE: usize = 1000;

/// Issue one CASE-batched UPDATE per chunk of `chunk_size` rows. A chunk must
/// never be empty: `slice::chunks` never yields an empty slice for a
/// non-empty `chunk_size`, so an empty `to_update` issues no statement at
/// all — sea_query renders an empty `CaseStatement`'s `ELSE` arm with no
/// `WHEN`, which is invalid SQL, so that case must never reach `db.execute`.
async fn apply_updates_in_chunks<C: ConnectionTrait>(
    db: &C,
    to_update: &[(Uuid, String)],
    chunk_size: usize,
) -> Result<(), DbErr> {
    for chunk in to_update.chunks(chunk_size) {
        let mut case = CaseStatement::new();
        for (id, canonical) in chunk {
            case = case.case(
                Expr::col(Alias::new("id")).eq(*id),
                Expr::val(canonical.clone()),
            );
        }
        let case = case.finally(Expr::col(Alias::new("email")));
        let ids: Vec<Uuid> = chunk.iter().map(|(id, _)| *id).collect();
        let update = Query::update()
            .table(Alias::new("users"))
            .value(Alias::new("email"), case)
            .and_where(Expr::col(Alias::new("id")).is_in(ids))
            .to_owned();
        db.execute(&update).await?;
    }
    Ok(())
}

/// Check for collisions, then rewrite every non-canonical `users.email` to its
/// canonical form. Never merges rows; never validates or rejects an existing
/// row (a row whose canonical form fails the `FromStr` validation survives,
/// with a masked warning — silence there would hide that the account is
/// unreachable by email-keyed login until an operator fixes it).
///
/// Transient-collision safety: unique constraints are checked per row as each
/// CASE-batched UPDATE chunk writes it, chunks running in sequence over rows
/// already covered by the pre-check above, so a collision against the BINARY
/// unique constraint would still need some row's new canonical value to equal
/// another row's current value; if that row is already canonical the
/// pre-check caught the pair, and if not, a canonical value cannot equal a
/// non-canonical one. The proof holds only because the pre-check and this
/// update use the SAME Rust function — do not split them across SQL and Rust.
///
/// # Errors
///
/// Returns `DbErr::Custom` with [`format_collision_message`] output when
/// collisions exist, or any database error from the reads/writes.
pub async fn normalize<C: ConnectionTrait>(db: &C) -> Result<(), DbErr> {
    let groups = check_collisions(db, db.get_database_backend()).await?;
    if !groups.is_empty() {
        return Err(DbErr::Custom(format_collision_message(&groups)));
    }

    let select = Query::select()
        .columns([Alias::new("id"), Alias::new("email")])
        .from(Alias::new("users"))
        .to_owned();
    let rows = db.query_all(&select).await?;

    let mut changed = 0u64;
    // Rewrite is a series of CASE-batched UPDATEs: the loop below only
    // computes each row's canonical value and collects the ones that
    // changed; the actual writes happen after the loop, one statement per
    // chunk of at most `NORMALIZE_UPDATE_CHUNK_SIZE` rows.
    let mut to_update: Vec<(Uuid, String)> = Vec::new();
    for row in &rows {
        let id: Uuid = row.try_get("", "id")?;
        let email: MaskedEmail = row.try_get("", "email")?;
        let canonical = MaskedEmail::canonical_form(email.expose_email());

        if canonical.parse::<MaskedEmail>().is_err() {
            tracing::warn!(
                user_id = %id,
                email = %email,
                "user email fails canonical validation; no ingress path can produce a matching \
                 parse — the account is unreachable by email-keyed login until an operator fixes \
                 the row"
            );
        }

        if canonical != email.expose_email() {
            // Intent tense: this line is emitted inside the migration
            // transaction — a rollback can undo the write while journald
            // keeps the line.
            tracing::info!(
                user_id = %id,
                before = %email,
                after = %email.canonicalized(),
                "normalizing user email to canonical form"
            );
            to_update.push((id, canonical));
            changed += 1;
        }
    }

    apply_updates_in_chunks(db, &to_update, NORMALIZE_UPDATE_CHUNK_SIZE).await?;

    tracing::info!(
        rows = rows.len(),
        changed,
        "user email normalization pass complete"
    );
    Ok(())
}

#[cfg(test)]
#[cfg(feature = "migration")]
#[cfg(feature = "db-sqlite")]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use sea_orm::{
        ConnectOptions, ConnectionTrait, Database, DatabaseConnection, MockDatabase, Value,
    };
    use sea_orm_migration::prelude::MigratorTrait;
    use tracing_test::traced_test;

    use super::*;
    use crate::migration::Migrator;

    /// Migrates up to, but not including, the canonicalize migration: these
    /// tests exercise the helper on pre-migration data, and that migration's
    /// `uix_users_lower_email` backstop index rejects colliding fixtures.
    async fn test_db() -> DatabaseConnection {
        let opt = ConnectOptions::new("sqlite::memory:");
        let db = Database::connect(opt).await.expect("test db");
        let idx = Migrator::migrations()
            .iter()
            .position(|m| m.name() == "m20260926_000001_canonicalize_user_emails")
            .expect("canonicalize migration must be registered");
        let steps: u32 = idx.try_into().expect("migration index fits u32");
        Migrator::up(&db, Some(steps))
            .await
            .expect("run prefix migrations");
        db
    }

    async fn insert_raw_user(db: &sea_orm::DatabaseConnection, id: Uuid, email: &str) {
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
        db.execute(&stmt).await.expect("insert raw user");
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

    fn ids_of(group: &EmailCollisionGroup) -> BTreeSet<Uuid> {
        group.rows.iter().map(|(id, _)| *id).collect()
    }

    #[tokio::test]
    async fn check_reports_ascii_case_collisions() {
        let db = test_db().await;
        let id_a = Uuid::now_v7();
        let id_b = Uuid::now_v7();
        insert_raw_user(&db, id_a, "Duplicate@x.com").await;
        insert_raw_user(&db, id_b, "duplicate@x.com").await;

        let groups = check_collisions(&db, DbBackend::Sqlite)
            .await
            .expect("check collisions");
        assert_eq!(groups.len(), 1);
        assert_eq!(ids_of(&groups[0]), BTreeSet::from([id_a, id_b]));

        let message = format_collision_message(&groups);
        assert!(message.contains(&id_a.to_string()));
        assert!(message.contains(&id_b.to_string()));
        assert!(message.contains("dup***@x.com"));
        assert!(message.contains("Dup***@x.com"));
        assert!(!message.contains("duplicate@x.com"));
        assert!(!message.contains("Duplicate@x.com"));
        assert!(
            message.contains("re-run migrations via --migrate-and-exit"),
            "abort message must tell the operator how to resume: {message}"
        );
    }

    #[tokio::test]
    async fn check_reports_whitespace_collisions() {
        let db = test_db().await;
        let id_a = Uuid::now_v7();
        let id_b = Uuid::now_v7();
        insert_raw_user(&db, id_a, "dup@x.com").await;
        insert_raw_user(&db, id_b, "  dup@x.com").await;

        let groups = check_collisions(&db, DbBackend::Sqlite)
            .await
            .expect("check collisions");
        assert_eq!(groups.len(), 1);
        assert_eq!(ids_of(&groups[0]), BTreeSet::from([id_a, id_b]));
    }

    #[tokio::test]
    async fn check_clean_on_distinct_rows() {
        let db = test_db().await;
        insert_raw_user(&db, Uuid::now_v7(), "a@x.com").await;
        insert_raw_user(&db, Uuid::now_v7(), "b@x.com").await;

        let groups = check_collisions(&db, DbBackend::Sqlite)
            .await
            .expect("check collisions");
        assert!(groups.is_empty());
    }

    #[tokio::test]
    async fn check_postgres_key_trims_then_unicode_lowercases() {
        // Ä@x.com / ä@x.com (leading space): distinct under the ASCII-only
        // canonical key, but collide under Postgres's Unicode-aware lower().
        let db = test_db().await;
        let id_a = Uuid::now_v7();
        let id_b = Uuid::now_v7();
        insert_raw_user(&db, id_a, "Ä@x.com").await;
        insert_raw_user(&db, id_b, " ä@x.com").await;

        let pg_groups = check_collisions(&db, DbBackend::Postgres)
            .await
            .expect("check collisions (postgres key)");
        assert_eq!(pg_groups.len(), 1);
        assert_eq!(ids_of(&pg_groups[0]), BTreeSet::from([id_a, id_b]));

        let sqlite_groups = check_collisions(&db, DbBackend::Sqlite)
            .await
            .expect("check collisions (sqlite key)");
        assert!(sqlite_groups.is_empty());

        // Fresh DB: ASCII-case pair must produce exactly one group under the
        // Postgres key (not two), i.e. the message must contain exactly two
        // `user_id=` entries.
        let db2 = test_db().await;
        let id_c = Uuid::now_v7();
        let id_d = Uuid::now_v7();
        insert_raw_user(&db2, id_c, "Duplicate@x.com").await;
        insert_raw_user(&db2, id_d, "duplicate@x.com").await;
        let ascii_groups = check_collisions(&db2, DbBackend::Postgres)
            .await
            .expect("check collisions (postgres key, ascii pair)");
        assert_eq!(ascii_groups.len(), 1);
        assert_eq!(ascii_groups[0].rows.len(), 2);
        let message = format_collision_message(&ascii_groups);
        assert_eq!(message.matches("user_id=").count(), 2);

        // Fresh DB: Greek final-sigma-style pair (context rule) still
        // collides under the Postgres key.
        let db3 = test_db().await;
        let id_e = Uuid::now_v7();
        let id_f = Uuid::now_v7();
        insert_raw_user(&db3, id_e, "ΑΣ@x.com").await;
        insert_raw_user(&db3, id_f, "ασ@x.com").await;
        let greek_groups = check_collisions(&db3, DbBackend::Postgres)
            .await
            .expect("check collisions (postgres key, greek pair)");
        assert_eq!(greek_groups.len(), 1);
        assert_eq!(greek_groups[0].rows.len(), 2);
    }

    #[tokio::test]
    async fn normalize_rewrites_only_non_canonical() {
        let db = test_db().await;
        let id_mixed = Uuid::now_v7();
        let id_fine = Uuid::now_v7();
        insert_raw_user(&db, id_mixed, "MiXeD@Case.COM").await;
        insert_raw_user(&db, id_fine, "already@fine.com").await;

        normalize(&db).await.expect("normalize");

        assert_eq!(select_email(&db, id_mixed).await, "mixed@case.com");
        assert_eq!(select_email(&db, id_fine).await, "already@fine.com");
    }

    #[tokio::test]
    async fn normalize_aborts_on_collision() {
        let db = test_db().await;
        let id_a = Uuid::now_v7();
        let id_b = Uuid::now_v7();
        let id_other = Uuid::now_v7();
        insert_raw_user(&db, id_a, "Duplicate@x.com").await;
        insert_raw_user(&db, id_b, "duplicate@x.com").await;
        insert_raw_user(&db, id_other, "Other@x.com").await;

        let err = normalize(&db).await.expect_err("must abort on collision");
        match err {
            DbErr::Custom(msg) => assert!(msg.starts_with("canonical email collision")),
            other => panic!("expected DbErr::Custom, got {other:?}"),
        }

        assert_eq!(select_email(&db, id_other).await, "Other@x.com");
    }

    #[tokio::test]
    async fn normalize_uses_connection_backend_key() {
        // normalize() calls check_collisions(db, db.get_database_backend()),
        // so on a SQLite connection it must use the SQLite key
        // (canonical_form: trim + ASCII-lowercase), not the Postgres key —
        // otherwise this ASCII-distinct pair would be reported as a
        // collision and normalize() would abort instead of succeeding.
        let db = test_db().await;
        let id_a = Uuid::now_v7();
        let id_b = Uuid::now_v7();
        insert_raw_user(&db, id_a, "Ä@x.com").await;
        insert_raw_user(&db, id_b, " ä@x.com").await;

        normalize(&db).await.expect("normalize");

        assert_eq!(select_email(&db, id_a).await, "Ä@x.com");
        assert_eq!(select_email(&db, id_b).await, "ä@x.com");
    }

    /// `#[traced_test]` captures the `tracing::warn!` for a survivor row
    /// whose canonical form fails `FromStr`. The warn must carry the masked
    /// form (`MaskedEmail`'s `Display`). No log line may carry the raw
    /// stored value.
    #[traced_test]
    #[tokio::test]
    async fn normalize_tolerates_invalid_survivor() {
        let db = test_db().await;
        let id = Uuid::now_v7();
        insert_raw_user(&db, id, "  No-At-Sign ").await;

        normalize(&db)
            .await
            .expect("normalize tolerates invalid row");

        assert_eq!(select_email(&db, id).await, "no-at-sign");
        // The per-row "normalizing" info line also carries the masked form,
        // so only a line that has both the WARN level and the warn text
        // proves that the warn fired.
        logs_assert(|lines: &[&str]| {
            let warned = lines.iter().any(|line| {
                line.contains("WARN")
                    && line.contains("fails canonical validation")
                    && line.contains("No-***")
            });
            if warned {
                Ok(())
            } else {
                Err("no WARN line names the masked invalid survivor".to_owned())
            }
        });
        assert!(
            !logs_contain("No-At-Sign"),
            "warn log must never contain the raw stored email"
        );
    }

    /// `#[traced_test]` captures the per-row info line and the summary line.
    /// The per-row line uses intent tense and carries the user ID and the
    /// masked before/after forms. Only a changed row gets a per-row line. No
    /// log line may carry the raw before or after value.
    #[traced_test]
    #[tokio::test]
    async fn normalize_logs_masked_intent_and_summary() {
        let db = test_db().await;
        let id_mixed = Uuid::now_v7();
        let id_fine = Uuid::now_v7();
        insert_raw_user(&db, id_mixed, "MixedCase@Example.COM").await;
        insert_raw_user(&db, id_fine, "already@fine.com").await;

        normalize(&db).await.expect("normalize");

        let id_text = id_mixed.to_string();
        logs_assert(|lines: &[&str]| {
            let per_row: Vec<&&str> = lines
                .iter()
                .filter(|line| line.contains("normalizing user email to canonical form"))
                .collect();
            let [line] = per_row.as_slice() else {
                return Err(format!("expected one per-row line, got {}", per_row.len()));
            };
            if !(line.contains("INFO")
                && line.contains(&id_text)
                && line.contains("before=Mix***@Example.COM")
                && line.contains("after=mix***@example.com"))
            {
                return Err(format!(
                    "per-row line lacks level, ID, or masked forms: {line}"
                ));
            }
            let summary = lines.iter().any(|line| {
                line.contains("INFO")
                    && line.contains("user email normalization pass complete")
                    && line.contains("rows=2")
                    && line.contains("changed=1")
            });
            if summary {
                Ok(())
            } else {
                Err("no INFO summary line with rows=2 changed=1".to_owned())
            }
        });
        assert!(
            !logs_contain("MixedCase@Example.COM"),
            "log must never contain the raw before value"
        );
        assert!(
            !logs_contain("mixedcase@example.com"),
            "log must never contain the raw after value"
        );
    }

    #[tokio::test]
    async fn normalize_postgres_backend_uses_unicode_key() {
        // normalize() derives its collision key from db.get_database_backend(),
        // so on a Postgres connection the key must be the Unicode-lowercased
        // canonical form (matching Postgres's own Unicode-aware lower()). A
        // normalize() that picked the SQLite key (ASCII-only) would treat this
        // pair as distinct and let both rows through to the raw unique-index
        // error instead of this friendly, row-naming abort.
        let id_a = Uuid::now_v7();
        let id_b = Uuid::now_v7();
        let row_a = BTreeMap::from([
            ("id".to_owned(), Value::from(id_a)),
            ("email".to_owned(), Value::from("Ä@x.com")),
        ]);
        let row_b = BTreeMap::from([
            ("id".to_owned(), Value::from(id_b)),
            ("email".to_owned(), Value::from(" ä@x.com")),
        ]);
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([vec![row_a, row_b]])
            .into_connection();

        let err = normalize(&db)
            .await
            .expect_err("must abort on Postgres-key collision");
        match err {
            DbErr::Custom(msg) => {
                assert!(msg.starts_with("canonical email collision"));
                assert!(msg.contains(&id_a.to_string()));
                assert!(msg.contains(&id_b.to_string()));
            }
            other => panic!("expected DbErr::Custom, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn normalize_rewrites_multiple_rows_in_one_pass() {
        let db = test_db().await;
        let id_first = Uuid::now_v7();
        let id_second = Uuid::now_v7();
        let id_third = Uuid::now_v7();
        let id_fourth = Uuid::now_v7();
        insert_raw_user(&db, id_first, "First@A.com").await;
        insert_raw_user(&db, id_second, "  second@b.com").await;
        insert_raw_user(&db, id_third, "THIRD@c.COM").await;
        insert_raw_user(&db, id_fourth, "fourth@d.com").await;

        normalize(&db).await.expect("normalize");

        // Kills mutations that keep only the last WHEN or reuse one value for
        // every WHEN: each row must read back its OWN canonical value.
        assert_eq!(select_email(&db, id_first).await, "first@a.com");
        assert_eq!(select_email(&db, id_second).await, "second@b.com");
        assert_eq!(select_email(&db, id_third).await, "third@c.com");
        assert_eq!(select_email(&db, id_fourth).await, "fourth@d.com");
    }

    #[tokio::test]
    async fn normalize_noop_when_nothing_to_rewrite() {
        // (a) fresh DB, empty users table.
        let db = test_db().await;
        normalize(&db).await.expect("normalize on empty table");

        // (b) only already-canonical rows: no rewrite, no change.
        let id_a = Uuid::now_v7();
        let id_b = Uuid::now_v7();
        insert_raw_user(&db, id_a, "a@x.com").await;
        insert_raw_user(&db, id_b, "b@x.com").await;

        normalize(&db)
            .await
            .expect("normalize with only canonical rows");

        assert_eq!(select_email(&db, id_a).await, "a@x.com");
        assert_eq!(select_email(&db, id_b).await, "b@x.com");
    }

    #[tokio::test]
    async fn apply_updates_in_chunks_rewrites_all_rows_across_chunk_boundaries() {
        // Chunk size 2 over 3 rows: exercises more than one chunk without
        // waiting for NORMALIZE_UPDATE_CHUNK_SIZE (1000) rows.
        let db = test_db().await;
        let id_a = Uuid::now_v7();
        let id_b = Uuid::now_v7();
        let id_c = Uuid::now_v7();
        insert_raw_user(&db, id_a, "a@x.com").await;
        insert_raw_user(&db, id_b, "b@x.com").await;
        insert_raw_user(&db, id_c, "c@x.com").await;

        let to_update = vec![
            (id_a, "a2@x.com".to_owned()),
            (id_b, "b2@x.com".to_owned()),
            (id_c, "c2@x.com".to_owned()),
        ];
        apply_updates_in_chunks(&db, &to_update, 2)
            .await
            .expect("chunked update");

        assert_eq!(select_email(&db, id_a).await, "a2@x.com");
        assert_eq!(select_email(&db, id_b).await, "b2@x.com");
        assert_eq!(select_email(&db, id_c).await, "c2@x.com");
    }
}
