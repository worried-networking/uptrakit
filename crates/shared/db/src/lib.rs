pub mod access_grants;
pub mod db_error;
#[cfg(any(feature = "migration", feature = "db-migrate"))]
pub mod email_canonical;
pub mod encrypted_columns;
pub mod entity;
#[cfg(feature = "db-migrate")]
pub mod migrate_core_tables;
#[cfg(feature = "migration")]
pub mod migration;
pub mod provider_settings;
pub mod raw_settings;
pub mod users;
pub mod visibility;
pub use uptrakit_db_tx::begin_immediate;
pub use uptrakit_tenant_db::{HostScoped, TenantDb, TenantScoped};

pub use db_error::is_unique_constraint_violation;
pub use visibility::TenantDbVisibleExt;
