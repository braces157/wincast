use anyhow::{Result, anyhow};

use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext, ResultItem,
    ViewMode,
};
use crate::platform::virtual_desktop::{DesktopAction, DesktopOutcome, apply_desktop_action};
use crate::platform::window_mgr::{SnapAction, SnapOutcome, apply_snap};
use crate::providers::Provider;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowCmdAction {
    Snap(SnapAction),
    Desktop(DesktopAction),
}

struct WindowCmdDef {
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    badge: &'static str,
    symbol: &'static str,
    action: WindowCmdAction,
    keywords: &'static [&'static str],
}

const WINDOW_COMMANDS: &[WindowCmdDef] = &[
    WindowCmdDef {
        id: "wm:left_half",
        title: "Left Half",
        subtitle: "Snap active window to the left half of the screen",
        badge: "Window",
        symbol: "snap_left",
        action: WindowCmdAction::Snap(SnapAction::LeftHalf),
        keywords: &["left", "half", "snap", "window", "tile"],
    },
    WindowCmdDef {
        id: "wm:right_half",
        title: "Right Half",
        subtitle: "Snap active window to the right half of the screen",
        badge: "Window",
        symbol: "snap_right",
        action: WindowCmdAction::Snap(SnapAction::RightHalf),
        keywords: &["right", "half", "snap", "window", "tile"],
    },
    WindowCmdDef {
        id: "wm:top_half",
        title: "Top Half",
        subtitle: "Snap active window to the top half of the screen",
        badge: "Window",
        symbol: "snap_top",
        action: WindowCmdAction::Snap(SnapAction::TopHalf),
        keywords: &["top", "up", "half", "snap", "window"],
    },
    WindowCmdDef {
        id: "wm:bottom_half",
        title: "Bottom Half",
        subtitle: "Snap active window to the bottom half of the screen",
        badge: "Window",
        symbol: "snap_bottom",
        action: WindowCmdAction::Snap(SnapAction::BottomHalf),
        keywords: &["bottom", "down", "half", "snap", "window"],
    },
    WindowCmdDef {
        id: "wm:first_third",
        title: "First Third",
        subtitle: "Snap active window to the left third of the screen",
        badge: "Window",
        symbol: "third_left",
        action: WindowCmdAction::Snap(SnapAction::FirstThird),
        keywords: &["first", "left", "third", "snap", "window"],
    },
    WindowCmdDef {
        id: "wm:center_third",
        title: "Center Third",
        subtitle: "Snap active window to the middle third of the screen",
        badge: "Window",
        symbol: "third_center",
        action: WindowCmdAction::Snap(SnapAction::CenterThird),
        keywords: &["center", "middle", "third", "snap", "window"],
    },
    WindowCmdDef {
        id: "wm:last_third",
        title: "Last Third",
        subtitle: "Snap active window to the right third of the screen",
        badge: "Window",
        symbol: "third_right",
        action: WindowCmdAction::Snap(SnapAction::LastThird),
        keywords: &["last", "right", "third", "snap", "window"],
    },
    WindowCmdDef {
        id: "wm:first_two_thirds",
        title: "First Two Thirds",
        subtitle: "Snap active window to the left two-thirds of the screen",
        badge: "Window",
        symbol: "two_thirds_left",
        action: WindowCmdAction::Snap(SnapAction::FirstTwoThirds),
        keywords: &["first", "two", "thirds", "2/3", "snap", "window"],
    },
    WindowCmdDef {
        id: "wm:last_two_thirds",
        title: "Last Two Thirds",
        subtitle: "Snap active window to the right two-thirds of the screen",
        badge: "Window",
        symbol: "two_thirds_right",
        action: WindowCmdAction::Snap(SnapAction::LastTwoThirds),
        keywords: &["last", "two", "thirds", "2/3", "snap", "window"],
    },
    WindowCmdDef {
        id: "wm:center_70",
        title: "Center (70%)",
        subtitle: "Center active window at 70% of the work area",
        badge: "Window",
        symbol: "snap_center",
        action: WindowCmdAction::Snap(SnapAction::Center70),
        keywords: &["center", "70", "focus", "snap", "window"],
    },
    WindowCmdDef {
        id: "wm:maximize",
        title: "Maximize",
        subtitle: "Fill the entire monitor work area",
        badge: "Window",
        symbol: "snap_max",
        action: WindowCmdAction::Snap(SnapAction::Maximize),
        keywords: &["maximize", "max", "full", "snap", "window"],
    },
    WindowCmdDef {
        id: "wm:next_monitor",
        title: "Next Monitor",
        subtitle: "Move active window to the next display",
        badge: "Window",
        symbol: "monitor_next",
        action: WindowCmdAction::Snap(SnapAction::NextMonitor),
        keywords: &["next", "monitor", "display", "screen", "move"],
    },
    WindowCmdDef {
        id: "wm:prev_monitor",
        title: "Previous Monitor",
        subtitle: "Move active window to the previous display",
        badge: "Window",
        symbol: "monitor_previous",
        action: WindowCmdAction::Snap(SnapAction::PrevMonitor),
        keywords: &["previous", "prev", "monitor", "display", "screen", "move"],
    },
    WindowCmdDef {
        id: "wm:next_desktop",
        title: "Next Desktop",
        subtitle: "Switch to the next virtual desktop",
        badge: "Desktop",
        symbol: "desktop_next",
        action: WindowCmdAction::Desktop(DesktopAction::NextDesktop),
        keywords: &[
            "next",
            "right",
            "desktop",
            "virtual",
            "space",
            "switch",
            "workspace",
        ],
    },
    WindowCmdDef {
        id: "wm:prev_desktop",
        title: "Previous Desktop",
        subtitle: "Switch to the previous virtual desktop",
        badge: "Desktop",
        symbol: "desktop_previous",
        action: WindowCmdAction::Desktop(DesktopAction::PrevDesktop),
        keywords: &[
            "previous",
            "prev",
            "left",
            "desktop",
            "virtual",
            "space",
            "switch",
            "workspace",
        ],
    },
    WindowCmdDef {
        id: "wm:new_desktop",
        title: "New Desktop",
        subtitle: "Create and switch to a new virtual desktop",
        badge: "Desktop",
        symbol: "desktop_new",
        action: WindowCmdAction::Desktop(DesktopAction::NewDesktop),
        keywords: &[
            "new",
            "create",
            "add",
            "desktop",
            "virtual",
            "space",
            "workspace",
        ],
    },
    WindowCmdDef {
        id: "wm:close_desktop",
        title: "Close Desktop",
        subtitle: "Close current virtual desktop (windows move to adjacent desktop)",
        badge: "Desktop",
        symbol: "desktop_close",
        action: WindowCmdAction::Desktop(DesktopAction::CloseDesktop),
        keywords: &[
            "close",
            "remove",
            "delete",
            "desktop",
            "virtual",
            "space",
            "workspace",
        ],
    },
    WindowCmdDef {
        id: "wm:move_next_desktop",
        title: "Move Window to Next Desktop",
        subtitle: "Move active window to the next virtual desktop and switch to it",
        badge: "Desktop",
        symbol: "desktop_move_next",
        action: WindowCmdAction::Desktop(DesktopAction::MoveWindowNextDesktop),
        keywords: &[
            "move", "send", "next", "right", "desktop", "virtual", "window", "space", "switch",
        ],
    },
    WindowCmdDef {
        id: "wm:move_prev_desktop",
        title: "Move Window to Previous Desktop",
        subtitle: "Move active window to the previous virtual desktop and switch to it",
        badge: "Desktop",
        symbol: "desktop_move_previous",
        action: WindowCmdAction::Desktop(DesktopAction::MoveWindowPrevDesktop),
        keywords: &[
            "move", "send", "previous", "prev", "left", "desktop", "virtual", "window", "space",
            "switch",
        ],
    },
];

pub struct WindowCommandsProvider;

impl WindowCommandsProvider {
    pub fn new() -> Self {
        Self
    }
}

impl Default for WindowCommandsProvider {
    fn default() -> Self {
        Self::new()
    }
}

pub fn snap_action_for_id(id: &str) -> Option<SnapAction> {
    WINDOW_COMMANDS
        .iter()
        .find(|c| c.id == id)
        .and_then(|c| match c.action {
            WindowCmdAction::Snap(a) => Some(a),
            WindowCmdAction::Desktop(_) => None,
        })
}

pub fn describe(id: &str) -> Option<(&'static str, &'static str)> {
    WINDOW_COMMANDS
        .iter()
        .find(|c| c.id == id)
        .map(|c| (c.title, c.symbol))
}

pub fn desktop_action_for_id(id: &str) -> Option<DesktopAction> {
    WINDOW_COMMANDS
        .iter()
        .find(|c| c.id == id)
        .and_then(|c| match c.action {
            WindowCmdAction::Desktop(a) => Some(a),
            WindowCmdAction::Snap(_) => None,
        })
}

pub fn execute_snap_by_id(id: &str, target_hwnd: isize) -> Result<ExecOutcome> {
    let cmd = WINDOW_COMMANDS
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| anyhow!("Unknown window command: {id}"))?;
    match cmd.action {
        WindowCmdAction::Snap(action) => match apply_snap(target_hwnd, action)? {
            SnapOutcome::Snapped => Ok(ExecOutcome::Hide),
            SnapOutcome::AdminBlocked(msg) => Ok(ExecOutcome::Toast(msg)),
            SnapOutcome::NoTarget => Ok(ExecOutcome::Toast("No active window to snap".into())),
        },
        WindowCmdAction::Desktop(action) => match apply_desktop_action(target_hwnd, action)? {
            DesktopOutcome::Done => Ok(ExecOutcome::Hide),
            DesktopOutcome::Boundary(msg)
            | DesktopOutcome::AdminBlocked(msg)
            | DesktopOutcome::Unsupported(msg) => Ok(ExecOutcome::Toast(msg)),
            DesktopOutcome::NoTarget => Ok(ExecOutcome::Toast("No active window to move".into())),
        },
    }
}

fn score_window_command(q: &str, cmd: &WindowCmdDef) -> Option<i64> {
    let title_lower = cmd.title.to_lowercase();
    if title_lower == q {
        return Some(950);
    }
    if title_lower.starts_with(q) {
        return Some(780);
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    if words.len() > 1
        && words
            .iter()
            .all(|w| title_lower.contains(w) || cmd.keywords.iter().any(|k| k.contains(w)))
    {
        return Some(620);
    }
    if title_lower.contains(q) || cmd.keywords.iter().any(|k| k.contains(q)) {
        return Some(550);
    }
    None
}

impl Provider for WindowCommandsProvider {
    fn id(&self) -> &'static str {
        "window_commands"
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::Root | ViewMode::WindowManager)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if !self.supports_mode(&ctx.mode) || ctx.is_cancelled() {
            return Vec::new();
        }
        let q = ctx.query.trim().to_lowercase();
        let mut results = Vec::new();

        for (idx, cmd) in WINDOW_COMMANDS.iter().enumerate() {
            let score = if q.is_empty() {
                if matches!(ctx.mode, ViewMode::WindowManager) {
                    500 - idx as i64
                } else if matches!(ctx.mode, ViewMode::Root)
                    && ctx.prefs.favorites.iter().any(|fav| fav == cmd.id)
                {
                    200
                } else {
                    continue;
                }
            } else if let Some(s) = score_window_command(&q, cmd) {
                s
            } else {
                continue;
            };

            results.push(ResultItem {
                id: cmd.id.to_string(),
                provider_id: self.id(),
                title: cmd.title.to_string(),
                subtitle: cmd.subtitle.to_string(),
                badge: cmd.badge.into(),
                icon: IconSource::Symbol(cmd.symbol.to_string()),
                score,
                preview: PreviewContent::None,
                actions: vec![ActionItem::new("snap", cmd.title, "Enter")],
                keywords: cmd.keywords.iter().map(|s| (*s).to_string()).collect(),
            });
        }
        results
    }

    fn execute(&self, item_id: &str, _action_id: &str, env: &ExecEnv) -> Result<ExecOutcome> {
        execute_snap_by_id(item_id, env.previous_hwnd)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    use super::*;
    use crate::core::types::SearchPrefs;

    fn mk_ctx(query: &str, mode: ViewMode) -> QueryContext {
        QueryContext {
            raw_query: query.into(),
            query: query.into(),
            mode,
            generation: 1,
            cancel_gen: Arc::new(AtomicU64::new(1)),
            prefs: SearchPrefs::default(),
        }
    }

    #[test]
    fn desktop_commands_match_natural_queries() {
        let provider = WindowCommandsProvider::new();

        let switch_hits: Vec<String> = provider
            .query(&mk_ctx("switch desktop", ViewMode::Root))
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert!(switch_hits.contains(&"wm:next_desktop".to_string()));
        assert!(switch_hits.contains(&"wm:prev_desktop".to_string()));

        let move_hits: Vec<String> = provider
            .query(&mk_ctx("move next desktop", ViewMode::Root))
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert!(move_hits.contains(&"wm:move_next_desktop".to_string()));

        let all_desktop: Vec<String> = provider
            .query(&mk_ctx("desktop", ViewMode::Root))
            .into_iter()
            .map(|r| r.id)
            .collect();
        for expected in [
            "wm:next_desktop",
            "wm:prev_desktop",
            "wm:new_desktop",
            "wm:close_desktop",
            "wm:move_next_desktop",
            "wm:move_prev_desktop",
        ] {
            assert!(
                all_desktop.contains(&expected.to_string()),
                "missing {expected}"
            );
            assert!(desktop_action_for_id(expected).is_some());
        }
    }

    #[test]
    fn window_manager_mode_lists_snaps_and_desktops() {
        let provider = WindowCommandsProvider::new();
        let all = provider.query(&mk_ctx("", ViewMode::WindowManager));
        assert!(all.iter().any(|r| r.id == "wm:left_half"));
        assert!(all.iter().any(|r| r.id == "wm:next_desktop"));
        assert!(all.iter().any(|r| r.id == "wm:move_prev_desktop"));
    }

    #[test]
    fn multi_word_all_words_score_precedes_generic_contains() {
        let cmd = WINDOW_COMMANDS
            .iter()
            .find(|cmd| cmd.id == "wm:move_next_desktop")
            .unwrap();
        assert_eq!(score_window_command("to next", cmd), Some(620));
    }
}
