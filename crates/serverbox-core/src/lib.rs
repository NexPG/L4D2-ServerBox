// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

//! Core logic for L4D2 ServerBox: configuration, Docker lifecycle, addon sync,
//! RCON and background jobs. This crate has no UI dependency.

pub mod addons;
pub mod catalog;
pub mod config;
pub mod docker;
pub mod error;
pub mod jobs;
pub mod net;
pub mod rcon;
pub mod status;
pub mod steam;
pub mod tickrate;

pub const VERSION: &str = "0.0.6-alpha";
pub const AUTHOR: &str = "NexPG";
pub const REPOSITORY: &str = "https://github.com/NexPG/L4D2-ServerBox";

pub use error::{Error, Result};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_current() {
        assert_eq!(VERSION, "0.0.6-alpha");
        assert_eq!(AUTHOR, "NexPG");
    }
}
