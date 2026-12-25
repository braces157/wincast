use std::sync::Arc;

use super::{EPHEMERAL_PREFIX, PROVIDER_ID, Plugin, STABLE_PREFIX};
use crate::core::types::{ActionItem, IconSource, PreviewContent, PreviewMetaRow, ResultItem};
use crate::platform::icons::RgbaIcon;

/// Text past this length is cut in the preview. Copy and paste always use the full value.
const MAX_PREVIEW_CHARS: usize = 4_000;
const MAX_TITLE_CHARS: usize = 160;
/// Fixed entries are ranked by the shared matcher, just below apps that match equally well.
const ENTRY_SCORE: i64 = -8_000;

enum Act {
    /// Copies the payload; Ctrl+Enter pastes it.
    Copy,
    /// Opens the payload with the shell.
    Open,
    /// Calls the plugin with this action id.
    Call(&'static str, &'static str),
    /// Opens the plugin's own view with the payload typed in.
    Fill,
}

/// One result, described by what it does rather than by launcher types.
pub(crate) struct Row {
    title: String,
    subtitle: String,
    payload: String,
    act: Act,
    badge: Option<&'static str>,
    icon: Option<IconSource>,
    text: String,
    is_code: bool,
    image: Option<Arc<RgbaIcon>>,
    meta: Vec<PreviewMetaRow>,
    extra_actions: Vec<ActionItem>,
    entry: Option<(String, String)>,
    secret: bool,
}

impl Row {
    fn new(
        title: impl Into<String>,
        subtitle: impl Into<String>,
        payload: impl Into<String>,
        act: Act,
    ) -> Self {
        Self {
            title: title.into(),
            subtitle: subtitle.into(),
            payload: payload.into(),
            act,
            badge: None,
            icon: None,
            text: String::new(),
            is_code: false,
            image: None,
            meta: Vec::new(),
            extra_actions: Vec::new(),
            entry: None,
            secret: false,
        }
    }

    /// A value to copy or paste, titled by the value itself.
    pub fn value(value: impl Into<String>, label: impl Into<String>) -> Self {
        let value = value.into();
        let mut row = Self::new(one_line(&value), label, "", Act::Copy);
        row.text = bounded(&value);
        row.is_code = value.contains('\n');
        row.payload = value;
        row
    }

    /// A value to copy or paste under a separate title.
    pub fn copy(
        title: impl Into<String>,
        subtitle: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        let value = value.into();
        let mut row = Self::new(title, subtitle, "", Act::Copy);
        row.text = bounded(&value);
        row.is_code = value.contains('\n');
        row.payload = value;
        row
    }

    pub fn open(
        title: impl Into<String>,
        subtitle: impl Into<String>,
        target: impl Into<String>,
    ) -> Self {
        Self::new(title, subtitle, target, Act::Open)
    }

    /// Runs `action` in the plugin's own handler with `payload`.
    pub fn call(
        title: impl Into<String>,
        subtitle: impl Into<String>,
        action: &'static str,
        label: &'static str,
        payload: impl Into<String>,
    ) -> Self {
        Self::new(title, subtitle, payload, Act::Call(action, label))
    }

    /// Explains what to type. Enter puts `fill` in the search box.
    pub fn hint(title: impl Into<String>, subtitle: impl Into<String>, fill: &str) -> Self {
        Self::new(title, subtitle, fill, Act::Fill)
    }

    /// Keeps the value out of the confirmation message.
    pub fn secret(mut self) -> Self {
        self.secret = true;
        self
    }

    pub fn badge(mut self, badge: &'static str) -> Self {
        self.badge = Some(badge);
        self
    }

    pub fn icon(mut self, symbol: &str) -> Self {
        self.icon = Some(IconSource::Symbol(symbol.to_owned()));
        self
    }

    pub fn text(mut self, text: impl AsRef<str>) -> Self {
        self.text = bounded(text.as_ref());
        self
    }

    pub fn code(mut self, text: impl AsRef<str>) -> Self {
        self.text = bounded(text.as_ref());
        self.is_code = true;
        self
    }

    pub fn image(mut self, image: RgbaIcon) -> Self {
        self.image = Some(Arc::new(image));
        self
    }

    pub fn meta(mut self, label: impl Into<String>, value: impl Into<String>) -> Self {
        self.meta.push(PreviewMetaRow::new(label, value));
        self
    }

    pub fn action(
        mut self,
        id: &'static str,
        title: impl Into<String>,
        shortcut: &'static str,
    ) -> Self {
        self.extra_actions
            .push(ActionItem::new(id, title, shortcut));
        self
    }

    pub fn destructive(
        mut self,
        id: &'static str,
        title: impl Into<String>,
        shortcut: &'static str,
    ) -> Self {
        self.extra_actions
            .push(ActionItem::destructive(id, title, shortcut));
        self
    }

    /// Marks a fixed entry. It is matched and ranked like an app, and can be pinned.
    pub fn entry(mut self, key: impl Into<String>, keywords: &str) -> Self {
        // One string, so a query can match one word of the title and one keyword.
        self.entry = Some((key.into(), format!("{} {keywords}", self.title)));
        self
    }

    pub(super) fn primary_action(&self) -> &'static str {
        match self.act {
            Act::Copy => "copy",
            Act::Open => "open",
            Act::Call(action, _) => action,
            Act::Fill => "fill",
        }
    }

    pub(super) fn into_payload(self) -> String {
        self.payload
    }

    pub(super) fn into_item(self, plugin: &'static Plugin, score: i64) -> ResultItem {
        let (id, keywords, score) = match self.entry {
            Some((key, keywords)) => (
                format!("{STABLE_PREFIX}{}/{key}", plugin.id),
                vec![keywords],
                ENTRY_SCORE,
            ),
            None => (
                format!("{EPHEMERAL_PREFIX}{}:{}", plugin.id, self.payload),
                Vec::new(),
                score,
            ),
        };
        let mut actions = match self.act {
            Act::Copy => vec![
                ActionItem::new(
                    if self.secret { "copy_secret" } else { "copy" },
                    "Copy",
                    "Enter",
                ),
                ActionItem::new("paste", "Paste into Active App", "Ctrl+Enter"),
            ],
            Act::Open => vec![
                ActionItem::new("open", "Open", "Enter"),
                ActionItem::new("copy", "Copy Address", "Ctrl+Shift+C"),
            ],
            Act::Call(action, label) => vec![ActionItem::new(action, label, "Enter")],
            Act::Fill => vec![ActionItem::new("fill", "Use This", "Enter")],
        };
        actions.extend(self.extra_actions);
        actions.push(ActionItem::new(
            "toggle_plugin",
            format!("Turn Off {}", plugin.name),
            "",
        ));
        let preview = match self.image {
            Some(image) => PreviewContent::Pixels {
                image,
                text: self.text,
                meta: self.meta,
            },
            None if self.text.is_empty() && self.meta.is_empty() => PreviewContent::None,
            None => PreviewContent::Rich {
                title: String::new(),
                text: self.text,
                is_code: self.is_code,
                image_path: None,
                meta: self.meta,
            },
        };
        ResultItem {
            id,
            provider_id: PROVIDER_ID,
            title: self.title,
            subtitle: self.subtitle,
            badge: self.badge.unwrap_or(plugin.name).to_owned(),
            icon: self
                .icon
                .unwrap_or_else(|| IconSource::Symbol(plugin.icon.to_owned())),
            score,
            preview,
            actions,
            keywords,
        }
    }
}

pub(super) fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_TITLE_CHARS * 4));
    let mut count = 0;
    let mut pending_space = false;
    for ch in text.trim().chars() {
        if ch.is_whitespace() {
            pending_space = true;
            continue;
        }
        if count >= MAX_TITLE_CHARS {
            out.push('…');
            break;
        }
        if pending_space && !out.is_empty() {
            out.push(' ');
            count += 1;
        }
        pending_space = false;
        out.push(ch);
        count += 1;
    }
    out
}

fn bounded(text: &str) -> String {
    match text.char_indices().nth(MAX_PREVIEW_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}
