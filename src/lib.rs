mod catalog;
mod icon_svg;
mod query_text;

use catalog::PackageInfo;
use icon_svg::{download_icon_svg, icon_to_svg, iter_icons, progress_icon_svg, IconRecord, IconSet};
use query_text::parse_query;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use wox_plugin::{
    export_wox_plugin, ActionContext, Context, CopyParams, DownloadState, DownloadStatus,
    GridLayout, InitParams, InvokePluginToolHandlerOption, InvokePluginToolHandlerResult, LogLevel,
    OpenArchiveOption, Query, QueryLayout, QueryRefinement, QueryRefinementOption, QueryResponse,
    QueryResult, QueryResultAction, QueryResultRestore, ReadCacheOption,
    ReadNextArchiveEntryOption, RefreshQueryParam, RestoreQueryResultRequest, ShowToastMsgOption,
    StartDownloadOption, UpdatableResult, WoxApi, WoxImage, WoxPlugin, WriteCacheOption,
};

const STATUS_RESULT_ID: &str = "iconify-catalog-status";
const STATUS_ACTION_ID: &str = "iconify-download";
const RESULT_LIMIT: usize = 100;
const MAX_DOWNLOAD_BYTES: i64 = 200 << 20;
const OFFER_TIMEOUT_MS: i32 = 2500;
const DOWNLOAD_OFFER_TIMEOUT_MS: i32 = 20000;

const EXECUTE_SVG: &str = concat!(
    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" viewBox=\"0 0 24 24\" fill=\"none\" ",
    "stroke=\"var(--wox-theme-icon-color)\" stroke-width=\"1.8\" stroke-linecap=\"round\" stroke-linejoin=\"round\">",
    "<path d=\"M13 2 4.5 13.5h5.5L9 22l10-13h-6z\"/></svg>"
);
const COPY_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="var(--wox-theme-icon-color)" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/></svg>"#;
const LINK_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="var(--wox-theme-icon-color)" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M9 15l6-6M10 7l1.8-1.8a5 5 0 0 1 7 7L17 14M14 17l-1.8 1.8a5 5 0 0 1-7-7L7 10"/></svg>"#;
const COPY_NAME_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="var(--wox-theme-icon-color)" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="8" y="8" width="13" height="13" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/><path d="M12 12h5m-2.5 0v5"/></svg>"#;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Phase {
    #[default]
    Missing,
    Downloading,
    Verifying,
    Indexing,
    Ready,
    Error,
}

impl Phase {
    fn is_running(self) -> bool {
        matches!(self, Phase::Downloading | Phase::Verifying | Phase::Indexing)
    }
}

/// Progress of the cooperative indexing run that follows a completed download.
struct IndexRun {
    handle: String,
    next_id: i64,
    version: String,
}

#[derive(Default)]
struct State {
    platform: String,
    phase: Phase,
    done: i64,
    total: i64,
    detail: String,
    error: String,
    offer: Option<PackageInfo>,
    offer_tried: bool,
    status_ids: Vec<String>,
    last_search: String,
    translations: HashMap<String, String>,
    index: Option<IndexRun>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mutex = STATE.get_or_init(|| Mutex::new(State::default()));
    let mut guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

// ---------------------------------------------------------------------------
// Text helpers
// ---------------------------------------------------------------------------

fn format_i18n(template: &str, params: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (key, value) in params {
        out = out.replace(&format!("{{{key}}}"), value);
    }
    out
}

/// Translations are cached because status views are rebuilt on every progress update.
fn tr(ctx: &Context, api: &WoxApi, key: &str, params: &[(&str, &str)]) -> String {
    let cached = with_state(|s| s.translations.get(key).cloned());
    let raw = match cached {
        Some(raw) => raw,
        None => {
            let fetched = api.get_translation(ctx, key);
            with_state(|s| s.translations.insert(key.to_string(), fetched.clone()));
            fetched
        }
    };
    let raw = if raw.is_empty() { key.to_string() } else { raw };
    format_i18n(&raw, params)
}

fn short_error(error: &str) -> String {
    let text = error.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > 240 {
        let head: String = text.chars().take(237).collect();
        return format!("{head}...");
    }
    text
}

/// Percent-encodes like Python's urllib.parse.quote(value, safe="").
fn percent_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn palette_filter(value: Option<&String>) -> &'static str {
    match value.and_then(|v| v.split(',').next()).map(str::trim) {
        Some("color") => "color",
        Some("mono") => "mono",
        _ => "all",
    }
}

/// Uses the query hint's search argument when present, so command-style queries still work.
fn search_text(query: &Query) -> String {
    if let Some(hint) = &query.query_hint {
        for element in &hint.elements {
            if element.id == "search" && element.kind == "argument" {
                return element.value.clone();
            }
        }
    }
    query.search.clone()
}

fn primary_hotkey(platform: &str, key: &str) -> String {
    let modifier = if platform.eq_ignore_ascii_case("darwin") {
        "cmd"
    } else {
        "ctrl"
    };
    format!("{modifier}+{key}")
}

// ---------------------------------------------------------------------------
// Download offer
// ---------------------------------------------------------------------------

fn parse_cached_offer(data: &str) -> Option<PackageInfo> {
    serde_json::from_str(data).ok()
}

/// The package shown in the download offer: memory first, then the cache, then one quick lookup.
fn display_offer(ctx: &Context, api: &WoxApi) -> Option<PackageInfo> {
    if let Some(offer) = with_state(|s| s.offer.clone()) {
        return Some(offer);
    }
    let cached = api.read_cache(ctx, ReadCacheOption::new(catalog::OFFER_CACHE_KEY));
    if cached.success && cached.found {
        if let Some(offer) = parse_cached_offer(&cached.data) {
            with_state(|s| s.offer = Some(offer.clone()));
            return Some(offer);
        }
    }
    if with_state(|s| std::mem::replace(&mut s.offer_tried, true)) {
        return None;
    }
    let offer = catalog::fetch_package_info(ctx, api, OFFER_TIMEOUT_MS).ok()?;
    store_offer(ctx, api, &offer);
    Some(offer)
}

fn store_offer(ctx: &Context, api: &WoxApi, offer: &PackageInfo) {
    with_state(|s| s.offer = Some(offer.clone()));
    if let Ok(data) = serde_json::to_string(offer) {
        api.write_cache(ctx, WriteCacheOption::new(catalog::OFFER_CACHE_KEY, data));
    }
}

// ---------------------------------------------------------------------------
// Status result
// ---------------------------------------------------------------------------

fn svg(data: String) -> WoxImage {
    WoxImage::svg(data)
}

fn byte_progress(ctx: &Context, api: &WoxApi, done: i64, total: i64) -> (String, String, String, WoxImage) {
    if total <= 0 && done <= 0 {
        return (
            tr(ctx, api, "progress_starting_title", &[]),
            tr(ctx, api, "progress_starting_subtitle", &[]),
            tr(ctx, api, "progress_starting_action", &[]),
            svg(progress_icon_svg(None)),
        );
    }
    let done_text = catalog::format_bytes(done);
    if total <= 0 {
        return (
            tr(ctx, api, "progress_downloading_title", &[]),
            tr(ctx, api, "progress_downloading_unknown_subtitle", &[("done", &done_text)]),
            tr(ctx, api, "progress_downloading_unknown_action", &[("done", &done_text)]),
            svg(progress_icon_svg(None)),
        );
    }
    let percent = ((done * 100 / total).min(100)).to_string();
    let total_text = catalog::format_bytes(total);
    let params = [("done", done_text.as_str()), ("total", total_text.as_str()), ("percent", percent.as_str())];
    (
        tr(ctx, api, "progress_downloading_title", &[]),
        tr(ctx, api, "progress_downloading_subtitle", &params),
        tr(ctx, api, "progress_downloading_action", &params),
        svg(progress_icon_svg(Some(done as f64 / total as f64))),
    )
}

/// Title, subtitle, action name and icon for the current catalog phase.
fn status_view(ctx: &Context, api: &WoxApi) -> (String, String, String, WoxImage) {
    let (phase, done, total, error, detail) =
        with_state(|s| (s.phase, s.done, s.total, s.error.clone(), s.detail.clone()));
    match phase {
        Phase::Downloading => byte_progress(ctx, api, done, total),
        Phase::Verifying => (
            tr(ctx, api, "progress_verifying_title", &[]),
            tr(ctx, api, "progress_verifying_subtitle", &[]),
            tr(ctx, api, "progress_verifying_action", &[]),
            svg(progress_icon_svg(None)),
        ),
        Phase::Indexing => {
            let detail_suffix = if detail.is_empty() {
                String::new()
            } else {
                tr(ctx, api, "progress_indexing_detail_suffix", &[("detail", &detail)])
            };
            let (done_text, total_text) = (done.to_string(), total.to_string());
            let fraction = (total > 0).then(|| done as f64 / total as f64);
            (
                tr(ctx, api, "progress_indexing_title", &[]),
                tr(
                    ctx,
                    api,
                    "progress_indexing_subtitle",
                    &[("done", &done_text), ("total", &total_text), ("detail", &detail_suffix)],
                ),
                tr(
                    ctx,
                    api,
                    "progress_indexing_action",
                    &[("done", &done_text), ("total", &total_text)],
                ),
                svg(progress_icon_svg(fraction)),
            )
        }
        Phase::Error => {
            let message = {
                let short = short_error(&error);
                if short.is_empty() {
                    tr(ctx, api, "download_failed_title", &[])
                } else {
                    short
                }
            };
            (
                tr(ctx, api, "download_failed_title", &[]),
                tr(ctx, api, "download_failed_subtitle", &[("error", &message)]),
                tr(ctx, api, "download_retry_action", &[]),
                svg(download_icon_svg()),
            )
        }
        Phase::Ready => (
            tr(ctx, api, "download_ready_title", &[]),
            tr(ctx, api, "download_ready_subtitle", &[]),
            tr(ctx, api, "download_ready_action", &[]),
            svg(download_icon_svg()),
        ),
        Phase::Missing => {
            let size_suffix = display_offer(ctx, api)
                .filter(|offer| offer.download_size > 0)
                .map(|offer| {
                    tr(
                        ctx,
                        api,
                        "download_size_suffix",
                        &[("size", &catalog::format_bytes(offer.download_size))],
                    )
                })
                .unwrap_or_default();
            (
                tr(ctx, api, "download_title", &[]),
                tr(ctx, api, "download_subtitle", &[("size", &size_suffix)]),
                tr(ctx, api, "download_action", &[("size", &size_suffix)]),
                svg(download_icon_svg()),
            )
        }
    }
}

fn status_result(ctx: &Context, api: &WoxApi) -> QueryResult {
    let (title, subtitle, action_name, icon) = status_view(ctx, api);
    let action = api
        .action_with_id(ctx, STATUS_ACTION_ID, action_name, |ctx, api, action| {
            on_download(ctx, api, action)
        })
        .with_icon(svg(EXECUTE_SVG.to_string()))
        .with_default(true)
        .with_prevent_hide(true);
    QueryResult::new(title)
        .with_id(STATUS_RESULT_ID)
        .with_subtitle(subtitle)
        .with_icon(icon)
        .with_score(1000)
        .with_actions(vec![action])
}

fn remember_status(result_id: &str) {
    with_state(|s| {
        if !s.status_ids.iter().any(|id| id == STATUS_RESULT_ID) {
            s.status_ids.push(STATUS_RESULT_ID.to_string());
        }
        if !result_id.is_empty() && !s.status_ids.iter().any(|id| id == result_id) {
            s.status_ids.push(result_id.to_string());
        }
    });
}

/// Pushes the current phase to every visible status result.
fn publish_status(ctx: &Context, api: &WoxApi) {
    let status = status_result(ctx, api);
    let ids = with_state(|s| s.status_ids.clone());
    for id in ids {
        api.update_result(
            ctx,
            UpdatableResult::new(id)
                .with_title(status.title.clone())
                .with_subtitle(status.sub_title.clone())
                .with_icon(status.icon.clone())
                .with_actions(status.actions.clone()),
        );
    }
}

fn set_phase(phase: Phase, error: &str) {
    with_state(|s| {
        s.phase = phase;
        s.error = error.to_string();
    });
}

// ---------------------------------------------------------------------------
// Download and indexing
// ---------------------------------------------------------------------------

fn on_download(ctx: &Context, api: &WoxApi, action: ActionContext) {
    remember_status(&action.result_id);
    if catalog::is_ready(ctx, api) {
        api.refresh_query(ctx, RefreshQueryParam::default().preserve_selected_index(false));
        return;
    }
    if with_state(|s| s.phase.is_running()) {
        publish_status(ctx, api);
        return;
    }
    with_state(|s| {
        s.phase = Phase::Downloading;
        s.done = 0;
        s.total = 0;
        s.detail.clear();
        s.error.clear();
    });

    // Resolve the newest package for the actual download; fall back to the offer shown earlier.
    let offer = match catalog::fetch_package_info(ctx, api, DOWNLOAD_OFFER_TIMEOUT_MS) {
        Ok(offer) => {
            store_offer(ctx, api, &offer);
            offer
        }
        Err(err) => match with_state(|s| s.offer.clone()) {
            Some(offer) => offer,
            None => return fail_download(ctx, api, err),
        },
    };
    let mut option = StartDownloadOption::new(catalog::DOWNLOAD_ID, offer.tarball_url.clone(), catalog::ARCHIVE_CACHE_KEY)
        .integrity(offer.integrity.clone())
        .max_bytes(MAX_DOWNLOAD_BYTES);
    if let Some(mirror) = catalog::mirror_url(&offer.tarball_url) {
        option = option.fallback_url(mirror);
    }
    option
        .headers
        .insert("User-Agent".to_string(), "Wox.Plugin.Iconify/1.0.0".to_string());
    with_state(|s| {
        s.index = Some(IndexRun {
            handle: String::new(),
            next_id: 1,
            version: offer.version.clone(),
        })
    });
    let started = api.start_download(ctx, option, |ctx, api, status| on_download_progress(ctx, api, status));
    if !started.success {
        return fail_download(ctx, api, started.err_msg);
    }
    publish_status(ctx, api);
}

fn fail_download(ctx: &Context, api: &WoxApi, message: String) {
    api.log(ctx, LogLevel::Error, format!("Iconify download failed: {message}"));
    with_state(|s| s.index = None);
    set_phase(Phase::Error, &message);
    publish_status(ctx, api);
    api.show_toast_msg(ctx, ShowToastMsgOption::new("i18n:download_failed_title"));
}

/// Receives download status. After completion it is called once per indexing step while it returns true.
fn on_download_progress(ctx: &Context, api: &WoxApi, status: DownloadStatus) -> bool {
    match status.state {
        DownloadState::Downloading | DownloadState::Pending => {
            with_state(|s| {
                s.phase = Phase::Downloading;
                s.done = status.bytes_done;
                s.total = status.bytes_total;
            });
            publish_status(ctx, api);
            false
        }
        DownloadState::Verifying => {
            set_phase(Phase::Verifying, "");
            publish_status(ctx, api);
            false
        }
        DownloadState::Completed => index_step(ctx, api),
        DownloadState::Failed => {
            fail_download(ctx, api, status.error);
            false
        }
        DownloadState::Canceled => {
            with_state(|s| {
                s.index = None;
                s.phase = Phase::Missing;
                s.done = 0;
                s.total = 0;
            });
            publish_status(ctx, api);
            false
        }
        _ => false,
    }
}

fn fail_index(ctx: &Context, api: &WoxApi, message: String) -> bool {
    if let Some(run) = with_state(|s| s.index.take()) {
        if !run.handle.is_empty() {
            api.close_archive(ctx, wox_plugin::CloseArchiveOption { handle: run.handle });
        }
    }
    api.db_delete(ctx, wox_plugin::DbDeleteOption::new(catalog::BUILD_DB));
    api.log(ctx, LogLevel::Error, format!("Iconify indexing failed: {message}"));
    set_phase(Phase::Error, &message);
    publish_status(ctx, api);
    api.show_toast_msg(ctx, ShowToastMsgOption::new("i18n:download_failed_title"));
    false
}

/// Indexes one icon set per call so queries can run between steps. Returns true while more remain.
fn index_step(ctx: &Context, api: &WoxApi) -> bool {
    let begun = with_state(|s| s.index.as_ref().map(|run| !run.handle.is_empty()));
    let Some(begun) = begun else {
        // The run was canceled or failed before the download completed.
        return false;
    };
    if !begun {
        return begin_index(ctx, api);
    }

    let handle = with_state(|s| s.index.as_ref().map(|run| run.handle.clone())).unwrap_or_default();
    let entry = api.read_next_archive_entry(ctx, ReadNextArchiveEntryOption::new(handle.clone()));
    if !entry.success {
        return fail_index(ctx, api, entry.err_msg);
    }
    if entry.eof {
        return finish_index(ctx, api, handle);
    }

    let stem = entry
        .name
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .trim_end_matches(".json")
        .to_string();
    // Sets that are too large for one read or that fail to parse are skipped, like unreadable JSON before.
    if !entry.truncated {
        if let Ok(set) = serde_json::from_str::<IconSet>(&entry.data) {
            drop(entry);
            let records = iter_icons(&set, &stem);
            drop(set);
            let mut next_id = with_state(|s| s.index.as_ref().map_or(1, |run| run.next_id));
            if let Err(err) = catalog::insert_records(ctx, api, &records, &mut next_id) {
                return fail_index(ctx, api, err);
            }
            with_state(|s| {
                if let Some(run) = s.index.as_mut() {
                    run.next_id = next_id;
                }
            });
        }
    }
    with_state(|s| {
        s.done += 1;
        s.detail = stem;
    });
    publish_status(ctx, api);
    true
}

fn begin_index(ctx: &Context, api: &WoxApi) -> bool {
    api.db_delete(ctx, wox_plugin::DbDeleteOption::new(catalog::BUILD_DB));
    let schema = api.db_exec(
        ctx,
        wox_plugin::DbExecOption::batch(catalog::BUILD_DB, catalog::schema_statements()),
    );
    if !schema.success {
        return fail_index(ctx, api, schema.err_msg);
    }
    let opened = api.open_archive(
        ctx,
        OpenArchiveOption::new(catalog::ARCHIVE_CACHE_KEY)
            .prefix("package/json/")
            .suffix(".json"),
    );
    if !opened.success {
        return fail_index(ctx, api, opened.err_msg);
    }
    with_state(|s| {
        if let Some(run) = s.index.as_mut() {
            run.handle = opened.handle.clone();
        }
        s.phase = Phase::Indexing;
        s.done = 0;
        s.total = opened.total_entries;
        s.detail.clear();
        s.error.clear();
    });
    publish_status(ctx, api);
    true
}

fn finish_index(ctx: &Context, api: &WoxApi, handle: String) -> bool {
    let (next_id, version) = with_state(|s| {
        s.index
            .as_ref()
            .map(|run| (run.next_id, run.version.clone()))
            .unwrap_or((1, String::new()))
    });
    let icon_count = next_id - 1;
    if icon_count <= 0 {
        return fail_index(ctx, api, "The archive did not contain any icons".to_string());
    }
    let sealed = api.db_exec(
        ctx,
        wox_plugin::DbExecOption::batch(
            catalog::BUILD_DB,
            catalog::finalize_statements(icon_count, &version),
        ),
    );
    if !sealed.success {
        return fail_index(ctx, api, sealed.err_msg);
    }
    api.close_archive(ctx, wox_plugin::CloseArchiveOption { handle });
    with_state(|s| {
        if let Some(run) = s.index.as_mut() {
            run.handle.clear();
        }
    });
    // Swapping the finished database in makes the whole catalog appear at once.
    let swapped = api.db_rename(ctx, wox_plugin::DbRenameOption::new(catalog::BUILD_DB, catalog::FINAL_DB));
    if !swapped.success {
        return fail_index(ctx, api, swapped.err_msg);
    }
    api.delete_download_cache(
        ctx,
        wox_plugin::DeleteDownloadCacheOption {
            cache_key: catalog::ARCHIVE_CACHE_KEY.to_string(),
        },
    );
    catalog::mark_ready(true);
    with_state(|s| {
        s.index = None;
        s.phase = Phase::Ready;
        s.error.clear();
    });
    publish_status(ctx, api);
    api.log(ctx, LogLevel::Info, format!("Iconify catalog ready, {icon_count} icons"));
    api.show_toast_msg(ctx, ShowToastMsgOption::new("i18n:download_ready_title"));
    if !with_state(|s| s.last_search.trim().is_empty()) {
        api.refresh_query(ctx, RefreshQueryParam::default().preserve_selected_index(false));
    }
    false
}

// ---------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------

fn icon_context(record: &IconRecord, color: Option<&str>) -> HashMap<String, String> {
    HashMap::from([
        ("prefix".to_string(), record.prefix.clone()),
        ("name".to_string(), record.name.clone()),
        ("color".to_string(), color.unwrap_or_default().to_string()),
    ])
}

fn icon_url(record: &IconRecord, color: Option<&str>) -> String {
    let mut url = format!(
        "https://api.iconify.design/{}/{}.svg",
        percent_encode(&record.prefix),
        percent_encode(&record.name)
    );
    if let Some(color) = color.filter(|c| !c.is_empty()) {
        url.push_str(&format!("?color={}", percent_encode(color)));
    }
    url
}

fn grid_response(results: Vec<QueryResult>, refinement: QueryRefinement) -> QueryResponse {
    QueryResponse::from_results(results)
        .with_refinements(vec![refinement])
        .with_layout(QueryLayout::default().grid(GridLayout::new(10, 1.0).item_padding(12).item_margin(6)))
}

fn palette_refinement(ctx: &Context, api: &WoxApi) -> QueryRefinement {
    let platform = with_state(|s| s.platform.clone());
    QueryRefinement::single_select(
        "palette",
        tr(ctx, api, "refinement_palette", &[]),
        vec![
            QueryRefinementOption::new("all", tr(ctx, api, "refinement_palette_all", &[])),
            QueryRefinementOption::new("color", tr(ctx, api, "refinement_palette_color", &[])),
            QueryRefinementOption::new("mono", tr(ctx, api, "refinement_palette_mono", &[])),
        ],
    )
    .with_hotkey(primary_hotkey(&platform, "t"))
    .with_default_value(vec!["all".to_string()])
    .with_persist(true)
}

fn register_copy_actions(ctx: &Context, api: &WoxApi) -> [wox_plugin::QueryResultAction; 3] {
    let copy_svg = api
        .action_with_id(ctx, "copy_svg", "i18n:action_copy_svg", |ctx, api, action| {
            let data = &action.context_data;
            let prefix = data.get("prefix").cloned().unwrap_or_default();
            let name = data.get("name").cloned().unwrap_or_default();
            match catalog::get(ctx, api, &prefix, &name) {
                Ok(Some(record)) => {
                    let color = data.get("color").filter(|c| !c.is_empty()).map(String::as_str);
                    api.copy(ctx, CopyParams::text(icon_to_svg(&record, color)));
                    api.show_toast_msg(ctx, ShowToastMsgOption::new("i18n:notify_svg_copied"));
                }
                _ => {
                    let message = tr(
                        ctx,
                        api,
                        "notify_svg_fetch_error",
                        &[("error", "icon is not in the local catalog")],
                    );
                    api.show_toast_msg(ctx, ShowToastMsgOption::new(message));
                }
            }
        })
        .with_icon(svg(COPY_SVG.to_string()))
        .with_default(true);
    let copy_url = api
        .action_with_id(ctx, "copy_url", "i18n:action_copy_url", |ctx, api, action| {
            let url = action.context_data.get("url").cloned().unwrap_or_default();
            api.copy(ctx, CopyParams::text(url));
            api.show_toast_msg(ctx, ShowToastMsgOption::new("i18n:notify_url_copied"));
        })
        .with_icon(svg(LINK_SVG.to_string()));
    let copy_name = api
        .action_with_id(ctx, "copy_name", "i18n:action_copy_name", |ctx, api, action| {
            let name = action.context_data.get("full_name").cloned().unwrap_or_default();
            api.copy(ctx, CopyParams::text(name.clone()));
            let message = tr(ctx, api, "notify_name_copied", &[("name", &name)]);
            api.show_toast_msg(ctx, ShowToastMsgOption::new(message));
        })
        .with_icon(svg(COPY_NAME_SVG.to_string()));
    [copy_svg, copy_url, copy_name]
}

fn icon_subtitle(ctx: &Context, api: &WoxApi, color: Option<&str>) -> String {
    let suffix = match color.filter(|c| !c.is_empty()) {
        Some(color) => tr(ctx, api, "result_subtitle_color_suffix", &[("color", color)]),
        None => String::new(),
    };
    tr(ctx, api, "result_subtitle", &[("suffix", &suffix)])
}

fn build_icon_result(
    record: &IconRecord,
    color: Option<&str>,
    subtitle: String,
    score: i64,
    copy_actions: &[QueryResultAction; 3],
) -> QueryResult {
    let color = color.filter(|c| !c.is_empty());
    let icon_name = format!("{}:{}", record.prefix, record.name);
    let identity_key = match color {
        Some(c) => format!("iconify:{icon_name}:{c}"),
        None => format!("iconify:{icon_name}"),
    };
    let mut restore_data = HashMap::from([
        ("prefix".to_string(), record.prefix.clone()),
        ("name".to_string(), record.name.clone()),
    ]);
    if let Some(c) = color {
        restore_data.insert("color".to_string(), c.to_string());
    }

    let mut data = icon_context(record, color);
    let mut url_data = data.clone();
    url_data.insert("url".to_string(), icon_url(record, color));
    let mut name_data = data.clone();
    name_data.insert("full_name".to_string(), icon_name.clone());
    data.remove("url");
    let display_color = color.unwrap_or("var(--wox-theme-icon-color)");

    QueryResult::new(icon_name.clone())
        .with_id(icon_name)
        .with_identity_key(identity_key)
        .with_restore(QueryResultRestore::new().with_data(restore_data))
        .with_subtitle(subtitle)
        .with_score(score)
        .with_icon(svg(icon_to_svg(record, Some(display_color))))
        .with_actions(vec![
            copy_actions[0].clone().with_context_data(data),
            copy_actions[1].clone().with_context_data(url_data),
            copy_actions[2].clone().with_context_data(name_data),
        ])
}

// ---------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct IconifyPlugin;

impl WoxPlugin for IconifyPlugin {
    fn init(&mut self, ctx: &Context, api: &WoxApi, params: InitParams) -> Result<(), String> {
        with_state(|s| s.platform = params.platform.clone());
        if catalog::is_ready(ctx, api) {
            with_state(|s| s.phase = Phase::Ready);
            api.log(ctx, LogLevel::Info, "Iconify catalog ready");
        }
        Ok(())
    }

    fn query(&mut self, ctx: &Context, api: &WoxApi, query: Query) -> Result<QueryResponse, String> {
        with_state(|s| s.last_search = query.search.clone());
        if !catalog::is_ready(ctx, api) {
            remember_status(STATUS_RESULT_ID);
            return Ok(QueryResponse::from_results(vec![status_result(ctx, api)]));
        }

        let (term, color) = parse_query(&search_text(&query));
        let palette = palette_filter(query.refinements.get("palette"));
        let refinement = palette_refinement(ctx, api);
        if term.is_empty() {
            return Ok(grid_response(Vec::new(), refinement));
        }
        let search = catalog::search(ctx, api, &term, RESULT_LIMIT, palette);
        if ctx.is_canceled() {
            return Ok(QueryResponse::default());
        }
        let records = match search {
            Ok(records) => records,
            Err(err) => {
                api.log(ctx, LogLevel::Error, format!("Local icon search failed: {err}"));
                let result = QueryResult::new("i18n:error_search_title")
                    .with_subtitle(err)
                    .with_icon(WoxImage::relative_path("images/app.svg"));
                return Ok(QueryResponse::from_results(vec![result]));
            }
        };

        let subtitle = icon_subtitle(ctx, api, color.as_deref());
        let copy_actions = register_copy_actions(ctx, api);
        let mut results = Vec::with_capacity(records.len());
        for (index, record) in records.enumerate() {
            results.push(build_icon_result(
                &record,
                color.as_deref(),
                subtitle.clone(),
                (RESULT_LIMIT - index) as i64,
                &copy_actions,
            ));
            // Stop before building another icon or serializing a stale grid.
            if ctx.is_canceled() {
                return Ok(QueryResponse::default());
            }
        }
        Ok(grid_response(results, refinement))
    }

    fn restore_query_result(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        request: RestoreQueryResultRequest,
    ) -> Result<Option<QueryResult>, String> {
        let (fallback_prefix, fallback_name, fallback_color) = request
            .identity_key
            .strip_prefix("iconify:")
            .and_then(|rest| {
                let (prefix, tail) = rest.split_once(':')?;
                match tail.split_once(':') {
                    Some((name, color)) => Some((prefix, name, Some(color))),
                    None => Some((prefix, tail, None)),
                }
            })
            .unwrap_or(("", "", None));
        let prefix = request
            .data
            .get("prefix")
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_prefix);
        let name = request
            .data
            .get("name")
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_name);
        if prefix.is_empty() || name.is_empty() {
            return Ok(None);
        }
        if !catalog::is_ready(ctx, api) {
            return Err("Iconify catalog is not downloaded yet".to_string());
        }
        let Some(record) = catalog::get(ctx, api, prefix, name)? else {
            return Ok(None);
        };
        let color = request
            .data
            .get("color")
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .or(fallback_color.filter(|s| !s.is_empty()));
        let subtitle = icon_subtitle(ctx, api, color);
        let copy_actions = register_copy_actions(ctx, api);
        Ok(Some(build_icon_result(
            &record,
            color,
            subtitle,
            100,
            &copy_actions,
        )))
    }

    fn on_manifest_tool(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        handler: &str,
        option: InvokePluginToolHandlerOption,
    ) -> InvokePluginToolHandlerResult {
        if !matches!(handler, "search_icons" | "get_icon") {
            return InvokePluginToolHandlerResult::err(
                "TOOL_NOT_FOUND",
                format!("unhandled manifest tool handler: {handler}"),
            );
        }
        if !catalog::is_ready(ctx, api) {
            return InvokePluginToolHandlerResult::err(
                "CATALOG_NOT_READY",
                "Download the catalog using the icon query first",
            );
        }
        let args = &option.arguments;
        if handler == "search_icons" {
            let term = args.get("query").and_then(|v| v.as_str()).unwrap_or_default().trim();
            if term.is_empty() {
                return InvokePluginToolHandlerResult::err("INVALID_ARGUMENTS", "query must not be blank");
            }
            let limit = args.get("limit").and_then(|v| v.as_i64()).unwrap_or(20).max(0) as usize;
            let palette = match args.get("palette").and_then(|v| v.as_str()) {
                Some("color") => "color",
                Some("mono") => "mono",
                _ => "all",
            };
            return match catalog::search(ctx, api, term, limit, palette) {
                Ok(records) => {
                    let icons: Vec<String> = records
                        .map(|record| format!("{}:{}", record.prefix, record.name))
                        .collect();
                    let mut output = serde_json::Map::new();
                    output.insert("icons".to_string(), json!(icons));
                    InvokePluginToolHandlerResult::ok(output)
                }
                Err(err) => InvokePluginToolHandlerResult::err("EXECUTION_FAILED", err),
            };
        }

        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let (prefix, icon_name) = match name.split_once(':') {
            Some((prefix, icon_name)) if !prefix.is_empty() && !icon_name.is_empty() => (prefix, icon_name),
            _ => return InvokePluginToolHandlerResult::err("INVALID_ARGUMENTS", "name must be prefix:name"),
        };
        let mut color: Option<String> = None;
        if let Some(raw) = args.get("color").and_then(|v| v.as_str()) {
            match parse_query(&format!("icon {raw}")) {
                (term, Some(parsed)) if term == "icon" => color = Some(parsed),
                _ => {
                    return InvokePluginToolHandlerResult::err(
                        "INVALID_ARGUMENTS",
                        "Unsupported color; use #RGB, #RRGGBB or a common CSS color name",
                    )
                }
            }
        }
        match catalog::get(ctx, api, prefix, icon_name) {
            Ok(Some(record)) => {
                let mut output = serde_json::Map::new();
                output.insert("name".to_string(), json!(name));
                output.insert("svg".to_string(), json!(icon_to_svg(&record, color.as_deref())));
                InvokePluginToolHandlerResult::ok(output)
            }
            Ok(None) => InvokePluginToolHandlerResult::err("ICON_NOT_FOUND", format!("Icon not found: {name}")),
            Err(err) => InvokePluginToolHandlerResult::err("EXECUTION_FAILED", err),
        }
    }
}

export_wox_plugin!(IconifyPlugin);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_encodes_like_python_quote() {
        assert_eq!(percent_encode("mdi"), "mdi");
        assert_eq!(percent_encode("#ff0000"), "%23ff0000");
        assert_eq!(percent_encode("a b/c"), "a%20b%2Fc");
        assert_eq!(percent_encode("日"), "%E6%97%A5");
        assert_eq!(percent_encode("a_b-c.d~"), "a_b-c.d~");
    }

    #[test]
    fn picks_palette_and_search_text() {
        assert_eq!(palette_filter(Some(&"color".to_string())), "color");
        assert_eq!(palette_filter(Some(&" mono, other".to_string())), "mono");
        assert_eq!(palette_filter(Some(&"weird".to_string())), "all");
        assert_eq!(palette_filter(None), "all");

        let mut query = Query::default();
        query.search = "fallback".to_string();
        assert_eq!(search_text(&query), "fallback");
        query.query_hint = Some(wox_plugin::QueryHint {
            elements: vec![wox_plugin::QueryHintElement {
                id: "search".to_string(),
                kind: "argument".to_string(),
                value: "from hint".to_string(),
                ..Default::default()
            }],
        });
        assert_eq!(search_text(&query), "from hint");
    }

    #[test]
    fn formats_text_and_hotkeys() {
        assert_eq!(format_i18n("{done} / {total}", &[("done", "1"), ("total", "2")]), "1 / 2");
        assert_eq!(primary_hotkey("darwin", "t"), "cmd+t");
        assert_eq!(primary_hotkey("windows", "t"), "ctrl+t");
        let long = "x ".repeat(200);
        assert!(short_error(&long).ends_with("...") && short_error(&long).chars().count() == 240);
        assert_eq!(short_error("a\n  b"), "a b");
    }

    #[test]
    fn builds_urls_with_optional_color() {
        let record = IconRecord {
            prefix: "mdi".into(),
            name: "home outline".into(),
            body: String::new(),
            width: 24,
            height: 24,
            left: 0,
            top: 0,
            rotate: 0,
            h_flip: false,
            v_flip: false,
        };
        assert_eq!(icon_url(&record, None), "https://api.iconify.design/mdi/home%20outline.svg");
        assert_eq!(
            icon_url(&record, Some("#fff")),
            "https://api.iconify.design/mdi/home%20outline.svg?color=%23fff"
        );
    }

    #[test]
    fn offer_cache_round_trips() {
        let offer = PackageInfo {
            version: "2.0.0".to_string(),
            tarball_url: "https://registry.npmjs.org/x.tgz".to_string(),
            integrity: "sha512-abc".to_string(),
            download_size: 42,
        };
        let data = serde_json::to_string(&offer).unwrap();
        assert_eq!(parse_cached_offer(&data), Some(offer));
        assert!(parse_cached_offer("nope").is_none());
    }
}
