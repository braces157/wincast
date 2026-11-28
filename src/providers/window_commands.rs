use anyhow::{Result, anyhow};

use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext, ResultItem,
    ViewMode,
};
use crate::platform::window_mgr::{SnapAction, SnapOutcome, apply_snap};
use crate::providers::Provider;

struct SnapDef {
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    symbol: &'static str,
    action: SnapAction,
    keywords: &'static [&'static str],
}

const SNAP_COMMANDS: &[SnapDef] = &[
    SnapDef {
        id: "wm:left_half", title: "Left Half",
        subtitle: "Snap active window to the left half of the screen",
        symbol: "snap_left", action: SnapAction::LeftHalf,
        keywords: &["left", "half", "snap", "window", "tile"],
    },
    SnapDef {
        id: "wm:right_half", title: "Right Half",
        subtitle: "Snap active window to the right half of the screen",
        symbol: "snap_right", action: SnapAction::RightHalf,
        keywords: &["right", "half", "snap", "window", "tile"],
    },
    SnapDef {
        id: "wm:top_half", title: "Top Half",
        subtitle: "Snap active window to the top half of the screen",
        symbol: "snap_top", action: SnapAction::TopHalf,
        keywords: &["top", "up", "half", "snap", "window"],
    },
    SnapDef {
        id: "wm:bottom_half", title: "Bottom Half",
        subtitle: "Snap active window to the bottom half of the screen",
        symbol: "snap_bottom", action: SnapAction::BottomHalf,
        keywords: &["bottom", "down", "half", "snap", "window"],
    },
    SnapDef {
        id: "wm:first_third", title: "First Third",
        subtitle: "Snap active window to the left third of the screen",
        symbol: "snap_left", action: SnapAction::FirstThird,
        keywords: &["first", "left", "third", "snap", "window"],
    },
    SnapDef {
        id: "wm:center_third", title: "Center Third",
        subtitle: "Snap active window to the middle third of the screen",
        symbol: "snap_center", action: SnapAction::CenterThird,
        keywords: &["center", "middle", "third", "snap", "window"],
    },
    SnapDef {
        id: "wm:last_third", title: "Last Third",
        subtitle: "Snap active window to the right third of the screen",
        symbol: "snap_right", action: SnapAction::LastThird,
        keywords: &["last", "right", "third", "snap", "window"],
    },
    SnapDef {
        id: "wm:first_two_thirds", title: "First Two Thirds",
        subtitle: "Snap active window to the left two-thirds of the screen",
        symbol: "snap_left", action: SnapAction::FirstTwoThirds,
        keywords: &["first", "two", "thirds", "2/3", "snap", "window"],
    },
    SnapDef {
        id: "wm:last_two_thirds", title: "Last Two Thirds",
        subtitle: "Snap active window to the right two-thirds of the screen",
        symbol: "snap_right", action: SnapAction::LastTwoThirds,
        keywords: &["last", "two", "thirds", "2/3", "snap", "window"],
    },
    SnapDef {
        id: "wm:center_70", title: "Center (70%)",
        subtitle: "Center active window at 70% of the work area",
        symbol: "snap_center", action: SnapAction::Center70,
        keywords: &["center", "70", "focus", "snap", "window"],
    },
    SnapDef {
        id: "wm:maximize", title: "Maximize",
        subtitle: "Fill the entire monitor work area",
        symbol: "snap_max", action: SnapAction::Maximize,
        keywords: &["maximize", "max", "full", "snap", "window"],
    },
    SnapDef {
        id: "wm:next_monitor", title: "Next Monitor",
        subtitle: "Move active window to the next display",
        symbol: "monitor", action: SnapAction::NextMonitor,
        keywords: &["next", "monitor", "display", "screen", "move"],
    },
    SnapDef {
        id: "wm:prev_monitor", title: "Previous Monitor",
        subtitle: "Move active window to the previous display",
        symbol: "monitor", action: SnapAction::PrevMonitor,
        keywords: &["previous", "prev", "monitor", "display", "screen", "move"],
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
    SNAP_COMMANDS.iter().find(|c| c.id == id).map(|c| c.action)
}

pub fn execute_snap_by_id(id: &str, target_hwnd: isize) -> Result<ExecOutcome> {
    let action = snap_action_for_id(id).ok_or_else(|| anyhow!("Unknown snap command: {id}"))?;
    match apply_snap(target_hwnd, action)? {
        SnapOutcome::Snapped => Ok(ExecOutcome::Hide),
        SnapOutcome::AdminBlocked(msg) => Ok(ExecOutcome::Toast(msg)),
        SnapOutcome::NoTarget => Ok(ExecOutcome::Toast("No active window to snap".into())),
    }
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

        for (idx, cmd) in SNAP_COMMANDS.iter().enumerate() {
            let score = if q.is_empty() {
                if matches!(ctx.mode, ViewMode::WindowManager) {
                    500 - idx as i64
                } else {
                    continue;
                }
            } else {
                let title_lower = cmd.title.to_lowercase();
                if title_lower == q {
                    950
                } else if title_lower.starts_with(&q) {
                    780
                } else if title_lower.contains(&q) || cmd.keywords.iter().any(|k| k.contains(&q)) {
                    550
                } else {
                    continue;
                }
            };

            results.push(ResultItem {
                id: cmd.id.to_string(),
                provider_id: self.id(),
                title: cmd.title.to_string(),
                subtitle: cmd.subtitle.to_string(),
                badge: "Window".into(),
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
