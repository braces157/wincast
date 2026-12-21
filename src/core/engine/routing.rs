use super::{SearchEngine, ViewMode};

impl SearchEngine {
    pub fn detect_prefix_switch(raw_query: &str) -> Option<(ViewMode, String)> {
        const PREFIXES: &[(&str, ViewMode)] = &[
            ("f ", ViewMode::Files),
            ("'", ViewMode::Files),
            ("cb ", ViewMode::Clipboard),
            ("ai ", ViewMode::AiChat),
            ("sn ", ViewMode::Snippets),
            ("ql ", ViewMode::Quicklinks),
            ("wm ", ViewMode::WindowManager),
            ("w ", ViewMode::WindowManager),
            ("kill ", ViewMode::KillProcess),
            ("kp ", ViewMode::KillProcess),
            ("sp ", ViewMode::SmartPaste),
        ];
        let trimmed = raw_query.trim_start();
        for (prefix, mode) in PREFIXES {
            if let Some(rest) = strip_ascii_prefix_ci(trimmed, prefix) {
                return Some((mode.clone(), rest.trim().to_owned()));
            }
        }
        None
    }

    pub fn route_query(&self, raw_query: &str, current_mode: &ViewMode) -> (ViewMode, String) {
        if current_mode.is_root()
            && let Some(switched) = Self::detect_prefix_switch(raw_query)
        {
            return switched;
        }
        (current_mode.clone(), raw_query.trim().to_owned())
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
