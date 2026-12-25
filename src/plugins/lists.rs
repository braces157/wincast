//! To-dos and notes, stored in the same local database as snippets.

use anyhow::{Result, anyhow};

use super::datetime::ago;
use super::provider::words_match;
use super::{Ask, PLUGINS, Row, Run, index_of, lock};
use crate::core::now_epoch_secs;
use crate::core::storage::PluginEntry;
use crate::core::types::ExecOutcome;

const TODO: &str = "todo";
const NOTE: &str = "notes";

fn entries(ask: &Ask, plugin: &str) -> Vec<PluginEntry> {
    let mut entries = lock(ask.storage)
        .list_plugin_entries(plugin)
        .unwrap_or_default();
    entries.retain(|entry| words_match(ask.text, &entry.body, ""));
    entries
}

pub(super) fn todo_rows(ask: &Ask, out: &mut Vec<Row>) {
    let entries = entries(ask, TODO);
    if !ask.text.is_empty() {
        out.push(
            Row::call(
                format!("Add “{}”", ask.text),
                "New to-do",
                "add_todo",
                "Add To-Do",
                ask.text,
            )
            .icon("add"),
        );
    } else if entries.is_empty() {
        out.push(Row::hint(
            "Nothing to do",
            "Type todo and some text to add a line",
            "todo ",
        ));
    }
    let now = now_epoch_secs();
    for entry in entries {
        let (symbol, label) = if entry.done {
            ("todo", "Mark as Not Done")
        } else {
            ("todo_open", "Mark as Done")
        };
        out.push(
            Row::call(
                &entry.body,
                format!("Added {}", ago(entry.created_at, now)),
                "toggle_todo",
                label,
                entry.id.to_string(),
            )
            .icon(symbol)
            .text(&entry.body)
            .action("copy_todo", "Copy Text", "Ctrl+Shift+C")
            .destructive("delete_todo", "Delete", "Ctrl+Del")
            .destructive("clear_done", "Delete All Completed", ""),
        );
    }
}

pub(super) fn note_rows(ask: &Ask, out: &mut Vec<Row>) {
    let entries = entries(ask, NOTE);
    if !ask.text.is_empty() {
        out.push(Row::call(
            format!("Save “{}”", ask.text),
            "New note",
            "add_note",
            "Save Note",
            ask.text,
        ));
    } else if entries.is_empty() {
        out.push(Row::hint(
            "No notes yet",
            "Type note and some text to save it",
            "note ",
        ));
    }
    let now = now_epoch_secs();
    for entry in entries {
        out.push(
            Row::call(
                super::row::one_line(&entry.body),
                format!("Saved {}", ago(entry.created_at, now)),
                "copy_note",
                "Copy",
                entry.id.to_string(),
            )
            .text(&entry.body)
            .action("paste_note", "Paste into Active App", "Ctrl+Enter")
            .destructive("delete_note", "Delete", "Ctrl+Del"),
        );
    }
}

/// Shows the whole list again, with the search text cleared.
fn show_list(plugin: &str) -> Result<ExecOutcome> {
    let index = index_of(plugin).ok_or_else(|| anyhow!("{plugin} is not registered"))?;
    Ok(ExecOutcome::SwitchModeWithQuery(
        PLUGINS[index].mode(),
        String::new(),
    ))
}

pub(super) fn run(run: &Run) -> Result<ExecOutcome> {
    let storage = lock(&run.env.storage);
    let plugin = if run.action.ends_with("_note") {
        NOTE
    } else {
        TODO
    };
    let id = || {
        run.payload
            .parse::<i64>()
            .map_err(|_| anyhow!("Unknown entry"))
    };
    let body = || -> Result<String> {
        let id = id()?;
        storage
            .list_plugin_entries(plugin)?
            .into_iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.body)
            .ok_or_else(|| anyhow!("That entry was deleted"))
    };
    match run.action {
        "add_todo" | "add_note" => {
            storage.add_plugin_entry(plugin, run.payload.trim(), now_epoch_secs())?;
            show_list(plugin)
        }
        "toggle_todo" => {
            storage.toggle_plugin_entry(plugin, id()?)?;
            Ok(ExecOutcome::RefreshResults)
        }
        "delete_todo" | "delete_note" => {
            storage.delete_plugin_entry(plugin, id()?)?;
            Ok(ExecOutcome::RefreshAndToast("Deleted".into()))
        }
        "clear_done" => {
            let count = storage.delete_done_plugin_entries(plugin)?;
            Ok(ExecOutcome::RefreshAndToast(format!(
                "Deleted {count} completed"
            )))
        }
        "copy_todo" | "copy_note" => Ok(ExecOutcome::CopyAndToast {
            text: body()?,
            toast: "Copied".into(),
        }),
        "paste_note" => Ok(ExecOutcome::PasteText(body()?)),
        other => Err(anyhow!("Unknown action {other}")),
    }
}
