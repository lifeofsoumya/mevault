//! mevault: a private, local, encrypted memory about one person, shared with
//! local AI agents over MCP. There is no network code in this crate.

pub mod db;
pub mod hooks;
pub mod install;
pub mod keys;
pub mod mcp;
pub mod query;
pub mod secrets;
pub mod store;
pub mod types;
pub mod util;

pub type R<T> = Result<T, String>;

/// Map any displayable error into this crate's plain string error.
pub(crate) fn s<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}
