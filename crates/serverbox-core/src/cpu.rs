// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

//! Host CPU topology helpers.
//!
//! L4D2 servers are happiest when they stay off the cores the game client uses.
//! We pin the container to the *last* physical cores of the machine, including
//! all their SMT siblings, so the first cores remain free for Windows and the
//! game.

/// Logical CPU ids for the last `cores` physical cores.
///
/// Windows and Linux enumerate SMT siblings in blocks: for a 6-core/12-thread
/// CPU the primary threads are 0..5 and their siblings are 6..11. The helper
/// follows that layout and falls back to the last logical ids when the
/// topology is unknown or reports fewer logical CPUs than physical ones.
pub fn last_cores_cpuset(cores: u32, physical: u32, logical: u32) -> String {
    if logical == 0 {
        return String::new();
    }
    let requested = cores.max(1).min(physical.max(1)).min(logical);
    let physical = physical.max(1).min(logical);
    let threads_per_core = (logical / physical).max(1);

    let mut ids = Vec::new();
    if logical >= physical && threads_per_core >= 1 {
        let start = physical.saturating_sub(requested);
        for core in start..physical {
            for thread in 0..threads_per_core {
                let id = core + thread * physical;
                if id < logical {
                    ids.push(id);
                }
            }
        }
    }
    if ids.is_empty() {
        let start = logical.saturating_sub(requested);
        ids.extend(start..logical);
    }
    ids.sort_unstable();
    ids.dedup();
    ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
}

/// Number of logical CPUs that belong to `cores` physical cores.
pub fn logical_threads(cores: u32, physical: u32, logical: u32) -> u32 {
    if logical == 0 || physical == 0 {
        return cores;
    }
    let per_core = (logical / physical).max(1);
    cores.max(1).min(physical) * per_core
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_last_physical_cores_with_smt_siblings() {
        assert_eq!(last_cores_cpuset(2, 6, 12), "4,5,10,11");
        assert_eq!(last_cores_cpuset(2, 8, 16), "6,7,14,15");
        assert_eq!(last_cores_cpuset(1, 4, 8), "3,7");
    }

    #[test]
    fn falls_back_to_last_logical_ids_without_smt() {
        assert_eq!(last_cores_cpuset(2, 4, 4), "2,3");
        assert_eq!(last_cores_cpuset(2, 8, 8), "6,7");
    }

    #[test]
    fn clamps_requests_larger_than_the_host() {
        assert_eq!(last_cores_cpuset(4, 2, 4), "0,1,2,3");
        assert_eq!(last_cores_cpuset(2, 1, 1), "0");
        assert_eq!(last_cores_cpuset(2, 0, 0), "");
    }

    #[test]
    fn counts_logical_threads_for_the_requested_cores() {
        assert_eq!(logical_threads(2, 6, 12), 4);
        assert_eq!(logical_threads(2, 4, 4), 2);
        assert_eq!(logical_threads(1, 8, 16), 2);
    }
}
