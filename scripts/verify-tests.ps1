# Copyright (C) 2026 NexPG
# SPDX-License-Identifier: GPL-3.0-only
#
# Red/green proof for the guard tests. Every case mutates a real source line,
# runs the targeted test, expects a non-zero exit (red), restores the source,
# then expects the same test to pass (green). A test that stays green under its
# mutation is reported as a failure.

param(
    # Verify only cases whose source file is changed in the working tree.
    [switch]$Changed,
    # Keep the old per-case green run (slower); by default one final suite run
    # proves that every restored test is green.
    [switch]$PerCaseGreen,
    # Only run cases whose test name or file contains this text.
    [string]$Filter = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

$cases = @(
    @{
        File = 'crates/serverbox-core/src/net.rs'
        Find = 'VIRTUAL_HINTS.iter().any(|hint| lower.contains(hint))'
        Replace = 'false'
        Test = 'net::tests::returns_none_for_vpn_only'
        Why = 'VPN-only adapters must never be selected as the LAN address'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = 'let text = text.trim_start_matches(''\n'');'
        Replace = 'let text = text;'
        Test = 'config::tests::write_text_trims_leading_blank_lines'
        Why = 'a leading blank line makes Source exec abort the config'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = 'while port < u16::MAX && is_reserved_game_port(port)'
        Replace = 'while false && port < u16::MAX && is_reserved_game_port(port)'
        Test = 'config::tests::next_safe_port_skips_reserved_ports'
        Why = '27015/27017 must be skipped when allocating game ports'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = 'names.push("sourcemod/l4d2_npc_manager.cfg".to_string());'
        Replace = 'let _ = "sourcemod/l4d2_npc_manager.cfg";'
        Test = 'config::tests::cfg_files_include_the_sourcemod_npc_config'
        Why = 'the NPC manager config must be visible in the Config tab'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = '("fps_max", "199")'
        Replace = '("fps_max", "60")'
        Test = 'config::tests::tick_preset_uses_l4dtoolz_and_bounded_fps'
        Why = '100 tick needs fps_max above the tickrate; 199 leaves headroom without 900-frame overhead'
    },
    @{
        File = 'crates/serverbox-core/src/tickrate.rs'
        Find = 'nb_uf_onoff \"1\"'
        Replace = 'nb_uf_onoff \"0\"'
        Test = 'tickrate::tests::migrates_old_npc_defaults_and_keeps_user_edits'
        Why = 'the generated NPC config must keep the plugin enabled'
    },
    @{
        File = 'crates/serverbox-core/src/tickrate.rs'
        Find = 'nb_uf_Common \"0.01\"'
        Replace = 'nb_uf_Common \"0.024\"'
        Test = 'tickrate::tests::migrates_old_npc_defaults_and_keeps_user_edits'
        Why = 'every infected class must be smoothed at 0.01'
    },
    @{
        File = 'crates/serverbox-core/src/tickrate.rs'
        Find = '.starts_with("// L4D2 ServerBox:")'
        Replace = '.starts_with("// never")'
        Test = 'tickrate::tests::migrates_old_npc_defaults_and_keeps_user_edits'
        Why = 'generated fixes-only configs must upgrade to per-class rates'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = '("nb_update_frequency", "0.01")'
        Replace = '("nb_update_frequency", "0.04")'
        Test = 'config::tests::tick_preset_writes_the_npc_block_only_when_components_are_installed'
        Why = 'the global NextBot frequency must stay in server.cfg at 0.01'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'let host_port = port.to_string();'
        Replace = 'let host_port = "27015".to_string();'
        Test = 'docker::tests::game_ports_follow_profile_port_not_client_default'
        Why = 'the published game port must follow the profile, not 27015'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'let seeded = format!("{RUNTIME_IMAGE_VERSION}|{base}");'
        Replace = 'let seeded = base.to_string();'
        Test = 'docker::tests::runtime_image_tag_changes_when_the_dockerfile_changes'
        Why = 'a rebuilt runtime image needs a new tag or installs keep the broken one'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = '&& mkdir -p /home/louis/l4d2/left4dead2/addons /home/louis/l4d2/left4dead2/cfg /home/louis/l4d2/left4dead2/ems'
        Replace = '&& true'
        Test = 'docker::tests::runtime_dockerfile_keeps_the_game_libs_and_fixes_symlinks'
        Why = 'the runtime image must turn the symlinked addons/cfg into real mount points'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'ln -sfn cfg/motd.txt'
        Replace = 'true'
        Test = 'docker::tests::runtime_dockerfile_keeps_the_game_libs_and_fixes_symlinks'
        Why = 'left4dead2/motd.txt must point at the cfg volume the editor writes'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'chown louis:louis /home/louis/l4d2/left4dead2/ems'
        Replace = 'true'
        Test = 'docker::tests::runtime_dockerfile_keeps_the_game_libs_and_fixes_symlinks'
        Why = 'a fresh ems volume must be writable by the game user'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'format!("serverbox-ems-{profile_id}")'
        Replace = 'format!("serverbox-ems-x-{profile_id}")'
        Test = 'docker::tests::addons_volume_is_profile_specific'
        Why = 'the ems volume must keep its stable per-profile name'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'cp -a /dst/. /backup/'
        Replace = 'true'
        Test = 'docker::tests::ems_sync_backs_up_then_replaces_the_volume'
        Why = 'the server ems must be backed up before an explicit replace'
    },
    @{
        File = 'crates/serverbox-core/src/lib.rs'
        Find = '(!source.license.trim().is_empty()).then_some(source.license)'
        Replace = 'Some(source.license)'
        Test = 'tests::license_label_is_hidden_when_the_upstream_has_none'
        Why = 'an empty license must not produce a License row'
    },
    @{
        File = 'crates/serverbox-core/src/lib.rs'
        Find = 'https://mms.alliedmods.net/mmsdrop/1.12/'
        Replace = 'http://mms.alliedmods.net/mmsdrop/1.12/'
        Test = 'tests::download_sources_are_https_and_unique'
        Why = 'every downloaded component must use https'
    },
    @{
        File = 'crates/serverbox-core/src/addons.rs'
        Find = 'normalize_game_root(game_root).join("ems")'
        Replace = 'normalize_game_root(game_root).join("ems-old")'
        Test = 'addons::tests::ems_dir_accepts_the_game_root_or_left4dead2'
        Why = 'ems settings live in left4dead2/ems, not an old path'
    },

    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'cp -a -n /cfg/. /dst/'
        Replace = 'true'
        Test = 'docker::tests::cfg_sync_keeps_the_image_default_configs'
        Why = 'wiping the cfg volume deletes valve.rc and srcds never starts the map'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = 'if !has_marker {'
        Replace = 'if true {'
        Test = 'config::tests::ensure_tick_preset_preserves_user_tick_edits'
        Why = 'app startup and config refreshes must not overwrite user-edited tick cvars'
    },
    @{
        File = 'crates/serverbox-core/src/addons.rs'
        Find = 'if file_is_current(source, target) {'
        Replace = 'if false {'
        Test = 'addons::tests::throttled_copy_copies_large_files_and_skips_current_destinations'
        Why = 'an unchanged addon must not be copied again on every sync'
    },
    @{
        File = 'crates/serverbox-core/src/playit.rs'
        Find = 'container_running && should_start(profile)'
        Replace = 'should_start(profile)'
        Test = 'playit::tests::a_server_starts_the_tunnel_only_when_enabled_and_configured'
        Why = 'the relay must only start when the game container is actually running'
    },
    @{
        File = 'crates/serverbox-core/src/rcon.rs'
        Find = 'let value = rest.strip_prefix('':'')?.trim();'
        Replace = 'let value = rest.trim();'
        Test = 'rcon::tests::parses_the_map_from_a_console_status_reply'
        Why = 'readiness falls back to the netcon status map when A2S stays silent'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'logs != previous_logs'
        Replace = 'true'
        Test = 'docker::tests::startup_progress_keeps_waiting_but_stops_on_a_crash_loop'
        Why = 'a silent engine must stop the readiness wait instead of hanging forever'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'if crate::catalog::map_available_in_addons(&profile.map, &addons) {'
        Replace = 'if true {'
        Test = 'docker::tests::missing_custom_map_is_rejected_before_start'
        Why = 'a map that no server VPK ships must be rejected before srcds hangs'
    },
    @{
        File = 'crates/serverbox-core/src/catalog.rs'
        Find = 'official_maps().contains(&map) || addon_maps(addons_dir).iter().any(|m| m == map)'
        Replace = 'official_maps().contains(&map)'
        Test = 'catalog::tests::addon_vpk_maps_are_reported_and_validate_the_server_map'
        Why = 'custom maps shipped by addon VPKs must count as installed'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'if !gslt.is_empty() {'
        Replace = 'if false {'
        Test = 'docker::tests::gslt_is_passed_to_the_launch_before_the_map'
        Why = 'a configured GSLT must be passed to srcds'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = 'set_cfg_value(&text, "sv_lan", Some("0"))'
        Replace = 'set_cfg_value(&text, "sv_lan", Some("1"))'
        Test = 'config::tests::server_cfg_stays_online_for_internet_players'
        Why = 'sv_lan must stay 0 so friends outside the LAN can join'
    },
    @{
        File = 'crates/serverbox-core/src/cpu.rs'
        Find = 'raw / limit_threads as f32'
        Replace = 'raw'
        Test = 'cpu::tests::cpu_percent_is_normalized_to_the_allocated_threads'
        Why = 'Docker CPU percent must be divided by the allocated thread count'
    },
    @{
        File = 'crates/serverbox-core/src/cpu.rs'
        Find = '.clamp(0.0, 100.0)'
        Replace = '.clamp(0.0, 200.0)'
        Test = 'cpu::tests::cpu_percent_is_normalized_to_the_allocated_threads'
        Why = 'CPU usage of the allocated threads must be capped at 100 percent'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'prefix.starts_with("http://") || prefix.starts_with("https://")'
        Replace = 'true'
        Test = 'tests::motd_image_src_requires_an_http_prefix_and_a_safe_name'
        Why = 'the game cannot load relative MOTD image paths'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = 'content=\"text/html; charset=utf-8\"'
        Replace = 'content=\"text/html; charset=windows-1252\"'
        Test = 'config::tests::motd_charset_is_inserted_into_fragments_and_documents'
        Why = 'the MOTD must declare UTF-8 for Russian text'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'EXPOSE 27080'
        Replace = 'EXPOSE 27081'
        Test = 'docker::tests::runtime_dockerfile_keeps_the_game_libs_and_fixes_symlinks'
        Why = 'the MOTD image server must be exposed on the published port'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'const MOTD_BOTTOM_RESERVE: f32 = 300.0;'
        Replace = 'const MOTD_BOTTOM_RESERVE: f32 = 100.0;'
        Test = 'tests::motd_editor_grows_into_the_available_height'
        Why = 'the MOTD editor must leave room for the Images card and bottom margin'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'cmd == srcds_args(profile)'
        Replace = 'true'
        Test = 'docker::tests::stale_container_command_needs_a_recreate'
        Why = 'a saved map change must recreate the container before starting it'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'created && running && restart_required'
        Replace = 'created && restart_required'
        Test = 'tests::restart_prompt_hidden_for_stopped_server'
        Why = 'a stopped server must not show the start/restart nag'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'created && running && recreate_needed'
        Replace = 'created && recreate_needed'
        Test = 'tests::saving_settings_never_starts_a_stopped_server'
        Why = 'saving settings must not start a stopped server'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = '"sync-ems" =>'
        Replace = '"sync-ems-disabled" =>'
        Test = 'tests::action_status_names_the_new_actions'
        Why = 'the EMS action must show its own status, not the generic one'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'if before.is_some() && before == after {'
        Replace = 'if true {'
        Test = 'tests::image_update_message_distinguishes_a_changed_image'
        Why = 'a changed or newly downloaded image needs a container recreate'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = '!titles.contains_key(&id.to_string())'
        Replace = 'true'
        Test = 'tests::unresolved_workshop_ids_skip_cached_and_dedupe'
        Why = 'cached Workshop titles must not be requested again'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = '"coop" => "Campaign".to_string(),'
        Replace = '"coop" => "Coop".to_string(),'
        Test = 'tests::live_mode_and_difficulty_labels_are_human_readable'
        Why = 'the Overview must show Campaign, not the raw coop cvar'
    },
    @{
        File = 'crates/serverbox-core/src/tickrate.rs'
        Find = 'has_mm && has_sm && has_tick && has_fixes && has_vomit && has_npc && has_collision'
        Replace = 'has_mm && has_sm'
        Test = 'tickrate::tests::detects_100tick_installation_from_required_components'
        Why = 'the 100 tick detection must include the NPC manager and collision fix'
    },
    @{
        File = 'crates/serverbox-core/src/rcon.rs'
        Find = 'String::from_utf8_lossy(&output).to_string()'
        Replace = 'String::from_utf8(output).unwrap_or_default()'
        Test = 'rcon::tests::rcon_decodes_non_utf8_console_output_lossily'
        Why = 'RCON console output is not guaranteed to be valid UTF-8'
    },
    @{
        File = 'crates/serverbox-core/src/addons.rs'
        Find = 'report.copied.push(entry.path.clone());'
        Replace = 'report.skipped.push(entry.path.clone());'
        Test = 'addons::tests::sync_copies_every_addon_including_cosmetic_vpks'
        Why = 'every addon, cosmetic or not, must be copied to the server'
    },
    @{
        File = 'crates/serverbox-core/src/addons.rs'
        Find = 'fs::rename(from, to)?;'
        Replace = 'let _ = (from, to);'
        Test = 'addons::tests::disabling_renames_the_file_so_the_engine_cannot_mount_it'
        Why = 'disabling must rename the VPK so srcds stops mounting it'
    },
    @{
        File = 'crates/serverbox-core/src/addons.rs'
        Find = '(stem.to_string(), false)'
        Replace = '(stem.to_string(), true)'
        Test = 'addons::tests::disabling_renames_the_file_so_the_engine_cannot_mount_it'
        Why = 'a .vpk.disabled file must be reported as disabled, not mounted'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'args.extend(["+map".to_string(), profile.map.clone()]);'
        Replace = 'args.extend(["+map".to_string(), profile.map.clone(), profile.game_mode.clone()]);'
        Test = 'docker::tests::srcds_args_launch_the_map_and_the_profile_tickrate'
        Why = 'nothing may follow the +map argument or srcds ignores later + commands'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'if restarts < 1 {'
        Replace = 'if false {'
        Test = 'docker::tests::recovery_restarts_then_recreates_then_gives_up'
        Why = 'a hung startup must be restarted automatically before recreating'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = '} else if recreates < 1 {'
        Replace = '} else if false {'
        Test = 'docker::tests::recovery_restarts_then_recreates_then_gives_up'
        Why = 'a still-hung startup must be recreated automatically'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = '&& !logs.contains("VAC secure mode")'
        Replace = '&& true'
        Test = 'docker::tests::detects_a_steam_initialization_stall'
        Why = 'a server that reached VAC/map is not in a Steam stall'
    },
    @{
        File = 'crates/serverbox-core/src/addons.rs'
        Find = 'hash = hash.wrapping_mul(0x0000_0100_0000_01b3);'
        Replace = 'hash = 0x1234;'
        Test = 'addons::tests::addon_signature_changes_when_the_installed_set_or_state_changes'
        Why = 'the volume mirror must notice added, removed or disabled addons'
    },
    @{
        File = 'crates/serverbox-core/src/addons.rs'
        Find = 'let (desired, opposite) = if entry.enabled {'
        Replace = 'let (desired, opposite) = if true {'
        Test = 'addons::tests::sync_preserves_disabled_state_and_writes_addonlist'
        Why = 'a disabled client addon must stay disabled on the server'
    },
    @{
        File = 'crates/serverbox-core/src/addons.rs'
        Find = 'removed.push(entry.path.clone());'
        Replace = 'let _ = entry;'
        Test = 'addons::tests::removing_addons_reports_the_paths_that_must_leave_the_volume'
        Why = 'deleting an addon must return its path so the same file leaves the docker volume'
    },
    @{
        File = 'crates/serverbox-core/src/addons.rs'
        Find = 'format!("{}.disabled", entry.path)'
        Replace = 'entry.path.clone()'
        Test = 'addons::tests::expected_volume_files_keep_the_disabled_suffix'
        Why = 'the volume check must compare a disabled addon by its renamed file'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = '\"/dst/$name.disabled\"'
        Replace = '\"/dst/$name\"'
        Test = 'docker::tests::addon_removal_script_deletes_enabled_and_disabled_vpks'
        Why = 'deleting a disabled addon must remove the renamed .vpk.disabled file too'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'find /dst -type f'
        Replace = 'true'
        Test = 'docker::tests::addon_mirror_script_removes_hidden_stale_vpks_before_copying'
        Why = 'a hidden stale VPK must be deleted before the host folder is copied'
    },
    @{
        File = 'crates/serverbox-core/src/catalog.rs'
        Find = '.position(|chapter| chapter.map == map)'
        Replace = '.position(|chapter| chapter.map != map)'
        Test = 'catalog::tests::map_lookup_uses_only_installed_campaigns'
        Why = 'a missing map must not be shown as an installed campaign'
    },
    @{
        File = 'crates/serverbox-core/src/catalog.rs'
        Find = 'contents.has_scripts = true;'
        Replace = 'contents.has_scripts = false;'
        Test = 'catalog::tests::vpk_v2_scripts_are_detected'
        Why = 'VScript addons must be classified as useful for the server'
    },
    @{
        File = 'crates/serverbox-core/src/addons.rs'
        Find = 'let text = text.trim_start_matches(''\u{feff}'');'
        Replace = 'let text = text;'
        Test = 'addons::tests::addonlist_roundtrip_survives_odd_lines'
        Why = 'a BOM in addonlist.txt must not corrupt the first addon path'
    },
    @{
        File = 'crates/serverbox-core/src/catalog.rs'
        Find = '(12..=MAX_VPK_DIRECTORY).contains(&size)'
        Replace = '(12..=usize::MAX).contains(&size)'
        Test = 'catalog::tests::vpk_directory_size_cap_is_enforced'
        Why = 'a corrupt VPK header must not allocate gigabytes'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = '"-tickrate {} +maxplayers {} +z_difficulty {}"'
        Replace = '"-tickrate 30 +maxplayers {} +z_difficulty {}"'
        Test = 'docker::tests::extra_args_carry_tickrate_and_never_exec'
        Why = 'the entrypoint must receive the profile tickrate'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = 'key.starts_with(preset)'
        Replace = 'false'
        Test = 'config::tests::tick_preset_preserves_custom_cvars_and_avoids_duplicates'
        Why = 're-applying the tick preset must replace its lines, not duplicate them'
    },
    @{
        File = 'crates/serverbox-core/src/addons.rs'
        Find = 'c if c.is_whitespace() && !quoted => {'
        Replace = 'c if c.is_whitespace() => {'
        Test = 'addons::tests::addonlist_keeps_file_names_with_spaces'
        Why = 'addon file names with spaces must survive addonlist parsing'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = 'text = set_cfg_value(&text, "sv_steamgroup", None);'
        Replace = 'text = set_cfg_value(&text, "sv_steamgroup", Some("1"));'
        Test = 'config::tests::sync_removes_a_steam_group_line_left_by_older_versions'
        Why = 'sv_steamgroup in server.cfg blocks startup while Steam is slow'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = 'lines.push("sv_consistency 0".to_string());'
        Replace = 'lines.push("sv_consistency 1".to_string());'
        Test = 'config::tests::consistency_is_disabled_by_default_and_migrated'
        Why = 'consistency checking kicks players who use custom addons'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = '"+map".to_string(),'
        Replace = '"+exec".to_string(),'
        Test = 'docker::tests::srcds_args_launch_the_map_and_the_profile_tickrate'
        Why = 'the direct launch must pass +map, not an early +exec'
    },
    @{
        File = 'crates/serverbox-core/src/rcon.rs'
        Find = 'let start = response.find(": \"")? + 3;'
        Replace = 'let start = response.find(": \"")?;'
        Test = 'rcon::tests::parses_sourcemod_string_cvars'
        Why = 'the live game mode comes from sm_cvar mp_gamemode'
    },
    @{
        File = 'crates/serverbox-core/src/rcon.rs'
        Find = 'if !line.starts_with(&prefix) {'
        Replace = 'if false {'
        Test = 'rcon::tests::parses_cvar_strings_from_rcon_replies'
        Why = 'the overview must read the live map mode and tickrate from RCON'
    },
    @{
        File = 'crates/serverbox-core/src/cpu.rs'
        Find = 'let start = physical.saturating_sub(requested);'
        Replace = 'let start = 0;'
        Test = 'cpu::tests::picks_the_last_physical_cores_with_smt_siblings'
        Why = 'the server must be pinned to the last physical cores, not the first'
    },
    @{
        File = 'crates/serverbox-core/src/cpu.rs'
        Find = 'if groups.len() as u32 > cores.max(1) {'
        Replace = 'if false {'
        Test = 'cpu::tests::manual_cpuset_respects_the_core_limit'
        Why = 'a manual affinity must never exceed the physical-core limit'
    },
    @{
        File = 'crates/serverbox-core/src/cpu.rs'
        Find = 'ids.retain(|id| *id < 8192);'
        Replace = 'ids.retain(|id| *id < 0);'
        Test = 'cpu::tests::normalizes_manual_cpu_sets'
        Why = 'a manually chosen cpuset must survive normalization'
    },
    @{
        File = 'crates/serverbox-core/src/cpu.rs'
        Find = 'let take = cores.max(1).min(grouped.len() as u32) as usize;'
        Replace = 'let take = 0;'
        Test = 'cpu::tests::exact_core_map_selects_last_performance_cores'
        Why = 'the exact P/E map must select P-cores, never E-cores'
    },
    @{
        File = 'crates/serverbox-core/src/rcon.rs'
        Find = '_ => "sv_steamgroup 0".to_string(),'
        Replace = '_ => "sv_steamgroup 1".to_string(),'
        Test = 'rcon::tests::steam_group_command_disables_on_empty_or_zero'
        Why = 'an empty Steam group field must disable the group'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = '} else if has_scripts {'
        Replace = '} else if false {'
        Test = 'tests::addon_badge_colors_map_green_scripts_blue_cosmetic_red'
        Why = 'addon lists must label scripts blue instead of calling them maps'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = '112 + (hash % 48) as u8,'
        Replace = '40 + (hash % 74) as u8,'
        Test = 'tests::fallback_preview_colors_stay_warm'
        Why = 'fallback map art must follow the warm beige palette'
    },
    @{
        File = 'crates/serverbox-core/src/playit.rs'
        Find = 'Some(format!("container:{}", profile.container_name)),'
        Replace = 'Some("bridge".to_string()),'
        Test = 'playit::tests::agent_shares_the_server_network_and_keeps_the_key_out_of_args'
        Why = 'the relay must share the server loopback so the default localhost origin works'
    },
    @{
        File = 'crates/serverbox-core/src/playit.rs'
        Find = 'pub const AGENT_IMAGE: &str = "ghcr.io/playit-cloud/playit-agent:2.1.0";'
        Replace = 'pub const AGENT_IMAGE: &str = "ghcr.io/playit-cloud/playit-agent:latest";'
        Test = 'playit::tests::agent_shares_the_server_network_and_keeps_the_key_out_of_args'
        Why = 'a floating agent tag could change the tunnel protocol without an app update'
    },
    @{
        File = 'crates/serverbox-core/src/playit.rs'
        Find = 'matches!(tunnel.port_type.as_str(), "udp" | "both")'
        Replace = 'matches!(tunnel.port_type.as_str(), "tcp")'
        Test = 'playit::tests::reads_tunnel_addresses_and_prefers_udp'
        Why = 'the copy address must be the UDP tunnel L4D2 can actually use'
    },
    @{
        File = 'crates/serverbox-core/src/playit.rs'
        Find = '&& secret.len().is_multiple_of(2)'
        Replace = '&& true'
        Test = 'playit::tests::agent_key_must_be_hex_not_a_password'
        Why = 'an odd-length hex string is not a playit agent key'
    },
    @{
        File = 'crates/serverbox-core/src/playit.rs'
        Find = 'if code.len() != 10'
        Replace = 'if false'
        Test = 'playit::tests::claim_code_and_url_use_the_ten_hex_format'
        Why = 'a short pasted value must never become a playit claim link'
    },
    @{
        File = 'crates/serverbox-core/src/playit.rs'
        Find = 'profile.playit_enabled && secret_looks_valid(&profile.playit_secret)'
        Replace = 'secret_looks_valid(&profile.playit_secret)'
        Test = 'playit::tests::a_server_starts_the_tunnel_only_when_enabled_and_configured'
        Why = 'a saved key alone must not publish the server without the user opt-in'
    },
    @{
        File = 'crates/serverbox-core/src/playit.rs'
        Find = '"InvalidAgentKey" | "MalformedSecret" | "InvalidSecret" =>'
        Replace = '"NeverMatches" =>'
        Test = 'playit::tests::playit_machine_errors_become_actionable_text'
        Why = 'an invalid agent key must tell the user to reconnect, not print a raw API code'
    },
    @{
        File = 'crates/serverbox-core/src/playit.rs'
        Find = '&& port != expected_port'
        Replace = '&& false'
        Test = 'playit::tests::tunnel_origin_must_match_the_server_port_and_loopback'
        Why = 'a tunnel pointing at 27015 must be reported instead of shown as working'
    },
    @{
        File = 'crates/serverbox-core/src/playit.rs'
        Find = 'if !matches!(ip, "127.0.0.1" | "localhost" | "::1" | "[::1]")'
        Replace = 'if false'
        Test = 'playit::tests::tunnel_origin_must_match_the_server_port_and_loopback'
        Why = 'the relay shares loopback, so a non-loopback tunnel origin cannot work'
    },
    @{
        File = 'crates/serverbox-core/src/playit.rs'
        Find = '"local_port" => local_port = value.parse::<u16>().ok(),'
        Replace = '"local_port" => local_port = None,'
        Test = 'playit::tests::reads_tunnel_addresses_and_prefers_udp'
        Why = 'the tunnel origin port must be read from the API to detect a mismatch'
    },
    @{
        File = 'crates/serverbox-core/src/playit.rs'
        Find = 'Some(format!("{ip}:{port}"))'
        Replace = 'Some(format!("{ip}"))'
        Test = 'playit::tests::public_address_prefers_the_ipv4_literal_and_keeps_the_port'
        Why = 'the copied public address must keep the playit tunnel port'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = '(id == profile_id).then_some(payload)'
        Replace = 'Some(payload)'
        Test = 'tests::claim_messages_are_bound_to_their_profile'
        Why = 'a claim opened for one server must not save its key into another profile'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = '        "Tunnel running"
    } else {'
        Replace = '        "Tunnel stopped"
    } else {'
        Test = 'tests::playit_card_explains_every_state'
        Why = 'a running relay must be shown as running, not as stopped'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = '&secret[..4]'
        Replace = '&secret[..2]'
        Test = 'tests::playit_secret_is_masked'
        Why = 'the masked agent key must keep exactly the first and last four characters'
    },
    @{
        File = 'crates/serverbox-core/src/playit.rs'
        Find = '"/permissions/has_premium"'
        Replace = '"/permissions/missing"'
        Test = 'playit::tests::agent_status_reports_the_plan'
        Why = 'the plan next to the agent key must come from the agent has_premium flag'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'PollAction::Wait(interval - elapsed)'
        Replace = 'PollAction::Wait(Duration::ZERO)'
        Test = 'tests::stats_poll_runs_at_a_steady_interval'
        Why = 'the poll must schedule a wakeup instead of sleeping until the next input event'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'format!("{value:.1}%")'
        Replace = 'format!("{value:.0}%")'
        Test = 'tests::cpu_tile_keeps_one_decimal'
        Why = 'the CPU tile must show a changing decimal on an idle server'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'Some(true) => "Premium"'
        Replace = 'Some(true) => "Free"'
        Test = 'tests::playit_plan_label_uses_the_agent_flag'
        Why = 'a premium agent must show Premium, not Free'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'if ms <= 120 {'
        Replace = 'if ms <= 121 {'
        Test = 'tests::ping_colors_follow_the_green_yellow_red_thresholds'
        Why = 'the Overview ping must turn yellow above 120 ms'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'format!("{used:.0} / {limit:.0} MB")'
        Replace = 'format!("{used:.0} MB")'
        Test = 'tests::memory_tile_shows_used_out_of_the_allocated_limit'
        Why = 'the RAM tile must show used memory out of the allocated limit'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'usage.saturating_sub(inactive) as f64'
        Replace = 'usage as f64'
        Test = 'docker::tests::docker_memory_excludes_reclaimable_page_cache'
        Why = 'Docker memory usage includes page cache and must be corrected'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'focused && !minimized && !occluded'
        Replace = 'focused'
        Test = 'tests::stats_pause_when_the_window_is_not_in_front'
        Why = 'minimized and fully occluded windows must pause statistics polling'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = '.filter(|_| show_playit)'
        Replace = '.filter(|_| true)'
        Test = 'tests::overview_keeps_lan_and_adds_playit_only_when_the_tunnel_is_live'
        Why = 'the Overview must hide the playit address until the tunnel is live'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = '"playit-start" =>'
        Replace = '"playit-start-x" =>'
        Test = 'tests::action_status_names_the_new_actions'
        Why = 'the busy status must name the tunnel action, not the generic one'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'docker_ok && !self.fresh && !pending_action'
        Replace = 'docker_ok && !self.fresh'
        Test = 'tests::snapshot_gate_ends_loading_after_a_fresh_snapshot_arrives'
        Why = 'a stale snapshot must show loading, while a running action keeps its own label'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'if active && !self.was_active {'
        Replace = 'if active {'
        Test = 'tests::snapshot_gate_focus_return_invalidates_once_and_waits_for_a_new_epoch'
        Why = 'only the transition back from the background may discard the old snapshot'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'self.fresh && now.saturating_duration_since(self.last_accepted) > limit'
        Replace = 'now.saturating_duration_since(self.last_accepted) > limit'
        Test = 'tests::snapshot_gate_expires_an_old_fresh_snapshot'
        Why = 'a stale snapshot must not stay fresh when no focus event arrives'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'previous.scan_ok = false;'
        Replace = 'previous.scan_ok = true;'
        Test = 'tests::a_timed_out_snapshot_is_incomplete_but_ends_loading'
        Why = 'a timed-out scan must be marked incomplete so Start/Stop stays hidden'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = '!self.fresh && now.saturating_duration_since(self.load_started) > limit'
        Replace = 'false'
        Test = 'tests::a_timed_out_snapshot_is_incomplete_but_ends_loading'
        Why = 'a missing snapshot must eventually leave the endless Loading state'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'snapshot_ready && scan_ok'
        Replace = 'snapshot_ready || scan_ok'
        Test = 'tests::server_actions_need_a_completed_docker_scan'
        Why = 'Start/Stop may only appear after a Docker scan actually completed'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'requested && window_open'
        Replace = 'requested || window_open'
        Test = 'tests::a_confirmed_dialog_closes_even_while_egui_still_reports_it_open'
        Why = 'a confirmation must close after its action instead of waiting for the X'
    },
    @{
        File = 'crates/serverbox-core/src/catalog.rs'
        Find = 'contents.maps.push(name);'
        Replace = 'let _ = name;'
        Test = 'catalog::tests::vpk_maps_after_the_first_share_the_group'
        Why = 'every map in a shared VPK group must be offered, not only the first one'
    },
    @{
        File = 'crates/serverbox-core/src/catalog.rs'
        Find = 'if find_subslice(&data, b"nut\0scripts").is_some() {'
        Replace = 'if false {'
        Test = 'catalog::tests::vpk_v2_scripts_are_detected'
        Why = 'VScript addons must still be detected as server-compatible content'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = 'part == ".."'
        Replace = 'part == ""'
        Test = 'tests::container_paths_stay_inside_the_game_mounts'
        Why = 'fs paths must not escape the game/addons/cfg mounts'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = 'if path == GAME_ROOT || path == "/addons" || path == "/cfg" {'
        Replace = 'if false {'
        Test = 'tests::fs_delete_refuses_mount_roots_and_uses_recursive_flags'
        Why = 'fs delete must never remove the whole game/addons/cfg mount'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = '["rm", "-rf"]'
        Replace = '["rm", "-f"]'
        Test = 'tests::fs_delete_refuses_mount_roots_and_uses_recursive_flags'
        Why = 'fs delete --recursive must pass rm -rf'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = '&& trimmed.contains(''"'')'
        Replace = '&& false'
        Test = 'tests::single_quoted_inline_code_is_unwrapped'
        Why = 'script-run --code must unwrap a single-quoted cmd.exe argument'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = 'if old.get(key) != new.get(key) {'
        Replace = 'if false {'
        Test = 'tests::snapshot_manifest_diff_lists_every_change'
        Why = 'snapshot diff must report profile and addonlist changes'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = 'hash = hash.wrapping_mul(0x0000_0100_0000_01b3);'
        Replace = 'hash = 0x1234;'
        Test = 'tests::snapshot_hash_is_stable_and_content_sensitive'
        Why = 'snapshot hashes must change when file contents change'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = '"on" | "1" | "true" | "yes" => Ok("1"),'
        Replace = '"on" | "1" | "true" | "yes" => Ok("0"),'
        Test = 'tests::session_cheats_accept_only_on_or_off'
        Why = 'session --cheats on must enable sv_cheats'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = ".split_once('=')"
        Replace = ".split_once(':')"
        Test = 'tests::timeline_steps_are_sorted_and_validated'
        Why = 'timeline steps use seconds=command, not a colon'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = '"==" => actual == value,'
        Replace = '"==" => actual != value,'
        Test = 'tests::wait_conditions_compare_numbers_and_text'
        Why = 'wait --until must compare numbers with the requested operator'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = 'if let Some(expr) = return_expr {'
        Replace = 'if false && let Some(expr) = return_expr {'
        Test = 'tests::script_source_preserves_quotes_and_adds_the_result_marker'
        Why = 'script run --return must append the result marker'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = 'getroottable().printl <-'
        Replace = 'getroottable().printl_x <-'
        Test = 'tests::runtime_capture_wraps_printl_once_and_writes_to_ems'
        Why = 'logs capture must override printl so runtime output reaches ems/serverbox.log'
    },
    @{
        File = 'crates/serverbox-core/src/rcon.rs'
        Find = 'if response_is_error(&response) {'
        Replace = 'if false {'
        Test = 'rcon::tests::strict_rcon_fails_on_engine_error_text'
        Why = 'rcon must exit non-zero when the engine reports an error'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = 'if name.eq_ignore_ascii_case(image) {'
        Replace = 'if false {'
        Test = 'tests::tasklist_csv_parses_the_game_pid'
        Why = 'client status must find the running game PID'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = '"-condebug".into(),'
        Replace = '"-nocondebug".into(),'
        Test = 'docker::tests::srcds_args_launch_the_map_and_the_profile_tickrate'
        Why = 'the engine must write console.log so logs can include runtime output'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = "    !matches!(
        command,"
        Replace = "    matches!(
        command,"
        Test = 'tests::profile_less_commands_do_not_require_a_profile'
        Why = 'commands that work without a selected profile must not require one'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = 'if catalog::modes().contains(&value.as_str())'
        Replace = 'if true'
        Test = 'tests::mode_and_difficulty_validation_is_case_insensitive'
        Why = 'the CLI must reject unknown game modes'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = 'if catalog::difficulties().contains(&value.as_str())'
        Replace = 'if true'
        Test = 'tests::mode_and_difficulty_validation_is_case_insensitive'
        Why = 'the CLI must reject unknown difficulties'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = ".all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))"
        Replace = '.all(|_| true)'
        Test = 'tests::container_names_follow_docker_rules'
        Why = 'container names must not contain spaces or other Docker-invalid characters'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = 'if (1..=31).contains(&value)'
        Replace = 'if true'
        Test = 'tests::max_players_stays_in_the_server_range'
        Why = 'max players must stay between 1 and 31'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = 'if value.eq_ignore_ascii_case("auto")'
        Replace = 'if false'
        Test = 'tests::cpuset_auto_clears_and_garbage_is_rejected'
        Why = 'the CLI must treat auto as clearing the manual CPU set'
    },
    @{
        File = 'crates/serverbox-cli/src/main.rs'
        Find = '(Some(before), Some(after)) if before != after'
        Replace = '(Some(before), Some(after)) if before == after'
        Test = 'tests::image_check_explains_whether_a_recreate_is_needed'
        Why = 'image-check must tell an updated image apart from an unchanged one'
    },
    @{
        File = 'crates/serverbox-core/src/catalog.rs'
        Find = 'digits.to_string()'
        Replace = '"1".to_string()'
        Test = 'catalog::tests::custom_campaign_chapters_keep_their_numbers'
        Why = 'custom campaign chapters must show their real number, not 1 for every map'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = 'return location.root;'
        Replace = 'let _ = location; return base_root.join(DEFAULT_DATA_DIR);'
        Test = 'config::tests::data_location_pointer_redirects_to_the_selected_folder'
        Why = 'the saved data folder location must survive an app restart'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = 'if new_root.read_dir()?.next().is_some() {'
        Replace = 'if false {'
        Test = 'config::tests::data_relocation_refuses_a_non_empty_destination_and_keeps_data'
        Why = 'moving app data must never merge into a folder with unrelated files'
    },
    @{
        File = 'crates/serverbox-core/src/tickrate.rs'
        Find = 'for file in [CRASH_FIX_AUTOLOAD, CRASH_FIX_EXTENSION] {'
        Replace = 'for file in [CRASH_FIX_AUTOLOAD] {'
        Test = 'tickrate::tests::crash_fix_install_copies_extension_and_gamedata'
        Why = 'the CUtlRBTree crash fix needs the Linux extension plus gamedata to load'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'normalize_docker_bind_source(source)'
        Replace = 'source.to_string()'
        Test = 'docker::tests::moved_data_folder_marks_the_motd_bind_stale'
        Why = 'Docker Desktop host bind paths must compare correctly when detecting a moved data folder'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = '(available - ADDON_LIST_CHROME).clamp(ADDON_LIST_MIN_HEIGHT, ADDON_LIST_MAX_HEIGHT)'
        Replace = 'ADDON_LIST_MAX_HEIGHT'
        Test = 'tests::addon_lists_shrink_before_notices_or_progress_overflow_the_page'
        Why = 'addon notices and progress bars must shrink the inner lists instead of overflowing the one-page layout'
    },
    @{
        File = 'crates/serverbox-core/src/crash.rs'
        Find = 'right.cmp(left)'
        Replace = 'left.cmp(right)'
        Test = 'crash::tests::lists_crash_reports_newest_first_and_ignores_other_logs'
        Why = 'the newest crash report must be first so logs crashes prints the latest crash'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = 'tail -n "$MAX_LINES" "$CONSOLE_LOG"'
        Replace = 'true'
        Test = 'docker::tests::runtime_entrypoint_records_crash_reports_and_keeps_auto_restart'
        Why = 'a crash report must include the end of the engine console.log explaining the crash'
    },
    @{
        File = 'crates/serverbox-core/src/docker.rs'
        Find = '.any(|bind| crash_logs_bind_matches(bind, &profile.id, paths))'
        Replace = '.any(|_| false)'
        Test = 'docker::tests::moved_data_folder_marks_the_motd_bind_stale'
        Why = 'moving data must recreate the container so crash reports keep reaching the selected folder'
    },
    @{
        File = 'crates/serverbox-core/src/addons.rs'
        Find = 'file.set_modified(modified)'
        Replace = 'modified'
        Test = 'addons::tests::throttled_copy_preserves_the_source_modification_time'
        Why = 'a moved addon file must keep its mtime or the volume fingerprint triggers a full re-copy'
    },
    @{
        File = 'crates/serverbox-core/src/config.rs'
        Find = 'files_done: done.0,'
        Replace = 'files_done: 0,'
        Test = 'config::tests::data_copy_preserves_mtime_and_addon_signature_and_reports_progress'
        Why = 'moving app data must report progressing file/byte counts while copying'
    },
    @{
        File = 'apps/desktop/src/main.rs'
        Find = 'if message.starts_with("[progress] ") {'
        Replace = 'if false {'
        Test = 'tests::action_progress_messages_do_not_end_the_busy_action'
        Why = 'progress updates must keep action buttons disabled until the action really finishes'
    }
)

# The Rust toolchain and other processes can briefly hold a source file open
# on Windows. Retry instead of aborting a whole red/green run with a locked file.
function Write-AllTextWithRetry([string]$path, [string]$text) {
    for ($attempt = 0; $attempt -lt 20; $attempt++) {
        try {
            [IO.File]::WriteAllText($path, $text)
            return
        } catch [System.IO.IOException] {
            Start-Sleep -Milliseconds 250
        }
    }
    [IO.File]::WriteAllText($path, $text)
}

function Invoke-CargoTest([string]$name, [string]$file) {
    # Mutating serverbox-core used to rebuild the GUI and CLI too, which made
    # every proof take tens of seconds. Test only the crate that owns the test.
    $package = if ($file -like 'apps/desktop/*') { 'l4d2-serverbox' } elseif ($file -like 'crates/serverbox-cli/*') { 'serverbox-cli' } else { 'serverbox-core' }
    Push-Location $root
    try {
        if ($package -eq 'serverbox-core') {
            & cmd /c "cargo test -p serverbox-core --lib $name -- --exact >nul 2>&1"
        } elseif ($package -eq 'serverbox-cli') {
            & cmd /c "cargo test -p serverbox-cli --bins $name -- --exact >nul 2>&1"
        } else {
            & cmd /c "cargo test -p l4d2-serverbox --bins $name -- --exact >nul 2>&1"
        }
        return $LASTEXITCODE
    } finally {
        Pop-Location
    }
}

function Invoke-GreenForCases([object[]]$cases) {
    $packages = @(
        $cases |
            ForEach-Object {
                if ($_.File -like 'apps/desktop/*') {
                    'l4d2-serverbox'
                } elseif ($_.File -like 'crates/serverbox-cli/*') {
                    'serverbox-cli'
                } else {
                    'serverbox-core'
                }
            } |
            Sort-Object -Unique
    )
    Push-Location $root
    try {
        foreach ($package in $packages) {
            if ($package -eq 'serverbox-core') {
                & cmd /c "cargo test -p serverbox-core --lib >nul 2>&1"
            } elseif ($package -eq 'serverbox-cli') {
                & cmd /c "cargo test -p serverbox-cli --bins >nul 2>&1"
            } else {
                & cmd /c "cargo test -p l4d2-serverbox --bins >nul 2>&1"
            }
            if ($LASTEXITCODE -ne 0) {
                return $false
            }
        }
        return $true
    } finally {
        Pop-Location
    }
}

$casesToRun = $cases
if ($Changed) {
    $changedFiles = @(
        git -C $root diff --name-only
        git -C $root diff --cached --name-only
        git -C $root ls-files --others --exclude-standard
    ) |
        Where-Object { $_ } |
        ForEach-Object { $_.Trim() } |
        Sort-Object -Unique
    $casesToRun = @($cases | Where-Object { $changedFiles -contains $_.File })
    Write-Host "Changed mode: $($casesToRun.Count) of $($cases.Count) cases match the working tree." -ForegroundColor Cyan
    if ($casesToRun.Count -eq 0) {
        Write-Host "No red/green cases for the changed files." -ForegroundColor Yellow
        exit 0
    }
}

if ($Filter) {
    $casesToRun = @($casesToRun | Where-Object { $_.Test -like "*$Filter*" -or $_.File -like "*$Filter*" })
    Write-Host "Filter '$Filter': $($casesToRun.Count) case(s)." -ForegroundColor Cyan
    if ($casesToRun.Count -eq 0) {
        Write-Host "No red/green cases match the filter." -ForegroundColor Yellow
        exit 0
    }
}

$failed = 0
foreach ($case in $casesToRun) {
    $path = Join-Path $root $case.File
    $original = [IO.File]::ReadAllText($path)
    try {
        $mutated = $original.Replace($case.Find, $case.Replace)
        if ($mutated -eq $original) {
            throw "mutation text not found in $($case.File): $($case.Find)"
        }
        Write-AllTextWithRetry $path $mutated
        $red = Invoke-CargoTest $case.Test $case.File
        if ($red -eq 0) {
            Write-Host "FAIL red: $($case.Test) stayed green ($($case.Why))" -ForegroundColor Red
            $failed++
            continue
        }
        Write-Host "ok red:   $($case.Test) failed under mutation ($($case.Why))" -ForegroundColor Green
    } finally {
        Write-AllTextWithRetry $path $original
    }
    if ($PerCaseGreen) {
        $green = Invoke-CargoTest $case.Test $case.File
        if ($green -ne 0) {
            Write-Host "FAIL green: $($case.Test) did not pass after restore" -ForegroundColor Red
            $failed++
        } else {
            Write-Host "ok green: $($case.Test) passes after restore" -ForegroundColor Green
        }
    }
}

if ($failed -eq 0) {
    $green = if ($Changed) {
        Invoke-GreenForCases $casesToRun
    } else {
        Push-Location $root
        try {
            & cmd /c "cargo test --workspace >nul 2>&1"
            $LASTEXITCODE -eq 0
        } finally {
            Pop-Location
        }
    }
    if ($green) {
        Write-Host "ok green: the restored test suite passes" -ForegroundColor Green
    } else {
        Write-Host "FAIL green: the restored test suite did not pass" -ForegroundColor Red
        $failed++
    }
}

if ($failed -gt 0) {
    Write-Host "$failed red/green proof(s) failed" -ForegroundColor Red
    exit 1
}
Write-Host "All $($casesToRun.Count) red/green proofs passed" -ForegroundColor Green
