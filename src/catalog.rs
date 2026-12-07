//! The local Iconify catalog: package lookup and the SQLite index stored by Wox for this plugin.

use crate::icon_svg::{is_colorful, IconRecord};
use crate::query_text::{escape_like, parse_icon_query};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use wox_plugin::{
    Context, DbExecOption, DbQueryOption, DbStatement, HttpFetchOption, HttpFetchResult, WoxApi,
};

pub const FINAL_DB: &str = "icons";
pub const BUILD_DB: &str = "icons_building";
pub const ARCHIVE_CACHE_KEY: &str = "iconify-json.tgz";
pub const DOWNLOAD_ID: &str = "iconify-catalog";
pub const OFFER_CACHE_KEY: &str = "package_offer";
const INSERT_BATCH: usize = 200;
const INSERT_ICON_SQL: &str =
    "INSERT INTO icons (id, body, width, height, x, y, rotate, hflip, vflip) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)";
const INSERT_NAME_SQL: &str =
    "INSERT INTO names (id, prefix, name, key, colorful) VALUES (?, ?, ?, ?, ?)";
const USER_AGENT: &str = "Wox.Plugin.Iconify/1.0.0";
const METADATA_URLS: [&str; 2] = [
    "https://registry.npmjs.org/@iconify/json/latest",
    "https://registry.npmmirror.com/@iconify/json/latest",
];

static READY: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackageInfo {
    pub version: String,
    pub tarball_url: String,
    pub integrity: String,
    pub download_size: i64,
}

pub fn mark_ready(ready: bool) {
    READY.store(ready, Ordering::SeqCst);
}

// ---------------------------------------------------------------------------
// Package lookup
// ---------------------------------------------------------------------------

fn header<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Reads the archive size. A range response carries the full length in Content-Range.
pub fn content_length_from_headers(headers: &HashMap<String, String>) -> i64 {
    if let Some(range) = header(headers, "Content-Range") {
        if let Some((_, total)) = range.rsplit_once('/') {
            if let Ok(value) = total.trim().parse::<i64>() {
                return value;
            }
        }
    }
    header(headers, "Content-Length")
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(0)
}

pub fn format_bytes(size: i64) -> String {
    let mut value = size.max(0) as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if value < 1024.0 || unit == "GB" {
            return if unit == "B" {
                format!("{} B", value as i64)
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1} GB")
}

/// The npm mirror that serves the same tarball, used as a download fallback.
pub fn mirror_url(url: &str) -> Option<String> {
    let mirror = url.replace("://registry.npmjs.org/", "://registry.npmmirror.com/");
    (mirror != url).then_some(mirror)
}

fn is_success(result: &HttpFetchResult) -> bool {
    result.success && (200..300).contains(&result.status_code)
}

fn probe_content_length(ctx: &Context, api: &WoxApi, url: &str, timeout_ms: i32) -> i64 {
    let head = api.http_fetch(
        ctx,
        HttpFetchOption::new(url)
            .method("HEAD")
            .header("User-Agent", USER_AGENT)
            .timeout_ms(timeout_ms),
    );
    if is_success(&head) {
        let size = content_length_from_headers(&head.headers);
        if size > 0 {
            return size;
        }
    }
    let ranged = api.http_fetch(
        ctx,
        HttpFetchOption::new(url)
            .header("User-Agent", USER_AGENT)
            .header("Range", "bytes=0-0")
            .timeout_ms(timeout_ms),
    );
    if is_success(&ranged) {
        return content_length_from_headers(&ranged.headers);
    }
    0
}

/// Resolves the latest @iconify/json tarball and, best effort, its download size.
pub fn fetch_package_info(ctx: &Context, api: &WoxApi, timeout_ms: i32) -> Result<PackageInfo, String> {
    let mut errors = Vec::new();
    for url in METADATA_URLS {
        let res = api.http_fetch(
            ctx,
            HttpFetchOption::new(url)
                .header("User-Agent", USER_AGENT)
                .header("Accept", "application/json")
                .timeout_ms(timeout_ms),
        );
        if !is_success(&res) {
            let reason = if res.err_msg.is_empty() {
                format!("HTTP {}", res.status_code)
            } else {
                res.err_msg.clone()
            };
            errors.push(format!("{url}: {reason}"));
            continue;
        }
        let payload: Value = match serde_json::from_str(&res.body) {
            Ok(payload) => payload,
            Err(err) => {
                errors.push(format!("{url}: {err}"));
                continue;
            }
        };
        let dist = &payload["dist"];
        let Some(tarball) = dist["tarball"].as_str().filter(|t| !t.is_empty()) else {
            errors.push(format!("{url}: package metadata has no tarball"));
            continue;
        };
        let mut download_size = 0;
        let mut resolved = tarball.to_string();
        let candidates = std::iter::once(tarball.to_string()).chain(mirror_url(tarball));
        for candidate in candidates {
            let size = probe_content_length(ctx, api, &candidate, timeout_ms);
            if size > 0 {
                download_size = size;
                resolved = candidate;
                break;
            }
        }
        return Ok(PackageInfo {
            version: payload["version"].as_str().unwrap_or_default().to_string(),
            tarball_url: resolved,
            integrity: dist["integrity"].as_str().unwrap_or_default().to_string(),
            download_size,
        });
    }
    Err(format!(
        "Unable to resolve the Iconify icon package. {}",
        errors.join("; ")
    ))
}

// ---------------------------------------------------------------------------
// SQLite index
// ---------------------------------------------------------------------------

/// Tables for a new index. Icon bodies live apart from names so searching does not read every SVG.
pub fn schema_statements() -> Vec<DbStatement> {
    [
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT)",
        "CREATE TABLE icons (id INTEGER PRIMARY KEY, body TEXT NOT NULL, width INTEGER NOT NULL, height INTEGER NOT NULL, x INTEGER NOT NULL, y INTEGER NOT NULL, rotate INTEGER NOT NULL, hflip INTEGER NOT NULL, vflip INTEGER NOT NULL)",
        "CREATE TABLE names (id INTEGER PRIMARY KEY, prefix TEXT NOT NULL, name TEXT NOT NULL, key TEXT NOT NULL, colorful INTEGER NOT NULL)",
    ]
    .into_iter()
    .map(|sql| DbStatement::new(sql, Vec::new()))
    .collect()
}

pub fn finalize_statements(icon_count: i64, version: &str) -> Vec<DbStatement> {
    vec![
        DbStatement::new("CREATE INDEX idx_names_prefix_name ON names(prefix, name)", Vec::new()),
        DbStatement::new(
            "INSERT INTO meta (key, value) VALUES (?, ?), (?, ?), (?, ?)",
            vec![
                json!("ready"),
                json!("1"),
                json!("icons"),
                json!(icon_count.to_string()),
                json!("version"),
                json!(version),
            ],
        ),
    ]
}

/// Inserts records in batches, one prepared transaction each, assigning ids from `next_id`.
pub fn insert_records(
    ctx: &Context,
    api: &WoxApi,
    records: &[IconRecord],
    next_id: &mut i64,
) -> Result<(), String> {
    for chunk in records.chunks(INSERT_BATCH) {
        let mut icon_rows: Vec<Vec<Value>> = Vec::with_capacity(chunk.len());
        let mut name_rows: Vec<Vec<Value>> = Vec::with_capacity(chunk.len());
        for record in chunk {
            let id = *next_id;
            *next_id += 1;
            icon_rows.push(vec![
                json!(id),
                json!(record.body),
                json!(record.width),
                json!(record.height),
                json!(record.left),
                json!(record.top),
                json!(record.rotate),
                json!(record.h_flip as i64),
                json!(record.v_flip as i64),
            ]);
            name_rows.push(vec![
                json!(id),
                json!(record.prefix),
                json!(record.name),
                json!(format!("{}:{}", record.prefix, record.name).to_lowercase()),
                json!(is_colorful(&record.body) as i64),
            ]);
        }
        let batch = vec![
            DbStatement::with_rows(INSERT_ICON_SQL, icon_rows),
            DbStatement::with_rows(INSERT_NAME_SQL, name_rows),
        ];
        let result = api.db_exec(ctx, DbExecOption::batch(BUILD_DB, batch));
        if !result.success {
            return Err(result.err_msg);
        }
    }
    Ok(())
}

/// True once a complete index exists. The positive answer is remembered for this process.
pub fn is_ready(ctx: &Context, api: &WoxApi) -> bool {
    if READY.load(Ordering::SeqCst) {
        return true;
    }
    let result = api.db_query(
        ctx,
        DbQueryOption::new(
            FINAL_DB,
            "SELECT (SELECT value FROM meta WHERE key = 'ready'), (SELECT COUNT(*) FROM names)",
        ),
    );
    let ready = result.success
        && result.rows.first().is_some_and(|row| {
            row.first().and_then(Value::as_str) == Some("1")
                && row.get(1).and_then(Value::as_i64).unwrap_or(0) > 0
        });
    if ready {
        mark_ready(true);
    }
    ready
}

fn int_at(row: &[Value], index: usize) -> i64 {
    row.get(index)
        .and_then(|value| value.as_i64().or_else(|| value.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
}

fn text_at(row: &[Value], index: usize) -> String {
    row.get(index)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Columns: prefix, name, body, width, height, x, y, rotate, hflip, vflip.
const RECORD_COLUMNS: &str = "n.prefix, n.name, i.body, i.width, i.height, i.x, i.y, i.rotate, i.hflip, i.vflip";

fn row_to_record(row: &[Value]) -> IconRecord {
    IconRecord {
        prefix: text_at(row, 0),
        name: text_at(row, 1),
        body: text_at(row, 2),
        width: int_at(row, 3),
        height: int_at(row, 4),
        left: int_at(row, 5),
        top: int_at(row, 6),
        rotate: int_at(row, 7),
        h_flip: int_at(row, 8) != 0,
        v_flip: int_at(row, 9) != 0,
    }
}

/// Builds the search statement for a term; `palette` is all, color or mono.
pub fn build_search(term: &str, limit: usize, palette: &str) -> Option<(String, Vec<Value>)> {
    let spec = parse_icon_query(term)?;
    if limit == 0 {
        return None;
    }
    let like = |value: &str| format!("%{}%", escape_like(value));
    let (mut filter, filter_args, exact) = if !spec.prefix.is_empty() && !spec.name.is_empty() {
        (
            "n.prefix = ? AND n.key LIKE ? ESCAPE '\\'".to_string(),
            vec![json!(spec.prefix), json!(like(&spec.name))],
            spec.name.clone(),
        )
    } else if !spec.prefix.is_empty() {
        ("n.prefix = ?".to_string(), vec![json!(spec.prefix)], String::new())
    } else {
        (
            spec.tokens
                .iter()
                .map(|_| "n.key LIKE ? ESCAPE '\\'")
                .collect::<Vec<_>>()
                .join(" AND "),
            spec.tokens.iter().map(|token| json!(like(token))).collect(),
            spec.text.clone(),
        )
    };
    match palette {
        "color" => filter.push_str(" AND n.colorful = 1"),
        "mono" => filter.push_str(" AND n.colorful = 0"),
        _ => {}
    }
    let mut args = filter_args;
    args.push(json!(exact));
    args.push(json!(format!("{}%", escape_like(&exact))));
    args.push(json!(limit as i64));
    let sql = format!(
        "SELECT {RECORD_COLUMNS} FROM names n JOIN icons i ON i.id = n.id WHERE {filter} \
ORDER BY CASE WHEN lower(n.name) = ? THEN 0 WHEN lower(n.name) LIKE ? ESCAPE '\\' THEN 1 ELSE 2 END, \
length(n.name), n.prefix, n.name LIMIT ?"
    );
    Some((sql, args))
}

pub fn search(
    ctx: &Context,
    api: &WoxApi,
    term: &str,
    limit: usize,
    palette: &str,
) -> Result<impl ExactSizeIterator<Item = IconRecord>, String> {
    let rows = if let Some((sql, args)) = build_search(term, limit, palette) {
        let result = api.db_query(ctx, DbQueryOption::new(FINAL_DB, sql).args(args).max_rows(limit));
        if !result.success {
            return Err(result.err_msg);
        }
        result.rows
    } else {
        Vec::new()
    };
    // Decode rows on demand so a canceled query can skip the remaining SVG bodies.
    Ok(rows.into_iter().map(|row| row_to_record(&row)))
}

pub fn get(ctx: &Context, api: &WoxApi, prefix: &str, name: &str) -> Result<Option<IconRecord>, String> {
    let result = api.db_query(
        ctx,
        DbQueryOption::new(
            FINAL_DB,
            format!(
                "SELECT {RECORD_COLUMNS} FROM names n JOIN icons i ON i.id = n.id WHERE n.prefix = ? AND n.name = ?"
            ),
        )
        .args(vec![json!(prefix), json!(name)])
        .max_rows(1),
    );
    if !result.success {
        return Err(result.err_msg);
    }
    Ok(result.rows.first().map(|row| row_to_record(row)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_size_from_range_or_length_headers() {
        let mut headers = HashMap::new();
        headers.insert("content-length".to_string(), "1".to_string());
        headers.insert("Content-Range".to_string(), "bytes 0-0/52428800".to_string());
        assert_eq!(content_length_from_headers(&headers), 52_428_800);
        headers.remove("Content-Range");
        assert_eq!(content_length_from_headers(&headers), 1);
        assert_eq!(content_length_from_headers(&HashMap::new()), 0);
    }

    #[test]
    fn formats_sizes_and_mirrors() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(52_428_800), "50.0 MB");
        assert_eq!(
            mirror_url("https://registry.npmjs.org/@iconify/json/-/json-1.tgz").as_deref(),
            Some("https://registry.npmmirror.com/@iconify/json/-/json-1.tgz")
        );
        assert!(mirror_url("https://registry.npmmirror.com/x.tgz").is_none());
    }

    #[test]
    fn builds_token_prefix_and_palette_searches() {
        let (sql, args) = build_search("big dog", 20, "mono").unwrap();
        assert!(sql.contains("n.key LIKE ? ESCAPE '\\' AND n.key LIKE ? ESCAPE '\\' AND n.colorful = 0"));
        assert_eq!(args[0], json!("%big%"));
        assert_eq!(args[1], json!("%dog%"));
        assert_eq!(args[2], json!("big dog"));
        assert_eq!(args[3], json!("big dog%"));
        assert_eq!(args[4], json!(20));

        let (sql, args) = build_search("mdi:home", 5, "all").unwrap();
        assert!(sql.contains("n.prefix = ? AND n.key LIKE ?"));
        assert_eq!(args[0], json!("mdi"));
        assert_eq!(args[1], json!("%home%"));
        assert_eq!(args[2], json!("home"));

        let (sql, args) = build_search("mdi:", 5, "color").unwrap();
        assert!(sql.contains("WHERE n.prefix = ? AND n.colorful = 1"));
        assert_eq!(args[1], json!(""));

        assert!(build_search("  ", 5, "all").is_none());
        assert!(build_search("dog", 0, "all").is_none());
        // Wildcards in the term are escaped, not interpreted.
        assert_eq!(build_search("a_b", 1, "all").unwrap().1[0], json!("%a\\_b%"));
    }

    #[test]
    fn schema_and_prepared_insert_statements_are_well_formed() {
        assert_eq!(schema_statements().len(), 3);
        let stmt = DbStatement::with_rows(INSERT_NAME_SQL, vec![vec![json!(1), json!("mdi")]]);
        assert_eq!(stmt.sql, INSERT_NAME_SQL);
        assert!(stmt.args.is_empty());
        assert_eq!(stmt.rows_args.len(), 1);
        let finalize = finalize_statements(7, "2.0");
        assert_eq!(finalize[1].args[3], json!("7"));
    }

    #[test]
    fn converts_rows_to_records() {
        let row = vec![
            json!("mdi"),
            json!("home"),
            json!("<path/>"),
            json!(24),
            json!(24),
            json!(0),
            json!(0),
            json!(1),
            json!(1),
            json!(0),
        ];
        let record = row_to_record(&row);
        assert_eq!((record.prefix.as_str(), record.name.as_str()), ("mdi", "home"));
        assert!(record.h_flip && !record.v_flip);
        assert_eq!(record.rotate, 1);
    }
}
