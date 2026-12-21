use super::FilesSearchProvider;
use super::builder::file_hit_to_result;
use crate::core::types::{FileFilter, QueryContext, ResultItem};
use crate::indexer::arena::FileHit;
use std::path::{Path, PathBuf};
pub(super) const MAX_RESULTS: usize = 50;

const MAX_FILTERED_FETCH: usize = MAX_RESULTS * 30;

impl FilesSearchProvider {
    pub(super) fn query_root_inline(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if !ctx.prefs.root_include_files || ctx.prefs.root_max_files == 0 {
            return Vec::new();
        }
        let term = ctx.query.trim();
        if term.chars().count() < 2 {
            return Vec::new();
        }
        let fetch = ctx.prefs.root_max_files.saturating_mul(2).clamp(8, 20);
        let (hits, _) = self.index.search(term, fetch, || ctx.is_cancelled());
        if ctx.is_cancelled() {
            return Vec::new();
        }
        hits.into_iter()
            .take(ctx.prefs.root_max_files)
            .enumerate()
            .map(|(i, h)| file_hit_to_result(h, i, true))
            .collect()
    }

    pub(super) fn query_files_mode(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        let term = ctx.query.trim();
        let filter = ctx.prefs.file_filter;
        let scope = ctx.prefs.folder_scope.as_deref();

        if term.is_empty() {
            return if let Some(dir) = scope {
                list_directory_items(dir, filter, || ctx.is_cancelled())
            } else {
                self.build_files_empty_state(filter, || ctx.is_cancelled())
            };
        }

        let scope_lower = scope.map(|s| normalize_dir_prefix(&s.to_string_lossy()));
        let scoped = index_query(term, scope_lower.as_deref(), filter);
        let limit = if filter == FileFilter::All && scope.is_none() {
            MAX_RESULTS
        } else {
            MAX_FILTERED_FETCH
        };
        let (mut hits, _) = self.index.search(&scoped, limit, || ctx.is_cancelled());
        if ctx.is_cancelled() {
            return Vec::new();
        }
        // Path terms disable fuzzy matching in the native index. Keep the old
        // bounded fallback for misspellings, and verify scope on every result.
        if hits.is_empty() && scope.is_some() {
            let unscoped = index_query(term, None, filter);
            (hits, _) = self
                .index
                .search(&unscoped, MAX_FILTERED_FETCH, || ctx.is_cancelled());
        }
        if ctx.is_cancelled() {
            return Vec::new();
        }
        hits.into_iter()
            .filter(|h| matches_scope_and_filter(h, scope_lower.as_deref(), filter))
            .take(MAX_RESULTS)
            .enumerate()
            .map(|(i, h)| file_hit_to_result(h, i, false))
            .collect()
    }
}

// Push constraints into the index before ranking. The NTFS service caps
// responses at 200 hits regardless of the requested limit.
pub(super) fn index_query<'a>(
    term: &'a str,
    scope: Option<&str>,
    filter: FileFilter,
) -> std::borrow::Cow<'a, str> {
    if scope.is_none() && filter == FileFilter::All {
        return term.into();
    }
    let mut query = String::new();
    if let Some(prefix) = scope {
        query.push_str(&format!(r#"path:"{prefix}" "#));
    }
    let extensions = match filter {
        FileFilter::All => "",
        FileFilter::Folders => {
            query.push_str("folder: ");
            ""
        }
        FileFilter::Documents => "pdf;doc;docx;xls;xlsx;ppt;pptx;txt;md;rtf;odt;csv;epub",
        FileFilter::Images => "png;jpg;jpeg;webp;gif;bmp;svg;ico;tif;tiff;heic;avif",
        FileFilter::Code => {
            "rs;ts;tsx;js;jsx;py;go;java;c;cpp;h;hpp;cs;rb;php;swift;kt;sh;ps1;bat;cmd;toml;json;yaml;yml;xml;html;css;scss;sql;slint;lua;zig"
        }
        FileFilter::Archives => "zip;7z;rar;tar;gz;bz2;xz;zst;tgz;iso",
    };
    if !extensions.is_empty() {
        // Multiple ext: terms are a union. Preserve explicit extensions and
        // apply the category predicate to those results after searching.
        let parsed = crate::indexer::query::ParsedQuery::parse(term);
        if parsed.extensions.is_empty() {
            query.push_str("ext:");
            query.push_str(extensions);
            query.push(' ');
        }
    }
    query.push_str(term);
    query.into()
}

pub(super) fn matches_scope_and_filter(
    hit: &FileHit,
    scope_lower: Option<&str>,
    filter: FileFilter,
) -> bool {
    if let Some(prefix) = scope_lower {
        let p_low = hit.path.to_lowercase();
        if !p_low.starts_with(prefix) {
            return false;
        }
    }
    let ext = Path::new(&hit.name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    filter.matches(hit.is_dir, ext.as_deref())
}

pub(super) fn normalize_dir_prefix(dir: &str) -> String {
    let mut s = dir.trim().replace('/', "\\").to_lowercase();
    if !s.ends_with('\\') {
        s.push('\\');
    }
    s
}

pub(super) fn list_directory_items<F>(
    dir: &Path,
    filter: FileFilter,
    is_cancelled: F,
) -> Vec<ResultItem>
where
    F: Fn() -> bool,
{
    if is_cancelled() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut rows: Vec<(bool, String, String, PathBuf)> = Vec::with_capacity(MAX_RESULTS + 1);
    for entry in entries.flatten() {
        if is_cancelled() {
            return Vec::new();
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        if !filter.matches(is_dir, ext.as_deref()) {
            continue;
        }
        rows.push((is_dir, name.to_lowercase(), name.to_string(), path));
        if rows.len() > MAX_RESULTS {
            rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            rows.truncate(MAX_RESULTS);
        }
    }
    if is_cancelled() {
        return Vec::new();
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    rows.into_iter()
        .take(MAX_RESULTS)
        .enumerate()
        .map(|(i, (is_dir, _, name, path))| {
            file_hit_to_result(
                FileHit {
                    name,
                    path: path.to_string_lossy().into_owned(),
                    is_dir,
                    score: 0,
                },
                i,
                false,
            )
        })
        .collect()
}
