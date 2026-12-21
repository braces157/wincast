use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::RwLock;
use std::thread;
use std::time::SystemTime;

use anyhow::{Context, Result, anyhow};
use directories::BaseDirs;
use serde::{Deserialize, Serialize};

use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext, ResultItem,
    ViewMode,
};
use crate::providers::Provider;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_CAPTURED_OUTPUT_BYTES: usize = 256 * 1024;
const SUPPORTED_EXTS: &[&str] = &["ps1", "py", "js", "ts", "cmd", "bat", "exe"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScriptMode {
    Silent,
    Compact,
    FullOutput,
    Inline,
}

impl ScriptMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "silent" => Self::Silent,
            "fulloutput" => Self::FullOutput,
            "inline" => Self::Inline,
            _ => Self::Compact,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptArgument {
    #[serde(rename = "type", default = "default_arg_type")]
    pub arg_type: String,
    #[serde(default)]
    pub placeholder: String,
    #[serde(default)]
    pub optional: bool,
    #[serde(rename = "percentEncoded", default)]
    pub percent_encoded: bool,
}

fn default_arg_type() -> String {
    "text".into()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptCommand {
    pub id: String,
    pub path: PathBuf,
    pub title: String,
    pub mode: ScriptMode,
    pub package_name: Option<String>,
    pub description: Option<String>,
    pub schema_version: Option<String>,
    pub arguments: Vec<ScriptArgument>,
}

#[derive(Debug, Clone)]
struct ScriptCache {
    commands: Vec<ScriptCommand>,
    dir_mtimes: Vec<(PathBuf, Option<SystemTime>)>,
    file_mtimes: Vec<(PathBuf, Option<SystemTime>)>,
}

impl ScriptCache {
    fn capture(dirs: &[PathBuf], commands: &[ScriptCommand]) -> Self {
        Self {
            commands: commands.to_vec(),
            dir_mtimes: dirs
                .iter()
                .map(|dir| (dir.clone(), path_mtime(dir)))
                .collect(),
            file_mtimes: commands
                .iter()
                .map(|cmd| (cmd.path.clone(), path_mtime(&cmd.path)))
                .collect(),
        }
    }

    fn is_fresh(&self, dirs: &[PathBuf]) -> bool {
        if self.dir_mtimes.len() != dirs.len() {
            return false;
        }
        if self
            .dir_mtimes
            .iter()
            .any(|(dir, mtime)| path_mtime(dir) != *mtime)
        {
            return false;
        }
        self.file_mtimes
            .iter()
            .all(|(path, mtime)| path_mtime(path) == *mtime)
    }
}

fn path_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

pub struct ScriptCommandsProvider {
    dirs: Vec<PathBuf>,
    cache: RwLock<Option<ScriptCache>>,
}

impl Default for ScriptCommandsProvider {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl ScriptCommandsProvider {
    pub fn default_scripts_dir() -> PathBuf {
        BaseDirs::new()
            .map(|b| b.config_dir().join("Wincast").join("scripts"))
            .unwrap_or_else(|| PathBuf::from("scripts"))
    }

    pub fn new(extra_dirs: Vec<PathBuf>) -> Self {
        let mut dirs = vec![Self::default_scripts_dir()];
        dirs.extend(extra_dirs);
        Self {
            dirs,
            cache: RwLock::new(None),
        }
    }

    pub fn with_dirs(dirs: Vec<PathBuf>) -> Self {
        Self {
            dirs,
            cache: RwLock::new(None),
        }
    }

    pub fn reload(&self) {
        let scanned = scan_script_dirs(&self.dirs);
        let cache = ScriptCache::capture(&self.dirs, &scanned);
        if let Ok(mut guard) = self.cache.write() {
            *guard = Some(cache);
        }
    }

    fn load_scripts(&self) -> Vec<ScriptCommand> {
        if let Ok(guard) = self.cache.read()
            && let Some(cache) = guard.as_ref()
            && cache.is_fresh(&self.dirs)
        {
            return cache.commands.clone();
        }
        let scanned = scan_script_dirs(&self.dirs);
        let cache = ScriptCache::capture(&self.dirs, &scanned);
        if let Ok(mut guard) = self.cache.write() {
            *guard = Some(cache);
        }
        scanned
    }
}

impl Provider for ScriptCommandsProvider {
    fn id(&self) -> &'static str {
        "scripts"
    }
    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::Root)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if ctx.is_cancelled() {
            return Vec::new();
        }
        let raw = ctx.query.trim();
        let q = raw.to_lowercase();
        let mut out = Vec::new();
        for script in self.load_scripts() {
            let title_l = script.title.to_lowercase();
            let pkg_l = script.package_name.as_deref().unwrap_or("").to_lowercase();
            let desc_l = script.description.as_deref().unwrap_or("").to_lowercase();
            let (score, inline_arg) = if q.is_empty() {
                (120, None)
            } else if title_l == q {
                (950, None)
            } else if title_l.starts_with(&q) {
                (820, None)
            } else if title_l.contains(&q) || pkg_l.contains(&q) || desc_l.contains(&q) {
                (680, None)
            } else if let Some((end, _)) = raw.match_indices(' ').nth(title_l.matches(' ').count())
                && raw[..end].to_lowercase() == title_l
            {
                // Case folding can change UTF-8 length. Slice the original query
                // at its own word boundary, never at an offset in the folded text.
                (860, Some(raw[end..].trim().to_string()))
            } else {
                continue;
            };
            let id = match inline_arg {
                Some(arg) if !arg.is_empty() => format!("{}::arg={arg}", script.id),
                _ => script.id.clone(),
            };
            let subtitle = script
                .description
                .clone()
                .or_else(|| script.package_name.clone())
                .unwrap_or_else(|| script.path.to_string_lossy().into_owned());
            let keywords = script.package_name.into_iter().collect();
            out.push(ResultItem {
                id,
                provider_id: "scripts",
                title: script.title,
                subtitle,
                badge: "Script".into(),
                icon: IconSource::Symbol("script".into()),
                score,
                preview: PreviewContent::Text(script.path.to_string_lossy().into_owned()),
                actions: vec![
                    ActionItem::new("run", "Run Script", "Enter"),
                    ActionItem::new("copy_path", "Copy Script Path", "Ctrl+Shift+C"),
                ],
                keywords,
            });
        }
        out
    }

    fn execute(&self, item_id: &str, action_id: &str, _env: &ExecEnv) -> Result<ExecOutcome> {
        let (base_id, arg) = item_id
            .split_once("::arg=")
            .map_or((item_id, None), |(i, a)| (i, Some(a)));
        let script = self
            .load_scripts()
            .into_iter()
            .find(|s| s.id == base_id)
            .ok_or_else(|| anyhow!("script command not found: {base_id}"))?;
        if action_id == "copy_path" {
            crate::platform::paste::copy_text_to_clipboard(&script.path.to_string_lossy(), false)?;
            return Ok(ExecOutcome::Toast("Copied script path".into()));
        }
        let args: Vec<&str> = arg.into_iter().collect();
        execute_script_command(&script, &args)
    }
}

pub fn scan_script_dirs(dirs: &[PathBuf]) -> Vec<ScriptCommand> {
    let mut commands = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(ext) = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
            else {
                continue;
            };
            if !SUPPORTED_EXTS.contains(&ext.as_str()) {
                continue;
            }
            if let Some(cmd) = parse_script_file(&path, &ext) {
                commands.push(cmd);
            }
        }
    }
    commands.sort_by_key(|a| a.title.to_lowercase());
    commands
}

fn parse_script_file(path: &Path, ext: &str) -> Option<ScriptCommand> {
    if ext == "exe" {
        let title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Script")
            .to_string();
        return Some(ScriptCommand {
            id: format!("script:{}", path.display()),
            path: path.to_path_buf(),
            title,
            mode: ScriptMode::Silent,
            package_name: None,
            description: None,
            schema_version: None,
            arguments: Vec::new(),
        });
    }
    Some(parse_script_header(
        path,
        &std::fs::read_to_string(path).ok()?,
    ))
}

pub fn parse_script_header(path: &Path, content: &str) -> ScriptCommand {
    let fallback = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Script")
        .to_string();
    let (mut title, mut mode) = (None, ScriptMode::Compact);
    let (mut package_name, mut description, mut schema_version) = (None, None, None);
    let mut arguments: Vec<(usize, ScriptArgument)> = Vec::new();

    for line in content.lines().take(48) {
        let Some(rest) = strip_comment_prefix(line).and_then(|b| b.strip_prefix("@raycast."))
        else {
            continue;
        };
        let mut parts = rest.splitn(2, char::is_whitespace);
        let Some(key) = parts.next() else { continue };
        let val = parts.next().unwrap_or("").trim();
        if val.is_empty() {
            continue;
        }
        match key {
            "title" => title = Some(val.to_string()),
            "mode" => mode = ScriptMode::parse(val),
            "packageName" => package_name = Some(val.to_string()),
            "description" => description = Some(val.to_string()),
            "schemaVersion" => schema_version = Some(val.to_string()),
            k if k.starts_with("argument") => {
                if let Ok(idx) = k["argument".len()..].parse::<usize>()
                    && let Ok(arg) = serde_json::from_str::<ScriptArgument>(val)
                {
                    arguments.push((idx, arg));
                }
            }
            _ => {}
        }
    }
    arguments.sort_by_key(|(idx, _)| *idx);
    ScriptCommand {
        id: format!("script:{}", path.display()),
        path: path.to_path_buf(),
        title: title.unwrap_or(fallback),
        mode,
        package_name,
        description,
        schema_version,
        arguments: arguments.into_iter().map(|(_, a)| a).collect(),
    }
}

fn strip_comment_prefix(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if let Some(r) = t.strip_prefix('#') {
        return Some(r.trim_start());
    }
    if let Some(r) = t.strip_prefix("//") {
        return Some(r.trim_start());
    }
    if let Some(r) = t.strip_prefix("::") {
        return Some(r.trim_start());
    }
    if t.len() >= 4 && t[..3].eq_ignore_ascii_case("rem") && t.as_bytes()[3].is_ascii_whitespace() {
        return Some(t[3..].trim_start());
    }
    None
}

pub fn execute_script_command(script: &ScriptCommand, args: &[&str]) -> Result<ExecOutcome> {
    let mut cmd = build_command(&script.path, args);
    cmd.creation_flags(CREATE_NO_WINDOW);
    if let Some(parent) = script.path.parent() {
        cmd.current_dir(parent);
    }
    if script.mode == ScriptMode::Silent {
        cmd.spawn()
            .with_context(|| format!("spawn script {}", script.path.display()))?;
        return Ok(ExecOutcome::Hide);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .with_context(|| format!("run script {}", script.path.display()))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = thread::spawn(move || read_capped_output(stdout_pipe));
    let stderr_reader = thread::spawn(move || read_capped_output(stderr_pipe));
    let status = child
        .wait()
        .with_context(|| format!("wait for script {}", script.path.display()))?;
    let (stdout_bytes, stdout_truncated) =
        stdout_reader.join().unwrap_or_else(|_| (Vec::new(), false));
    let (stderr_bytes, stderr_truncated) =
        stderr_reader.join().unwrap_or_else(|_| (Vec::new(), false));
    let stdout = decode_capped_output(stdout_bytes, stdout_truncated);
    let stderr = decode_capped_output(stderr_bytes, stderr_truncated);
    let combined = match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (_, true) => stdout,
        (true, false) => stderr,
        (false, false) => format!("{stdout}\n{stderr}"),
    };
    Ok(map_mode_outcome(script.mode, &combined, status.success()))
}

fn read_capped_output<R: Read>(pipe: Option<R>) -> (Vec<u8>, bool) {
    let Some(mut reader) = pipe else {
        return (Vec::new(), false);
    };
    let mut out = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = MAX_CAPTURED_OUTPUT_BYTES.saturating_sub(out.len());
                if remaining >= n {
                    out.extend_from_slice(&buf[..n]);
                } else {
                    if remaining > 0 {
                        out.extend_from_slice(&buf[..remaining]);
                    }
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    (out, truncated)
}

fn decode_capped_output(bytes: Vec<u8>, truncated: bool) -> String {
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if truncated {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("… [output truncated]");
    }
    text
}

pub fn map_mode_outcome(mode: ScriptMode, output: &str, success: bool) -> ExecOutcome {
    match mode {
        ScriptMode::Silent => ExecOutcome::Hide,
        ScriptMode::Compact | ScriptMode::Inline => {
            let first = output
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or(if success { "Done" } else { "Script failed" });
            ExecOutcome::Toast(first.to_string())
        }
        ScriptMode::FullOutput => ExecOutcome::ShowPreview(PreviewContent::Code {
            language: "text".into(),
            content: output.to_string(),
        }),
    }
}

fn build_command(path: &Path, args: &[&str]) -> Command {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let mut cmd = match ext.as_str() {
        "ps1" => {
            let mut c = Command::new("powershell.exe");
            c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(path);
            c
        }
        "py" => {
            let mut c = Command::new("python.exe");
            c.arg(path);
            c
        }
        "js" | "ts" => {
            let mut c = Command::new("node.exe");
            c.arg(path);
            c
        }
        "cmd" | "bat" => {
            let mut c = Command::new("cmd.exe");
            c.arg("/C").arg(path);
            c
        }
        _ => Command::new(path),
    };
    cmd.args(args);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_argument_preserves_case() {
        let provider = ScriptCommandsProvider::with_dirs(vec![]);
        let mut script = parse_script_header(Path::new("case.ps1"), "");
        script.title = "İnvoke Tool".into();
        *provider.cache.write().unwrap() = Some(ScriptCache::capture(&[], &[script]));
        let query = "İNVOKE tool   MyFile.TXT AbCß";
        let results = provider.query(&QueryContext {
            raw_query: query.into(),
            query: query.into(),
            mode: ViewMode::Root,
            generation: 0,
            cancel_gen: Default::default(),
            prefs: Default::default(),
        });
        assert_eq!(results[0].id, "script:case.ps1::arg=MyFile.TXT AbCß");
    }

    #[test]
    fn parses_ps1_and_py_headers_with_arguments() {
        let ps1 = "# @raycast.schemaVersion 1\n# @raycast.title Flush DNS Cache\n# @raycast.mode compact\n# @raycast.packageName Networking\n# @raycast.description Flushes Windows DNS\n# @raycast.argument1 { \"type\": \"text\", \"placeholder\": \"Host\", \"optional\": true }\nipconfig /flushdns\n";
        let cmd = parse_script_header(Path::new("flush_dns.ps1"), ps1);
        assert_eq!(cmd.title, "Flush DNS Cache");
        assert_eq!(cmd.mode, ScriptMode::Compact);
        assert_eq!(cmd.package_name.as_deref(), Some("Networking"));
        assert_eq!(cmd.schema_version.as_deref(), Some("1"));
        assert_eq!(cmd.arguments.len(), 1);
        assert_eq!(cmd.arguments[0].placeholder, "Host");
        assert!(cmd.arguments[0].optional);

        let py = "#!/usr/bin/env python3\n# @raycast.title Format JSON\n# @raycast.mode fullOutput\nprint('{}')\n";
        let py_cmd = parse_script_header(Path::new("fmt.py"), py);
        assert_eq!(py_cmd.title, "Format JSON");
        assert_eq!(py_cmd.mode, ScriptMode::FullOutput);
    }

    #[test]
    fn parses_js_and_cmd_comment_prefixes() {
        let js = "// @raycast.schemaVersion 1\n// @raycast.title Open Sprint Board\n// @raycast.mode silent\n";
        let js_cmd = parse_script_header(Path::new("sprint.js"), js);
        assert_eq!(js_cmd.title, "Open Sprint Board");
        assert_eq!(js_cmd.mode, ScriptMode::Silent);

        let bat = "@echo off\nREM @raycast.title System Uptime\n:: @raycast.mode inline\n:: @raycast.packageName System\n";
        let bat_cmd = parse_script_header(Path::new("uptime.cmd"), bat);
        assert_eq!(bat_cmd.title, "System Uptime");
        assert_eq!(bat_cmd.mode, ScriptMode::Inline);
        assert_eq!(bat_cmd.package_name.as_deref(), Some("System"));
    }

    #[test]
    fn maps_script_modes_to_exec_outcomes() {
        assert!(matches!(
            map_mode_outcome(ScriptMode::Silent, "x", true),
            ExecOutcome::Hide
        ));
        assert!(
            matches!(map_mode_outcome(ScriptMode::Compact, "\n  First \nSecond", true), ExecOutcome::Toast(ref s) if s == "First")
        );
        assert!(
            matches!(map_mode_outcome(ScriptMode::FullOutput, "a\nb", true), ExecOutcome::ShowPreview(PreviewContent::Code { ref content, .. }) if content == "a\nb")
        );
    }
}
