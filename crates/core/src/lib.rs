//! Reusable SSH host catalog and foreground operations. No global runtime or CLI dependency.
pub mod credentials;
pub mod error;
pub mod importer;
pub mod job;
pub mod model;
pub mod platform;
pub mod process;
pub mod reach;
pub mod ssh;
pub mod store;
pub mod tailscale;
pub mod transfer;
pub mod trust;
pub use credentials::{CredentialStore, SystemCredentials};
pub use error::{Error, Result};
pub use model::*;
pub use ssh::{ExecutionOptions, OpenSsh};
pub use store::Store;
