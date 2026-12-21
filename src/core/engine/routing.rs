use super::{RouteDecision, SearchEngine, ViewMode};

impl SearchEngine {
    pub fn detect_prefix_switch(raw_query: &str) -> Option<(ViewMode, String)> {
        let trimmed = raw_query.trim_start();
        if let Some(rest) =
            strip_ascii_prefix_ci(trimmed, "f ").or_else(|| trimmed.strip_prefix('\''))
        {
            return Some((ViewMode::Files, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "cb ") {
            return Some((ViewMode::Clipboard, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "ai ") {
            return Some((ViewMode::AiChat, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "sn ") {
            return Some((ViewMode::Snippets, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "ql ") {
            return Some((ViewMode::Quicklinks, rest.trim().to_string()));
        }
        if let Some(rest) =
            strip_ascii_prefix_ci(trimmed, "wm ").or_else(|| strip_ascii_prefix_ci(trimmed, "w "))
        {
            return Some((ViewMode::WindowManager, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "kill ") {
            return Some((ViewMode::KillProcess, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "kp ") {
            return Some((ViewMode::KillProcess, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "sp ") {
            return Some((ViewMode::SmartPaste, rest.trim().to_string()));
        }
        None
    }

    pub fn route_query(&self, raw_query: &str, current_mode: &ViewMode) -> (ViewMode, String) {
        if !current_mode.is_root() {
            return (current_mode.clone(), raw_query.trim().to_string());
        }
        if let Some(switched) = Self::detect_prefix_switch(raw_query) {
            return switched;
        }
        (ViewMode::Root, raw_query.trim().to_string())
    }

    pub(super) fn route_decision(&self, raw_query: &str, current_mode: &ViewMode) -> RouteDecision {
        let (mode, effective_query) = self.route_query(raw_query, current_mode);
        RouteDecision {
            mode,
            effective_query,
        }
    }
}

pub(super) fn strip_ascii_prefix_ci<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    let head = input.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &input[prefix.len()..])
}

pub(super) fn is_provider_disabled(
    provider_id: &str,
    disabled: &std::collections::HashSet<String>,
) -> bool {
    match provider_id {
        "system_commands" => false,
        "quicklinks" => disabled.contains("quicklinks") && disabled.contains("snippets"),
        other => disabled.contains(other),
    }
}

pub(super) fn strip_file_operator_tokens(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    for tok in query.split_whitespace() {
        if tok.starts_with('!')
            || strip_ascii_prefix_ci(tok, "ext:").is_some()
            || strip_ascii_prefix_ci(tok, "type:").is_some()
            || ["folder:", "folders:", "dir:", "file:", "files:"]
                .iter()
                .any(|op| tok.eq_ignore_ascii_case(op))
        {
            continue;
        }
        if let Some(rest) = strip_ascii_prefix_ci(tok, "folder:")
            .or_else(|| strip_ascii_prefix_ci(tok, "dir:"))
            .or_else(|| strip_ascii_prefix_ci(tok, "file:"))
        {
            if rest.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&rest.to_lowercase());
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(tok);
    }
    out
}
