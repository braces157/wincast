use std::sync::Arc;

pub const MAX_SMART_PASTE_SOURCE_BYTES: usize = 256 * 1024;

pub(super) fn clip_utf8_prefix(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

#[derive(Clone)]
pub(super) enum SourceSnapshot {
    Empty,
    Oversized { prefix: Arc<str> },
    Ready { text: Arc<str> },
}

impl SourceSnapshot {
    pub(super) fn capture(raw: &str) -> Self {
        let (text, truncated) = clip_utf8_prefix(raw.trim(), MAX_SMART_PASTE_SOURCE_BYTES);
        if truncated {
            Self::Oversized {
                prefix: text.into(),
            }
        } else if text.is_empty() {
            Self::Empty
        } else {
            Self::Ready { text: text.into() }
        }
    }

    pub(super) fn preview_source(&self) -> &str {
        match self {
            Self::Empty => "",
            Self::Oversized { prefix } => prefix,
            Self::Ready { text } => text,
        }
    }
}
