// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

//! Host CPU topology helpers.
//!
//! L4D2 servers are happiest when they stay off the cores the game client uses.
//! We pin the container to the *last performance cores* of the machine,
//! including their SMT siblings, so the first cores remain free for Windows
//! and the game.
//!
//! Intel hybrid CPUs (12th gen and newer) enumerate their P-cores first and
//! their E-cores last. Picking the literal last logical CPUs would put `srcds`
//! on slow E-cores without SMT. Instead the hybrid branch deliberately uses
//! the last **P-cores** (2 cores = 4 threads), because `srcds` is single-thread
//! bound and 100 tick needs that per-core speed.

/// Logical CPU ids for the last `cores` performance cores.
///
/// Windows and Linux enumerate SMT siblings in blocks: for a 6-core/12-thread
/// CPU the primary threads are 0..5 and their siblings are 6..11. On a hybrid
/// CPU with `P` performance cores the primary threads are 0..P-1, their
/// siblings P..2P-1, and the E-cores follow after that.
pub fn last_cores_cpuset(cores: u32, physical: u32, logical: u32) -> String {
    if logical == 0 {
        return String::new();
    }
    let physical = physical.max(1).min(logical);
    let mut ids = Vec::new();

    if logical > physical && logical < 2 * physical {
        // Hybrid: P = logical - physical, E = 2 * physical - logical.
        let performance = logical - physical;
        let requested = cores.max(1).min(performance).min(logical);
        let start = performance.saturating_sub(requested);
        for core in start..performance {
            ids.push(core);
            ids.push(core + performance);
        }
    } else {
        let requested = cores.max(1).min(physical).min(logical);
        let threads_per_core = (logical / physical).max(1);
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
        let requested = cores.max(1).min(logical);
        let start = logical.saturating_sub(requested);
        ids.extend(start..logical);
    }
    ids.sort_unstable();
    ids.dedup();
    ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
}

/// Number of logical CPUs that belong to `cores` performance cores.
pub fn logical_threads(cores: u32, physical: u32, logical: u32) -> u32 {
    if logical == 0 || physical == 0 {
        return cores;
    }
    let physical = physical.max(1).min(logical);
    if logical > physical && logical < 2 * physical {
        let performance = logical - physical;
        return cores.max(1).min(performance) * 2;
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
    fn hybrid_cpus_use_the_last_performance_cores_not_e_cores() {
        // 8 P-cores + 16 E-cores = 24 physical / 32 logical.
        assert_eq!(last_cores_cpuset(2, 24, 32), "6,7,14,15");
        // 6 P-cores + 4 E-cores = 10 physical / 16 logical.
        assert_eq!(last_cores_cpuset(2, 10, 16), "4,5,10,11");
        // 2 P-cores + 8 E-cores: the only P-cores are used.
        assert_eq!(last_cores_cpuset(2, 10, 12), "0,1,2,3");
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
        assert_eq!(logical_threads(2, 24, 32), 4, "hybrid P-cores have SMT");
        assert_eq!(logical_threads(2, 10, 12), 4);
    }
}
