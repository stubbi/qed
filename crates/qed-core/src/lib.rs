//! Domain types, database access, hashing and the attestation log shared by every QED service.
//!
//! The write side (attestations, the log, the job queue, runs and steps, witness runs) belongs to
//! the engine; `read` holds the web's read-only queries.

pub mod address;
pub mod attestation;
pub mod blob;
pub mod canonical;
#[cfg(feature = "db")]
pub mod db;
pub mod export_check;
pub mod git;
pub mod learn_rules;
pub mod library_basis;
pub mod library_index;
pub mod library_replay;
pub mod licence;
pub mod listing;
pub mod log;
pub mod module;
pub mod names;
pub mod package;
pub mod project;
pub mod publication;
pub mod refusal;
pub mod registry_entries;
pub mod rekor;
pub mod run;
pub mod search;
pub mod shutdown;
pub mod witness;

#[cfg(feature = "db")]
pub mod read;

pub mod build;

use sha2::{Digest, Sha256};

/// Hex SHA-256 of bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    #[test]
    fn sha256_of_empty_input() {
        assert_eq!(
            super::sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
