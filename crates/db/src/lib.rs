pub mod migrate;
pub mod pool;
#[cfg(feature = "seed")]
pub mod seed;

#[cfg(feature = "seed")]
pub use seed::seed;

use sqlx::migrate::Migrator;

pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");
