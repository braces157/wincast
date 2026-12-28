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
    let needs_quicklinks = settings
        .favorites
        .iter()
        .any(|id| id.starts_with("quicklink:"));
    let needs_snippets = settings
        .favorites
        .iter()
        .any(|id| id.starts_with("snippet:"));
    let mut quicklinks: Vec<(String, String)> = Vec::new();
    let mut snippets: Vec<(String, String)> = Vec::new();
    if needs_quicklinks || needs_snippets {
        let guard = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
        if needs_quicklinks && let Ok(list) = guard.list_quicklinks() {
            quicklinks = list.into_iter().map(|q| (q.id, q.name)).collect();
        }
        if needs_snippets && let Ok(list) = guard.list_snippets() {
            snippets = list.into_iter().map(|s| (s.id, s.name)).collect();
        }
    }
    dock_candidates(
        &settings.favorites,
        |id| rt.apps.find_entry_by_id(id),
        |id| {
            if let Some(ql_id) = crate::providers::quicklinks::decode_quicklink_item_id(id) {
                return quicklinks
                    .iter()
                    .find(|(qid, _)| qid == ql_id)
                    .map(|(_, name)| (name.clone(), "quicklinks"));
            }
            if let Some(snip_id) = id.strip_prefix("snippet:") {
                return snippets
                    .iter()
                    .find(|(sid, _)| sid == snip_id)
                    .map(|(_, name)| (name.clone(), "snippets"));
            }
            None
        },
    )
}

pub(super) fn dock_candidates(
    favorites: &[String],
    find_app: impl Fn(&str) -> Option<AppEntry>,
    find_library: impl Fn(&str) -> Option<(String, &'static str)>,
) -> Vec<DockCandidate> {
    let mut out: Vec<_> = favorites
        .iter()
        .filter_map(|id| resolve_dock_candidate(find_app(id), id, &find_library))
        .collect();

    if out.is_empty() {
        let starters = [
            "mode:ai_chat",
            "mode:files",
            "mode:clipboard",
            "mode:window_mgr",
            "sys:settings",
        ];
        for id in starters {
            if let Some(candidate) = resolve_dock_candidate(find_app(id), id, &find_library) {
                out.push(candidate);
            }
        }
    }

    for (index, candidate) in out.iter_mut().enumerate() {
        candidate.title = truncate_dock_title(&candidate.title);
        candidate.slot_hint = if index < 9 {
            format!("Alt {}", index + 1)
        } else {
            String::new()
        };
    }
    out
}

fn resolve_dock_candidate(
    app: Option<AppEntry>,
    id: &str,
    find_library: &impl Fn(&str) -> Option<(String, &'static str)>,
) -> Option<DockCandidate> {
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

    if let Some((title, symbol)) = crate::providers::window_commands::describe(id) {
        return Some(DockCandidate {
            id: id.to_string(),
            provider_id: "window_commands",
            title: title.to_string(),
            icon_source: IconSource::Symbol(symbol.into()),
            slot_hint: String::new(),
        });
    }

    let override_title_symbol: Option<(&'static str, &'static str)> = match id {
        "mode:ai_chat" => Some(("Ask AI", "ai")),
        "mode:files" => Some(("Files", "files")),
        "mode:clipboard" => Some(("Clipboard", "clipboard")),
        "mode:window_mgr" => Some(("Layouts", "window")),
        "sys:settings" => Some(("Settings", "settings")),
        "sys:task_manager" => Some(("Task Mgr", "task_manager")),
        "sys:lock" => Some(("Lock", "lock")),
        "sys:toggle_theme" => Some(("Theme", "theme")),
        _ => None,
    };
    if let Some((title, symbol)) = override_title_symbol {
        return Some(DockCandidate {
            id: id.to_string(),
            provider_id: "system_commands",
            title: title.to_string(),
            icon_source: IconSource::Symbol(symbol.into()),
            slot_hint: String::new(),
        });
    }

    if let Some((title, symbol)) = crate::providers::system_commands::describe(id) {
        return Some(DockCandidate {
            id: id.to_string(),
            provider_id: "system_commands",
            title: title.to_string(),
            icon_source: IconSource::Symbol(symbol.into()),
            slot_hint: String::new(),
        });
    }

    if let Some((title, symbol)) = find_library(id) {
        return Some(DockCandidate {
            id: id.to_string(),
            provider_id: "quicklinks",
            title,
            icon_source: IconSource::Symbol(symbol.into()),
            slot_hint: String::new(),
        });
    }

    None
}
