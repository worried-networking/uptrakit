# Database Migrations

This guide covers everything a contributor needs to know to write, register, and test database
migrations for Uptrakit.

See also: [Testing](testing.md) for the test DB helper pattern.

---

## Where migrations live

All migration source files are in `crates/shared/db/src/migration/`.

The module is gated behind the `migration` feature flag of `uptrakit-shared-db`:

```toml
# In crates that need to run migrations (e.g. the controller binary):
uptrakit-shared-db = { path = "../../shared/db", features = ["migration"] }

# In test code only (e.g. web-api dev-dependencies):
[dev-dependencies]
uptrakit-shared-db = { path = "../../shared/db", features = ["migration", "db-sqlite"] }
```

The public entry point exposed by the feature is:

```rust
uptrakit_shared_db::migration::run_migrations(&db).await?;
```

The controller's `src/migration/mod.rs` is a thin wrapper that calls this function and maps the
error into the controller's `DbError` type. **Do not add migration files to the controller crate.**

---

## Naming convention

Migration filenames follow SeaORM's standard convention:

```text
m{YYYYMMDD}_{6-digit-sequence}_{short_description}.rs
```

Examples:

```text
m20260209_000001_initial.rs
m20260226_000001_add_some_feature.rs
```

- The date is the wall-clock date when you write the migration (UTC).
- The sequence resets to `000001` each day; increment it if multiple migrations land on the same
  day.
- The description uses `_` as a separator and should be short but unambiguous.

---

## Migration skeleton

Every migration file follows this pattern:

```rust
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(MyTable::Table)
                    .if_not_exists()
                    // ... columns ...
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(MyTable::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum MyTable {
    Table,
    Id,
    // ... other columns ...
}
```

---

## Timestamp Columns

All entity columns that store point-in-time values must use `time::OffsetDateTime`, backed by
SeaORM's `.timestamp()` column type (mapped to `TEXT` in SQLite via RFC 3339, and to the native
`TIMESTAMP` type on PostgreSQL).

```rust
// ✓ Correct
.col(ColumnDef::new(MyTable::CreatedAt).timestamp().not_null())
.col(ColumnDef::new(MyTable::UpdatedAt).timestamp().not_null())

// ✗ Wrong — i64 unix timestamps silently store 0 on clock error; lose timezone info
.col(ColumnDef::new(MyTable::CreatedAt).integer().not_null())
```

In entity models, use `time::OffsetDateTime` directly:

```rust
// ✓ Correct
pub created_at: time::OffsetDateTime,
pub updated_at: time::OffsetDateTime,

// ✗ Wrong — i64 unix timestamps are not acceptable for entity fields
pub created_at: i64,
```

Always stamp new rows with `time::OffsetDateTime::now_utc()`. Never use `SystemTime::now()` with
`.unwrap_or(0)`: a system-clock error silently produces the Unix epoch (1970-01-01), which is
indistinguishable from a real timestamp and makes stale-detection logic incorrect.

### Converting existing INTEGER timestamps

If an existing table stores timestamps as `INTEGER` (unix seconds), write a data migration using
SQLite's `strftime` function. `strftime` is builder-expressible via `Func::cust("strftime").arg(...)`
— it is not a genuine sea_query gap — so new code should build it that way rather than reaching for
`execute_unprepared()`. The raw form below is accepted only because it already lives inside a merged
migration's `up()`/`down()` body: rewriting a shipped migration risks live-vs-fresh-install
divergence, so **frozen merged migration** — not a claimed sea_query limitation — is the reason
`execute_unprepared()` is accepted here:

```rust
// Frozen merged migration: `strftime` is builder-expressible via `Func::cust`, but rewriting
// a shipped migration body risks live-vs-fresh-install divergence.
manager
    .get_connection()
    .execute_unprepared(
        "INSERT INTO my_table_new SELECT id, name, \
         strftime('%Y-%m-%dT%H:%M:%S+00:00', created_at, 'unixepoch'), \
         strftime('%Y-%m-%dT%H:%M:%S+00:00', updated_at, 'unixepoch') \
         FROM my_table",
    )
    .await?;
```

The reverse (`down()`) uses `CAST(strftime('%s', col) AS INTEGER)`.

---

## Foreign Key and Sort Column Indexing

Every column that appears in a `WHERE`, `JOIN ON`, or `ORDER BY` clause must have a standalone
index. SeaORM's `Index::create()` is the preferred API:

```rust
manager
    .create_index(
        Index::create()
            .name("idx_my_table_fk_col")
            .table(MyTable::Table)
            .col(MyTable::FkCol)
            .to_owned(),
    )
    .await?;
```

Always drop the index in `down()`:

```rust
manager
    .drop_index(
        Index::drop()
            .name("idx_my_table_fk_col")
            .table(MyTable::Table)
            .to_owned(),
    )
    .await?;
```

### Avoiding duplicate indexes

A `UNIQUE` constraint (created via `.unique_key()` on a column, `string_uniq()`, or
`Index::create().unique()`) already creates an implicit index in all three supported
backends (SQLite, PostgreSQL). Do **not** add a separate non-unique index on the same
column — it wastes disk space and slows every write:

```rust
// ✗ Wrong — the UNIQUE key already creates an index on "slug"
.col(ColumnDef::new(Tenant::Slug).string().not_null().unique_key())
// ... and then separately ...
manager.create_index(
    Index::create().name("idx_tenants_slug").table(Tenant::Table).col(Tenant::Slug)
        .to_owned(),
).await?;

// ✓ Correct — the unique constraint's implicit index is sufficient
.col(ColumnDef::new(Tenant::Slug).string().not_null().unique_key())
```

The only case where an explicit index alongside a unique constraint is justified is a
**partial (filtered) unique index**. Use `Index::create()` with `.and_where()` from the
`ConditionalStatement` trait (re-exported via `sea_orm_migration::prelude::*`):

```rust
manager
    .create_index(
        Index::create()
            .name("uq_plugin_configs_active_name")
            .table(PluginConfigs::Table)
            .col(PluginConfigs::TenantId)
            .col(PluginConfigs::Name)
            .unique()
            .and_where(Expr::col(PluginConfigs::DeactivatedAt).is_null())
            .to_owned(),
    )
    .await?;
```

### Composite indexes for multi-column queries

When a query filters or sorts on multiple columns together (e.g.
`WHERE user_id = ? ORDER BY expires_at`), create a composite index covering both columns
in query order:

```rust
manager
    .create_index(
        Index::create()
            .name("idx_sessions_user_expires")
            .table(Sessions::Table)
            .col(Sessions::UserId)       // equality filter — leftmost
            .col(Sessions::ExpiresAt)    // range/sort — second
            .to_owned(),
    )
    .await?;
```

Column order matters: put the equality-filtered column first; the range or sort column
second. The composite index also supports single-column lookups on the leftmost column.

### Checklist when adding a new table

For each new table, verify:

- Primary key column — always indexed (implicit for `PRIMARY KEY`)
- `tenant_id` column — included in composite PK or has a standalone index
- Every FK column referenced in `SELECT … WHERE fk = ?` or `JOIN … ON a.fk = b.id`
- Any column used in `ORDER BY` in API list endpoints (e.g. `created_at`)

---

## Composite foreign keys

When a table references another table via a composite primary key (e.g. `(host_id, software_item_id)`),
use `from_tbl`/`from_col`/`to_tbl`/`to_col` chaining on `ForeignKey::create()`:

```rust
manager
    .create_table(
        Table::create()
            .table(HostSoftwareItemPlugins::Table)
            .if_not_exists()
            // ... columns ...
            .foreign_key(
                &mut ForeignKey::create()
                    .name("fk_hsip_host_software_item")
                    .from_tbl(HostSoftwareItemPlugins::Table)
                    .from_col(HostSoftwareItemPlugins::HostId)
                    .from_col(HostSoftwareItemPlugins::SoftwareItemId)
                    .to_tbl(HostSoftwareItems::Table)
                    .to_col(HostSoftwareItems::HostId)
                    .to_col(HostSoftwareItems::SoftwareItemId)
                    .on_delete(ForeignKeyAction::Cascade)
                    .to_owned(),
            )
            .to_owned(),
    )
    .await?;
```

The single-column `.from(table, col)` / `.to(table, col)` shorthand only supports one column.
For composite keys, chain multiple `.from_col()` / `.to_col()` calls after `.from_tbl()` /
`.to_tbl()`.

---

## No raw SQL — use sea_query builders for DML

**Raw SQL strings are banned everywhere in this codebase**, including migrations and tests.
All DML (`INSERT`, `UPDATE`, `DELETE`, `SELECT`) that cannot be expressed with the SeaORM entity
API must use the **sea_query typed builder API** instead of `execute_unprepared()` or
`format!()`-constructed strings.

This rule is clippy-enforced: `clippy.toml` bans the raw-SQL entry points via
`disallowed-methods`/`disallowed-macros`. Exceptions require a taxonomy-conformant
`#[expect(..., reason)]` — the categories, granularity rules, and the merged-migration freeze
live in [coding-standards.md](coding-standards.md#raw-sql-ban-disallowed-methods--disallowed-macros),
which is the canonical home; this section keeps owning what qualifies as genuinely
inexpressible (category 1).

### Why

- Raw strings bypass the type system — a renamed column silently breaks a query at runtime.
- `format!()` SQL is a SQL-injection vector.
- sea_query builders adapt automatically to the active database dialect (SQLite / PostgreSQL).

### UUID values must be bound as BLOB — never interpolated as strings

This is the single most important rule for SQLite migrations.

SeaORM/sqlx reads `uuid`-typed columns via `sqlite3_column_blob()`. When a UUID is stored as a
36-character TEXT string (e.g. the result of `format!("'{uuid}'")`), the read fails at runtime
with `ParseByteLength { len: 36 }`.

**Always** pass UUID values through `uuid.into()` inside `values_panic([…])`. sea-query then
binds it as `Value::Uuid` which SQLite stores as a 16-byte BLOB — the same encoding the entity
reader expects.

```rust
// ✓ Correct — Uuid bound as 16-byte BLOB
manager.exec_stmt(
    Query::insert()
        .into_table(Alias::new("permissions"))
        .columns([Alias::new("id"), Alias::new("name")])
        .values_panic([Uuid::now_v7().into(), "my_perm".into()])
        .to_owned(),
)
.await?;

// ✗ WRONG — UUID embedded as TEXT literal; breaks SeaORM reads
db.execute_unprepared(&format!(
    "INSERT INTO permissions (id, name) VALUES ('{uuid}', 'my_perm')"
))
.await?;
```

### Dialect-portable uuid handling in data migrations (plugin migrations included)

Plugin-contributed migrations run on whichever backend is active — they must be dialect-portable
**and** bind-compatible with the entity layer:

- Declare uuid columns with the `.uuid()` builder (`uuid_text` on SQLite, `uuid` on Postgres),
  never raw `TEXT`. A `TEXT` column rejects the `Value::Uuid` binds every SeaORM entity write
  produces on Postgres.
- Generate new primary keys in Rust (`uuid::Uuid::now_v7()`) and bind them as `Value::Uuid`
  (`.into()`), never with backend SQL (`randomblob()`/`hex()` fail to parse on Postgres) and never
  as `.to_string()` (sqlx's SQLite uuid codec is blob-only — text uuid cells fail every entity read
  with `ParseByteLength { len: 36 }`).
- Read source rows with `txn.query_all(&Query::select()...)` and ordinal
  `<T>::try_get_by_index(row, n)` reads; accumulate every row into one batched `Query::insert()`
  (generating a fresh `now_v7()` id per row) and execute it once, guarded by a `!rows.is_empty()`
  check because a zero-row insert emits an empty `VALUES` list — a syntax error on both backends.
- Carried-over timestamps round-trip as `time::OffsetDateTime` values, never as strings.

Reference implementations: `m20260504_000001..3` + `m20260714_000001` in the Proxmox plugin's
`controller_migration.rs` (builder tables, Rust-side id generation, and the TEXT→BLOB repair),
alongside the `m20260307_000001` / `m20260308_000002` precedents in this crate.

### INSERT via sea_query

In a `MigrationTrait` impl use `manager.exec_stmt(stmt)`, which takes ownership of the built
statement:

```rust
use sea_orm_migration::prelude::*;

#[derive(DeriveIden)]
enum MyTable {
    Table,
    Id,
    Name,
    CreatedAt,
}

manager
    .exec_stmt(
        Query::insert()
            .into_table(MyTable::Table)
            .columns([MyTable::Id, MyTable::Name, MyTable::CreatedAt])
            .values_panic([Uuid::now_v7().into(), "example".into(), now.into()])
            .to_owned(),
    )
    .await?;
```

In tests (where there is no `manager`), use `db.execute(&stmt)` on a
`DatabaseConnection`:

```rust
use sea_orm::ConnectionTrait as _;

db.execute(
    &Query::insert()
        .into_table(Alias::new("my_table"))
        .columns([Alias::new("id"), Alias::new("name")])
        .values_panic([Uuid::now_v7().into(), "example".into()])
        .to_owned(),
)
.await?;
```

> `SchemaManager::exec_stmt` takes ownership (`stmt: impl StatementBuilder`).
> `ConnectionTrait::execute` takes a reference (`stmt: &impl StatementBuilder`).
> Never call `.build(DbBackend::…)` yourself; the framework picks the backend.

### INSERT with ON CONFLICT DO NOTHING (idempotent seeds)

For seed data that must be safe to re-run, add `on_conflict`:

```rust
manager
    .exec_stmt(
        Query::insert()
            .into_table(Alias::new("permissions"))
            .columns([Alias::new("id"), Alias::new("name"), Alias::new("created_at")])
            .values_panic([Uuid::now_v7().into(), "my_perm".into(), now.into()])
            .on_conflict(
                OnConflict::column(Alias::new("name")).do_nothing().to_owned(),
            )
            .to_owned(),
    )
    .await?;
```

For a composite-PK join table use `OnConflict::columns([…])`:

```rust
OnConflict::columns([Alias::new("role_id"), Alias::new("permission_id")])
    .do_nothing()
    .to_owned()
```

### INSERT … SELECT

To populate a table from another (e.g. granting a permission to a role by name without
hardcoding UUIDs):

```rust
// `select_from` returns Result<&mut Self, String>; map the error, then call
// .to_owned() to get an owned InsertStatement for exec_stmt.
let insert = Query::insert()
    .into_table(Alias::new("role_permissions"))
    .columns([Alias::new("role_id"), Alias::new("permission_id")])
    .select_from(
        Query::select()
            .from_as(Alias::new("roles"), Alias::new("r"))
            .from_as(Alias::new("permissions"), Alias::new("p"))
            .column((Alias::new("r"), Alias::new("id")))
            .column((Alias::new("p"), Alias::new("id")))
            .and_where(Expr::col((Alias::new("r"), Alias::new("name"))).eq("owner"))
            .and_where(Expr::col((Alias::new("p"), Alias::new("name"))).eq("my_perm"))
            .to_owned(),
    )
    .map_err(|e| DbErr::Migration(e.to_string()))?
    .on_conflict(
        OnConflict::columns([Alias::new("role_id"), Alias::new("permission_id")])
            .do_nothing()
            .to_owned(),
    )
    .to_owned();

manager.exec_stmt(insert).await?;
```

For repeated grants (e.g. multiple roles or multiple permissions), extract a helper:

```rust
async fn grant_permission(
    manager: &SchemaManager<'_>,
    role_name: &str,
    perm_name: &str,
) -> Result<(), DbErr> {
    let insert = Query::insert()
        .into_table(Alias::new("role_permissions"))
        // … same as above …
        .to_owned();
    manager.exec_stmt(insert).await
}
```

### INSERT … SELECT with literal values and CURRENT_TIMESTAMP

To seed a table from another while injecting literal values (e.g. initializing counters to 0
and timestamps to `CURRENT_TIMESTAMP`):

```rust
let insert = Query::insert()
    .into_table(SettingsVersion::Table)
    .columns([
        SettingsVersion::TenantId,
        SettingsVersion::Version,
        SettingsVersion::GlobalVersion,
        SettingsVersion::RevocationVersion,
        SettingsVersion::UpdatedAt,
    ])
    .select_from(
        Query::select()
            .column(Tenants::Id)
            .expr(Expr::val(0i32))
            .expr(Expr::val(0i32))
            .expr(Expr::val(0i32))
            .expr(Expr::current_timestamp())
            .from(Tenants::Table)
            .to_owned(),
    )
    .map_err(|e| DbErr::Migration(e.to_string()))?
    .to_owned();
manager.exec_stmt(insert).await?;
```

The number of `.columns()` entries must match the number of `SELECT` expressions exactly,
otherwise `select_from` returns an error.

### UPDATE via sea_query

```rust
manager
    .exec_stmt(
        Query::update()
            .table(Alias::new("scheduled_tasks"))
            .value(Alias::new("enabled"), false)
            .and_where(Expr::col(Alias::new("task_type")).eq("legacy_task"))
            .to_owned(),
    )
    .await?;
```

To set a binary (BLOB) value — needed when migrating UUID storage format:

```rust
txn.execute(
    &Query::update()
        .table(Alias::new("permissions"))
        .value(Alias::new("id"), Value::Bytes(Some(bytes)))
        .and_where(Expr::col(Alias::new("name")).eq("my_perm"))
        .to_owned(),
)
.await?;
```

### DELETE via sea_query

```rust
manager
    .exec_stmt(
        Query::delete()
            .from_table(Alias::new("scheduled_tasks"))
            .and_where(Expr::col(Alias::new("task_type")).eq("event_cleanup"))
            .to_owned(),
    )
    .await?;
```

To delete by a subquery (e.g. delete role assignments by permission name):

```rust
manager
    .exec_stmt(
        Query::delete()
            .from_table(Alias::new("role_permissions"))
            .and_where(
                Expr::col(Alias::new("permission_id")).in_subquery(
                    Query::select()
                        .from(Alias::new("permissions"))
                        .column(Alias::new("id"))
                        .and_where(Expr::col(Alias::new("name")).eq("my_perm"))
                        .to_owned(),
                ),
            )
            .to_owned(),
    )
    .await?;
```

### Test-only INSERT with out-of-band values

Tests sometimes need to inject rows that simulate broken or future states (e.g. a TEXT-stored
UUID to test a repair migration, or an unknown enum variant for forward-compatibility tests).
Pass the value directly; sea-query will bind it with the Rust type's `Into<Value>` conversion:

```rust
use sea_orm::ConnectionTrait as _;

// String → Value::String → SQLite stores as TEXT (used to simulate a broken UUID row)
db.execute(
    &Query::insert()
        .into_table(Alias::new("permissions"))
        .columns([Alias::new("id"), Alias::new("name")])
        .values_panic(["018f1234-0000-7000-8000-000000000001".to_owned().into(), "broken".into()])
        .to_owned(),
)
.await?;
```

For an unknown enum string, wrap with `Expr::value(...)`:

```rust
use sea_orm::sea_query::{Expr as SqExpr, Query};

let insert = Query::insert()
    .into_table(scheduled_task::Entity)
    .columns([scheduled_task::Column::Id, scheduled_task::Column::TaskType])
    .values_panic([
        SqExpr::value(Uuid::now_v7()),
        SqExpr::value("future_unknown_task_type"),
    ])
    .to_owned();
db.execute(&insert).await.expect("insert");
```

### Table recreation (SQLite column changes)

SQLite does not support `ALTER TABLE ALTER COLUMN`, and its `ALTER TABLE DROP COLUMN` fails
when the column is referenced by an index, FK constraint, trigger, or view. The standard
workaround is the **table recreation** pattern.

#### When to use table recreation

| Operation                                        | Approach                                                      |
| ------------------------------------------------ | ------------------------------------------------------------- |
| Add a new column (no constraints referencing it) | `ALTER TABLE ADD COLUMN` — no recreation needed               |
| Drop a column referenced by an index or FK       | Table recreation                                              |
| Change a column's type or nullability            | Table recreation                                              |
| Add a `GENERATED ALWAYS AS` stored column        | Table recreation                                              |
| Add a foreign key to an existing table           | Table recreation (SQLite has no `ALTER TABLE ADD CONSTRAINT`) |
| Restructure a table's schema                     | Table recreation                                              |

For PostgreSQL, `ALTER TABLE ADD/DROP/ALTER COLUMN` and `ALTER TABLE ADD CONSTRAINT`
work directly. Migrations that need table recreation on SQLite should branch on the backend
using `helpers::is_sqlite(manager)` and use `ALTER TABLE` on PostgreSQL.

**All steps — table creation, data copy, drop, rename, and index recreation — must use
sea_query builders or the shared helpers.** Never use raw SQL strings for these operations.
`CASE` expressions (`CaseStatement`, which implements `Into<Expr>`) and SQLite-specific
functions like `strftime` (`Func::cust`) are both builder-expressible — neither is a genuine
sea_query gap. The only accepted exception for the data copy step is a frozen merged
migration: raw SQL already shipped inside an `up()`/`down()` body is kept as-is rather than
rewritten, because rewriting a shipped migration risks live-vs-fresh-install divergence; see
[Data copy strategies](#data-copy-strategies) below.

#### Shared helpers

Reusable helpers live in `crates/shared/db/src/migration/helpers.rs` (imported as
`super::helpers` from migration modules):

| Helper                                       | Purpose                                                                |
| -------------------------------------------- | ---------------------------------------------------------------------- |
| `check_crash_recovery(manager, table, temp)` | Detect partial previous runs and return the appropriate recovery state |
| `drop_original(manager, table)`              | Drop the original table after data has been copied to the temp table   |
| `rename_temp(manager, temp, canonical)`      | Rename the temp table to the canonical name                            |
| `is_sqlite(manager)`                         | Check whether the current backend is SQLite                            |

FK enforcement during a table recreation is no longer a migration author's concern: it is owned
end-to-end by the migration runner, not by individual migrations. See
[Runner-owned FK lifecycle](#runner-owned-fk-lifecycle-file-backed-vs-in-memory-sqlite) below
for the mechanism. Migrations only need `check_crash_recovery`, `drop_original`, `rename_temp`,
and `is_sqlite`.

#### Crash recovery (three-state model)

A table recreation can crash at any point. The migration must handle three possible
states on re-entry:

| State                  | Original table | Temp table     | Action                                                  |
| ---------------------- | -------------- | -------------- | ------------------------------------------------------- |
| **A** (normal)         | Exists         | Does not exist | Full recreation: create → copy → drop → rename          |
| **B** (partial)        | Exists         | Exists         | Discard temp (original data intact), restart as State A |
| **C** (rename pending) | Does not exist | Exists         | Skip to rename (data already copied)                    |

`check_crash_recovery()` detects the current state automatically. In State B it drops the
partial temp table and returns `Normal`. In State C it returns `RenameOnly`.

#### Complete pattern with helpers

```rust
use crate::migration::helpers::{self, CrashRecoveryState};

async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
    // 1. Detect and recover from partial previous runs.
    let state = helpers::check_crash_recovery(
        manager, "my_table", "my_table_new",
    ).await?;

    if state == CrashRecoveryState::Normal {
        // 2. Create the replacement table with the new schema.
        manager.create_table(build_new_schema()).await?;

        // 3. Copy data from old → new.
        copy_data(manager).await?;

        // 4. Drop the original table (indexes are dropped implicitly).
        helpers::drop_original(manager, "my_table").await?;
    }
    // If RenameOnly, the temp table already has the complete dataset.

    // 5. Rename temp → canonical.
    helpers::rename_temp(manager, "my_table_new", "my_table").await?;

    // 6. Recreate indexes (they were dropped with the old table).
    create_indexes(manager).await?;
    Ok(())
}
```

Note what is **absent** from this pattern: no `set_foreign_keys` calls. FK suspension is no
longer a per-migration responsibility — the migration runner establishes it at the connection
level before any migration code runs. See
[Runner-owned FK lifecycle](#runner-owned-fk-lifecycle-file-backed-vs-in-memory-sqlite).

#### Runner-owned FK lifecycle (file-backed vs. in-memory SQLite)

`run_migrations_with_plugins()` (`crates/shared/db/src/migration/mod.rs`) owns the entire FK
enforcement lifecycle for a migration run. No migration — table recreation or otherwise — needs
to touch `PRAGMA foreign_keys` itself. The strategy differs by backend and, on SQLite, by
whether the database is file-backed or in-memory:

- **File-backed SQLite** (the production path): migrations run on a **dedicated
  single-connection pool** that is opened with `foreign_keys(false)` at connect time — not via
  a `PRAGMA` executed later. All pending migrations run inside one wrapping transaction on that
  pool for all-or-nothing atomicity, matching the pre-existing single-transaction guarantee. The
  caller's own connection pool (FK ON) is never touched. After the transaction commits, the
  runner closes the dedicated pool and runs a post-commit `PRAGMA foreign_key_check` **on the
  caller's pool**, which fails migration startup — naming every offending table — if it finds
  any violation.
- **In-memory SQLite** (test-only): migrations run inside the **caller's own pool**, with FK
  enforcement **ON** for the whole run, still wrapped in one transaction, and still gated by the
  same post-commit `foreign_key_check`. Any FK violation fails loudly at the offending
  statement.
- **PostgreSQL**: unchanged — a plain wrapping transaction, no FK toggling of any kind.

**Why the in-memory path deliberately differs from the file-backed path:** `sqlite::memory:`
cannot be reopened by a second connection pool — a second pool connecting to the same
in-memory URL gets a **different, empty** database, not the caller's data. Since the dedicated
FK-OFF pool trick used for file-backed databases is unavailable for `:memory:`, in-memory runs
keep using the caller's pool directly, which means FK enforcement stays on for the duration of
the migration run. This is a deliberate divergence, not an oversight: the two paths reach the
same guarantee (a post-commit `foreign_key_check` gate) by different means because only one of
them can use a second connection.

**Why FK-OFF matters for table recreation specifically:** `DROP TABLE` on a table with FK
enforcement ON implicitly performs `ON DELETE CASCADE` for every child row referencing it —
silently deleting data with no `DELETE` statement to review. Opening the migration connection
with FK enforcement off from the start (rather than toggling a `PRAGMA` mid-migration, which is
what `set_foreign_keys()` used to do) guarantees the `DROP TABLE` in a table recreation never
cascades, because the file-backed path never runs with FK ON at all during migrations.

**What the post-commit gate does and does not catch:** `PRAGMA foreign_key_check` finds orphan
rows — child rows whose FK target no longer exists. It **cannot** detect a cascade wipe,
because a cascade delete leaves the database perfectly FK-consistent (the child rows are just
gone). Cascade safety on the file-backed path comes entirely from the migration connection being
born with FK OFF, not from this gate. The gate is a safety net for accidental orphan-creating
mistakes, not a substitute for the FK-OFF connection.

> **Migration-authoring invariant (human-enforced, no CI gate):** no recreated parent table may
> have cascade-child rows seeded by an earlier migration. Since file-backed migrations always
> run with FK OFF, a cascade wipe on that path would happen silently and would not be caught by
> the post-commit `foreign_key_check` gate (see above). This is stated explicitly in the
> [migration-authoring checklist](#migration-authoring-checklist-for-table-recreation) below —
> verify it by hand for every table recreation migration that touches a table with existing
> child rows.

#### Migration-authoring checklist (for table recreation)

Before merging a table recreation migration, verify:

- [ ] The migration uses `check_crash_recovery`, `drop_original`, `rename_temp` — no
      `set_foreign_keys` call (FK suspension is the runner's job, not the migration's).
- [ ] **No recreated parent table has cascade-child rows seeded by an earlier migration.** This
      is human-enforced — there is no CI gate for it. A cascade wipe on the file-backed
      (FK-OFF) production path is silent and passes the post-commit `foreign_key_check` gate,
      because cascades leave the database FK-consistent. If the parent table you are recreating
      has child rows via `ON DELETE CASCADE` that earlier migrations may have populated, verify
      by hand (or add an explicit pre-recreation row count / backup step) before merging.
- [ ] `down()` is implemented, even if it is a documented no-op.
- [ ] Both `up()` and `down()` are exercised by a test that runs against a real migrated
      database (see [Running migrations in tests](#running-migrations-in-tests)).

> **Data-loss advisory (SQLite upgrades through `m20260414_000001`, 2026-04):** every released
> tag of every workspace binary (`uptrakit-controller-v0.0.1` through `uptrakit-controller-v0.0.5`
> and all other per-crate release tags cut 2026-06-05 through 2026-06-11) ran the
> `update_history` recreation in `m20260414_000001_update_execution_ownership.rs` with FK
> enforcement active — the single-transaction migration wrapper (introduced 2026-03-04)
> shipped without the FK-OFF dedicated connection this document now describes. The implicit
> `ON DELETE CASCADE` fired by that migration's `DROP TABLE` cascade-cleared all
> `update_output_lines` rows (per-update output history) for any populated SQLite installation
> that upgraded through a version containing that migration. The data is not recoverable, and
> no code remediation is possible for installs that already ran it — the runner-owned FK
> lifecycle in this document fixes the underlying cause for all migrations going forward, but
> cannot retroactively restore rows already cascade-deleted. If you administer a long-lived
> SQLite deployment that upgraded through one of the affected releases, `update_output_lines`
> for updates predating that upgrade will be empty; this does not affect `update_history` itself
> or any other table.

#### Data copy strategies

**Always prefer sea_query builders.** The data copy step must use sea_query's
`INSERT...SELECT` builder whenever possible — including `CASE` expressions (via
`CaseStatement`, which implements `Into<Expr>`) and SQLite-specific functions like
`strftime` (via `Func::cust`) inside the `SELECT` column list; both are builder-expressible:

```rust
let select = Query::select().columns(DATA_COLS).from(OldTable::Table).to_owned();
let mut insert = Query::insert()
    .into_table(NewTable::Table)
    .columns(DATA_COLS)
    .to_owned();
insert
    .select_from(select)
    .map_err(|e| DbErr::Custom(e.to_string()))?;
manager.execute(insert).await?;
```

**`execute_unprepared` exception** — only for a frozen merged migration: raw SQL already
shipped inside an `up()`/`down()` body is kept as-is rather than rewritten, because rewriting
a shipped migration risks live-vs-fresh-install divergence, even when the same `SELECT` is
builder-expressible (e.g., via `CaseStatement` or `Func::cust`). Every such call **must**
include an inline comment naming that rationale:

```rust
// Frozen merged migration: CASE is builder-expressible via CaseStatement, but rewriting
// a shipped migration body risks live-vs-fresh-install divergence.
manager
    .get_connection()
    .execute_unprepared(
        "INSERT INTO my_table_new (id, name, category) \
         SELECT id, name, \
           CASE status WHEN 'active' THEN 'enabled' ELSE 'disabled' END \
         FROM my_table",
    )
    .await?;
```

If the copy is a straightforward column mapping (even with column renames), or is new code
that needs `CASE` or a SQLite scalar function, use sea_query's builders (`CaseStatement`,
`Func::cust`) — do not reach for `execute_unprepared` as a convenience shortcut.

#### Backend branching

When a migration uses table recreation on SQLite but `ALTER TABLE` on PostgreSQL:

```rust
async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
    if helpers::is_sqlite(manager) {
        self.up_sqlite(manager).await
    } else {
        self.up_alter(manager).await
    }
}
```

#### Reference implementations

- `m20260302_000003_host_packages_has_update.rs` — table recreation with
  `GENERATED ALWAYS AS` stored column, both `up` and `down` use the helpers
- `m20260318_000002_cron_to_interval.rs` — table recreation with `CASE`-based
  data transformation, backend branching (SQLite recreation vs. PostgreSQL
  `ALTER TABLE`)

### DROP TABLE in tests

```rust
let drop = Table::drop().table(Alias::new("my_table")).to_owned();
db.execute(&drop).await?;
```

### When `execute_unprepared()` or raw statements are still allowed

Raw SQL is accepted for two distinct reasons, and the inline comment must name which one
applies: (1) the construct has no sea_query equivalent at all, or (2) the raw SQL already
ships inside a merged migration's `up()`/`down()` body, kept as-is because rewriting risks
live-vs-fresh-install divergence, even when the same SQL is builder-expressible. The table
below enumerates constructs with genuinely no sea_query equivalent (reason 1), and it tracks the
real call sites one-for-one — a construct with no call site does not belong in it. `strftime`,
`typeof()`, and `CASE` do not belong in this table — they are builder-expressible via
`Func::cust` and `CaseStatement` respectively, so raw SQL using them is accepted only under
reason 2 (a frozen merged migration), never as a claimed sea_query gap. The same holds for
`LIKE` (`ExprTrait::like`) and for a `CASE` inside `ON CONFLICT DO UPDATE` — `OnConflict::values`
takes `(column, Expr)` pairs and `CaseStatement` converts into `Expr`, so that composition builds.
**Read** pragmas likewise do not belong here: SQLite exposes them as the read-only `pragma_*`
table-valued functions, so `Query::select().from_function(Func::cust(Alias::new("pragma_table_info")).arg(Expr::val(table)), …)`
sent via `query_all` expresses them with the pragma argument bound as a parameter. Only the
setter form below has no table-valued-function counterpart.

| Construct                               | Reason sea_query cannot express it                                                                                                                                                                                                                                                                                                                                |
| --------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `PRAGMA <name> = <value>` (setter form) | SQLite pragma **writes** have no table-valued-function counterpart (`pragma_*` functions are read-only); used only by `#[cfg(test)]` helpers to seed rows without parents (`crates/shared/db/src/migration/mod.rs`, `crates/ui/web-api-auth/src/auth/device_flow.rs`) — production FK suspension uses `SqliteConnectOptions::foreign_keys(false)`, never a pragma |
| `ALTER TABLE ADD CONSTRAINT ... CHECK`  | sea_query's check branch emits no `ADD` prefix, producing invalid `ALTER TABLE` SQL (`crates/shared/db/src/migration/m20260414_000001_update_execution_ownership.rs`)                                                                                                                                                                                             |
| `ALTER TABLE DROP CONSTRAINT IF EXISTS` | `drop_constraint` exists but has no `IF EXISTS` variant (`crates/shared/db/src/migration/m20260414_000001_update_execution_ownership.rs`)                                                                                                                                                                                                                         |
| `ROLLBACK`                              | transaction-control verb, not a statement sea_query builds (`crates/shared/db/src/migration/mod.rs`)                                                                                                                                                                                                                                                              |
| `CREATE DATABASE`                       | cluster-level DDL with no sea_query builder (`crates/core/integration-tests/tests/database_helpers/db_providers.rs`)                                                                                                                                                                                                                                              |

**Frozen merged migration — inline comment requirement:** `typeof()` is builder-expressible
via `Func::cust("typeof")`, so it is never accepted as a sea_query gap; raw SQL using it is
accepted only where the call already lives inside a merged migration's `up()`/`down()` body:

```rust
// Frozen merged migration: `typeof()` is builder-expressible via `Func::cust`, but rewriting
// a shipped migration body risks live-vs-fresh-install divergence.
db.query_one_raw(Statement::from_string(
    DatabaseBackend::Sqlite,
    "SELECT typeof(id) FROM permissions WHERE name = 'x'",
))
.await?;
```

If you find yourself reaching for `execute_unprepared()` for a plain `DELETE`, `INSERT`,
`UPDATE`, or `SELECT` that does not fall into the table above and is not inside an
already-shipped migration body, use a sea_query builder instead.

---

## Down migrations

Always implement `down()`. If a migration is destructive and data cannot be recovered:

```rust
async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
    // Down: no-op — dropped column data cannot be recovered.
    Ok(())
}
```

Document the no-op with a comment explaining why.

---

## Registering a new migration

1. Create the file `crates/shared/db/src/migration/m{date}_{seq}_{desc}.rs`.
2. In `crates/shared/db/src/migration/mod.rs`:
   - Add `mod m{date}_{seq}_{desc};` to the module declarations.
   - Append `Box::new(m{date}_{seq}_{desc}::Migration)` to the **end** of the `migrations()` vec.

```rust
// mod.rs excerpt
mod m20260209_000001_initial;
mod m20260224_000001_mqtt_ha_discovery;
// ... existing entries ...
mod m20260226_000001_add_foo_column;   // ← new

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20260209_000001_initial::Migration),
            Box::new(m20260224_000001_mqtt_ha_discovery::Migration),
            // ... existing entries ...
            Box::new(m20260226_000001_add_foo_column::Migration),  // ← appended at end
        ]
    }
}
```

**Never reorder existing entries.** SeaORM applies migrations in order and records which ones
have run; reordering breaks existing databases.

---

## Service-owned migrations (`service_migrations()`)

Some Services own a local DB whose schema travels with the runtime crate, e.g.
`uptrakit-agent-ssh-runtime` owns the `ssh_hosts` table. When the controller embeds the
Service in-process, the Service's migrations must run against the controller's shared DB
alongside the controller's own migrations. The mechanism is a static method on the
`ServiceHandler` trait, gated by the `service-migrations` feature in
`uptrakit-service-sdk`.

### When to override

Override `service_migrations()` only on `ServiceHandler` impls whose Service owns a local
DB (its own tables). Services without local persistence rely on the default empty
implementation.

### Cargo wiring

The runtime crate that contains the `ServiceHandler` impl must propagate the feature:

```toml
# crates/core/<service>-runtime/Cargo.toml
[features]
service-migrations = ["uptrakit-service-sdk/service-migrations"]
```

The embedding controller's per-service feature pulls it in:

```toml
# crates/core/controller-runtime/Cargo.toml
embedded-<service> = [
    "dep:uptrakit-<service>-runtime",
    "uptrakit-<service>-runtime/service-migrations",
    # ...
]
```

### Implementing the override

Inside `impl ServiceHandler for <YourHandler>`:

```rust
#[cfg(feature = "service-migrations")]
fn service_migrations() -> Vec<Box<dyn sea_orm_migration::MigrationTrait>>
where
    Self: Sized,
{
    use sea_orm_migration::MigratorTrait as _;
    crate::db::migration::Migrator::migrations()
}
```

`where Self: Sized` keeps the static method out of the `dyn ServiceHandler` vtable so the
trait remains object-safe. Call it as `<YourHandler>::service_migrations()` (never through
a `dyn ServiceHandler`).

### How the controller wires it

The controller collects every embedded Service's migrations at startup and merges them
with plugin-contributed ones into the combined migrator:

```rust
// crates/core/controller-runtime/src/migration/mod.rs
// `run_migrations_with_plugins` takes a provider CLOSURE, not a Vec:
// `Box<dyn MigrationTrait>` is not `Clone` and sea-orm-migration may call
// `migrations()` more than once per run, so each call regenerates the list.
let plugin_provider = || {
    let mut plugin_migrations: Vec<Box<dyn MigrationTrait>> = /* plugin-supplied */;

    #[cfg(feature = "embedded-ssh-agent")]
    plugin_migrations.extend(
        uptrakit_agent_ssh_runtime::AgentSshHandler::service_migrations(),
    );

    plugin_migrations
};

uptrakit_shared_db::migration::run_migrations_with_plugins(db, plugin_provider).await?;
```

### Existing deployments and the frozen-list constraint

For Services whose schema previously lived in `shared-db` as a one-shot migration, swap
that one-shot for a **repair migration** that inserts the individual `seaql_migrations`
rows for the runtime crate's migration list (with `ON CONFLICT DO NOTHING`) and deletes
the old one-shot row. On fresh installs the runtime migrations run normally; on existing
deployments they are recorded as already-run by the repair, then the Migrator finds them
in `seaql_migrations` and skips re-running them.

The repair migration's INSERT list is a **frozen** snapshot of the runtime crate's
migration filenames at repair-write time. New runtime migrations landing in the same
release as the repair must be appended to the INSERT list before cutting the release;
otherwise existing deployments will silently re-run those migrations against the live
table.

See [ADR-0005](../adr/0005-service-binary-runtime-boundary.md) for the full B+B1 strategy
and rationale.

---

## Running migrations in tests

**Never create tables manually in test setup.** Use `run_migrations` on a fresh in-memory
SQLite DB:

```rust
async fn setup_db() -> DatabaseConnection {
    let opt = ConnectOptions::new("sqlite::memory:");
    let db = Database::connect(opt).await.expect("test db");
    uptrakit_shared_db::migration::run_migrations(&db)
        .await
        .expect("migrations");
    db
}
```

This guarantees that tests run against the exact same schema as production.
`sea-orm-migration` v2 enables `PRAGMA foreign_keys = ON` after migrating, so tests must
create parent rows rather than disabling FK checks.

### Never use `PRAGMA foreign_keys = OFF` in tests or normal migrations

Disabling FK enforcement to avoid inserting parent rows is **forbidden**.
Create the required parent rows instead:

> This rule targets migration and test **authors** reaching for the pragma as a shortcut. It
> does not apply to the migration runner's own connect-time FK-OFF connection for file-backed
> SQLite table recreation — that is a distinct, deliberate mechanism owned by the runner, not a
> violation of this rule. See
> [Runner-owned FK lifecycle](#runner-owned-fk-lifecycle-file-backed-vs-in-memory-sqlite).

```rust
// ✗ Wrong — disabling FKs to work around missing parent data
db.execute_unprepared("PRAGMA foreign_keys = OFF").await?;

// ✓ Correct — insert the required parent row first
tenant::ActiveModel {
    id: ActiveValue::Set(Uuid::nil()),
    name: ActiveValue::Set("Test Tenant".to_string()),
    // …
}
.insert(&db)
.await
.expect("insert test tenant");
```

### Repair migrations that touch both sides of a FK relationship

`PRAGMA foreign_keys = OFF` is **silently ignored inside an active transaction** (SQLite
requirement: the pragma can only be changed outside a transaction). sea-orm-migration v2
wraps every `up()` call in a transaction, so setting the PRAGMA inside `up()` is a no-op
and FK enforcement remains ON.

Instead use a **delete-fix-reinsert** sequence that never has an FK-violating intermediate
state:

1. SELECT the child-side rows that reference the soon-to-be-changed parent key.
2. DELETE those child rows (the old key still exists in the parent, so no FK error).
3. UPDATE the parent row to the new key value.
4. Re-INSERT the child rows with the corrected key (`ON CONFLICT DO NOTHING` for idempotency).

```rust
// 1. Collect which roles reference the TEXT permission_id.
let role_rows = txn
    .query_all(&Query::select()
        .from(Alias::new("role_permissions"))
        .column(Alias::new("role_id"))
        .and_where(Expr::col(Alias::new("permission_id")).eq(text_id.clone()))
        .to_owned())
    .await?;

// 2. Delete child rows — old TEXT key still exists in permissions, no FK error.
txn.execute(&Query::delete()
    .from_table(Alias::new("role_permissions"))
    .and_where(Expr::col(Alias::new("permission_id")).eq(text_id.clone()))
    .to_owned())
    .await?;

// 3. Fix the parent row TEXT id → BLOB id.
txn.execute(&Query::update()
    .table(Alias::new("permissions"))
    .value(Alias::new("id"), blob.clone())
    .and_where(Expr::col(Alias::new("name")).eq(name.as_str()))
    .to_owned())
    .await?;

// 4. Re-insert child rows with the corrected BLOB permission_id.
for role_id_bytes in role_ids {
    txn.execute(&Query::insert()
        .into_table(Alias::new("role_permissions"))
        .columns([Alias::new("role_id"), Alias::new("permission_id")])
        .values_panic([
            Expr::val(Value::Bytes(Some(role_id_bytes))),
            Expr::val(blob.clone()),
        ])
        .on_conflict(
            OnConflict::columns([Alias::new("role_id"), Alias::new("permission_id")])
                .do_nothing()
                .to_owned(),
        )
        .to_owned())
        .await?;
}
```

### Avoid the migration-seeded default tenant for tests with unique-per-tenant constraints

The initial migration creates a **default tenant** and seeds one row per `task_type` in
`scheduled_tasks` for it. Because the table has a `UNIQUE(tenant_id, task_type)` constraint,
inserting a second `auth_cleanup` row for the same tenant will fail.

**Do not fetch the default tenant** in tests that insert their own task rows. Create a fresh
non-default tenant instead:

```rust
async fn seed_tenant(db: &DatabaseConnection) -> tenant::Model {
    let now = OffsetDateTime::now_utc();
    // A fresh non-default tenant has no pre-seeded scheduled_tasks rows.
    tenant::ActiveModel {
        id: ActiveValue::Set(Uuid::now_v7()),
        name: ActiveValue::Set("Test Tenant".to_string()),
        slug: ActiveValue::Set(format!("test-{}", Uuid::now_v7())),
        is_default: ActiveValue::Set(false),
        deactivated_at: ActiveValue::Set(None),
        created_at: ActiveValue::Set(now),
        updated_at: ActiveValue::Set(now),
    }
    .insert(db)
    .await
    .expect("insert test tenant")
}
```

### Testing re-encryption without raw SQL `UPDATE`

The `reencrypt` module tests need to insert rows that simulate legacy plaintext values
(i.e., the `ENC:v1:…` prefix is absent). Do **not** use a raw `UPDATE` to backfill the column.
Instead, use the `testing` feature of `uptrakit-crypto`:

```toml
# crates/my-crate/Cargo.toml
[dev-dependencies]
uptrakit-crypto = { workspace = true, features = ["testing"] }
```

```rust
// Inserts a row using a plaintext (unencrypted) EncryptedString value —
// simulates a legacy row written before encryption was added.
let mut am: ca_certificate::ActiveModel = row.into();
am.key_pem = Set(EncryptedString::plaintext_for_test("raw_key".to_string()));
am.update(&db).await.expect("set plaintext key_pem");
```

`EncryptedString::plaintext_for_test` is gated on `#[cfg(any(test, feature = "testing"))]` in
`uptrakit-crypto/src/lib.rs` and **must never be called in production code**.

### Do not use `#[cfg(test)]` alone to share test helpers across crates

`#[cfg(test)]` is only active when the crate that declares the function is itself under test.
When another crate imports the function, `#[cfg(test)]` is not active for the dependency. Use a
`testing` Cargo feature (as shown above) for any helper that must be visible to dependent
crates' test builds.

See [Testing](testing.md) for the full test DB pattern and FK-helper conventions.

---

## Backend feature flags

The `db-sqlite` and `db-postgres` features of `uptrakit-shared-db` propagate to
`sea-orm-migration` only when the `migration` feature is also enabled (weak dependency). The
controller activates the correct backend via its own feature flags:

| Controller feature | Shared-db features enabled              |
| ------------------ | --------------------------------------- |
| `lean` (default)   | `db-sqlite`, `migration`                |
| `db-postgres`      | `db-postgres`, `migration`              |
| `db-all`           | `db-sqlite`, `db-postgres`, `migration` |

In-memory SQLite tests in web-api use `features = ["migration", "db-sqlite"]` as a
dev-dependency.

---

---

## Data migration

Schema migrations (described above) only manage the **structure** of the
database — tables, indexes, and the small amount of seeded reference data
(tenant, roles, permissions, scheduled tasks). They do not copy **user data**
between database backends.

To move an existing dataset from SQLite to PostgreSQL or MySQL (or between any
two supported backends), use the `db-migrate` subcommand of the controller
binary:

```sh
uptrakit-controller \
  --master-key-file /path/to/master.key \
  db-migrate \
  --source-db sqlite:///path/to/uptrakit.db \
  --target-db postgresql://user:pass@host:5432/uptrakit
```

### Where the data migration code lives

| Path                                                      | Purpose                                                                   |
| --------------------------------------------------------- | ------------------------------------------------------------------------- |
| `crates/core/controller-runtime/src/db_migrate/mod.rs`    | Top-level `run()` function, orchestration                                 |
| `crates/core/controller-runtime/src/db_migrate/error.rs`  | `DbMigrateError` and `Result<T>` type alias                               |
| `crates/core/controller-runtime/src/db_migrate/tables.rs` | `copy_all`, `clean_all`, `verify_all` orchestrators + coverage guard test |
| `crates/shared/db/src/migrate_core_tables.rs`             | `CoreTableDescriptor`, `core_tables()`, `copy`, `clean`, `verify`         |
| `crates/core/controller-runtime/src/cli.rs`               | `ControllerCommand::DbMigrate`, `DbMigrateArgs`                           |

### Algorithm

1. Run `run_migrations()` on the target to create the schema and seed rows.
2. Delete all seeded rows from the target in reverse FK order (`clean_all`).
3. Copy every core application table enumerated by `core_tables()`
   (`crates/shared/db/src/migrate_core_tables.rs`) plus every plugin-registered
   table, in FK-safe order using offset pagination (`copy_all`).
4. Count every table on both sides; fail on the first mismatch (`verify_all`).

`core_tables()` is the single authority for which core tables db-migrate covers.
To add a table, add one `CoreTableDescriptor::for_entity::<PreludeAlias>("table_name")`
line at an FK-safe position.

Some pending-flow tables hold claim emails that predate email canonicalization.
These tables must be emptied on the target but are never copied. They use
`CoreTableDescriptor::clean_only`, and `verify` requires each to stay empty on
the target.

The always-on `migration_coverage_complete` test in
`controller-runtime/src/db_migrate/tables.rs` enforces this coverage. It fails
until every live table is listed in `core_tables()`, registered by a plugin
descriptor, or listed in the `AGENT_ONLY_TABLES` exclusion.

Encrypted fields are copied as opaque blobs — no re-encryption occurs during
migration. The same master key used in normal operation must be supplied to
`db-migrate`, and the tool verifies the key can decrypt the source data before
wiping the target.

See the end-user guide for operator-facing instructions:
[docs/end-user/db-migration.md](../end-user/db-migration.md).

---

## Multi-backend integration testing

All migrations are tested against SQLite and PostgreSQL via the database integration tests in
`crates/core/integration-tests/tests/database/`. The `migrations.rs` module verifies that
migrations run successfully and all core tables exist on each backend.

```bash
# Run migration tests on all backends (requires Docker)
cargo test -p uptrakit-integration-tests --test database migrations -- --ignored
```

See [Testing — Database Integration Tests](testing.md#database-integration-tests) for the full
guide.

---

## Cross-references

- [Data migration guide](../end-user/db-migration.md) — operator-facing instructions for `db-migrate`
- [Testing](testing.md) — test DB helper pattern, FK conventions
- [Coding Standards](coding-standards.md) — general code quality rules
- [Security: Database](../security/secrets-encryption.md) — at-rest encryption for sensitive
  columns
