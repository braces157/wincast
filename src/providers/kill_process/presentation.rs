use std::collections::HashMap;
use std::path::Path;

use crate::core::types::{ActionItem, IconSource, PreviewContent, PreviewMetaRow, ResultItem};

use super::identity::{ProcessInfo, format_app_item_id, format_single_pid_item_id};
use super::snapshot::group_processes;

pub fn build_process_results<F>(
    provider_id: &'static str,
    processes: &[ProcessInfo],
    raw_query: &str,
    is_cancelled: F,
) -> Vec<ResultItem>
where
    F: Fn() -> bool,
{
    let q = raw_query.trim().to_lowercase();
    let is_numeric_pid_query = !q.is_empty() && q.bytes().all(|b| b.is_ascii_digit());

    if is_numeric_pid_query {
        return build_single_pid_results(provider_id, processes, &q, is_cancelled);
    }

    let groups = group_processes(processes);
    let mut name_group_counts: HashMap<String, usize> = HashMap::new();
    for g in &groups {
        *name_group_counts
            .entry(g.name.to_ascii_lowercase())
            .or_insert(0) += 1;
    }

    let mut results = Vec::new();

    for group in groups {
        if is_cancelled() {
            break;
        }
        let name_lower = group.name.to_lowercase();
        let stem_lower = name_lower.strip_suffix(".exe").unwrap_or(&name_lower);
        let path_lower = group.exe_path.as_deref().map(str::to_lowercase);
        let win_match = group
            .all_window_titles
            .iter()
            .any(|w| w.to_lowercase().contains(&q));

        let ram_kib = (group.total_memory_bytes / 1024).min(100_000_000) as i64;
        let ram_tie = (group.total_memory_bytes / (1024 * 1024)).min(4_000) as i64;

        let score = if q.is_empty() {
            if ram_kib > 0 { 10 + ram_kib } else { 1 }
        } else if name_lower == q || stem_lower == q {
            20_000 + ram_tie
        } else if name_lower.starts_with(&q) {
            12_000 + ram_tie
        } else if name_lower.contains(&q) {
            6_000 + ram_tie
        } else if win_match {
            5_000 + ram_tie
        } else if path_lower.as_deref().is_some_and(|p| p.contains(&q)) {
            3_000 + ram_tie
        } else {
            continue;
        };

        let ram_label = format_memory_bytes(group.total_memory_bytes);
        let has_duplicate_basename = name_group_counts.get(&name_lower).copied().unwrap_or(0) > 1;
        let mut subtitle_parts = Vec::with_capacity(4);
        if has_duplicate_basename
            && let Some(folder) = group
                .exe_path
                .as_deref()
                .and_then(|p| Path::new(p).parent())
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().into_owned())
        {
            subtitle_parts.push(folder);
        }
        if let Some(ref wt) = group.window_title {
            subtitle_parts.push(truncate_title(wt, 42));
        }
        if group.process_count > 1 {
            subtitle_parts.push(format!("{} processes", group.process_count));
            subtitle_parts.push(format!("PID {}", group.primary_pid));
        } else {
            subtitle_parts.push(format!("PID {}", group.primary_pid));
            if group.window_title.is_none() {
                subtitle_parts.push(format!("{} threads", group.total_threads));
            }
        }

        let icon = group
            .exe_path
            .clone()
            .map(IconSource::ShellPath)
            .unwrap_or_else(|| IconSource::Symbol("process".into()));

        let mut meta = vec![
            PreviewMetaRow::new("Memory", ram_label.clone()),
            PreviewMetaRow::new("Processes", group.process_count.to_string()),
            PreviewMetaRow::new("PID", group.primary_pid.to_string()),
            PreviewMetaRow::new("Threads", group.total_threads.to_string()),
            PreviewMetaRow::new("Parent PID", group.parent_pid.to_string()),
        ];
        if let Some(ref wt) = group.window_title {
            meta.push(PreviewMetaRow::new("Window", wt.clone()));
        }
        if let Some(ref exe) = group.exe_path {
            meta.push(PreviewMetaRow::new("Executable", exe.clone()));
        }

        let primary_label = if group.process_count > 1 {
            format!("Kill All {} ({})", group.name, group.process_count)
        } else if group.has_external_children {
            "Kill Process & Tree".to_string()
        } else {
            "Kill Process".to_string()
        };
        let mut actions = vec![ActionItem::destructive("kill", primary_label, "Enter")];
        if group.process_count > 1 || group.has_external_children {
            actions.push(ActionItem::destructive(
                "kill_single",
                format!("Kill Single PID ({})", group.primary_pid),
                "Ctrl+Shift+1",
            ));
        }
        actions.push(ActionItem::new("copy_pid", "Copy PID", "Ctrl+Shift+C"));
        if group.exe_path.is_some() {
            actions.push(ActionItem::new("reveal", "Reveal in Explorer", "Ctrl+E"));
        }
        actions.push(ActionItem::new("refresh", "Refresh Process List", "Ctrl+R"));

        let mut keywords = vec![
            group.primary_pid.to_string(),
            stem_lower.to_string(),
            "kill".into(),
            "process".into(),
        ];
        for wt in &group.all_window_titles {
            keywords.push(wt.to_lowercase());
        }
        if let Some(p) = path_lower {
            keywords.push(p);
        }

        results.push(ResultItem {
            id: format_app_item_id(
                group.primary_pid,
                group.primary_creation_time,
                group.exe_hash.as_deref(),
                &group.name,
            ),
            provider_id,
            title: group.name.clone(),
            subtitle: subtitle_parts.join(" · "),
            badge: ram_label,
            icon,
            score,
            preview: PreviewContent::Rich {
                title: group.name,
                text: group.window_title.unwrap_or_default(),
                is_code: false,
                image_path: None,
                meta,
            },
            actions,
            keywords,
        });
    }

    results
}

fn build_single_pid_results<F>(
    provider_id: &'static str,
    processes: &[ProcessInfo],
    q: &str,
    is_cancelled: F,
) -> Vec<ResultItem>
where
    F: Fn() -> bool,
{
    let mut results = Vec::new();
    for proc in processes {
        if is_cancelled() {
            break;
        }
        let pid_str = proc.pid.to_string();
        let ram_tie = (proc.memory_bytes / (1024 * 1024)).min(4_000) as i64;
        let score = if pid_str == q {
            25_000 + ram_tie
        } else if pid_str.starts_with(q) {
            10_000 + ram_tie
        } else {
            continue;
        };

        let ram_label = format_memory_bytes(proc.memory_bytes);
        let mut subtitle_parts = Vec::with_capacity(3);
        if let Some(ref wt) = proc.window_title {
            subtitle_parts.push(truncate_title(wt, 42));
        }
        subtitle_parts.push(format!("PID {}", proc.pid));
        if proc.instance_count > 1 {
            subtitle_parts.push(format!("{} instances", proc.instance_count));
        } else {
            subtitle_parts.push(format!("{} threads", proc.threads));
        }

        let icon = proc
            .exe_path
            .clone()
            .map(IconSource::ShellPath)
            .unwrap_or_else(|| IconSource::Symbol("process".into()));

        let mut meta = vec![
            PreviewMetaRow::new("Memory", ram_label.clone()),
            PreviewMetaRow::new("PID", pid_str.clone()),
            PreviewMetaRow::new("Threads", proc.threads.to_string()),
            PreviewMetaRow::new("Parent PID", proc.parent_pid.to_string()),
            PreviewMetaRow::new("Processes", proc.instance_count.to_string()),
        ];
        if let Some(ref wt) = proc.window_title {
            meta.push(PreviewMetaRow::new("Window", wt.clone()));
        }
        if let Some(ref exe) = proc.exe_path {
            meta.push(PreviewMetaRow::new("Executable", exe.clone()));
        }

        let mut actions = vec![ActionItem::destructive(
            "kill",
            "Kill Process & Tree",
            "Enter",
        )];
        if proc.instance_count > 1 {
            actions.push(ActionItem::destructive(
                "kill_all",
                format!("Kill All {} ({})", proc.name, proc.instance_count),
                "Ctrl+Shift+K",
            ));
        }
        actions.push(ActionItem::destructive(
            "kill_single",
            format!("Kill Single PID ({})", proc.pid),
            "Ctrl+Shift+1",
        ));
        actions.push(ActionItem::new("copy_pid", "Copy PID", "Ctrl+Shift+C"));
        if proc.exe_path.is_some() {
            actions.push(ActionItem::new("reveal", "Reveal in Explorer", "Ctrl+E"));
        }
        actions.push(ActionItem::new("refresh", "Refresh Process List", "Ctrl+R"));

        results.push(ResultItem {
            id: format_single_pid_item_id(proc.pid, proc.creation_time, &proc.name),
            provider_id,
            title: proc.name.clone(),
            subtitle: subtitle_parts.join(" · "),
            badge: ram_label,
            icon,
            score,
            preview: PreviewContent::Rich {
                title: proc.name.clone(),
                text: proc.window_title.clone().unwrap_or_default(),
                is_code: false,
                image_path: None,
                meta,
            },
            actions,
            keywords: vec![pid_str, proc.name.to_lowercase()],
        });
    }
    results
}

pub fn format_memory_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "—".into();
    }
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GB", b / GIB)
    } else if b >= 10.0 * MIB {
        format!("{:.0} MB", b / MIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else {
        format!("{:.0} KB", (b / KIB).max(1.0))
    }
}

fn truncate_title(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}
