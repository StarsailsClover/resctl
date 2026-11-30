// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! Evidence-based Windows memory-maintenance presets recovered from the
//! Microsoft PC Manager / RAMMap REA work on 2026-11-28.

use crate::metrics::Metrics;
use anyhow::{bail, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;

pub const MASK_FILE_CACHE: u32 = 0x01;
pub const MASK_COMBINE_MEMORY_LISTS: u32 = 0x02;
pub const MASK_REDUCE_WORKING_SETS: u32 = 0x04;
pub const MASK_LOW_PRIORITY_STANDBY: u32 = 0x08;
pub const MASK_STANDBY_LIST: u32 = 0x10;
pub const MASK_MODIFIED_LIST: u32 = 0x20;
pub const MASK_REGISTRY_HIVE: u32 = 0x40;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryPreset {
    #[default]
    Conservative,
    Balanced,
    Full,
    #[serde(rename = "rammap")]
    #[value(name = "rammap")]
    RamMap,
}

impl MemoryPreset {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Conservative => "conservative",
            Self::Balanced => "balanced",
            Self::Full => "full",
            Self::RamMap => "rammap",
        }
    }
}

pub fn mask_for_preset(preset: MemoryPreset) -> u32 {
    match preset {
        MemoryPreset::Conservative => MASK_LOW_PRIORITY_STANDBY,
        MemoryPreset::Balanced => MASK_REDUCE_WORKING_SETS | MASK_LOW_PRIORITY_STANDBY,
        MemoryPreset::Full => {
            MASK_FILE_CACHE
                | MASK_COMBINE_MEMORY_LISTS
                | MASK_REDUCE_WORKING_SETS
                | MASK_LOW_PRIORITY_STANDBY
                | MASK_STANDBY_LIST
                | MASK_MODIFIED_LIST
                | MASK_REGISTRY_HIVE
        }
        MemoryPreset::RamMap => {
            MASK_FILE_CACHE
                | MASK_REDUCE_WORKING_SETS
                | MASK_LOW_PRIORITY_STANDBY
                | MASK_STANDBY_LIST
                | MASK_MODIFIED_LIST
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemoryOperation {
    MemoryList { command: u32 },
    FileCacheInfo,
    SystemFileCache,
    CombineMemoryLists,
    RegistryHives,
}

#[derive(Clone, Debug, Serialize)]
pub struct ActionPlan {
    pub id: &'static str,
    pub label: &'static str,
    pub mask_bit: u32,
    pub operation: MemoryOperation,
    pub requires_elevation: bool,
    pub risk: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct MemorySnapshot {
    pub total_mb: u64,
    pub available_mb: u64,
    pub used_mb: u64,
    pub used_percent: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ActionReport {
    pub id: &'static str,
    pub label: &'static str,
    pub risk: &'static str,
    pub success: bool,
    pub status: i32,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct OptimizeReport {
    pub trigger: &'static str,
    pub preset: MemoryPreset,
    pub supported: bool,
    pub elevated: bool,
    pub before: MemorySnapshot,
    pub after: MemorySnapshot,
    pub success: bool,
    pub actions: Vec<ActionReport>,
}

pub fn plan(preset: MemoryPreset) -> Vec<ActionPlan> {
    if preset == MemoryPreset::RamMap {
        return vec![
            memory_list_action(
                "empty-working-sets",
                "RAMMap -Ew: Empty process working sets",
                MASK_REDUCE_WORKING_SETS,
                2,
                "medium",
            ),
            ActionPlan {
                id: "system-working-set",
                label: "RAMMap -Es: Empty the system working set",
                mask_bit: MASK_FILE_CACHE,
                operation: MemoryOperation::SystemFileCache,
                requires_elevation: true,
                risk: "high",
            },
            memory_list_action(
                "flush-modified-list",
                "RAMMap -Em: Flush the modified-page list",
                MASK_MODIFIED_LIST,
                3,
                "high",
            ),
            memory_list_action(
                "purge-standby",
                "RAMMap -Et: Purge the complete standby list",
                MASK_STANDBY_LIST,
                4,
                "high",
            ),
            memory_list_action(
                "purge-low-priority-standby",
                "RAMMap -E0: Purge the priority-0 standby list",
                MASK_LOW_PRIORITY_STANDBY,
                5,
                "low",
            ),
        ];
    }

    let mask = mask_for_preset(preset);
    let mut actions = Vec::new();

    if mask & MASK_FILE_CACHE != 0 {
        actions.push(ActionPlan {
            id: "file-cache",
            label: "Trim the system file-cache working set",
            mask_bit: MASK_FILE_CACHE,
            operation: MemoryOperation::FileCacheInfo,
            requires_elevation: true,
            risk: "high",
        });
    }
    if mask & MASK_COMBINE_MEMORY_LISTS != 0 {
        actions.push(ActionPlan {
            id: "combine-lists",
            label: "Ask the kernel to combine physical-memory lists",
            mask_bit: MASK_COMBINE_MEMORY_LISTS,
            operation: MemoryOperation::CombineMemoryLists,
            requires_elevation: true,
            risk: "low",
        });
    }
    if mask & MASK_REDUCE_WORKING_SETS != 0 {
        actions.push(memory_list_action(
            "empty-working-sets",
            "Empty process working sets",
            MASK_REDUCE_WORKING_SETS,
            2,
            "medium",
        ));
    }
    if mask & MASK_LOW_PRIORITY_STANDBY != 0 {
        actions.push(memory_list_action(
            "purge-low-priority-standby",
            "Purge the priority-0 standby list",
            MASK_LOW_PRIORITY_STANDBY,
            5,
            "low",
        ));
    }
    if mask & MASK_STANDBY_LIST != 0 {
        actions.push(memory_list_action(
            "purge-standby",
            "Purge the complete standby list",
            MASK_STANDBY_LIST,
            4,
            "high",
        ));
    }
    if mask & MASK_MODIFIED_LIST != 0 {
        actions.push(memory_list_action(
            "flush-modified-list",
            "Flush the modified-page list",
            MASK_MODIFIED_LIST,
            3,
            "high",
        ));
    }
    if mask & MASK_REGISTRY_HIVE != 0 {
        actions.push(ActionPlan {
            id: "reconcile-registry-hives",
            label: "Request registry-hive reconciliation",
            mask_bit: MASK_REGISTRY_HIVE,
            operation: MemoryOperation::RegistryHives,
            requires_elevation: true,
            risk: "medium",
        });
    }

    actions
}

fn memory_list_action(
    id: &'static str,
    label: &'static str,
    mask_bit: u32,
    command: u32,
    risk: &'static str,
) -> ActionPlan {
    ActionPlan {
        id,
        label,
        mask_bit,
        operation: MemoryOperation::MemoryList { command },
        requires_elevation: true,
        risk,
    }
}

pub fn confirmation_token(preset: MemoryPreset) -> &'static str {
    match preset {
        MemoryPreset::Conservative | MemoryPreset::Balanced => "APPLY",
        MemoryPreset::Full | MemoryPreset::RamMap => "APPLY-HIGH-RISK",
    }
}

pub fn plan_view(preset: MemoryPreset) -> serde_json::Value {
    serde_json::json!({
        "schema": "resctl.optimize.plan/v1",
        "preset": preset,
        "mask": format!("0x{:02X}", mask_for_preset(preset)),
        "supported": platform::supported(),
        "elevated": platform::is_elevated(),
        "confirmation_required": confirmation_token(preset),
        "actions": plan(preset),
        "process_fallback": false,
    })
}

pub(crate) fn platform_is_elevated() -> bool {
    platform::is_elevated()
}

pub fn snapshot() -> MemorySnapshot {
    let metrics = Metrics::new();
    let total_mb = metrics.total_ram_mb();
    let available_mb = metrics.available_ram_mb();
    let used_mb = metrics.used_ram_mb();
    let used_percent = if total_mb == 0 {
        0.0
    } else {
        used_mb as f64 * 100.0 / total_mb as f64
    };
    MemorySnapshot {
        total_mb,
        available_mb,
        used_mb,
        used_percent,
    }
}

pub fn apply_manual(preset: MemoryPreset, confirm: &str) -> Result<OptimizeReport> {
    let expected = confirmation_token(preset);
    if confirm != expected {
        bail!("confirmation token must be exactly {expected}");
    }
    apply(preset, "manual")
}

pub fn apply_auto(preset: MemoryPreset) -> Result<OptimizeReport> {
    if preset != MemoryPreset::Conservative {
        bail!(
            "auto optimization is restricted to conservative; configured preset is {}",
            preset.as_str()
        );
    }
    apply(preset, "auto")
}

pub fn append_audit(path: &Path, report: &OptimizeReport) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let now = crate::paths::now_secs();
    let record = serde_json::json!({
        "ts": now,
        "iso": crate::paths::iso_utc(now),
        "event": "optimizer_manual",
        "ticket": "-",
        "detail": report,
    });
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{}", serde_json::to_string(&record)?)?;
    Ok(())
}

fn apply(preset: MemoryPreset, trigger: &'static str) -> Result<OptimizeReport> {
    if !platform::supported() {
        bail!("memory optimization is only supported on Windows");
    }
    if !platform::is_elevated() {
        bail!("memory optimization requires an elevated administrator token");
    }

    platform::enable_required_privileges()?;
    let before = snapshot();
    let mut reports = Vec::new();

    for action in plan(preset) {
        let report = match platform::apply_operation(&action.operation) {
            Ok(status) => ActionReport {
                id: action.id,
                label: action.label,
                risk: action.risk,
                success: status >= 0,
                status,
                detail: format_ntstatus(status),
            },
            Err(error) => ActionReport {
                id: action.id,
                label: action.label,
                risk: action.risk,
                success: false,
                status: i32::MIN,
                detail: error.to_string(),
            },
        };
        reports.push(report);
    }

    let after = snapshot();
    let success = reports.iter().all(|report| report.success);
    Ok(OptimizeReport {
        trigger,
        preset,
        supported: true,
        elevated: true,
        before,
        after,
        success,
        actions: reports,
    })
}

fn format_ntstatus(status: i32) -> String {
    if status >= 0 {
        format!("NTSTATUS 0x{:08X}", status as u32)
    } else {
        format!("NTSTATUS 0x{:08X} (failure)", status as u32)
    }
}

#[cfg(windows)]
mod platform {
    use super::MemoryOperation;
    use anyhow::{bail, Result};
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr::{null, null_mut};

    type Handle = *mut c_void;
    type Bool = i32;

    const FALSE: Bool = 0;
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
    const TOKEN_ELEVATION_CLASS: u32 = 20;
    const SE_PRIVILEGE_ENABLED: u32 = 0x0000_0002;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Luid {
        low_part: u32,
        high_part: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct LuidAndAttributes {
        luid: Luid,
        attributes: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct TokenPrivileges {
        privilege_count: u32,
        privilege: LuidAndAttributes,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct TokenElevation {
        token_is_elevated: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileCacheInformation {
        current_size: i64,
        peak_size: i64,
        page_fault_count: u64,
        minimum_working_set: i64,
        maximum_working_set: i64,
        current_size_including_transition_pages: i64,
        peak_size_including_transition_pages: i64,
        transition_repurpose_count: u64,
        flags: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct MemoryCombineInformationEx {
        handle: usize,
        pages_combined: usize,
        flags: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> Handle;
        fn CloseHandle(handle: Handle) -> Bool;
        fn SetSystemFileCacheSize(
            minimum_file_cache_size: usize,
            maximum_file_cache_size: usize,
            flags: u32,
        ) -> Bool;
        fn SetLastError(error_code: u32);
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: Handle, desired_access: u32, token: *mut Handle) -> Bool;
        fn LookupPrivilegeValueW(
            system_name: *const u16,
            name: *const u16,
            luid: *mut Luid,
        ) -> Bool;
        fn AdjustTokenPrivileges(
            token: Handle,
            disable_all_privileges: Bool,
            new_state: *const TokenPrivileges,
            buffer_length: u32,
            previous_state: *mut c_void,
            return_length: *mut u32,
        ) -> Bool;
        fn GetTokenInformation(
            token: Handle,
            information_class: u32,
            information: *mut c_void,
            information_length: u32,
            return_length: *mut u32,
        ) -> Bool;
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtSetSystemInformation(
            system_information_class: u32,
            system_information: *mut c_void,
            system_information_length: u32,
        ) -> i32;
    }

    pub fn supported() -> bool {
        true
    }

    pub fn is_elevated() -> bool {
        let mut token = null_mut();
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if opened == FALSE {
            return false;
        }

        let mut elevation = TokenElevation::default();
        let mut returned = 0;
        let ok = unsafe {
            GetTokenInformation(
                token,
                TOKEN_ELEVATION_CLASS,
                (&mut elevation as *mut TokenElevation).cast(),
                size_of::<TokenElevation>() as u32,
                &mut returned,
            )
        };
        unsafe {
            CloseHandle(token);
        }
        ok != FALSE && elevation.token_is_elevated != 0
    }

    pub fn enable_required_privileges() -> Result<()> {
        let mut token = null_mut();
        let opened = unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES,
                &mut token,
            )
        };
        if opened == FALSE {
            bail!(
                "OpenProcessToken failed: {}",
                std::io::Error::last_os_error()
            );
        }

        let result = (|| {
            for privilege in [
                "SeIncreaseQuotaPrivilege",
                "SeProfileSingleProcessPrivilege",
                "SeDebugPrivilege",
            ] {
                enable_privilege(token, privilege)?;
            }
            Ok(())
        })();
        unsafe {
            CloseHandle(token);
        }
        result
    }

    fn enable_privilege(token: Handle, name: &str) -> Result<()> {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut luid = Luid::default();
        let found = unsafe { LookupPrivilegeValueW(null(), wide.as_ptr(), &mut luid) };
        if found == FALSE {
            bail!(
                "LookupPrivilegeValueW({name}) failed: {}",
                std::io::Error::last_os_error()
            );
        }

        let privileges = TokenPrivileges {
            privilege_count: 1,
            privilege: LuidAndAttributes {
                luid,
                attributes: SE_PRIVILEGE_ENABLED,
            },
        };
        unsafe {
            SetLastError(0);
        }
        let adjusted =
            unsafe { AdjustTokenPrivileges(token, FALSE, &privileges, 0, null_mut(), null_mut()) };
        if adjusted == FALSE {
            bail!(
                "AdjustTokenPrivileges({name}) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        let partial_error = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if partial_error != 0 {
            bail!(
                "AdjustTokenPrivileges({name}) did not assign every privilege: {}",
                std::io::Error::from_raw_os_error(partial_error)
            );
        }
        Ok(())
    }

    pub fn apply_operation(operation: &MemoryOperation) -> Result<i32> {
        match operation {
            MemoryOperation::MemoryList { command } => {
                let mut value = *command;
                Ok(unsafe {
                    NtSetSystemInformation(
                        80,
                        (&mut value as *mut u32).cast(),
                        size_of::<u32>() as u32,
                    )
                })
            }
            MemoryOperation::FileCacheInfo => {
                let mut information = FileCacheInformation {
                    minimum_working_set: -1,
                    maximum_working_set: -1,
                    ..Default::default()
                };
                Ok(unsafe {
                    NtSetSystemInformation(
                        21,
                        (&mut information as *mut FileCacheInformation).cast(),
                        size_of::<FileCacheInformation>() as u32,
                    )
                })
            }
            MemoryOperation::SystemFileCache => {
                let ok = unsafe { SetSystemFileCacheSize(usize::MAX, usize::MAX, 0) };
                if ok == FALSE {
                    bail!(
                        "SetSystemFileCacheSize failed: {}",
                        std::io::Error::last_os_error()
                    );
                }
                Ok(0)
            }
            MemoryOperation::CombineMemoryLists => {
                let mut information = MemoryCombineInformationEx::default();
                Ok(unsafe {
                    NtSetSystemInformation(
                        130,
                        (&mut information as *mut MemoryCombineInformationEx).cast(),
                        size_of::<MemoryCombineInformationEx>() as u32,
                    )
                })
            }
            MemoryOperation::RegistryHives => {
                Ok(unsafe { NtSetSystemInformation(155, null_mut(), 0) })
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::MemoryOperation;
    use anyhow::{bail, Result};

    pub fn supported() -> bool {
        false
    }

    pub fn is_elevated() -> bool {
        false
    }

    pub fn enable_required_privileges() -> Result<()> {
        bail!("memory optimization is only supported on Windows")
    }

    pub fn apply_operation(_operation: &MemoryOperation) -> Result<i32> {
        bail!("memory optimization is only supported on Windows")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_match_recovered_contract() {
        assert_eq!(mask_for_preset(MemoryPreset::Conservative), 0x08);
        assert_eq!(mask_for_preset(MemoryPreset::Balanced), 0x0C);
        assert_eq!(mask_for_preset(MemoryPreset::Full), 0x7F);
        assert_eq!(mask_for_preset(MemoryPreset::RamMap), 0x3D);
    }

    #[test]
    fn conservative_plan_only_purges_priority_zero_standby() {
        let actions = plan(MemoryPreset::Conservative);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].id, "purge-low-priority-standby");
        assert!(matches!(
            &actions[0].operation,
            MemoryOperation::MemoryList { command: 5 }
        ));
    }

    #[test]
    fn full_plan_preserves_recovered_order() {
        let ids: Vec<&str> = plan(MemoryPreset::Full)
            .into_iter()
            .map(|action| action.id)
            .collect();
        assert_eq!(
            ids,
            vec![
                "file-cache",
                "combine-lists",
                "empty-working-sets",
                "purge-low-priority-standby",
                "purge-standby",
                "flush-modified-list",
                "reconcile-registry-hives",
            ]
        );
    }

    #[test]
    fn rammap_plan_matches_recovered_order() {
        let actions = plan(MemoryPreset::RamMap);
        let ids: Vec<&str> = actions.iter().map(|action| action.id).collect();
        assert_eq!(
            ids,
            vec![
                "empty-working-sets",
                "system-working-set",
                "flush-modified-list",
                "purge-standby",
                "purge-low-priority-standby",
            ]
        );
    }

    #[test]
    fn high_risk_presets_require_strong_confirmation() {
        assert_eq!(confirmation_token(MemoryPreset::Conservative), "APPLY");
        assert_eq!(confirmation_token(MemoryPreset::Balanced), "APPLY");
        assert_eq!(confirmation_token(MemoryPreset::Full), "APPLY-HIGH-RISK");
        assert_eq!(confirmation_token(MemoryPreset::RamMap), "APPLY-HIGH-RISK");
    }

    #[test]
    fn automatic_mode_refuses_non_conservative_presets_before_platform_checks() {
        let error = apply_auto(MemoryPreset::Balanced).unwrap_err().to_string();
        assert!(error.contains("restricted to conservative"));
    }

    #[test]
    fn snapshot_reports_physical_memory() {
        let snapshot = snapshot();
        assert!(snapshot.total_mb > 0);
        assert!(snapshot.available_mb > 0);
    }
}
