//! Web searches, browser bookmarks, link cleaning, weather and a dictionary.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use super::network::{fetch, show_text};
use super::provider::words_match;
use super::{Ask, Row, Run, lock};
use crate::core::types::{ExecOutcome, PreviewMetaRow};
use crate::core::url_encode_component;

// ---- Searches ----

struct Engine {
    trigger: &'static str,
    name: &'static str,
    /// `{}` is replaced by the encoded search text.
    url: &'static str,
}

const fn engine(trigger: &'static str, name: &'static str, url: &'static str) -> Engine {
    Engine { trigger, name, url }
}

/// The first word of each entry must also be in `SEARCH_TRIGGERS`.
const ENGINES: [Engine; 28] = [
    engine("ddg", "DuckDuckGo", "https://duckduckgo.com/?q={}"),
    engine("bing", "Bing", "https://www.bing.com/search?q={}"),
    engine(
        "yt",
        "YouTube",
        "https://www.youtube.com/results?search_query={}",
    ),
    engine(
        "wiki",
        "Wikipedia",
        "https://en.wikipedia.org/w/index.php?search={}",
    ),
    engine(
        "maps",
        "Google Maps",
        "https://www.google.com/maps/search/{}",
    ),
    engine(
        "img",
        "Google Images",
        "https://www.google.com/search?tbm=isch&q={}",
    ),
    engine(
        "tr",
        "Google Translate",
        "https://translate.google.com/?sl=auto&op=translate&text={}",
    ),
    engine("news", "Google News", "https://news.google.com/search?q={}"),
    engine(
        "scholar",
        "Google Scholar",
        "https://scholar.google.com/scholar?q={}",
    ),
    engine("reddit", "Reddit", "https://www.reddit.com/search/?q={}"),
    engine("tw", "X", "https://x.com/search?q={}"),
    engine("amazon", "Amazon", "https://www.amazon.com/s?k={}"),
    engine("ebay", "eBay", "https://www.ebay.com/sch/i.html?_nkw={}"),
    engine("imdb", "IMDb", "https://www.imdb.com/find/?q={}"),
    engine("spotify", "Spotify", "https://open.spotify.com/search/{}"),
    engine("twitch", "Twitch", "https://www.twitch.tv/search?term={}"),
    engine(
        "so",
        "Stack Overflow",
        "https://stackoverflow.com/search?q={}",
    ),
    engine("npm", "npm", "https://www.npmjs.com/search?q={}"),
    engine("pypi", "PyPI", "https://pypi.org/search/?q={}"),
    engine(
        "docsrs",
        "docs.rs",
        "https://docs.rs/releases/search?query={}",
    ),
    engine("nuget", "NuGet", "https://www.nuget.org/packages?q={}"),
    engine("docker", "Docker Hub", "https://hub.docker.com/search?q={}"),
    engine(
        "hf",
        "Hugging Face",
        "https://huggingface.co/models?search={}",
    ),
    engine(
        "mslearn",
        "Microsoft Learn",
        "https://learn.microsoft.com/en-us/search/?terms={}",
    ),
    engine("caniuse", "Can I use", "https://caniuse.com/?search={}"),
    engine("hn", "Hacker News", "https://hn.algolia.com/?q={}"),
    engine(
        "wa",
        "Wolfram Alpha",
        "https://www.wolframalpha.com/input?i={}",
    ),
    engine(
        "archive",
        "Wayback Machine",
        "https://web.archive.org/web/*/{}",
    ),
];

pub(super) const SEARCH_TRIGGERS: &[&str] = &[
    "search", "ddg", "bing", "yt", "wiki", "maps", "img", "tr", "news", "scholar", "reddit", "tw",
    "amazon", "ebay", "imdb", "spotify", "twitch", "so", "npm", "pypi", "docsrs", "nuget",
    "docker", "hf", "mslearn", "caniuse", "hn", "wa", "archive",
];

pub(super) fn search_rows(ask: &Ask, out: &mut Vec<Row>) {
    let chosen = ENGINES.iter().find(|engine| engine.trigger == ask.trigger);
    if let Some(engine) = chosen {
        if ask.text.is_empty() {
            out.push(Row::hint(
                format!("Search {}", engine.name),
                format!("Type {} and what to look for", engine.trigger),
                &format!("{} ", engine.trigger),
            ));
        } else {
            out.push(search_row(engine, ask.text));
        }
        return;
    }
    for engine in &ENGINES {
        if ask.text.is_empty() {
            out.push(Row::hint(
                engine.name,
                format!("{} and what to look for", engine.trigger),
                &format!("{} ", engine.trigger),
            ));
        } else {
            out.push(search_row(engine, ask.text));
        }
    }
}

fn search_row(engine: &Engine, text: &str) -> Row {
    Row::open(
        format!("Search {} for “{text}”", engine.name),
        engine.url.split('/').nth(2).unwrap_or_default(),
        engine.url.replace("{}", &url_encode_component(text)),
    )
}

// ---- Bookmarks ----

struct Bookmark {
    title: String,
    url: String,
    folder: String,
}

/// Bookmarks stay parsed only while the launcher is open.
static BOOKMARKS: Mutex<Option<Vec<Bookmark>>> = Mutex::new(None);

pub(super) fn release_cache() {
    *lock(&BOOKMARKS) = None;
}

fn chromium_profiles() -> Vec<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let roaming = std::env::var_os("APPDATA").map(PathBuf::from);
    let mut roots = Vec::new();
    if let Some(local) = local {
        roots.extend(
            [
                r"Google\Chrome\User Data",
                r"Microsoft\Edge\User Data",
                r"BraveSoftware\Brave-Browser\User Data",
                r"Vivaldi\User Data",
                r"Chromium\User Data",
                r"Thorium\User Data",
                r"Arc\User Data",
            ]
            .map(|path| local.join(path)),
        );
    }
    let mut files = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == "Default" || name.starts_with("Profile ") {
                files.push(entry.path().join("Bookmarks"));
            }
        }
    }
    // Opera keeps its only profile in the root of its folder.
    if let Some(roaming) = roaming {
        files.push(roaming.join(r"Opera Software\Opera Stable\Bookmarks"));
        files.push(roaming.join(r"Opera Software\Opera GX Stable\Bookmarks"));
    }
    files.retain(|file| file.is_file());
    files
}

fn read_chromium(node: &Value, folder: &str, found: &mut Vec<Bookmark>) {
    let name = node["name"].as_str().unwrap_or_default();
    if let Some(url) = node["url"].as_str() {
        if !url.starts_with("javascript:") {
            found.push(Bookmark {
                title: if name.is_empty() {
                    url.to_owned()
                } else {
                    name.to_owned()
                },
                url: url.to_owned(),
                folder: folder.to_owned(),
            });
        }
        return;
    }
    for child in node["children"].as_array().into_iter().flatten() {
        read_chromium(child, name, found);
    }
}

fn read_chromium_file(path: &Path, found: &mut Vec<Bookmark>) {
    let parsed = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    if let Some(roots) = parsed.as_ref().and_then(|file| file["roots"].as_object()) {
        for root in roots.values() {
            read_chromium(root, "", found);
        }
    }
}

fn read_firefox(found: &mut Vec<Bookmark>) {
    let Some(profiles) = std::env::var_os("APPDATA")
        .map(|path| PathBuf::from(path).join(r"Mozilla\Firefox\Profiles"))
        .and_then(|path| std::fs::read_dir(path).ok())
    else {
        return;
    };
    for profile in profiles.flatten() {
        let file = profile.path().join("places.sqlite");
        if file.is_file() {
            let _ = read_firefox_file(&file, found);
        }
    }
}

fn read_firefox_file(path: &Path, found: &mut Vec<Bookmark>) -> rusqlite::Result<()> {
    use rusqlite::{Connection, OpenFlags};
    // Firefox keeps this file locked. `immutable` reads it without taking part in the locking.
    let text = path.to_string_lossy().replace('\\', "/");
    let escaped = text
        .replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23");
    let connection = Connection::open_with_flags(
        format!("file:///{escaped}?immutable=1"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    let mut query = connection.prepare(
        "SELECT b.title, p.url, f.title FROM moz_bookmarks b
         JOIN moz_places p ON p.id = b.fk
         LEFT JOIN moz_bookmarks f ON f.id = b.parent
         WHERE b.type = 1 AND p.url LIKE 'http%' LIMIT 20000",
    )?;
    let rows = query.query_map([], |row| {
        let url: String = row.get(1)?;
        Ok(Bookmark {
            title: row
                .get::<_, Option<String>>(0)?
                .unwrap_or_else(|| url.clone()),
            url,
            folder: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
        })
    })?;
    found.extend(rows.flatten());
    Ok(())
}

fn load_bookmarks() -> Vec<Bookmark> {
    let mut found = Vec::new();
    for file in chromium_profiles() {
        read_chromium_file(&file, &mut found);
    }
    read_firefox(&mut found);
    let mut seen = std::collections::HashSet::new();
    found.retain(|bookmark| seen.insert(bookmark.url.clone()));
    found
}

pub(super) fn bookmark_rows(ask: &Ask, out: &mut Vec<Row>) {
    const MAX_ROWS: usize = 50;
    let mut cache = lock(&BOOKMARKS);
    let bookmarks = cache.get_or_insert_with(load_bookmarks);
    if bookmarks.is_empty() {
        out.push(Row::hint(
            "No bookmarks found",
            "Reads Chrome, Edge, Brave, Vivaldi, Opera and Firefox",
            "bm ",
        ));
        return;
    }
    let mut found: Vec<&Bookmark> = bookmarks
        .iter()
        .filter(|bookmark| {
            words_match(
                ask.text,
                &bookmark.title,
                &format!("{} {}", bookmark.folder, bookmark.url),
            ) || words_match(ask.text, &bookmark.url, "")
        })
        .collect();
    // Matches in the title come before matches in the address or folder.
    found.sort_by_key(|bookmark| !words_match(ask.text, &bookmark.title, ""));
    out.extend(found.into_iter().take(MAX_ROWS).map(|bookmark| {
        let site = bookmark.url.split('/').nth(2).unwrap_or(&bookmark.url);
        let place = if bookmark.folder.is_empty() {
            site.to_owned()
        } else {
            format!("{site} · {}", bookmark.folder)
        };
        Row::open(&bookmark.title, place, &bookmark.url).meta("Address", &bookmark.url)
    }));
}

// ---- Clean links ----

/// Whether a query parameter only identifies the click, not the page.
fn is_tracking(name: &str) -> bool {
    const EXACT: [&str; 34] = [
        "fbclid",
        "gclid",
        "gclsrc",
        "dclid",
        "gbraid",
        "wbraid",
        "msclkid",
        "yclid",
        "twclid",
        "ttclid",
        "igshid",
        "igsh",
        "mc_cid",
        "mc_eid",
        "mkt_tok",
        "oly_anon_id",
        "oly_enc_id",
        "vero_id",
        "_hsenc",
        "_hsmi",
        "__hssc",
        "__hstc",
        "hsctatracking",
        "wickedid",
        "s_cid",
        "ref_src",
        "ref_url",
        "si",
        "feature",
        "spm",
        "scm",
        "epik",
        "srsltid",
        "_openstat",
    ];
    let name = name.to_ascii_lowercase();
    name.starts_with("utm_")
        || name.starts_with("pk_")
        || name.starts_with("hsa_")
        || name.starts_with("matomo_")
        || EXACT.contains(&name.as_str())
}

/// The link without tracking parameters, or `None` when there is nothing to remove.
fn clean_link(link: &str) -> Option<String> {
    let link = link.trim();
    if !(link.starts_with("http://") || link.starts_with("https://")) || link.contains(' ') {
        return None;
    }
    let (rest, fragment) = link
        .split_once('#')
        .map_or((link, None), |(a, b)| (a, Some(b)));
    let (page, query) = rest.split_once('?')?;
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty() && !is_tracking(pair.split('=').next().unwrap_or(pair)))
        .collect();
    let mut clean = page.to_owned();
    if !kept.is_empty() {
        clean.push('?');
        clean.push_str(&kept.join("&"));
    }
    if let Some(fragment) = fragment {
        clean.push('#');
        clean.push_str(fragment);
    }
    (clean != link).then_some(clean)
}

pub(super) fn clean_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    match clean_link(&text) {
        Some(clean) => {
            let saved = text.trim().len() - clean.len();
            out.push(
                Row::value(clean, format!("{saved} tracking characters removed"))
                    .meta("Before", super::row::one_line(&text)),
            );
        }
        None => out.push(Row::hint(
            "No tracking to remove",
            "Copy a web link with parameters such as utm_source first",
            "clean ",
        )),
    }
}

// ---- Weather ----

pub(super) fn weather_rows(ask: &Ask, out: &mut Vec<Row>) {
    if !ask.text.is_empty() {
        out.push(Row::call(
            format!("Weather in {}", ask.text),
            "Now and the next seven days, from open-meteo.com",
            "weather",
            "Show Weather",
            ask.text,
        ));
    }
}

fn weather_word(code: i64) -> &'static str {
    match code {
        0 => "Clear",
        1 => "Mostly clear",
        2 => "Partly cloudy",
        3 => "Overcast",
        45 | 48 => "Fog",
        51..=57 => "Drizzle",
        61 | 80 => "Light rain",
        63 | 81 => "Rain",
        65 | 82 => "Heavy rain",
        66 | 67 => "Freezing rain",
        71 | 85 => "Light snow",
        73 | 77 => "Snow",
        75 | 86 => "Heavy snow",
        95..=99 => "Thunderstorm",
        _ => "Unknown",
    }
}

fn weather(place: &str) -> Result<ExecOutcome> {
    let search = format!(
        "https://geocoding-api.open-meteo.com/v1/search?count=1&name={}",
        url_encode_component(place)
    );
    let found: Value = serde_json::from_str(&fetch(&search)?)?;
    let found = &found["results"][0];
    let (Some(latitude), Some(longitude)) =
        (found["latitude"].as_f64(), found["longitude"].as_f64())
    else {
        return Err(anyhow!("No place called {place}"));
    };
    let forecast = fetch(&format!(
        "https://api.open-meteo.com/v1/forecast?latitude={latitude}&longitude={longitude}\
         &current=temperature_2m,apparent_temperature,relative_humidity_2m,wind_speed_10m,weather_code\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max\
         &timezone=auto"
    ))?;
    let name = [&found["name"], &found["country"]]
        .into_iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    describe_weather(&name, &forecast)
}

fn describe_weather(name: &str, forecast: &str) -> Result<ExecOutcome> {
    let forecast: Value = serde_json::from_str(forecast)?;
    let now = &forecast["current"];
    let number = |value: &Value| value.as_f64().map(|number| format!("{number:.0}"));
    let current = number(&now["temperature_2m"]).context("The forecast was empty")?;
    let days = &forecast["daily"];
    let mut lines = Vec::new();
    for (index, date) in days["time"].as_array().into_iter().flatten().enumerate() {
        let day = date
            .as_str()
            .and_then(|date| super::datetime::parse_date(date, 0))
            .map_or("", |day| &super::datetime::weekday(day)[..3]);
        let at = |field: &str| number(&days[field][index]).unwrap_or_else(|| "?".into());
        lines.push(format!(
            "{day}  {:>3}° / {:>3}°  {:>3}% rain  {}",
            at("temperature_2m_max"),
            at("temperature_2m_min"),
            at("precipitation_probability_max"),
            weather_word(days["weather_code"][index].as_i64().unwrap_or(-1)),
        ));
    }
    let with_unit = |field: &str, unit: &str| {
        format!(
            "{}{unit}",
            number(&now[field]).unwrap_or_else(|| "?".into())
        )
    };
    let sky = weather_word(now["weather_code"].as_i64().unwrap_or(-1));
    Ok(show_text(
        &format!("{current}°C, {sky} in {name}"),
        lines.join("\n"),
        vec![
            PreviewMetaRow::new("Feels like", with_unit("apparent_temperature", "°C")),
            PreviewMetaRow::new("Humidity", with_unit("relative_humidity_2m", "%")),
            PreviewMetaRow::new("Wind", with_unit("wind_speed_10m", " km/h")),
        ],
    ))
}

// ---- Dictionary ----

pub(super) fn define_rows(ask: &Ask, out: &mut Vec<Row>) {
    let word = ask.text;
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, ' ' | '-' | '\''))
    {
        out.push(Row::call(
            format!("Define “{word}”"),
            "Meanings and synonyms, from dictionaryapi.dev",
            "define",
            "Look Up",
            word,
        ));
    }
}

fn define(word: &str) -> Result<ExecOutcome> {
    let url = format!(
        "https://api.dictionaryapi.dev/api/v2/entries/en/{}",
        url_encode_component(word)
    );
    let reply = fetch(&url).map_err(|_| anyhow!("No definition of {word}"))?;
    describe_word(word, &reply)
}

fn describe_word(word: &str, reply: &str) -> Result<ExecOutcome> {
    const MAX_PER_KIND: usize = 4;
    let entries: Value = serde_json::from_str(reply)?;
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let mut lines = Vec::new();
    let mut synonyms: Vec<String> = Vec::new();
    for meaning in list(&entries)
        .iter()
        .flat_map(|entry| list(&entry["meanings"]))
    {
        lines.push(
            meaning["partOfSpeech"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        );
        for (index, sense) in list(&meaning["definitions"])
            .iter()
            .take(MAX_PER_KIND)
            .enumerate()
        {
            let text = sense["definition"].as_str().unwrap_or_default();
            lines.push(format!("{}. {text}", index + 1));
        }
        lines.push(String::new());
        for synonym in list(&meaning["synonyms"]) {
            if let Some(synonym) = synonym.as_str()
                && synonyms.len() < 8
            {
                synonyms.push(synonym.to_owned());
            }
        }
    }
    if lines.is_empty() {
        return Err(anyhow!("No definition of {word}"));
    }
    let mut meta = Vec::new();
    if let Some(sound) = list(&entries)
        .iter()
        .find_map(|entry| entry["phonetic"].as_str().map(str::to_owned))
    {
        meta.push(PreviewMetaRow::new("Sounds like", sound));
    }
    if !synonyms.is_empty() {
        meta.push(PreviewMetaRow::new("Synonyms", synonyms.join(", ")));
    }
    Ok(show_text(
        word,
        lines.join("\n").trim_end().to_owned(),
        meta,
    ))
}

pub(super) fn run(run: &Run) -> Result<ExecOutcome> {
    match run.action {
        "weather" => weather(run.payload),
        "define" => define(run.payload),
        other => Err(anyhow!("Unknown action {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_engine_has_its_trigger_and_a_slot() {
        assert_eq!(SEARCH_TRIGGERS.len(), ENGINES.len() + 1);
        for (engine, trigger) in ENGINES.iter().zip(&SEARCH_TRIGGERS[1..]) {
            assert_eq!(engine.trigger, *trigger);
            assert!(engine.url.starts_with("https://") && engine.url.contains("{}"));
        }
        let row = search_row(&ENGINES[2], "a b&c");
        assert_eq!(
            row.into_payload(),
            "https://www.youtube.com/results?search_query=a%20b%26c"
        );
    }

    #[test]
    fn tracking_is_removed_and_the_rest_is_kept() {
        for (link, clean) in [
            (
                "https://a.com/p?utm_source=x&id=5&fbclid=z#top",
                Some("https://a.com/p?id=5#top"),
            ),
            ("https://a.com/p?UTM_Medium=x", Some("https://a.com/p")),
            (
                "https://youtu.be/abc?si=xyz&t=30",
                Some("https://youtu.be/abc?t=30"),
            ),
            ("https://a.com/p?id=5", None),
            ("https://a.com/p", None),
            ("not a link?utm_source=x", None),
        ] {
            assert_eq!(clean_link(link).as_deref(), clean, "{link}");
        }
    }

    #[test]
    fn chromium_bookmarks_are_read_with_their_folder() {
        let file = r#"{"children":[{"name":"Work","type":"folder","children":[
            {"name":"Docs","type":"url","url":"https://docs.rs/"},
            {"name":"Bad","type":"url","url":"javascript:alert(1)"}]}],"name":"Bar","type":"folder"}"#;
        let mut found = Vec::new();
        read_chromium(&serde_json::from_str(file).unwrap(), "", &mut found);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].title.as_str(), found[0].folder.as_str()),
            ("Docs", "Work")
        );
    }

    #[test]
    fn firefox_bookmarks_are_read_while_the_file_is_in_use() {
        let folder = std::env::temp_dir().join(format!("wincast-ff-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("places #1.sqlite");
        let owner = rusqlite::Connection::open(&path).unwrap();
        owner
            .execute_batch(
                "CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT);
                 CREATE TABLE moz_bookmarks (id INTEGER PRIMARY KEY, type INTEGER, fk INTEGER,
                    parent INTEGER, title TEXT);
                 INSERT INTO moz_places VALUES (1, 'https://example.com/');
                 INSERT INTO moz_bookmarks VALUES (1, 2, NULL, 0, 'Menu'), (2, 1, 1, 1, 'Example');
                 BEGIN EXCLUSIVE;",
            )
            .unwrap();
        let mut found = Vec::new();
        read_firefox_file(&path, &mut found).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].title.as_str(), found[0].folder.as_str()),
            ("Example", "Menu")
        );
        drop(owner);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_forecast_becomes_one_line_per_day() {
        let reply = r#"{"current":{"temperature_2m":21.6,"apparent_temperature":20.1,
            "relative_humidity_2m":70,"wind_speed_10m":9.4,"weather_code":2},
            "daily":{"time":["2026-12-25","2026-12-26"],"weather_code":[61,0],
            "temperature_2m_max":[24.2,25.0],"temperature_2m_min":[17.7,16.0],
            "precipitation_probability_max":[55,null]}}"#;
        let Ok(ExecOutcome::ShowPreview(crate::core::types::PreviewContent::Rich {
            title,
            text,
            ..
        })) = describe_weather("Hanoi, Vietnam", reply)
        else {
            panic!("expected a preview");
        };
        assert_eq!(title, "22°C, Partly cloudy in Hanoi, Vietnam");
        assert_eq!(
            text.lines().next().unwrap(),
            "Fri   24° /  18°   55% rain  Light rain"
        );
        assert!(text.lines().nth(1).unwrap().contains("  ?% rain  Clear"));
        assert!(describe_weather("X", "{}").is_err());
    }

    #[test]
    fn a_definition_lists_meanings_and_synonyms() {
        let reply = r#"[{"phonetic":"/fast/","meanings":[{"partOfSpeech":"adjective",
            "definitions":[{"definition":"Moving quickly."}],"synonyms":["quick"]}]}]"#;
        let Ok(ExecOutcome::ShowPreview(crate::core::types::PreviewContent::Rich {
            text,
            meta,
            ..
        })) = describe_word("fast", reply)
        else {
            panic!("expected a preview");
        };
        assert_eq!(text, "adjective\n1. Moving quickly.");
        assert_eq!(meta.len(), 2);
        assert!(describe_word("x", "[]").is_err());
    }
}
