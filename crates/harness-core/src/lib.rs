//! Pure domain contracts, typed identifiers, schemas, and boundary traits
//! for the Software House Harness. Contains no IO, HTTP, SQLite, or Pi dependencies.

pub mod error;

pub use error::{HarnessError, Result};
