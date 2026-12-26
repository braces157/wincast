//! Known folders, recent files, editor projects, SSH hosts, WSL and games.
//!
//! Lists come from files other programs already keep. They are read when a plugin is first
//! asked and dropped when the launcher closes.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::{Result, anyhow};
use serde_json::Value;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW,
};
use windows::core::{HSTRING, PWSTR, w};

use super::datetime::ago;
use super::provider::words_match;
use super::{Ask, Row, Run, lock};
use crate::core::now_epoch_secs;
use crate::core::types::ExecOutcome;
use crate::platform::launch::{LaunchOptions, find_executable_on_path, shell_execute_on_monitor};

/// A listed place, from any source.
struct Place {
    title: String,
    note: String,
    /// What the plugin's `run` or the shell opens.
    target: String,
}

#[derive(Default)]
struct Cache {
    recent: Option<Vec<Place>>,
    projects: Option<Vec<Place>>,
    games: Option<Vec<Place>>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    recent: None,
    projects: None,
    games: None,
});

pub(super) fn release_cache() {
    *lock(&CACHE) = Cache::default();
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from)
}

// ---- Known folders ----

/// Key, title, shell name, extra words.
const FOLDERS: [(&str, &str, &str, &str); 24] = [
    ("downloads", "Downloads", "shell:Downloads", "folder"),
    ("documents", "Documents", "shell:Personal", "folder my"),
    ("desktop", "Desktop Folder", "shell:Desktop", ""),
    (
        "pictures",
        "Pictures",
        "shell:My Pictures",
        "folder photos images",
    ),
    (
        "screenshots",
        "Screenshots",
        "shell:Screenshots",
        "folder pictures captures",
    ),
    ("music", "Music", "shell:My Music", "folder"),
    ("videos", "Videos", "shell:My Video", "folder movies"),
    ("home", "Home Folder", "shell:Profile", "user profile"),
    (
        "recycle-bin",
        "Recycle Bin",
        "shell:RecycleBinFolder",
        "trash deleted folder",
    ),
    (
        "this-pc",
        "This PC",
        "shell:MyComputerFolder",
        "drives computer",
    ),
    (
        "apps",
        "All Apps Folder",
        "shell:AppsFolder",
        "installed programs",
    ),
    (
        "startup",
        "Startup Folder",
        "shell:Startup",
        "autostart login",
    ),
    (
        "startup-all",
        "Startup Folder for All Users",
        "shell:Common Startup",
        "autostart",
    ),
    (
        "start-menu",
        "Start Menu Folder",
        "shell:Programs",
        "shortcuts programs",
    ),
    ("send-to", "Send To Folder", "shell:SendTo", "context menu"),
    ("roaming", "AppData Roaming", "shell:AppData", "folder"),
    ("local", "AppData Local", "shell:Local AppData", "folder"),
    (
        "program-data",
        "ProgramData",
        "shell:Common AppData",
        "folder",
    ),
    (
        "program-files",
        "Program Files",
        "shell:ProgramFiles",
        "folder",
    ),
    (
        "program-files-x86",
        "Program Files (x86)",
        "shell:ProgramFilesX86",
        "folder",
    ),
    ("windows", "Windows Folder", "shell:Windows", ""),
    ("system32", "System32", "shell:System", "folder windows"),
    ("fonts", "Fonts Folder", "shell:Fonts", "typeface"),
    ("temp", "Temporary Files", "%TEMP%", "temp folder tmp"),
];

fn folder_row((_, title, target, _): (&str, &str, &str, &str)) -> Row {
    if target == "%TEMP%" {
        let temp = std::env::temp_dir();
        return Row::open(title, "Open in File Explorer", temp.to_string_lossy()).badge("Folder");
    }
    Row::open(title, "Open in File Explorer", target).badge("Folder")
}

fn hosts_row() -> Row {
    Row::call(
        "Edit Hosts File",
        "Opens in Notepad as administrator",
        "edit_hosts",
        "Edit",
        "",
    )
}

const HOSTS_WORDS: &str = "etc dns block notepad";

pub(super) fn folder_entry(key: &str) -> Option<Row> {
    if key == "hosts" {
        return Some(hosts_row().entry(key, HOSTS_WORDS));
    }
    let folder = FOLDERS.into_iter().find(|folder| folder.0 == key)?;
    Some(folder_row(folder).entry(key, folder.3))
}

pub(super) fn folder_rows(ask: &Ask, out: &mut Vec<Row>) {
    out.extend(
        FOLDERS
            .into_iter()
            .filter(|folder| words_match(ask.text, folder.1, folder.3))
            .map(folder_row),
    );
    if words_match(ask.text, "Edit Hosts File", HOSTS_WORDS) {
        out.push(hosts_row());
    }
}

pub(super) fn folder_root(ask: &Ask, out: &mut Vec<Row>) {
    const MIN_LETTERS: usize = 3;
    if ask.text.len() < MIN_LETTERS {
        return;
    }
    for (key, title, _, more) in FOLDERS {
        if words_match(ask.text, title, more) {
            out.extend(folder_entry(key));
        }
    }
    if words_match(ask.text, "Edit Hosts File", HOSTS_WORDS) {
        out.extend(folder_entry("hosts"));
    }
}

// ---- Recent files ----

fn load_recent() -> Vec<Place> {
    const MAX_FILES: usize = 200;
    let Some(entries) = env_path("APPDATA")
        .map(|path| path.join(r"Microsoft\Windows\Recent"))
        .and_then(|path| std::fs::read_dir(path).ok())
    else {
        return Vec::new();
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|kind| kind == "lnk"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    files.sort_unstable_by_key(|(time, _)| std::cmp::Reverse(*time));
    files.truncate(MAX_FILES);
    let now = now_epoch_secs();
    files
        .into_iter()
        .filter_map(|(time, path)| {
            let used = time.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs() as i64;
            Some(Place {
                title: path.file_stem()?.to_string_lossy().into_owned(),
                note: format!("Opened {}", ago(used, now)),
                target: path.to_string_lossy().into_owned(),
            })
        })
        .collect()
}

pub(super) fn recent_rows(ask: &Ask, out: &mut Vec<Row>) {
    let mut cache = lock(&CACHE);
    for place in cache.recent.get_or_insert_with(load_recent) {
        if words_match(ask.text, &place.title, "") {
            out.push(Row::open(&place.title, &place.note, &place.target));
        }
    }
}

// ---- Editor projects ----

/// Data folder, install folder and program name of each VS Code relative.
const EDITORS: [(&str, &str, &str); 5] = [
    ("Code", "Microsoft VS Code", "Code.exe"),
    (
        "Code - Insiders",
        "Microsoft VS Code Insiders",
        "Code - Insiders.exe",
    ),
    ("Cursor", "cursor", "Cursor.exe"),
    ("VSCodium", "VSCodium", "VSCodium.exe"),
    ("Windsurf", "Windsurf", "Windsurf.exe"),
];

fn percent_decode(text: &str) -> String {
    super::encode::decode_url(text).unwrap_or_else(|| text.to_owned())
}

/// `file:///d%3A/work/app` as `D:\work\app`.
fn uri_to_path(uri: &str) -> Option<String> {
    let path = percent_decode(uri.strip_prefix("file:///")?).replace('/', "\\");
    let mut letters = path.chars();
    let drive = letters.next()?.to_ascii_uppercase();
    Some(format!("{drive}{}", letters.as_str()))
}

fn read_projects(list: &str, editor: usize, found: &mut Vec<Place>) {
    let Ok(list) = serde_json::from_str::<Value>(list) else {
        return;
    };
    for entry in list["entries"].as_array().into_iter().flatten() {
        let (flag, uri) = if let Some(uri) = entry["folderUri"].as_str() {
            ("--folder-uri", uri)
        } else if let Some(uri) = entry["workspace"]["configPath"].as_str() {
            ("--file-uri", uri)
        } else {
            continue;
        };
        // The URI goes onto a command line, so anything that could end the quotes is refused.
        if uri.contains(['"', '\\']) || uri.chars().any(char::is_control) {
            continue;
        }
        let place = uri_to_path(uri).unwrap_or_else(|| percent_decode(uri));
        let name = place.rsplit(['\\', '/']).find(|part| !part.is_empty());
        found.push(Place {
            title: name
                .unwrap_or(&place)
                .trim_end_matches(".code-workspace")
                .to_owned(),
            note: format!("{} · {place}", EDITORS[editor].0),
            target: format!("{editor} {flag} {uri}"),
        });
    }
}

fn load_projects() -> Vec<Place> {
    use rusqlite::{Connection, OpenFlags, OptionalExtension};
    let mut found = Vec::new();
    let Some(roaming) = env_path("APPDATA") else {
        return found;
    };
    for (editor, (folder, ..)) in EDITORS.into_iter().enumerate() {
        let file = roaming.join(folder).join(r"User\globalStorage\state.vscdb");
        if !file.is_file() {
            continue;
        }
        let list = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY).and_then(
            |connection| {
                connection
                    .query_row(
                        "SELECT value FROM ItemTable WHERE key = 'history.recentlyOpenedPathsList'",
                        [],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()
            },
        );
        if let Ok(Some(list)) = list {
            read_projects(&list, editor, &mut found);
        }
    }
    found
}

fn editor_exe(index: usize) -> Option<PathBuf> {
    let (_, folder, program) = *EDITORS.get(index)?;
    ["LOCALAPPDATA", "ProgramFiles"]
        .into_iter()
        .filter_map(env_path)
        .flat_map(|root| [root.join("Programs").join(folder), root.join(folder)])
        .map(|folder| folder.join(program))
        .find(|path| path.is_file())
        .or_else(|| {
            // A custom install puts `bin\code.cmd` on PATH, one level below the program.
            let command = format!("{}.cmd", program.trim_end_matches(".exe").to_lowercase());
            let script = find_executable_on_path(&command)?;
            let path = script.parent()?.parent()?.join(program);
            path.is_file().then_some(path)
        })
}

pub(super) fn project_rows(ask: &Ask, out: &mut Vec<Row>) {
    let mut cache = lock(&CACHE);
    let projects = cache.projects.get_or_insert_with(load_projects);
    for place in projects.iter() {
        if words_match(ask.text, &place.title, &place.note) {
            out.push(Row::call(
                &place.title,
                &place.note,
                "open_project",
                "Open Project",
                &place.target,
            ));
        }
    }
    if projects.is_empty() {
        out.push(Row::hint(
            "No recent projects",
            "Reads VS Code, Cursor, VSCodium and Windsurf",
            "proj ",
        ));
    }
}

// ---- SSH ----

/// Host names of an SSH config. Patterns such as `*` are rules, not hosts.
fn ssh_hosts(config: &str) -> Vec<(String, String)> {
    let mut hosts: Vec<(String, String)> = Vec::new();
    let mut current = 0;
    for line in config.lines() {
        let line = line.trim();
        let (key, value) = line
            .split_once(|c: char| c.is_whitespace() || c == '=')
            .map_or((line, ""), |(key, value)| {
                (key, value.trim_matches([' ', '=', '\t', '"']))
            });
        if key.eq_ignore_ascii_case("host") {
            current = hosts.len();
            hosts.extend(
                value
                    .split_whitespace()
                    .filter(|name| is_host_name(name))
                    .map(|name| (name.to_owned(), String::new())),
            );
        } else if key.eq_ignore_ascii_case("hostname") {
            hosts[current..]
                .iter_mut()
                .for_each(|(_, address)| value.clone_into(address));
        }
    }
    hosts
}

/// Safe to pass as one argument, and never read as an option.
fn is_host_name(name: &str) -> bool {
    !name.starts_with('-')
        && !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '@' | ':'))
}

pub(super) fn ssh_rows(ask: &Ask, out: &mut Vec<Row>) {
    let config = env_path("USERPROFILE")
        .map(|home| home.join(r".ssh\config"))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();
    let row = |name: &str, note: String| {
        Row::call(
            format!("Connect to {name}"),
            note,
            "ssh",
            "Open Terminal",
            name,
        )
    };
    let mut exact = false;
    for (name, address) in ssh_hosts(&config) {
        if words_match(ask.text, &name, &address) || name == ask.text {
            exact |= name == ask.text;
            let note = if address.is_empty() {
                "From your SSH config".into()
            } else {
                address
            };
            out.push(row(&name, note));
        }
    }
    if !exact && is_host_name(ask.text) {
        out.push(row(ask.text, "SSH".into()));
    }
}

// ---- WSL ----

fn wsl_distributions() -> Vec<String> {
    let root = w!(r"Software\Microsoft\Windows\CurrentVersion\Lxss");
    let mut key = HKEY::default();
    let mut found = Vec::new();
    // SAFETY: The key is closed below, and every buffer is passed with its exact size.
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, root, None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return found;
        }
        for index in 0.. {
            let mut name = [0u16; 64];
            let mut length = name.len() as u32;
            let name_out = Some(PWSTR(name.as_mut_ptr()));
            if RegEnumKeyExW(key, index, name_out, &mut length, None, None, None, None)
                != ERROR_SUCCESS
            {
                break;
            }
            let child = HSTRING::from_wide(&name[..length as usize]);
            let mut value = [0u16; 128];
            let mut bytes = size_of_val(&value) as u32;
            let status = RegGetValueW(
                key,
                &child,
                w!("DistributionName"),
                RRF_RT_REG_SZ,
                None,
                Some(value.as_mut_ptr().cast()),
                Some(&mut bytes),
            );
            if status == ERROR_SUCCESS {
                let end = value.iter().position(|unit| *unit == 0).unwrap_or(0);
                found.push(String::from_utf16_lossy(&value[..end]));
            }
        }
        let _ = RegCloseKey(key);
    }
    found.retain(|name| is_host_name(name));
    found
}

pub(super) fn wsl_rows(ask: &Ask, out: &mut Vec<Row>) {
    for name in wsl_distributions() {
        if words_match(ask.text, &name, "") {
            out.push(
                Row::call(&name, "Linux on Windows", "wsl", "Open Terminal", &name).action(
                    "wsl_files",
                    "Browse Files",
                    "Ctrl+Shift+O",
                ),
            );
        }
    }
    if out.is_empty() && ask.text.is_empty() {
        out.push(Row::hint(
            "No Linux distribution is installed",
            "Run wsl --install in a terminal to add one",
            "wsl",
        ));
    }
}

// ---- Games ----

/// The quoted value that follows `"key"` on a line of a Valve data file.
fn vdf_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let mut parts = line
        .trim()
        .split('"')
        .filter(|part| !part.trim().is_empty());
    let name = parts.next()?;
    let value = parts.next()?;
    name.eq_ignore_ascii_case(key).then_some(value)
}

fn steam_folder() -> Option<PathBuf> {
    let mut value = [0u16; 260];
    let mut bytes = size_of_val(&value) as u32;
    // SAFETY: `bytes` is the size of `value`, and both outlive the call.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Valve\Steam"),
            w!("SteamPath"),
            RRF_RT_REG_SZ,
            None,
            Some(value.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    let end = value.iter().position(|unit| *unit == 0)?;
    (status == ERROR_SUCCESS).then(|| PathBuf::from(String::from_utf16_lossy(&value[..end])))
}

fn read_steam_game(manifest: &str) -> Option<Place> {
    let find = |key: &str| manifest.lines().find_map(|line| vdf_value(line, key));
    let id = find("appid")?;
    let name = find("name")?;
    // Shared runtimes and tools are installed like games but cannot be played.
    let is_tool = ["Steamworks Common", "Steam Linux Runtime", "Proton "]
        .iter()
        .any(|tool| name.starts_with(tool));
    (!is_tool && id.bytes().all(|b| b.is_ascii_digit())).then(|| Place {
        title: name.to_owned(),
        note: "Steam".into(),
        target: format!("steam://rungameid/{id}"),
    })
}

fn load_steam(found: &mut Vec<Place>) {
    let Some(steam) = steam_folder() else {
        return;
    };
    let libraries =
        std::fs::read_to_string(steam.join(r"steamapps\libraryfolders.vdf")).unwrap_or_default();
    let mut folders: Vec<PathBuf> = libraries
        .lines()
        .filter_map(|line| vdf_value(line, "path"))
        .map(|path| PathBuf::from(path.replace(r"\\", r"\")))
        .filter(|path| super::system::is_local(path))
        .collect();
    if folders.is_empty() {
        folders.push(steam);
    }
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(folder.join("steamapps")) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.path().extension().is_some_and(|kind| kind == "acf")
                && let Ok(manifest) = std::fs::read_to_string(entry.path())
            {
                found.extend(read_steam_game(&manifest));
            }
        }
    }
}

fn read_epic_game(manifest: &str) -> Option<Place> {
    let game: Value = serde_json::from_str(manifest).ok()?;
    let id = |key: &str| {
        game[key].as_str().filter(|id| {
            id.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        })
    };
    let (space, item, app) = (
        id("CatalogNamespace")?,
        id("CatalogItemId")?,
        id("AppName")?,
    );
    Some(Place {
        title: game["DisplayName"].as_str()?.to_owned(),
        note: "Epic Games".into(),
        target: format!(
            "com.epicgames.launcher://apps/{space}%3A{item}%3A{app}?action=launch&silent=true"
        ),
    })
}

fn load_epic(found: &mut Vec<Place>) {
    let Some(entries) = env_path("ProgramData")
        .map(|path| path.join(r"Epic\EpicGamesLauncher\Data\Manifests"))
        .and_then(|path| std::fs::read_dir(path).ok())
    else {
        return;
    };
    for entry in entries.flatten() {
        if entry.path().extension().is_some_and(|kind| kind == "item")
            && let Ok(manifest) = std::fs::read_to_string(entry.path())
        {
            found.extend(read_epic_game(&manifest));
        }
    }
}

pub(super) fn game_rows(ask: &Ask, out: &mut Vec<Row>) {
    let mut cache = lock(&CACHE);
    let games = cache.games.get_or_insert_with(|| {
        let mut games = Vec::new();
        load_steam(&mut games);
        load_epic(&mut games);
        games.sort_by_key(|game| game.title.to_lowercase());
        games
    });
    for game in games.iter() {
        if words_match(ask.text, &game.title, &game.note) {
            out.push(Row::open(&game.title, &game.note, &game.target));
        }
    }
    if games.is_empty() {
        out.push(Row::hint(
            "No games found",
            "Reads Steam and Epic Games",
            "game ",
        ));
    }
}

// ---- Actions ----

fn launch(run: &Run, verb: &str, file: &str, args: &str) -> Result<ExecOutcome> {
    shell_execute_on_monitor(LaunchOptions {
        verb,
        file,
        args: Some(args),
        dir: std::env::var("USERPROFILE").ok().as_deref(),
        target_monitor: run.env.target_monitor,
        follow_new_window: true,
    })?;
    Ok(ExecOutcome::Hide)
}

pub(super) fn run(run: &Run) -> Result<ExecOutcome> {
    match run.action {
        "edit_hosts" => {
            let root = env_path("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
            let hosts = root.join(r"System32\drivers\etc\hosts");
            launch(run, "runas", "notepad.exe", &hosts.to_string_lossy())
        }
        "open_project" => {
            let (editor, rest) = run
                .payload
                .split_once(' ')
                .ok_or_else(|| anyhow!("Unknown project"))?;
            let (flag, uri) = rest
                .split_once(' ')
                .ok_or_else(|| anyhow!("Unknown project"))?;
            let program =
                editor_exe(editor.parse()?).ok_or_else(|| anyhow!("The editor was not found"))?;
            launch(
                run,
                "open",
                &program.to_string_lossy(),
                &format!("{flag} \"{uri}\""),
            )
        }
        "ssh" | "wsl" | "wsl_files" if !is_host_name(run.payload) => {
            Err(anyhow!("That name cannot be used"))
        }
        "ssh" => launch(run, "open", "ssh.exe", run.payload),
        "wsl" => launch(
            run,
            "open",
            "wsl.exe",
            &format!("-d {} --cd ~", run.payload),
        ),
        "wsl_files" => {
            let folder = format!(r"\\wsl.localhost\{}", run.payload);
            launch(run, "open", "explorer.exe", &folder)
        }
        other => Err(anyhow!("Unknown action {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_entries_round_trip_by_key() {
        let keys: std::collections::HashSet<_> = FOLDERS.iter().map(|folder| folder.0).collect();
        assert_eq!(keys.len(), FOLDERS.len());
        for key in keys {
            assert!(folder_entry(key).is_some());
        }
        assert!(folder_entry("hosts").is_some());
        assert!(folder_entry("nope").is_none());
    }

    #[test]
    fn projects_come_from_the_recent_list() {
        let list = r#"{"entries":[
            {"folderUri":"file:///d%3A/work/my%20app"},
            {"fileUri":"file:///d%3A/notes.txt"},
            {"workspace":{"id":"1","configPath":"file:///c%3A/all.code-workspace"}},
            {"folderUri":"vscode-remote://ssh-remote%2Bbox/home/me/api","remoteAuthority":"ssh-remote+box"},
            {"folderUri":"file:///c%3A/x\" --evil \""}]}"#;
        let mut found = Vec::new();
        read_projects(list, 0, &mut found);
        let titles: Vec<_> = found.iter().map(|place| place.title.as_str()).collect();
        assert_eq!(titles, ["my app", "all", "api"]);
        assert_eq!(found[0].note, r"Code · D:\work\my app");
        assert_eq!(found[0].target, "0 --folder-uri file:///d%3A/work/my%20app");
    }

    #[test]
    fn ssh_config_hosts_skip_patterns_and_options() {
        let config = "Host web db-1\n  HostName 10.0.0.5\n\nHost *\n  User me\nhost=box\n\
                      Host -oProxyCommand=calc\nMatch all\n";
        assert_eq!(
            ssh_hosts(config),
            [
                ("web".into(), "10.0.0.5".into()),
                ("db-1".into(), "10.0.0.5".into()),
                ("box".into(), String::new()),
            ]
        );
        for bad in ["", "-v", "a b", "x;calc", "x\"y", "$(x)"] {
            assert!(!is_host_name(bad), "{bad}");
        }
    }

    #[test]
    fn game_manifests_are_read() {
        let steam = "\"AppState\"\n{\n\t\"appid\"\t\t\"620\"\n\t\"name\"\t\t\"Portal 2\"\n}";
        let game = read_steam_game(steam).unwrap();
        assert_eq!(
            (game.title.as_str(), game.target.as_str()),
            ("Portal 2", "steam://rungameid/620")
        );
        assert!(
            read_steam_game(&steam.replace("Portal 2", "Steamworks Common Redistributables"))
                .is_none()
        );
        assert_eq!(
            vdf_value(r#"		"path"		"D:\\SteamLibrary""#, "path"),
            Some(r"D:\\SteamLibrary")
        );
        let epic = r#"{"DisplayName":"Fortnite","AppName":"Fortnite","CatalogNamespace":"fn","CatalogItemId":"4fe7"}"#;
        assert!(
            read_epic_game(epic)
                .unwrap()
                .target
                .contains("fn%3A4fe7%3AFortnite")
        );
        assert!(read_epic_game(&epic.replace("\"fn\"", "\"f&n\"")).is_none());
    }
}
