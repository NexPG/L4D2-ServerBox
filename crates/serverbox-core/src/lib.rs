// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

//! Core logic for L4D2 ServerBox: configuration, Docker lifecycle, addon sync,
//! RCON and background jobs. This crate has no UI dependency.

pub mod addons;
pub mod catalog;
pub mod config;
pub mod cpu;
pub mod docker;
pub mod error;
pub mod jobs;
pub mod net;
pub mod rcon;
pub mod status;
pub mod steam;
pub mod tickrate;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const AUTHOR: &str = "NexPG";
pub const REPOSITORY: &str = "https://github.com/NexPG/L4D2-ServerBox";

/// One external source the utility downloads from. Listed in the Info tab so
/// the user can see exactly where every component comes from.
pub struct DownloadSource {
    pub name: &'static str,
    pub url: &'static str,
    pub note: &'static str,
    /// Empty when the upstream project does not publish a license.
    pub license: &'static str,
}

pub const DOWNLOAD_SOURCES: &[DownloadSource] = &[
    DownloadSource {
        name: "Dedicated server image",
        url: "https://hub.docker.com/r/left4devops/l4d2",
        note: "Left 4 Dead 2 dedicated server files (app 222860); pulled by Docker. The image name is configurable in app.toml.",
        license: "",
    },
    DownloadSource {
        name: "MetaMod:Source 1.12",
        url: "https://mms.alliedmods.net/mmsdrop/1.12/",
        note: "AlliedMods drop; always the latest 1.12 build.",
        license: "zLib/libpng",
    },
    DownloadSource {
        name: "SourceMod 1.12",
        url: "https://sm.alliedmods.net/smdrop/1.12/",
        note: "AlliedMods drop; always the latest 1.12 build.",
        license: "GPL-3.0",
    },
    DownloadSource {
        name: "L4DToolZ 2.5.1",
        url: "https://github.com/lakwsh/l4dtoolz/releases/tag/2.5.1",
        note: "GitHub release archive.",
        license: "",
    },
    DownloadSource {
        name: "Competitive Rework v1.0.0",
        url: "https://github.com/SirPlease/L4D2-Competitive-Rework/releases/tag/v1.0.0",
        note: "General fixes plus the resolve-collision extension.",
        license: "GPL-3.0",
    },
    DownloadSource {
        name: "Boomer vomit fix",
        url: "https://github.com/lakwsh/l4d2_vomit_fix",
        note: "SourceMod plugin and gamedata (raw GitHub).",
        license: "",
    },
    DownloadSource {
        name: "NextBot manager",
        url: "https://github.com/Mineralcr/L4D2_Public_Plugins",
        note: "Per-class smoothing and the climb fix (raw GitHub).",
        license: "",
    },
    DownloadSource {
        name: "Workshop titles",
        url: "https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/",
        note: "Steam Web API; only addon names are requested.",
        license: "",
    },
];

pub use error::{Error, Result};

/// License label to display for a source, or `None` when the upstream project
/// does not publish a license. The UI must not show an empty "License:" row.
pub fn license_label(source: &DownloadSource) -> Option<&'static str> {
    (!source.license.trim().is_empty()).then_some(source.license)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn download_sources_are_https_and_unique() {
        assert!(
            DOWNLOAD_SOURCES.len() >= 8,
            "every external component needs a source entry"
        );
        let mut urls = HashSet::new();
        for source in DOWNLOAD_SOURCES {
            assert!(
                source.url.starts_with("https://"),
                "{} must be fetched over https",
                source.name
            );
            assert!(!source.name.trim().is_empty());
            assert!(!source.note.trim().is_empty());
            assert!(
                urls.insert(source.url),
                "duplicate download source {}",
                source.url
            );
        }

        // Only components that actually publish a license carry a label.
        let license = |name: &str| {
            DOWNLOAD_SOURCES
                .iter()
                .find(|source| source.name == name)
                .map(|source| source.license)
                .unwrap_or("")
        };
        assert_eq!(license("MetaMod:Source 1.12"), "zLib/libpng");
        assert_eq!(license("SourceMod 1.12"), "GPL-3.0");
        assert_eq!(license("Competitive Rework v1.0.0"), "GPL-3.0");
        assert!(license("L4DToolZ 2.5.1").is_empty());
        assert!(license("Workshop titles").is_empty());
    }

    #[test]
    fn license_label_is_hidden_when_the_upstream_has_none() {
        let none = DownloadSource {
            name: "No license",
            url: "https://example.com",
            note: "note",
            license: "",
        };
        let zlib = DownloadSource {
            license: "zLib/libpng",
            ..none
        };
        assert_eq!(license_label(&none), None);
        assert_eq!(license_label(&zlib), Some("zLib/libpng"));
    }
}
