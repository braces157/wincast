use anyhow::{Result, anyhow};

use super::win32::current_pid;

/// Critical Windows kernel and session processes that must never be offered for termination.
const CRITICAL_PROCESSES: &[&str] = &[
    "system",
    "idle",
    "registry",
    "memory compression",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "services.exe",
    "svchost.exe",
    "lsass.exe",
    "winlogon.exe",
    "fontdrvhost.exe",
    "dwm.exe",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub parent_pid: u32,
    pub name: String,
    pub exe_path: Option<String>,
    pub creation_time: Option<u64>,
    pub memory_bytes: u64,
    pub threads: u32,
    pub instance_count: usize,
    pub window_title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessTarget {
    /// Grouped application entry scoped by executable identity (`exe_hash` when available).
    App {
        primary_pid: u32,
        primary_creation_time: Option<u64>,
        exe_hash: Option<String>,
        name: String,
    },
    /// Specific single PID validated by `creation_time` before termination.
    SinglePid {
        pid: u32,
        creation_time: Option<u64>,
        name: String,
    },
}

pub fn hash_exe_path(path: &str) -> String {
    let normalized = path.trim().to_ascii_lowercase();
    let digest = blake3::hash(normalized.as_bytes()).to_hex();
    digest[..12].to_string()
}

#[derive(PartialEq, Eq, Hash)]
pub(super) enum GroupKey {
    Executable(String, String),
    Isolated(u32),
}

impl ProcessInfo {
    pub(super) fn verified_exe_hash(&self) -> Option<String> {
        self.creation_time?;
        self.exe_path
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .map(hash_exe_path)
    }

    pub(super) fn group_key(&self) -> GroupKey {
        match self.verified_exe_hash() {
            Some(hash) => GroupKey::Executable(self.name.to_ascii_lowercase(), hash),
            None => GroupKey::Isolated(self.pid),
        }
    }
}

pub(super) fn matches_app_group(proc: &ProcessInfo, name: &str, exe_hash: Option<&str>) -> bool {
    proc.name.eq_ignore_ascii_case(name)
        && exe_hash.is_some_and(|hash| proc.verified_exe_hash().as_deref() == Some(hash))
}

pub fn format_app_item_id(
    primary_pid: u32,
    primary_creation_time: Option<u64>,
    exe_hash: Option<&str>,
    name: &str,
) -> String {
    let ct = primary_creation_time.unwrap_or(0);
    let hash = exe_hash.unwrap_or("");
    format!("proc_app:{primary_pid}:{ct}:{hash}:{name}")
}

pub fn format_single_pid_item_id(pid: u32, creation_time: Option<u64>, name: &str) -> String {
    let ct = creation_time.unwrap_or(0);
    format!("proc:{pid}:{ct}:{name}")
}

pub fn parse_process_item_id(id: &str) -> Result<ProcessTarget> {
    if let Some(rest) = id.strip_prefix("proc_app:") {
        let mut parts = rest.splitn(4, ':');
        let pid_str = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let ct_str = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let hash_str = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let name = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let primary_pid: u32 = pid_str
            .parse()
            .map_err(|_| anyhow!("Invalid PID in process item id: {id}"))?;
        let ct_raw: u64 = ct_str
            .parse()
            .map_err(|_| anyhow!("Invalid creation time in item id: {id}"))?;
        if name.is_empty() {
            return Err(anyhow!("Missing process name in id: {id}"));
        }
        return Ok(ProcessTarget::App {
            primary_pid,
            primary_creation_time: (ct_raw != 0).then_some(ct_raw),
            exe_hash: (!hash_str.is_empty()).then(|| hash_str.to_string()),
            name: name.to_string(),
        });
    }
    if let Some(rest) = id.strip_prefix("proc:") {
        let mut parts = rest.splitn(3, ':');
        let pid_str = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let ct_str = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let name = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let pid: u32 = pid_str
            .parse()
            .map_err(|_| anyhow!("Invalid PID in process item id: {id}"))?;
        let ct_raw: u64 = ct_str
            .parse()
            .map_err(|_| anyhow!("Invalid creation time in item id: {id}"))?;
        if name.is_empty() {
            return Err(anyhow!("Missing process name in id: {id}"));
        }
        return Ok(ProcessTarget::SinglePid {
            pid,
            creation_time: (ct_raw != 0).then_some(ct_raw),
            name: name.to_string(),
        });
    }
    Err(anyhow!("Invalid process item id: {id}"))
}

pub fn is_critical_process(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    CRITICAL_PROCESSES.contains(&lower.as_str())
}

pub(super) fn is_protected_pid_or_name(pid: u32, name: &str) -> bool {
    pid == 0 || pid == 4 || pid == current_pid() || is_critical_process(name)
}
