pub mod apps;
pub mod calculator;
pub mod clipboard;
pub mod files_search;
pub mod kill_process;
pub mod quicklinks;
pub mod smart_paste;
pub mod system_commands;
pub mod utilities;
pub mod window_commands;
pub mod windows_open;

use crate::core::types::{ExecEnv, ExecOutcome, QueryContext, ResultItem, ViewMode};

pub trait Provider: Send + Sync {
    fn id(&self) -> &'static str;

    fn prefix(&self) -> Option<&'static str> {
        None
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::Root)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem>;

    fn execute(&self, item_id: &str, action_id: &str, env: &ExecEnv)
    -> anyhow::Result<ExecOutcome>;
}
