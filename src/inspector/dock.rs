use crate::app_state::SharedRuntime;
use crate::core::settings::AppSettings;
use crate::core::types::IconSource;
use crate::providers::apps::{AppEntry, AppLaunchTarget};

#[derive(Debug, Clone)]
pub struct DockCandidate {
    pub id: String,
    pub provider_id: &'static str,
    pub title: String,
    pub icon_source: IconSource,
    pub slot_hint: String,
}

impl DockCandidate {
    pub(crate) fn into_launch_target(self) -> (String, &'static str) {
        (self.id, self.provider_id)
    }
}

const MAX_DOCK_TITLE_CHARS: usize = 16;

pub fn truncate_dock_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.chars().count() <= MAX_DOCK_TITLE_CHARS {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(MAX_DOCK_TITLE_CHARS - 1).collect();
    let clean = prefix.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '(' | '[' | '-' | '–' | '—' | ':')
    });
    if clean.is_empty() {
        format!("{prefix}…")
    } else {
        format!("{clean}…")
    }
}

pub fn build_favorites_dock(rt: &SharedRuntime, settings: &AppSettings) -> Vec<DockCandidate> {
    dock_candidates(&settings.favorites, |id| rt.apps.find_entry_by_id(id))
}

pub(super) fn dock_candidates(
    favorites: &[String],
    find_app: impl Fn(&str) -> Option<AppEntry>,
) -> Vec<DockCandidate> {
    const MAX_DOCK: usize = 5;
    let mut out: Vec<_> = favorites
        .iter()
        .filter_map(|id| resolve_dock_candidate(find_app(id), id))
        .take(MAX_DOCK)
        .collect();

    let starters = [
        "mode:ai_chat",
        "mode:files",
        "mode:clipboard",
        "mode:window_mgr",
        "sys:settings",
    ];
    for id in starters {
        if out.len() >= MAX_DOCK {
            break;
        }
        if out.iter().any(|c| c.id == id) {
            continue;
        }
        if let Some(candidate) = resolve_dock_candidate(find_app(id), id) {
            out.push(candidate);
        }
    }

    for (index, candidate) in out.iter_mut().enumerate() {
        candidate.title = truncate_dock_title(&candidate.title);
        candidate.slot_hint = format!("Alt {}", index + 1);
    }
    out
}

fn resolve_dock_candidate(app: Option<AppEntry>, id: &str) -> Option<DockCandidate> {
    if let Some(app) = app {
        let icon_source = match app.target {
            AppLaunchTarget::FilePath(p) => IconSource::ShellPath(p.to_string_lossy().into_owned()),
            AppLaunchTarget::AppsFolderAumid(a) => {
                IconSource::ShellPath(format!("shell:AppsFolder\\{a}"))
            }
        };
        return Some(DockCandidate {
            id: app.id,
            provider_id: "apps",
            title: app.name,
            icon_source,
            slot_hint: String::new(),
        });
    }

    if let Some((title, icon_source)) = crate::plugins::describe(id) {
        return Some(DockCandidate {
            id: id.to_string(),
            provider_id: crate::plugins::PROVIDER_ID,
            title,
            icon_source,
            slot_hint: String::new(),
        });
    }

    let (title, symbol, provider_id): (&str, &str, &'static str) = match id {
        "mode:ai_chat" => ("Ask AI", "ai", "system_commands"),
        "mode:files" => ("Files", "files", "system_commands"),
        "mode:clipboard" => ("Clipboard", "clipboard", "system_commands"),
        "mode:window_mgr" => ("Layouts", "window", "system_commands"),
        "mode:kill_process" => ("Kill Process", "kill", "system_commands"),
        "mode:quicklinks" => ("Quicklinks", "quicklinks", "system_commands"),
        "mode:snippets" => ("Snippets", "snippets", "system_commands"),
        "mode:plugins" => ("Plugins", "plugin", "system_commands"),
        "sys:settings" => ("Settings", "settings", "system_commands"),
        "sys:lock" => ("Lock", "lock", "system_commands"),
        "sys:sleep" => ("Sleep", "sleep", "system_commands"),
        "sys:toggle_theme" => ("Theme", "theme", "system_commands"),
        "sys:task_manager" => ("Task Mgr", "task_manager", "system_commands"),
        _ => return None,
    };

    Some(DockCandidate {
        id: id.to_string(),
        provider_id,
        title: title.to_string(),
        icon_source: IconSource::Symbol(symbol.into()),
        slot_hint: String::new(),
    })
}
