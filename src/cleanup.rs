// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! Plan-first cleanup based on the Microsoft PC Manager REA rules.
//! Computer-usage traces are excluded before any scan or apply can see them.

use anyhow::{bail, Context, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const PLAN_SCHEMA: &str = "resctl.clean-plan/v1";
const RESULT_SCHEMA: &str = "resctl.clean-result/v1";
const ALL_PATTERNS: &[&str] = &["*"];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum CleanProfile {
    Quick,
    #[default]
    Deep,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CleanRule {
    pub id: String,
    pub category: String,
    pub root_template: String,
    pub patterns: Vec<String>,
    pub min_age_hours: u64,
    pub search_depth: u32,
    pub requires_elevation: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CleanupCandidate {
    pub rule_id: String,
    pub category: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub last_write_unix_s: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RuleSummary {
    pub rule_id: String,
    pub category: String,
    pub files: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CleanPlan {
    pub schema: String,
    pub profile: CleanProfile,
    pub supported: bool,
    pub elevated: bool,
    pub protected_category: String,
    pub excluded_rules: Vec<String>,
    pub skipped_rules: Vec<String>,
    pub total_files: u64,
    pub total_bytes: u64,
    pub scan_errors: u64,
    pub truncated: bool,
    pub summary: Vec<RuleSummary>,
    pub candidates: Vec<CleanupCandidate>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CleanItemResult {
    pub path: PathBuf,
    pub success: bool,
    pub bytes: u64,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct CleanReport {
    pub schema: String,
    pub profile: CleanProfile,
    pub attempted: u64,
    pub succeeded: u64,
    pub failed: u64,
    pub bytes_processed: u64,
    pub protected_category: String,
    pub items: Vec<CleanItemResult>,
    pub audit_error: Option<String>,
}

pub fn supported() -> bool {
    cfg!(windows)
}

pub fn for_profile(profile: CleanProfile) -> Vec<CleanRule> {
    let mut rules = quick_rules();
    if profile == CleanProfile::Deep {
        rules.extend(deep_rules());
    }

    let mut seen = HashSet::new();
    rules.retain(|rule| seen.insert(rule.id.clone()) && !is_computer_usage_trace_rule(rule));
    rules
}

pub fn excluded_usage_trace_rules() -> Vec<String> {
    let mut ids = quick_rules()
        .into_iter()
        .chain(deep_rules())
        .filter(is_computer_usage_trace_rule)
        .map(|rule| rule.id)
        .collect::<Vec<_>>();
    ids.extend(
        [
            "recent_*",
            "edge_session_*",
            "edge_history_*",
            "edge_cookies_*",
            "chrome_session_*",
            "chrome_history_*",
            "chrome_cookies_*",
            "event_trace_*",
            "clipboard_*",
            "web_cache_2",
        ]
        .into_iter()
        .map(str::to_string),
    );
    ids.sort();
    ids.dedup();
    ids
}

pub fn is_computer_usage_trace_rule(rule: &CleanRule) -> bool {
    rule.category.eq_ignore_ascii_case("computer usage traces")
        || is_computer_usage_trace_id(&rule.id)
}

pub fn is_computer_usage_trace_id(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    id.starts_with("recent_")
        || id.starts_with("edge_session_")
        || id.starts_with("edge_history_")
        || id.starts_with("edge_cookies_")
        || id.starts_with("chrome_session_")
        || id.starts_with("chrome_history_")
        || id.starts_with("chrome_cookies_")
        || id.starts_with("event_trace_")
        || id.starts_with("clipboard_")
        || id.starts_with("windows_log_")
        || id == "web_cache_2"
        || id == "prefetch_1"
}

pub fn scan(profile: CleanProfile, max_candidates: usize, elevated: bool) -> Result<CleanPlan> {
    let configured = for_profile(profile);
    let mut scans = Vec::new();
    let mut skipped_rules = Vec::new();
    let per_rule_cap = max_candidates.div_ceil(configured.len().max(1)).max(256);

    for rule in configured {
        if rule.requires_elevation && !elevated {
            skipped_rules.push(format!("{}: administrator token required", rule.id));
            continue;
        }
        let Some(roots) = expand_rule_roots(&rule.root_template)? else {
            continue;
        };
        if roots.is_empty() {
            continue;
        }
        scans.push(scan_rule(&rule, &roots, per_rule_cap));
    }

    let mut candidates = Vec::new();
    let mut scan_errors = 0;
    for mut scan in scans {
        scan_errors += scan.errors;
        candidates.append(&mut scan.candidates);
    }
    candidates.sort_by(|left, right| {
        right
            .size_bytes
            .cmp(&left.size_bytes)
            .then_with(|| left.path.cmp(&right.path))
    });

    let truncated = candidates.len() > max_candidates;
    candidates.truncate(max_candidates);
    let total_bytes = candidates
        .iter()
        .map(|candidate| candidate.size_bytes)
        .sum();
    let total_files = candidates.len() as u64;

    Ok(CleanPlan {
        schema: PLAN_SCHEMA.to_string(),
        profile,
        supported: supported(),
        elevated,
        protected_category: "computer_usage_traces".to_string(),
        excluded_rules: excluded_usage_trace_rules(),
        skipped_rules,
        total_files,
        total_bytes,
        scan_errors,
        truncated,
        summary: summarize(&candidates),
        candidates,
    })
}

pub fn apply_delete(plan: &CleanPlan) -> Result<CleanReport> {
    if plan.schema != PLAN_SCHEMA {
        bail!("unsupported clean plan schema {}", plan.schema);
    }

    let elevated = is_elevated();
    let rule_map: HashMap<String, CleanRule> = for_profile(plan.profile)
        .into_iter()
        .map(|rule| (rule.id.clone(), rule))
        .collect();
    if plan.candidates.iter().any(|candidate| {
        rule_map
            .get(&candidate.rule_id)
            .is_some_and(|rule| rule.requires_elevation)
    }) && !elevated
    {
        bail!("clean plan contains system rules and must be applied elevated");
    }

    let mut items = Vec::with_capacity(plan.candidates.len());
    for candidate in &plan.candidates {
        let result = match rule_map.get(&candidate.rule_id) {
            Some(rule) => apply_candidate(candidate, rule),
            None => CleanItemResult {
                path: candidate.path.clone(),
                success: false,
                bytes: 0,
                message: "unknown clean rule".to_string(),
            },
        };
        items.push(result);
    }

    let succeeded = items.iter().filter(|item| item.success).count() as u64;
    let failed = items.len() as u64 - succeeded;
    let bytes_processed = items
        .iter()
        .filter(|item| item.success)
        .map(|item| item.bytes)
        .sum();

    Ok(CleanReport {
        schema: RESULT_SCHEMA.to_string(),
        profile: plan.profile,
        attempted: items.len() as u64,
        succeeded,
        failed,
        bytes_processed,
        protected_category: "computer_usage_traces".to_string(),
        items,
        audit_error: None,
    })
}

fn apply_candidate(candidate: &CleanupCandidate, rule: &CleanRule) -> CleanItemResult {
    if let Err(error) = validate_candidate(candidate, rule) {
        return CleanItemResult {
            path: candidate.path.clone(),
            success: false,
            bytes: 0,
            message: error.to_string(),
        };
    }

    match fs::remove_file(&candidate.path) {
        Ok(()) => CleanItemResult {
            path: candidate.path.clone(),
            success: true,
            bytes: candidate.size_bytes,
            message: "permanently deleted".to_string(),
        },
        Err(error) => CleanItemResult {
            path: candidate.path.clone(),
            success: false,
            bytes: 0,
            message: format!("delete file: {error}"),
        },
    }
}

fn validate_candidate(candidate: &CleanupCandidate, rule: &CleanRule) -> Result<()> {
    if is_computer_usage_trace_rule(rule) {
        bail!("protected computer-usage-trace rule");
    }
    let Some(roots) = expand_rule_roots(&rule.root_template)? else {
        bail!("rule root environment is unavailable");
    };
    if !roots
        .iter()
        .any(|root| ensure_path_within(&candidate.path, root).is_ok())
    {
        bail!("candidate is outside every configured rule root");
    }

    let metadata = fs::symlink_metadata(&candidate.path)
        .with_context(|| format!("stat candidate {}", candidate.path.display()))?;
    if is_reparse_point(&metadata) {
        bail!("candidate became a reparse point");
    }
    if !metadata.is_file() {
        bail!("candidate is no longer a file");
    }
    if is_hidden_system(&metadata) {
        bail!("candidate became hidden and system protected");
    }

    let name = candidate
        .path
        .file_name()
        .and_then(|value| value.to_str())
        .context("candidate has no UTF-8 filename")?;
    if !matches_any(&rule.patterns, name) {
        bail!("candidate no longer matches the rule pattern");
    }

    let modified = metadata.modified().context("read modification time")?;
    let created = metadata.created().unwrap_or(modified);
    if path_age_hours(modified, created) < rule.min_age_hours {
        bail!("candidate is newer than the rule threshold");
    }
    Ok(())
}

pub fn plan_view(plan: &CleanPlan) -> serde_json::Value {
    serde_json::json!({
        "schema": plan.schema,
        "profile": plan.profile,
        "supported": plan.supported,
        "elevated": plan.elevated,
        "protected_category": plan.protected_category,
        "excluded_rules": plan.excluded_rules,
        "skipped_rules": plan.skipped_rules,
        "total_files": plan.total_files,
        "total_bytes": plan.total_bytes,
        "total_mb": plan.total_bytes as f64 / 1024.0 / 1024.0,
        "scan_errors": plan.scan_errors,
        "truncated": plan.truncated,
        "summary": plan.summary,
        "confirmation_required": "CLEAN",
        "permanent_delete": true,
    })
}

pub fn write_plan(path: &Path, plan: &CleanPlan) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = File::create(path)?;
    serde_json::to_writer_pretty(BufWriter::new(file), plan)?;
    Ok(())
}

pub fn read_plan(path: &Path) -> Result<CleanPlan> {
    let file = File::open(path)?;
    let plan: CleanPlan = serde_json::from_reader(BufReader::new(file))?;
    if plan.schema != PLAN_SCHEMA {
        bail!("unsupported clean plan schema {}", plan.schema);
    }
    Ok(plan)
}

pub fn append_audit(path: &Path, report: &CleanReport) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let now = crate::paths::now_secs();
    let record = serde_json::json!({
        "ts": now,
        "iso": crate::paths::iso_utc(now),
        "event": "cleanup_manual",
        "ticket": "-",
        "detail": report,
    });
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{}", serde_json::to_string(&record)?)?;
    Ok(())
}

struct RuleScan {
    candidates: Vec<CleanupCandidate>,
    errors: u64,
}

fn scan_rule(rule: &CleanRule, roots: &[PathBuf], cap: usize) -> RuleScan {
    let mut candidates = Vec::new();
    let mut errors = 0;

    'roots: for root in roots {
        let root_metadata = match fs::symlink_metadata(root) {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if !root_metadata.is_dir() || is_reparse_point(&root_metadata) {
            continue;
        }

        let mut stack = vec![(root.clone(), rule.search_depth)];
        while let Some((directory, depth)) = stack.pop() {
            if depth == 0 {
                continue;
            }
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(_) => {
                    errors += 1;
                    continue;
                }
            };

            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(_) => {
                        errors += 1;
                        continue;
                    }
                };
                let path = entry.path();
                let metadata = match fs::symlink_metadata(&path) {
                    Ok(metadata) => metadata,
                    Err(_) => {
                        errors += 1;
                        continue;
                    }
                };
                if is_reparse_point(&metadata) {
                    continue;
                }
                if metadata.is_dir() {
                    stack.push((path, depth.saturating_sub(1)));
                    continue;
                }
                if !metadata.is_file() || is_hidden_system(&metadata) {
                    continue;
                }

                let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
                    continue;
                };
                if !matches_any(&rule.patterns, name) {
                    continue;
                }
                let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
                let created = metadata.created().unwrap_or(modified);
                if path_age_hours(modified, created) < rule.min_age_hours {
                    continue;
                }

                candidates.push(CleanupCandidate {
                    rule_id: rule.id.clone(),
                    category: rule.category.clone(),
                    path,
                    size_bytes: metadata.len(),
                    last_write_unix_s: system_time_unix_s(modified),
                });
                if candidates.len() >= cap {
                    break 'roots;
                }
            }
        }
    }
    RuleScan { candidates, errors }
}

fn summarize(candidates: &[CleanupCandidate]) -> Vec<RuleSummary> {
    let mut grouped: BTreeMap<(String, String), RuleSummary> = BTreeMap::new();
    for candidate in candidates {
        let summary = grouped
            .entry((candidate.rule_id.clone(), candidate.category.clone()))
            .or_insert_with(|| RuleSummary {
                rule_id: candidate.rule_id.clone(),
                category: candidate.category.clone(),
                files: 0,
                bytes: 0,
            });
        summary.files += 1;
        summary.bytes += candidate.size_bytes;
    }
    grouped.into_values().collect()
}

fn expand_rule_roots(template: &str) -> Result<Option<Vec<PathBuf>>> {
    let Some(expanded) = expand_env_vars(template)? else {
        return Ok(None);
    };
    let path = PathBuf::from(expanded);
    let components: Vec<Component<'_>> = path.components().collect();
    let mut base = PathBuf::new();
    let mut wildcard_index = None;

    for (index, component) in components.iter().enumerate() {
        let text = component.as_os_str().to_string_lossy();
        if text.contains('*') || text.contains('?') {
            wildcard_index = Some(index);
            break;
        }
        base.push(component.as_os_str());
    }

    let Some(wildcard_index) = wildcard_index else {
        return Ok(Some(if path.is_dir() {
            vec![path]
        } else {
            Vec::new()
        }));
    };

    let mut frontier = vec![(base, wildcard_index)];
    while frontier
        .first()
        .is_some_and(|(_, index)| *index < components.len())
    {
        let mut next = Vec::new();
        for (current, index) in frontier {
            let component = components[index].as_os_str().to_string_lossy();
            if component.contains('*') || component.contains('?') {
                let entries = match fs::read_dir(&current) {
                    Ok(entries) => entries,
                    Err(_) => continue,
                };
                for entry in entries.flatten() {
                    if !entry.path().is_dir() {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().to_string();
                    if wildcard_match(&component, &name) {
                        next.push((entry.path(), index + 1));
                    }
                }
            } else {
                next.push((current.join(component.as_ref()), index + 1));
            }
        }
        frontier = next;
    }

    let mut roots: Vec<PathBuf> = frontier
        .into_iter()
        .map(|(path, _)| path)
        .filter(|path| path.is_dir())
        .collect();
    roots.sort();
    roots.dedup();
    Ok(Some(roots))
}

fn expand_env_vars(template: &str) -> Result<Option<String>> {
    let mut output = String::with_capacity(template.len());
    let mut remainder = template;
    while let Some(start) = remainder.find('%') {
        output.push_str(&remainder[..start]);
        let after_start = &remainder[start + 1..];
        let Some(end) = after_start.find('%') else {
            output.push_str(&remainder[start..]);
            return Ok(Some(output));
        };
        let name = &after_start[..end];
        let Some(value) = env_value(name)? else {
            return Ok(None);
        };
        output.push_str(&value);
        remainder = &after_start[end + 1..];
    }
    output.push_str(remainder);
    Ok(Some(output))
}

fn env_value(name: &str) -> Result<Option<String>> {
    let canonical = match name.to_ascii_lowercase().as_str() {
        "localappdata" => "LOCALAPPDATA",
        "appdata" | "roamingappdata" => "APPDATA",
        "programdata" => "PROGRAMDATA",
        "windows" | "windir" => "WINDIR",
        "systemdrive" => "SystemDrive",
        "userprofile" => "USERPROFILE",
        "programfiles" => "ProgramFiles",
        _ => name,
    };
    match std::env::var(canonical) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let text: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let mut previous = vec![false; text.len() + 1];
    previous[0] = true;

    for p in pattern {
        let mut current = vec![false; text.len() + 1];
        if p == '*' {
            current[0] = previous[0];
            for index in 1..=text.len() {
                current[index] = previous[index] || current[index - 1];
            }
        } else {
            for index in 1..=text.len() {
                current[index] = previous[index - 1] && (p == '?' || p == text[index - 1]);
            }
        }
        previous = current;
    }
    previous[text.len()]
}

fn matches_any(patterns: &[String], name: &str) -> bool {
    patterns.iter().any(|pattern| wildcard_match(pattern, name))
}

fn path_age_hours(modified: SystemTime, created: SystemTime) -> u64 {
    let now = SystemTime::now();
    let modified_age = now.duration_since(modified).unwrap_or_default().as_secs();
    let created_age = now.duration_since(created).unwrap_or_default().as_secs();
    modified_age.min(created_age) / 3600
}

fn system_time_unix_s(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn ensure_path_within(path: &Path, root: &Path) -> Result<()> {
    let canonical_root = root.canonicalize()?;
    let canonical_path = path.canonicalize()?;
    if canonical_path.starts_with(&canonical_root) {
        Ok(())
    } else {
        bail!(
            "path {} escapes rule root {}",
            path.display(),
            root.display()
        )
    }
}

#[cfg(windows)]
fn is_hidden_system(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
    let attributes = metadata.file_attributes();
    attributes & FILE_ATTRIBUTE_HIDDEN != 0 && attributes & FILE_ATTRIBUTE_SYSTEM != 0
}

#[cfg(not(windows))]
fn is_hidden_system(_metadata: &fs::Metadata) -> bool {
    false
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(windows)]
fn is_elevated() -> bool {
    crate::optimize::platform_is_elevated()
}

#[cfg(not(windows))]
fn is_elevated() -> bool {
    false
}

fn quick_rules() -> Vec<CleanRule> {
    vec![
        rule(
            "temp_1",
            "Temporary files",
            "%LocalAppData%\\Temp",
            ALL_PATTERNS,
            9,
            12,
            false,
        ),
        rule(
            "temp_2",
            "Windows temporary files",
            "%Windows%\\Temp",
            ALL_PATTERNS,
            9,
            12,
            true,
        ),
        rule(
            "software_distribution_1",
            "Windows Update cache",
            "%Windows%\\SoftwareDistribution\\Download",
            ALL_PATTERNS,
            9,
            336,
            true,
        ),
        rule(
            "software_distribution_2",
            "Windows Update logs",
            "%Windows%\\SoftwareDistribution\\DataStore\\Logs",
            &["*.jrs", "*.log"],
            1,
            168,
            true,
        ),
        rule(
            "wer_report_1",
            "Windows Error Reporting",
            "%ProgramData%\\Microsoft\\Windows\\WER\\ReportArchive",
            ALL_PATTERNS,
            9,
            168,
            true,
        ),
        rule(
            "wer_report_2",
            "Windows Error Reporting",
            "%ProgramData%\\Microsoft\\Windows\\WER\\ReportQueue",
            ALL_PATTERNS,
            9,
            168,
            true,
        ),
        rule(
            "wer_report_3",
            "Windows Error Reporting",
            "%LocalAppData%\\Microsoft\\Windows\\WER\\ReportArchive",
            ALL_PATTERNS,
            9,
            168,
            true,
        ),
        rule(
            "wer_report_4",
            "Windows Error Reporting",
            "%LocalAppData%\\Microsoft\\Windows\\WER\\ReportQueue",
            ALL_PATTERNS,
            9,
            168,
            true,
        ),
        rule(
            "windows_log_1",
            "Computer usage traces",
            "%Windows%\\System32\\LogFiles",
            ALL_PATTERNS,
            9,
            168,
            true,
        ),
        rule(
            "windows_log_2",
            "Computer usage traces",
            "%Windows%\\Logs",
            ALL_PATTERNS,
            9,
            168,
            true,
        ),
        rule(
            "web_cache_1",
            "Internet cache",
            "%LocalAppData%\\Microsoft\\Windows\\INetCache\\IE",
            ALL_PATTERNS,
            9,
            0,
            false,
        ),
        rule(
            "web_cache_2",
            "Computer usage traces",
            "%LocalAppData%\\Microsoft\\Windows\\WebCache",
            ALL_PATTERNS,
            9,
            0,
            false,
        ),
        rule(
            "crash_dump_1",
            "Crash dumps",
            "%LocalAppData%\\CrashDumps",
            &["*.dmp"],
            9,
            168,
            false,
        ),
        rule(
            "crash_dump_2",
            "Crash dumps",
            "%Windows%",
            &["*.dmp"],
            1,
            168,
            true,
        ),
        rule(
            "crash_dump_3",
            "Crash dumps",
            "%Windows%\\Minidump",
            &["*.dmp"],
            1,
            168,
            true,
        ),
        rule(
            "recent_1",
            "Computer usage traces",
            "%RoamingAppData%\\Microsoft\\Windows\\Recent",
            &["*.lnk"],
            1,
            0,
            false,
        ),
        rule(
            "prefetch_1",
            "Computer usage traces",
            "%Windows%\\Prefetch",
            ALL_PATTERNS,
            1,
            168,
            true,
        ),
    ]
}

fn deep_rules() -> Vec<CleanRule> {
    let mut rules = vec![
        rule(
            "d3d_shader_cache",
            "DirectX shader cache",
            "%LocalAppData%\\D3DSCache",
            ALL_PATTERNS,
            9,
            0,
            false,
        ),
        rule(
            "thumbnail_cache",
            "Thumbnail cache",
            "%LocalAppData%\\Microsoft\\Windows\\Explorer",
            &["thumbcache_*.db"],
            1,
            0,
            false,
        ),
        rule(
            "delivery_optimization",
            "Delivery Optimization cache",
            "%ProgramData%\\Microsoft\\Windows\\DeliveryOptimization\\Cache",
            ALL_PATTERNS,
            9,
            0,
            true,
        ),
    ];

    rules.extend(browser_cache_rules("Edge", "Microsoft\\Edge", "edge_cache"));
    rules.extend(browser_cache_rules(
        "Chrome",
        "Google\\Chrome",
        "chrome_cache",
    ));
    rules.push(rule(
        "chrome_update_1",
        "Chrome installer cache",
        "%LocalAppData%\\Google\\Chrome\\Application\\*\\Installer",
        &["chrome.7z"],
        1,
        168,
        false,
    ));
    rules.push(rule(
        "chrome_update_2",
        "Chrome installer cache",
        "C:\\Program Files\\Google\\Chrome\\Application\\*\\Installer",
        &["chrome.7z"],
        1,
        168,
        true,
    ));

    for index in 1..=6 {
        rules.push(rule(
            &format!("edge_session_{index}"),
            "Computer usage traces",
            "%LocalAppData%\\Microsoft\\Edge\\User Data\\Default\\Sessions",
            ALL_PATTERNS,
            9,
            0,
            false,
        ));
        rules.push(rule(
            &format!("chrome_session_{index}"),
            "Computer usage traces",
            "%LocalAppData%\\Google\\Chrome\\User Data\\Default\\Sessions",
            ALL_PATTERNS,
            9,
            0,
            false,
        ));
    }
    rules
}

fn browser_cache_rules(browser: &str, base: &str, prefix: &str) -> Vec<CleanRule> {
    let root = format!("%LocalAppData%\\{base}\\User Data");
    vec![
        rule(
            &format!("{prefix}_1"),
            &format!("{browser} shader cache"),
            &format!("{root}\\ShaderCache"),
            ALL_PATTERNS,
            9,
            0,
            false,
        ),
        rule(
            &format!("{prefix}_2"),
            &format!("{browser} shader cache"),
            &format!("{root}\\GrShaderCache"),
            ALL_PATTERNS,
            9,
            0,
            false,
        ),
        rule(
            &format!("{prefix}_3"),
            &format!("{browser} cache"),
            &format!("{root}\\Default\\Cache"),
            ALL_PATTERNS,
            9,
            0,
            false,
        ),
        rule(
            &format!("{prefix}_4"),
            &format!("{browser} code cache"),
            &format!("{root}\\Default\\Code Cache"),
            ALL_PATTERNS,
            9,
            0,
            false,
        ),
        rule(
            &format!("{prefix}_5"),
            &format!("{browser} GPU cache"),
            &format!("{root}\\Default\\GPUCache"),
            ALL_PATTERNS,
            9,
            0,
            false,
        ),
        rule(
            &format!("{prefix}_6"),
            &format!("{browser} service worker cache"),
            &format!("{root}\\Default\\Service Worker\\CacheStorage"),
            ALL_PATTERNS,
            9,
            168,
            false,
        ),
        rule(
            &format!("{prefix}_7"),
            &format!("{browser} service worker cache"),
            &format!("{root}\\Default\\Service Worker\\ScriptCache"),
            ALL_PATTERNS,
            9,
            168,
            false,
        ),
        rule(
            &format!("{prefix}_8"),
            &format!("{browser} profile cache"),
            &format!("{root}\\Profile *\\Cache"),
            ALL_PATTERNS,
            9,
            0,
            false,
        ),
        rule(
            &format!("{prefix}_9"),
            &format!("{browser} profile cache"),
            &format!("{root}\\Profile *\\Code Cache"),
            ALL_PATTERNS,
            9,
            0,
            false,
        ),
        rule(
            &format!("{prefix}_10"),
            &format!("{browser} profile cache"),
            &format!("{root}\\Profile *\\GPUCache"),
            ALL_PATTERNS,
            9,
            0,
            false,
        ),
        rule(
            &format!("{prefix}_11"),
            &format!("{browser} profile service worker cache"),
            &format!("{root}\\Profile *\\Service Worker\\CacheStorage"),
            ALL_PATTERNS,
            9,
            168,
            false,
        ),
        rule(
            &format!("{prefix}_12"),
            &format!("{browser} profile service worker cache"),
            &format!("{root}\\Profile *\\Service Worker\\ScriptCache"),
            ALL_PATTERNS,
            9,
            168,
            false,
        ),
    ]
}

fn rule(
    id: &str,
    category: &str,
    root_template: &str,
    patterns: &[&str],
    search_depth: u32,
    min_age_hours: u64,
    requires_elevation: bool,
) -> CleanRule {
    CleanRule {
        id: id.to_string(),
        category: category.to_string(),
        root_template: root_template.to_string(),
        patterns: patterns.iter().map(|value| (*value).to_string()).collect(),
        min_age_hours,
        search_depth,
        requires_elevation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_trace_ids_are_never_cleanable() {
        for id in [
            "recent_1",
            "edge_session_2",
            "chrome_session_3",
            "event_trace_1",
            "clipboard_1",
            "windows_log_2",
            "prefetch_1",
        ] {
            assert!(is_computer_usage_trace_id(id), "{id}");
        }
        let ids: Vec<String> = for_profile(CleanProfile::Deep)
            .into_iter()
            .map(|rule| rule.id)
            .collect();
        assert!(!ids.iter().any(|id| is_computer_usage_trace_id(id)));
    }

    #[test]
    fn deep_profile_keeps_verified_temp_and_browser_caches() {
        let ids: Vec<String> = for_profile(CleanProfile::Deep)
            .into_iter()
            .map(|rule| rule.id)
            .collect();
        assert!(ids.contains(&"temp_1".to_string()));
        assert!(ids.contains(&"d3d_shader_cache".to_string()));
        assert!(ids.contains(&"edge_cache_3".to_string()));
        assert!(ids.contains(&"chrome_cache_3".to_string()));
    }

    #[test]
    fn wildcard_matching_is_case_insensitive() {
        assert!(wildcard_match("*.log", "SYSTEM.LOG"));
        assert!(wildcard_match("Profile *", "profile 2"));
        assert!(wildcard_match("thumbcache_*.db", "thumbcache_256.db"));
        assert!(!wildcard_match("*.log", "system.txt"));
    }

    #[test]
    fn missing_environment_variables_skip_rules() {
        assert!(expand_env_vars("%RESCTL_MISSING_TEST_VAR%\\Temp")
            .unwrap()
            .is_none());
    }

    #[test]
    fn validation_rejects_candidates_outside_the_rule_root() {
        let base = std::env::temp_dir().join(format!(
            "resctl-clean-root-{}-{}",
            std::process::id(),
            system_time_unix_s(SystemTime::now())
        ));
        let allowed = base.join("allowed");
        let outside = base.join("outside");
        fs::create_dir_all(&allowed).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let path = outside.join("old.tmp");
        fs::write(&path, b"test").unwrap();
        let rule = rule(
            "test_rule",
            "Temporary files",
            &allowed.display().to_string(),
            ALL_PATTERNS,
            1,
            0,
            false,
        );
        let candidate = CleanupCandidate {
            rule_id: rule.id.clone(),
            category: rule.category.clone(),
            path,
            size_bytes: 4,
            last_write_unix_s: 0,
        };
        assert!(validate_candidate(&candidate, &rule)
            .unwrap_err()
            .to_string()
            .contains("outside"));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn protected_rule_plan_cannot_delete_even_if_tampered() {
        let base = std::env::temp_dir().join(format!(
            "resctl-clean-protected-{}-{}",
            std::process::id(),
            system_time_unix_s(SystemTime::now())
        ));
        fs::create_dir_all(&base).unwrap();
        let path = base.join("recent.lnk");
        fs::write(&path, b"test").unwrap();
        let plan = CleanPlan {
            schema: PLAN_SCHEMA.to_string(),
            profile: CleanProfile::Deep,
            supported: true,
            elevated: false,
            protected_category: "computer_usage_traces".to_string(),
            excluded_rules: excluded_usage_trace_rules(),
            skipped_rules: Vec::new(),
            total_files: 1,
            total_bytes: 4,
            scan_errors: 0,
            truncated: false,
            summary: Vec::new(),
            candidates: vec![CleanupCandidate {
                rule_id: "recent_1".to_string(),
                category: "Computer usage traces".to_string(),
                path: path.clone(),
                size_bytes: 4,
                last_write_unix_s: 0,
            }],
        };
        let report = apply_delete(&plan).unwrap();
        assert_eq!(report.succeeded, 0);
        assert_eq!(report.failed, 1);
        assert!(path.exists());
        fs::remove_dir_all(base).unwrap();
    }
}
