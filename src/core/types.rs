use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::core::storage::Storage;
use crate::platform::icons::RgbaIcon;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ViewMode {
    Root,
    Clipboard,
    Files,
    Snippets,
    Quicklinks,
    WindowManager,
    KillProcess,
    SmartPaste,
    AiChat,
    Settings,
    Extension { id: String, title: String },
}

impl ViewMode {
    pub fn label(&self) -> String {
        match self {
            Self::Root => String::new(),
            Self::Clipboard => "Clipboard".to_string(),
            Self::Files => "Files".to_string(),
            Self::Snippets => "Snippets".to_string(),
            Self::Quicklinks => "Quicklinks".to_string(),
            Self::WindowManager => "Window".to_string(),
            Self::KillProcess => "Kill Process".to_string(),
            Self::SmartPaste => "Smart Paste".to_string(),
            Self::AiChat => "AI Chat".to_string(),
            Self::Settings => "Settings".to_string(),
            Self::Extension { title, .. } => title.clone(),
        }
    }

    pub fn placeholder(&self) -> &'static str {
        match self {
            Self::Root => "Search apps, files, commands, or math...",
            Self::Clipboard => "Search clipboard history...",
            Self::Files => "Search files and folders...",
            Self::Snippets => "Search or expand snippets...",
            Self::Quicklinks => "Search quicklinks...",
            Self::WindowManager => "Search open windows or layouts...",
            Self::KillProcess => "Filter running processes by name or PID...",
            Self::SmartPaste => {
                "Paste text to translate or clean (or leave empty for clipboard)..."
            }
            Self::AiChat => "Ask AI anything...",
            Self::Settings => "",
            Self::Extension { id, .. } => crate::plugins::placeholder(id),
        }
    }

    pub fn is_root(&self) -> bool {
        matches!(self, Self::Root)
    }

    pub fn is_split_mode(&self) -> bool {
        matches!(
            self,
            Self::Files
                | Self::Clipboard
                | Self::Snippets
                | Self::AiChat
                | Self::KillProcess
                | Self::SmartPaste
                | Self::Extension { .. }
        )
    }
}

/// The plugins that are switched on, one bit per entry of `plugins::PLUGINS`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PluginSet(u128);

impl PluginSet {
    pub const CAPACITY: usize = u128::BITS as usize;

    pub fn insert(&mut self, index: usize) {
        self.0 |= 1u128 << index;
    }

    pub fn contains(self, index: usize) -> bool {
        index < Self::CAPACITY && self.0 & (1u128 << index) != 0
    }

    pub fn len(self) -> usize {
        self.0.count_ones() as usize
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileFilter {
    #[default]
    All,
    Folders,
    Documents,
    Images,
    Code,
    Archives,
}

impl FileFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Folders => "Folders",
            Self::Documents => "Documents",
            Self::Images => "Images",
            Self::Code => "Code",
            Self::Archives => "Archives",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Folders,
            Self::Folders => Self::Documents,
            Self::Documents => Self::Images,
            Self::Images => Self::Code,
            Self::Code => Self::Archives,
            Self::Archives => Self::All,
        }
    }

    pub fn matches(self, is_dir: bool, ext_lower: Option<&str>) -> bool {
        match self {
            Self::All => true,
            Self::Folders => is_dir,
            Self::Documents => {
                !is_dir
                    && matches!(
                        ext_lower,
                        Some(
                            "pdf"
                                | "doc"
                                | "docx"
                                | "xls"
                                | "xlsx"
                                | "ppt"
                                | "pptx"
                                | "txt"
                                | "md"
                                | "rtf"
                                | "odt"
                                | "csv"
                                | "epub"
                        )
                    )
            }
            Self::Images => {
                !is_dir
                    && matches!(
                        ext_lower,
                        Some(
                            "png"
                                | "jpg"
                                | "jpeg"
                                | "webp"
                                | "gif"
                                | "bmp"
                                | "svg"
                                | "ico"
                                | "tif"
                                | "tiff"
                                | "heic"
                                | "avif"
                        )
                    )
            }
            Self::Code => {
                !is_dir
                    && matches!(
                        ext_lower,
                        Some(
                            "rs" | "ts"
                                | "tsx"
                                | "js"
                                | "jsx"
                                | "py"
                                | "go"
                                | "java"
                                | "c"
                                | "cpp"
                                | "h"
                                | "hpp"
                                | "cs"
                                | "rb"
                                | "php"
                                | "swift"
                                | "kt"
                                | "sh"
                                | "ps1"
                                | "bat"
                                | "cmd"
                                | "toml"
                                | "json"
                                | "yaml"
                                | "yml"
                                | "xml"
                                | "html"
                                | "css"
                                | "scss"
                                | "sql"
                                | "slint"
                                | "lua"
                                | "zig"
                        )
                    )
            }
            Self::Archives => {
                !is_dir
                    && matches!(
                        ext_lower,
                        Some(
                            "zip"
                                | "7z"
                                | "rar"
                                | "tar"
                                | "gz"
                                | "bz2"
                                | "xz"
                                | "zst"
                                | "tgz"
                                | "iso"
                        )
                    )
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClipboardFilter {
    #[default]
    All,
    Text,
    Images,
    Colors,
    Links,
    Files,
}

impl ClipboardFilter {
    pub fn as_index(self) -> i32 {
        match self {
            Self::All => 0,
            Self::Text => 1,
            Self::Images => 2,
            Self::Colors => 3,
            Self::Links => 4,
            Self::Files => 5,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Text,
            2 => Self::Images,
            3 => Self::Colors,
            4 => Self::Links,
            5 => Self::Files,
            _ => Self::All,
        }
    }

    pub fn cycle(self, forward: bool) -> Self {
        let count = 6;
        let cur = self.as_index();
        let next = if forward {
            (cur + 1) % count
        } else {
            (cur + count - 1) % count
        };
        Self::from_index(next)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewMetaRow {
    pub label: String,
    pub value: String,
}

impl PreviewMetaRow {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PreviewContent {
    #[default]
    None,
    Text(String),
    Markdown(String),
    ImagePath(PathBuf),
    Code {
        language: String,
        content: String,
    },
    AiStream {
        prompt: String,
        response: String,
        loading: bool,
    },
    Rich {
        title: String,
        text: String,
        is_code: bool,
        image_path: Option<PathBuf>,
        meta: Vec<PreviewMetaRow>,
    },
    /// An image that exists only in memory.
    Pixels {
        image: Arc<RgbaIcon>,
        text: String,
        meta: Vec<PreviewMetaRow>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionItem {
    pub id: String,
    pub title: String,
    pub shortcut: String,
    pub destructive: bool,
}

impl ActionItem {
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        shortcut: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            shortcut: shortcut.into(),
            destructive: false,
        }
    }

    pub fn destructive(
        id: impl Into<String>,
        title: impl Into<String>,
        shortcut: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            shortcut: shortcut.into(),
            destructive: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum IconSource {
    #[default]
    None,
    Symbol(String),
    ShellPath(String),
    PngPath(PathBuf),
}

#[derive(Debug, Clone)]
pub struct ResultItem {
    pub id: String,
    pub provider_id: &'static str,
    pub title: String,
    pub subtitle: String,
    pub badge: String,
    pub icon: IconSource,
    pub score: i64,
    pub preview: PreviewContent,
    pub actions: Vec<ActionItem>,
    pub keywords: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum ExecOutcome {
    Hide,
    KeepOpen,
    Toast(String),
    SwitchMode(ViewMode),
    SwitchModeWithQuery(ViewMode, String),
    SetFolderScope(Option<PathBuf>),
    OpenSettings,
    OpenSettingsTab(i32),
    CopyAndToast { text: String, toast: String },
    PasteText(String),
    PasteImage(PathBuf),
    PasteFiles(Vec<PathBuf>),
    PauseClipboard { minutes: u32 },
    ConfirmClearClipboard,
    ShowPreview(PreviewContent),
    RefreshResults,
    RefreshAndToast(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPrefs {
    pub root_include_files: bool,
    pub root_max_files: usize,
    pub disabled_providers: HashSet<String>,
    pub enable_live_currency_rates: bool,
    pub clipboard_enabled: bool,
    pub file_filter: FileFilter,
    pub clipboard_filter: ClipboardFilter,
    pub folder_scope: Option<PathBuf>,
    pub favorites: Vec<String>,
    pub hide_favorites_in_root: bool,
    pub aliases: HashMap<String, String>,
    pub plugins: PluginSet,
}

impl Default for SearchPrefs {
    fn default() -> Self {
        Self {
            root_include_files: true,
            root_max_files: 5,
            disabled_providers: HashSet::new(),
            enable_live_currency_rates: true,
            clipboard_enabled: true,
            file_filter: FileFilter::All,
            clipboard_filter: ClipboardFilter::All,
            folder_scope: None,
            favorites: Vec::new(),
            hide_favorites_in_root: false,
            aliases: HashMap::new(),
            plugins: PluginSet::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct QueryContext {
    pub raw_query: String,
    pub query: String,
    pub mode: ViewMode,
    pub generation: u64,
    pub cancel_gen: Arc<AtomicU64>,
    pub prefs: SearchPrefs,
}

impl QueryContext {
    pub fn is_cancelled(&self) -> bool {
        self.cancel_gen.load(Ordering::Relaxed) != self.generation
    }
}

pub struct ExecEnv {
    pub previous_hwnd: isize,
    pub target_monitor: isize,
    pub storage: Arc<Mutex<Storage>>,
    pub clipboard_text: Option<String>,
    pub data_dir: PathBuf,
    pub query_generation: Option<u64>,
}

impl ExecEnv {
    pub fn new(previous_hwnd: isize, storage: Arc<Mutex<Storage>>, data_dir: PathBuf) -> Self {
        Self {
            previous_hwnd,
            target_monitor: 0,
            storage,
            clipboard_text: None,
            data_dir,
            query_generation: None,
        }
    }

    pub fn with_target_monitor(mut self, target_monitor: isize) -> Self {
        self.target_monitor = target_monitor;
        self
    }

    pub fn with_query_generation(mut self, generation: u64) -> Self {
        self.query_generation = Some(generation);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardEntry {
    pub id: i64,
    pub hash: String,
    pub kind: String,
    pub text_content: Option<String>,
    pub image_path: Option<String>,
    pub preview_text: String,
    pub pinned: bool,
    pub created_at: i64,
    pub last_copied_at: i64,
    #[serde(default)]
    pub source_app: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quicklink {
    pub id: String,
    pub keyword: String,
    pub name: String,
    pub template: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    pub id: String,
    pub keyword: String,
    pub name: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyBinding {
    pub id: String,
    pub target_type: String,
    pub target_id: String,
    pub modifiers: u32,
    pub vk: u32,
    pub display: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurrencyRate {
    pub code: String,
    pub rate_per_usd: f64,
    pub updated_at: i64,
}
