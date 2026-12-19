// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

//! Crash reports written by the container entrypoint.
//!
//! The entrypoint keeps the engine console tail, exit reason and timestamp in
//! `<data>/logs/crashes/<profile>/crash-YYYYMMDD-HHMMSS.log` on the host, so a
//! crash remains diagnosable even after the engine auto-restarts or the app is
//! closed.

use std::fs;
use std::path::{Path, PathBuf};

pub const CRASH_REPORT_PREFIX: &str = "crash-";
pub const CRASH_REPORT_SUFFIX: &str = ".log";

/// True for names produced by the container entrypoint, such as
/// `crash-20261219-173707.log`. Other logs in the folder are ignored.
pub fn is_crash_report_name(name: &str) -> bool {
    name.starts_with(CRASH_REPORT_PREFIX)
        && name.ends_with(CRASH_REPORT_SUFFIX)
        && name.len() > CRASH_REPORT_PREFIX.len() + CRASH_REPORT_SUFFIX.len()
}

/// Saved crash reports, newest first. The filename contains a sortable UTC
/// timestamp, so it works without touching file metadata.
pub fn list_crash_reports(crashes_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(crashes_dir) else {
        return Vec::new();
    };
    let mut reports: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_file())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_crash_report_name)
        })
        .collect();
    reports.sort_by(|left, right| {
        let left = left
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let right = right
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        right.cmp(left)
    });
    reports
}

pub fn latest_crash_report(crashes_dir: &Path) -> Option<PathBuf> {
    list_crash_reports(crashes_dir).into_iter().next()
}

/// Resolve an explicitly requested report name without allowing path
/// traversal out of the profile's crash folder.
pub fn find_crash_report(crashes_dir: &Path, name: &str) -> Option<PathBuf> {
    if !is_crash_report_name(name) || name.contains(['/', '\\']) {
        return None;
    }
    let path = crashes_dir.join(name);
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-crash-{name}-{stamp}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lists_crash_reports_newest_first_and_ignores_other_logs() {
        let dir = temp_dir("list");
        fs::write(dir.join("crash-20261219-100000.log"), "older crash").unwrap();
        fs::write(dir.join("crash-20261219-120000.log"), "newest crash").unwrap();
        fs::write(dir.join("console-default.log"), "engine console").unwrap();
        fs::write(dir.join("crash-not-a-report.txt"), "ignored").unwrap();

        let reports = list_crash_reports(&dir);
        let names: Vec<String> = reports
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(
            names,
            vec![
                "crash-20261219-120000.log".to_string(),
                "crash-20261219-100000.log".to_string()
            ],
            "the newest crash report must be first so logs crashes prints it"
        );
        assert_eq!(
            latest_crash_report(&dir).unwrap(),
            dir.join("crash-20261219-120000.log")
        );
        assert_eq!(
            find_crash_report(&dir, "crash-20261219-100000.log").unwrap(),
            dir.join("crash-20261219-100000.log")
        );
        assert!(find_crash_report(&dir, "../crash-20261219-100000.log").is_none());
        assert!(find_crash_report(&dir, "console-default.log").is_none());

        fs::remove_dir_all(dir).unwrap();
    }
}
