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

/// One logical CPU with the topology Windows reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuCore {
    pub efficiency: u8,
    pub group: u16,
    pub core: u32,
    /// Global logical CPU id: `group * 64 + group-relative index`. This is the
    /// number Docker's cpuset uses, including on machines with more than 64
    /// logical CPUs (Windows processor groups).
    pub logical: u32,
}

/// Choose the last `cores` performance cores from an exact CPU map.
///
/// Windows exposes the core type through `EfficiencyClass` (P-cores have the
/// higher value, E-cores the lower one). Returns `None` when the map is flat
/// (non-hybrid), so the caller can use the simpler topology heuristic.
pub fn pick_last_performance(cores: u32, entries: &[CpuCore]) -> Option<(String, u32)> {
    let max = entries.iter().map(|entry| entry.efficiency).max()?;
    let min = entries.iter().map(|entry| entry.efficiency).min()?;
    let hybrid = max != min;
    let mut candidates: Vec<CpuCore> = entries
        .iter()
        .copied()
        .filter(|entry| !hybrid || entry.efficiency == max)
        .collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by_key(|entry| (entry.group, entry.core, entry.logical));
    let mut grouped: Vec<((u16, u32), Vec<u32>)> = Vec::new();
    for entry in candidates {
        let key = (entry.group, entry.core);
        match grouped.last_mut() {
            Some((last_key, ids)) if *last_key == key => ids.push(entry.logical),
            _ => grouped.push((key, vec![entry.logical])),
        }
    }
    let take = cores.max(1).min(grouped.len() as u32) as usize;
    let mut ids: Vec<u32> = grouped[grouped.len() - take..]
        .iter()
        .flat_map(|(_, ids)| ids.iter().copied())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() as u32 > cores.max(1) * 2 {
        // Broken or unusual topology map: let the caller use the fallback.
        return None;
    }
    let text = ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    Some((text, ids.len() as u32))
}

/// Normalize a manual cpuset such as `6, 7,14-15` to `6,7,14,15`.
pub fn normalize_cpuset(text: &str) -> Option<String> {
    let mut ids = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((start, end)) = part.split_once('-') {
            let start = start.trim().parse::<u32>().ok()?;
            let end = end.trim().parse::<u32>().ok()?;
            if start > end || end > 4096 {
                return None;
            }
            ids.extend(start..=end);
        } else {
            ids.push(part.parse::<u32>().ok()?);
        }
    }
    ids.retain(|id| *id < 8192);
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        None
    } else {
        Some(ids.iter().map(u32::to_string).collect::<Vec<_>>().join(","))
    }
}

/// Validate a manually chosen cpuset against the physical-core limit.
///
/// Returns `None` when the set is malformed, mentions a CPU that does not
/// exist, or spans more physical cores than the profile allows.
pub fn manual_cpuset(set: &str, cores: u32, entries: &[CpuCore]) -> Option<String> {
    let normalized = normalize_cpuset(set)?;
    let wanted: Vec<u32> = normalized
        .split(',')
        .filter_map(|id| id.parse().ok())
        .collect();
    let mut groups: Vec<(u16, u32)> = Vec::new();
    for id in wanted {
        let entry = entries.iter().find(|entry| entry.logical == id)?;
        groups.push((entry.group, entry.core));
    }
    groups.sort_unstable();
    groups.dedup();
    if groups.len() as u32 > cores.max(1) {
        return None;
    }
    Some(normalized)
}

/// Convert Docker's CPU percent to the share of the threads allocated to this
/// server.
///
/// Docker reports 100 % per core, so its maximum is `host_threads * 100`
/// (for example 1600 % on a 16-thread PC). A reading of 60 % therefore means
/// 0.6 of one core; with 4 allocated threads that is `60 / 4 = 15 %` of the
/// server's CPU allowance. Dividing by the host thread count and multiplying
/// by the allowance only happens to work when `allowed^2 == host`.
pub fn normalize_cpu_percent(raw: f32, limit_threads: u32) -> f32 {
    if limit_threads == 0 {
        return 0.0;
    }
    (raw / limit_threads as f32).clamp(0.0, 100.0)
}

/// Logical threads the profile may use (manual cpuset or automatic cores).
pub fn allowed_threads_for(profile: &crate::config::ServerProfile) -> u32 {
    if let Some(set) = manual_cpuset(&profile.cpu_set, profile.cpu_cores, &available_cores()) {
        return set.split(',').count() as u32;
    }
    server_cpuset(profile.cpu_cores).1
}

/// Every logical CPU with its core type, for the manual core picker.
pub fn available_cores() -> Vec<CpuCore> {
    #[cfg(windows)]
    if let Some(entries) = windows_cpu_cores() {
        return entries;
    }
    (0..num_cpus::get() as u32)
        .map(|index| CpuCore {
            efficiency: 0,
            group: 0,
            core: index,
            logical: index,
        })
        .collect()
}

/// CPU set and thread count for the server on this machine.
///
/// On Windows the exact P/E map is read from `GetSystemCpuSetInformation`.
/// When that is unavailable (older Windows, non-hybrid CPU), fall back to the
/// physical/logical topology heuristic.
pub fn server_cpuset(cores: u32) -> (String, u32) {
    #[cfg(windows)]
    if let Some(entries) = windows_cpu_cores()
        && let Some(result) = pick_last_performance(cores, &entries)
    {
        return result;
    }
    let physical = num_cpus::get_physical() as u32;
    let logical = num_cpus::get() as u32;
    (
        last_cores_cpuset(cores, physical, logical),
        logical_threads(cores, physical, logical),
    )
}

#[cfg(windows)]
fn windows_cpu_cores() -> Option<Vec<CpuCore>> {
    use windows_sys::Win32::System::SystemInformation::{
        GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
    };

    let mut needed = 0u32;
    unsafe {
        GetSystemCpuSetInformation(
            std::ptr::null_mut(),
            0,
            &mut needed,
            std::ptr::null_mut(),
            0,
        );
    }
    if needed == 0 {
        return None;
    }
    // u64 buffer keeps the returned records naturally aligned.
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    let mut returned = 0u32;
    let ok = unsafe {
        GetSystemCpuSetInformation(
            buffer.as_mut_ptr() as *mut SYSTEM_CPU_SET_INFORMATION,
            (buffer.len() * 8) as u32,
            &mut returned,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 || returned == 0 {
        return None;
    }
    let base = buffer.as_ptr() as *const u8;
    let mut entries = Vec::new();
    let mut offset = 0usize;
    while offset + std::mem::size_of::<SYSTEM_CPU_SET_INFORMATION>() <= returned as usize {
        let info = unsafe {
            std::ptr::read_unaligned(base.add(offset) as *const SYSTEM_CPU_SET_INFORMATION)
        };
        if info.Size == 0 {
            break;
        }
        if info.Type == 0 {
            let cpu = unsafe { info.Anonymous.CpuSet };
            entries.push(CpuCore {
                efficiency: cpu.EfficiencyClass,
                group: cpu.Group,
                core: u32::from(cpu.CoreIndex),
                logical: u32::from(cpu.Group) * 64 + u32::from(cpu.LogicalProcessorIndex),
            });
        }
        offset += info.Size as usize;
    }
    (!entries.is_empty()).then_some(entries)
}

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

    #[cfg(windows)]
    #[test]
    fn windows_cpu_map_parses_every_logical_cpu() {
        let Some(entries) = windows_cpu_cores() else {
            return; // older Windows or the API is unavailable
        };
        assert_eq!(
            entries.len(),
            num_cpus::get(),
            "GetSystemCpuSetInformation should report every logical CPU"
        );
    }

    #[test]
    fn exact_core_map_selects_last_performance_cores() {
        fn entry(efficiency: u8, core: u32, logical: u32) -> CpuCore {
            CpuCore {
                efficiency,
                group: 0,
                core,
                logical,
            }
        }
        let mut hybrid = Vec::new();
        for core in 0..8u32 {
            hybrid.push(entry(1, core, core));
            hybrid.push(entry(1, core, core + 8));
        }
        for core in 0..16u32 {
            hybrid.push(entry(0, 8 + core, 16 + core));
        }
        assert_eq!(
            pick_last_performance(2, &hybrid),
            Some(("6,7,14,15".to_string(), 4))
        );

        let flat: Vec<CpuCore> = (0..8u32)
            .flat_map(|core| [entry(0, core, core * 2), entry(0, core, core * 2 + 1)])
            .collect();
        assert_eq!(
            pick_last_performance(2, &flat),
            Some(("12,13,14,15".to_string(), 4)),
            "non-hybrid CPUs must use the exact CoreIndex map too"
        );
    }

    #[test]
    fn any_flat_core_count_returns_the_last_two_physical_cores() {
        for cores in 1..=64u32 {
            let entries: Vec<CpuCore> = (0..cores)
                .flat_map(|core| {
                    [
                        CpuCore {
                            efficiency: 0,
                            group: 0,
                            core,
                            logical: core * 2,
                        },
                        CpuCore {
                            efficiency: 0,
                            group: 0,
                            core,
                            logical: core * 2 + 1,
                        },
                    ]
                })
                .collect();
            let (set, threads) = pick_last_performance(2, &entries).expect("exact map");
            let ids: Vec<u32> = set.split(',').map(|id| id.parse().unwrap()).collect();
            let expected_start = cores.saturating_sub(2) * 2;
            let expected: Vec<u32> = (expected_start..cores * 2).collect();
            assert_eq!(ids, expected, "cores={cores}");
            assert_eq!(threads, expected.len() as u32, "cores={cores}");
            let distinct_core_values: std::collections::BTreeSet<u32> = entries
                .iter()
                .filter(|entry| ids.contains(&entry.logical))
                .map(|entry| entry.core)
                .collect();
            assert!(
                distinct_core_values.len() <= 2,
                "cores={cores}: selection spans more than two physical cores"
            );
        }
    }

    #[test]
    fn any_hybrid_layout_returns_the_last_two_p_cores() {
        for p in [2u32, 4, 6, 8] {
            for e in [0u32, 1, 4, 8, 16] {
                let mut entries = Vec::new();
                for core in 0..p {
                    entries.push(CpuCore {
                        efficiency: 1,
                        group: 0,
                        core,
                        logical: core,
                    });
                    entries.push(CpuCore {
                        efficiency: 1,
                        group: 0,
                        core,
                        logical: core + p,
                    });
                }
                for core in 0..e {
                    entries.push(CpuCore {
                        efficiency: 0,
                        group: 0,
                        core: p + core,
                        logical: 2 * p + core,
                    });
                }
                let (set, threads) = pick_last_performance(2, &entries).expect("exact map");
                let ids: Vec<u32> = set.split(',').map(|id| id.parse().unwrap()).collect();
                assert_eq!(threads, 4, "p={p} e={e}");
                let selected_cores: std::collections::BTreeSet<u32> = entries
                    .iter()
                    .filter(|entry| ids.contains(&entry.logical))
                    .map(|entry| entry.core)
                    .collect();
                assert_eq!(
                    selected_cores,
                    [p - 2, p - 1].into_iter().collect(),
                    "p={p} e={e}: must pick the last two P-cores"
                );
                assert!(
                    entries
                        .iter()
                        .filter(|entry| ids.contains(&entry.logical))
                        .all(|entry| entry.efficiency == 1),
                    "p={p} e={e}: an E-core leaked into the selection"
                );
            }
        }
    }

    #[test]
    fn processor_groups_use_global_logical_ids() {
        let mut entries = Vec::new();
        // 72 cores / 144 threads: group 0 has 32 cores, group 1 has 40.
        for core in 0..32u32 {
            entries.push(CpuCore {
                efficiency: 0,
                group: 0,
                core,
                logical: core * 2,
            });
            entries.push(CpuCore {
                efficiency: 0,
                group: 0,
                core,
                logical: core * 2 + 1,
            });
        }
        for core in 0..40u32 {
            entries.push(CpuCore {
                efficiency: 0,
                group: 1,
                core,
                logical: 64 + core * 2,
            });
            entries.push(CpuCore {
                efficiency: 0,
                group: 1,
                core,
                logical: 65 + core * 2,
            });
        }
        let (set, threads) = pick_last_performance(2, &entries).expect("exact map");
        assert_eq!(set, "140,141,142,143");
        assert_eq!(threads, 4);
    }

    #[test]
    fn current_machine_cpuset_matches_its_thread_count() {
        let (set, threads) = server_cpuset(2);
        assert!(!set.is_empty());
        assert_eq!(set.split(',').count() as u32, threads);
    }

    #[test]
    fn manual_cpuset_respects_the_core_limit() {
        let entries = vec![
            CpuCore {
                efficiency: 1,
                group: 0,
                core: 0,
                logical: 0,
            },
            CpuCore {
                efficiency: 1,
                group: 0,
                core: 0,
                logical: 8,
            },
            CpuCore {
                efficiency: 1,
                group: 0,
                core: 1,
                logical: 1,
            },
            CpuCore {
                efficiency: 1,
                group: 0,
                core: 1,
                logical: 9,
            },
            CpuCore {
                efficiency: 0,
                group: 0,
                core: 2,
                logical: 2,
            },
        ];
        assert_eq!(manual_cpuset("0,8", 1, &entries), Some("0,8".to_string()));
        assert_eq!(
            manual_cpuset("0,8,1,9", 2, &entries),
            Some("0,1,8,9".to_string())
        );
        assert_eq!(
            manual_cpuset("0,8,1,9", 1, &entries),
            None,
            "two physical cores do not fit into a one-core limit"
        );
        assert_eq!(manual_cpuset("0,99", 2, &entries), None);
    }

    #[test]
    fn normalizes_manual_cpu_sets() {
        assert_eq!(normalize_cpuset("6, 7,14-15"), Some("6,7,14,15".into()));
        assert_eq!(normalize_cpuset("3"), Some("3".into()));
        assert_eq!(normalize_cpuset("15-14"), None);
        assert_eq!(normalize_cpuset("x"), None);
        assert_eq!(normalize_cpuset(""), None);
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
    fn cpu_percent_is_normalized_to_the_allocated_threads() {
        // Docker's 60 % means 0.6 of one core. With 4 allocated threads that
        // is 15 % of the allowance; with 8 it is 7.5 %.
        assert_eq!(normalize_cpu_percent(60.0, 4), 15.0);
        assert_eq!(normalize_cpu_percent(60.0, 8), 7.5);
        assert_eq!(normalize_cpu_percent(160.0, 4), 40.0);
        assert_eq!(normalize_cpu_percent(40.0, 4), 10.0);
        assert_eq!(normalize_cpu_percent(100.0, 8), 12.5);
        assert_eq!(
            normalize_cpu_percent(500.0, 4),
            100.0,
            "a burst over the quota must not show more than 100 %"
        );
        assert_eq!(normalize_cpu_percent(50.0, 0), 0.0);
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
