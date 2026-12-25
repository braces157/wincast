//! JSON formatting and table conversion.

use super::{Ask, Row};
use serde::de::IgnoredAny;

pub(super) fn json_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    match serde_json::from_str::<IgnoredAny>(&text) {
        Ok(_) => {
            let pretty = reindent(&text, Some("  "));
            let compact = reindent(&text, None);
            let saved = text.len().saturating_sub(compact.len());
            out.push(
                Row::copy("Formatted JSON", "Two-space indent", &pretty)
                    .code(&pretty)
                    .meta("Lines", pretty.lines().count().to_string())
                    .meta("Size", format!("{} bytes", pretty.len())),
            );
            out.push(
                Row::copy("Minified JSON", format!("{saved} bytes smaller"), &compact)
                    .code(&compact)
                    .meta("Size", format!("{} bytes", compact.len())),
            );
            let quoted = serde_json::to_string(&compact).unwrap_or_default();
            out.push(
                Row::copy("JSON as a String", "Escaped for source code", &quoted).code(&quoted),
            );
        }
        Err(err) => {
            let line = text
                .lines()
                .nth(err.line().saturating_sub(1))
                .unwrap_or_default();
            out.push(
                Row::hint(
                    format!(
                        "Invalid JSON at line {}, column {}",
                        err.line(),
                        err.column()
                    ),
                    err.to_string(),
                    "json ",
                )
                .code(line),
            );
        }
    }
}

pub(super) fn table_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let Some(table) = parse_table(&text) else {
        out.push(Row::hint(
            "Copy a table first",
            "Works with cells copied from Excel, CSV text or a JSON list of objects",
            "table",
        ));
        return;
    };
    let size = format!(
        "{} columns, {} rows",
        table[0].len(),
        table.len().saturating_sub(1)
    );
    for (title, value) in [
        ("Markdown Table", to_markdown(&table)),
        ("JSON Objects", to_json(&table)),
        ("CSV", to_separated(&table, ',')),
        ("Tab-Separated (Excel)", to_separated(&table, '\t')),
    ] {
        out.push(Row::copy(title, &size, &value).code(&value));
    }
}

pub(super) fn pretty(text: &str) -> Option<String> {
    serde_json::from_str::<IgnoredAny>(text).ok()?;
    Some(reindent(text, Some("  ")))
}

/// Rewrites only the whitespace of valid JSON, so key order and number spelling survive.
fn reindent(text: &str, indent: Option<&str>) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut depth = 0usize;
    let mut chars = text.chars().peekable();
    let new_line = |out: &mut String, depth: usize| {
        if let Some(indent) = indent {
            out.push('\n');
            for _ in 0..depth {
                out.push_str(indent);
            }
        }
    };
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                out.push('"');
                while let Some(inner) = chars.next() {
                    out.push(inner);
                    match inner {
                        '\\' => out.extend(chars.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '{' | '[' => {
                out.push(ch);
                while chars.next_if(|c| c.is_whitespace()).is_some() {}
                if let Some(close) = chars.next_if(|c| matches!(c, '}' | ']')) {
                    out.push(close);
                } else {
                    depth += 1;
                    new_line(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                new_line(&mut out, depth);
                out.push(ch);
            }
            ',' => {
                out.push(',');
                new_line(&mut out, depth);
            }
            ':' => {
                out.push(':');
                if indent.is_some() {
                    out.push(' ');
                }
            }
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    out
}

type Table = Vec<Vec<String>>;

fn parse_table(text: &str) -> Option<Table> {
    let table = if text.trim_start().starts_with('[') {
        json_table(text)?
    } else {
        let first = text.lines().next()?;
        let separator = ['\t', ';', ',']
            .into_iter()
            .find(|separator| first.contains(*separator))?;
        parse_separated(text, separator)
    };
    let columns = table.first()?.len();
    (columns > 1 || table.len() > 1).then_some(table)
}

fn json_table(text: &str) -> Option<Table> {
    let rows: Vec<serde_json::Map<String, serde_json::Value>> = serde_json::from_str(text).ok()?;
    let mut columns: Vec<String> = Vec::new();
    for row in &rows {
        for key in row.keys() {
            if !columns.contains(key) {
                columns.push(key.clone());
            }
        }
    }
    if columns.is_empty() {
        return None;
    }
    let cell = |value: Option<&serde_json::Value>| match value {
        None | Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    };
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|row| columns.iter().map(|key| cell(row.get(key))).collect())
        .collect();
    Some(std::iter::once(columns).chain(body).collect())
}

fn parse_separated(text: &str, separator: char) -> Table {
    let mut table = Vec::new();
    let mut row = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if quoted => {
                if chars.next_if_eq(&'"').is_some() {
                    cell.push('"');
                } else {
                    quoted = false;
                }
            }
            '"' if cell.is_empty() => quoted = true,
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell));
                table.push(std::mem::take(&mut row));
            }
            c if c == separator && !quoted => row.push(std::mem::take(&mut cell)),
            c => cell.push(c),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        table.push(row);
    }
    let columns = table.iter().map(Vec::len).max().unwrap_or(0);
    for row in &mut table {
        row.resize(columns, String::new());
    }
    table
}

fn to_markdown(table: &Table) -> String {
    let clean = |cell: &String| cell.replace('|', "\\|").replace('\n', "<br>");
    let columns = table[0].len();
    let widths: Vec<usize> = (0..columns)
        .map(|column| {
            table
                .iter()
                .map(|row| clean(&row[column]).chars().count())
                .max()
                .unwrap_or(0)
                .max(3)
        })
        .collect();
    let line = |row: &Vec<String>| {
        let cells: Vec<String> = row
            .iter()
            .zip(&widths)
            .map(|(cell, width)| {
                let cell = clean(cell);
                let gap = width - cell.chars().count();
                format!("{cell}{}", " ".repeat(gap))
            })
            .collect();
        format!("| {} |", cells.join(" | "))
    };
    let rule: Vec<String> = widths.iter().map(|width| "-".repeat(*width)).collect();
    let mut lines = vec![line(&table[0]), format!("| {} |", rule.join(" | "))];
    lines.extend(table[1..].iter().map(line));
    lines.join("\n")
}

fn to_json(table: &Table) -> String {
    let quote = |text: &str| serde_json::to_string(text).unwrap_or_default();
    let objects: Vec<String> = table[1..]
        .iter()
        .map(|row| {
            let fields: Vec<String> = table[0]
                .iter()
                .zip(row)
                .map(|(key, cell)| {
                    let literal = cell == "true"
                        || cell == "false"
                        || (serde_json::from_str::<serde_json::Number>(cell).is_ok());
                    let value = if literal { cell.clone() } else { quote(cell) };
                    format!("    {}: {value}", quote(key))
                })
                .collect();
            format!("  {{\n{}\n  }}", fields.join(",\n"))
        })
        .collect();
    format!("[\n{}\n]", objects.join(",\n"))
}

fn to_separated(table: &Table, separator: char) -> String {
    let cell = |text: &String| {
        if text.contains([separator, '"', '\n']) {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            text.clone()
        }
    };
    table
        .iter()
        .map(|row| {
            row.iter()
                .map(cell)
                .collect::<Vec<_>>()
                .join(&separator.to_string())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_keeps_key_order_numbers_and_strings() {
        let source = r#"{"b":1.0,"a":[1,2,{}],"s":"x: [1, \"2\"]","e":[]}"#;
        let formatted = pretty(source).unwrap();
        assert_eq!(
            formatted,
            "{\n  \"b\": 1.0,\n  \"a\": [\n    1,\n    2,\n    {}\n  ],\n  \"s\": \"x: [1, \\\"2\\\"]\",\n  \"e\": []\n}"
        );
        assert_eq!(reindent(&formatted, None), source);
        assert_eq!(pretty("{oops}"), None);
    }

    #[test]
    fn tables_convert_between_formats() {
        let csv = "name,age\n\"Lee, Ann\",41\nBo,7";
        let table = parse_table(csv).unwrap();
        assert_eq!(table[1], ["Lee, Ann", "41"]);
        assert_eq!(to_separated(&table, ','), csv);
        assert_eq!(
            to_markdown(&table),
            "| name     | age |\n| -------- | --- |\n| Lee, Ann | 41  |\n| Bo       | 7   |"
        );
        let json = to_json(&table);
        let rows: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(rows[0]["age"], 41);
        assert_eq!(rows[1]["name"], "Bo");
        assert_eq!(json_table(&json).unwrap().len(), 3);
        assert!(parse_table("just a sentence").is_none());
    }

    #[test]
    fn quoted_cells_may_hold_quotes_and_line_breaks() {
        let table = parse_separated("a\tb\n\"x\ny\"\t\"say \"\"hi\"\"\"\n", '\t');
        assert_eq!(table[1], ["x\ny", "say \"hi\""]);
        assert_eq!(table.len(), 2);
    }
}
