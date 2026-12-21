pub fn format_relative_age(delta_secs: i64) -> String {
    let secs = delta_secs.max(0);
    if secs < 60 {
        "just now".into()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else if secs < 86_400 * 30 {
        format!("{}d ago", secs / 86_400)
    } else {
        format!("{}mo ago", secs / (86_400 * 30))
    }
}

pub fn format_value_with_commas(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((head, tail)) = trimmed.split_once(' ') {
        let formatted_head = format_number_commas(head);
        if formatted_head != head {
            return format!("{formatted_head} {tail}");
        }
    }
    format_number_commas(trimmed)
}

pub fn format_number_commas(raw: &str) -> String {
    let s = raw.trim();
    let (sign, rest) = if let Some(r) = s.strip_prefix('-') {
        ("-", r)
    } else {
        ("", s)
    };
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return s.to_string();
    }
    if int_part.len() <= 3 {
        return s.to_string();
    }
    let mut grouped = String::with_capacity(int_part.len() + int_part.len() / 3);
    for (i, ch) in int_part.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let int_fmt: String = grouped.chars().rev().collect();
    match frac_part {
        Some(f) => format!("{sign}{int_fmt}.{f}"),
        None => format!("{sign}{int_fmt}"),
    }
}

pub fn parse_ai_markdown_blocks(input: &str) -> Vec<(String, bool)> {
    let mut blocks: Vec<(String, bool)> = Vec::new();
    let mut in_code = false;
    let mut buf = String::new();

    let push_buf = |blocks: &mut Vec<(String, bool)>, buf: &mut String, is_code: bool| {
        if is_code {
            let trimmed = buf.trim_matches(['\r', '\n']);
            if !trimmed.is_empty() {
                blocks.push((trimmed.to_string(), true));
            }
        } else {
            let trimmed = buf.trim();
            if !trimmed.is_empty() {
                blocks.push((trimmed.to_string(), false));
            }
        }
        buf.clear();
    };

    for line in input.lines() {
        if line.trim_start().starts_with("```") {
            push_buf(&mut blocks, &mut buf, in_code);
            in_code = !in_code;
            continue;
        }
        if !buf.is_empty() {
            buf.push('\n');
        }
        buf.push_str(line);
    }
    push_buf(&mut blocks, &mut buf, in_code);
    blocks
}

pub(super) fn format_count_compact(n: u64) -> String {
    format_number_commas(&n.to_string())
}
