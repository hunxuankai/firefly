//! Firefly core proxy engine, storage, live state bus, and Control API.

pub mod client_source;
pub mod config;
pub mod control_api;
pub mod db;
pub mod hooks;
pub mod live;
pub mod protocol;
pub mod proxy;
pub mod sse;
pub mod terminal_tasks;

pub use control_api::{ServerBundle, start_servers};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_bundled_smoke_test() {
        assert!(!VERSION.is_empty());
        let conn = rusqlite::Connection::open_in_memory().expect("open in-memory SQLite");
        let val: i64 = conn
            .query_row("SELECT 1 + 1", [], |row| row.get(0))
            .expect("query SQLite");
        assert_eq!(val, 2);
    }
}
