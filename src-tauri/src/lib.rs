mod db;
mod downloader;
mod nhentai;
mod routes_library;
mod routes_media;
mod saucenao;

use axum::{
    extract::{DefaultBodyLimit, Path as AxumPath, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use db::{Db, FavoriteRow, TagRow};
use nhentai::{as_i64, as_str, CdnCache};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{plugin::PermissionState, Manager};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use tower_http::cors::CorsLayer;

#[derive(Default, Clone)]
pub struct ImportJob {
    pub running: bool,
    pub cancel_requested: bool,
    pub page: i64,
    pub num_pages: i64,
    pub imported: i64,
    pub skipped: i64,
    pub wait_until_ms: i64,
    pub message: String,
    pub error: String,
}

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Db>,
    pub client: reqwest::Client,
    pub cdn: Arc<CdnCache>,
    pub download_root: PathBuf,
    pub app_handle: tauri::AppHandle,
    pub import_job: Arc<Mutex<ImportJob>>,
}

struct AppPort(u16);

#[tauri::command]
fn get_api_base(port: tauri::State<'_, AppPort>) -> String {
    format!("http://127.0.0.1:{}", port.0)
}

#[tauri::command]
fn export_backup(app: tauri::AppHandle, port: tauri::State<'_, AppPort>) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{}/api/backup/export", port.0);
    app.opener().open_url(&url, None::<&str>).map_err(|e| e.to_string())
}

fn json_err(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

fn anchor_fav_at(anchor_sec: i64, offset_sec: i64) -> String {
    chrono::DateTime::from_timestamp(anchor_sec - offset_sec, 0)
        .unwrap_or_else(chrono::Utc::now)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

fn join_tag_type(tags: &[TagRow], ty: &str) -> String {
    tags.iter()
        .filter(|t| t.tag_type == ty)
        .map(|t| t.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn tags_from_cached_or_ids(db: &Db, id: i64, tag_ids: &[i64]) -> Vec<TagRow> {
    if let Some(raw) = db.get_cached_gallery(id, 0) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            if let Some(arr) = v.get("tags").and_then(|x| x.as_array()) {
                return arr.iter().map(|t| TagRow {
                    id: as_i64(t.get("id")),
                    tag_type: as_str(t.get("type")),
                    name: as_str(t.get("name")),
                    slug: as_str(t.get("slug")),
                    count: as_i64(t.get("count")),
                }).collect();
            }
        }
    }
    db.resolve_tag_ids(tag_ids)
}

fn notify_updates(app: &tauri::AppHandle, updates: &[(String, i64)]) {
    if updates.is_empty() { return; }
    let body = updates.iter().take(5)
        .map(|(n, c)| format!("{n} (+{c} new)"))
        .collect::<Vec<_>>().join(", ");
    let _ = app.notification().builder()
        .title("New Galleries from Followed Creators!")
        .body(&body)
        .show();
}

// ---------- GALLERIES ----------
async fn api_galleries(State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Response {
    let page = q.get("page").and_then(|s| s.parse::<i64>().ok()).unwrap_or(1).max(1);
    let raw_q = q.get("q").or_else(|| q.get("query")).map(|s| s.trim().to_string()).unwrap_or_default();
    let lang = q.get("lang").or_else(|| q.get("language")).map(|s| s.trim().to_string()).unwrap_or_default();
    let raw_sort = q.get("sort").map(|s| s.trim().to_string()).unwrap_or_else(|| "date".into());
    let sort = if raw_sort == "newest" { "date".to_string() } else { raw_sort };
    let tag_id = q.get("tag_id").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);

    let mut final_query = raw_q.clone();
    if !lang.is_empty() && lang != "all" && !final_query.to_ascii_lowercase().contains("language:") {
        final_query = if final_query.is_empty() {
            format!("language:{lang}")
        } else {
            format!("{final_query} language:{lang}")
        };
    }

    let endpoint = if tag_id > 0 && raw_q.is_empty() && (lang.is_empty() || lang == "all") {
        let mut ep = format!("/api/v2/galleries/tagged?tag_id={tag_id}&page={page}");
        if sort != "date" {
            ep.push_str(&format!("&sort={}", nhentai::urlencoding_seg(&sort)));
        }
        ep
    } else if !final_query.is_empty() || tag_id > 0 {
        if tag_id > 0 && raw_q.is_empty() {
            if let Some(t) = st.db.resolve_tag_ids(&[tag_id]).into_iter().next() {
                final_query = format!("{}:\"{}\" {}", t.tag_type, t.name, final_query).trim().to_string();
            }
        }
        let q_str = if final_query.is_empty() { "*" } else { &final_query };
        format!(
            "/api/v2/search?query={}&sort={}&page={page}",
            nhentai::urlencoding_seg(q_str),
            nhentai::urlencoding_seg(&sort)
        )
    } else if sort == "popular" {
        format!("/api/v2/galleries/popular?page={page}")
    } else if sort.starts_with("popular-") {
        format!("/api/v2/search?query=*&sort={}&page={page}", nhentai::urlencoding_seg(&sort))
    } else {
        format!("/api/v2/galleries?page={page}")
    };

    let cdn = nhentai::get_cdn_config(&st.client, &st.db, &st.cdn).await;
    match nhentai::nh_fetch(&st.client, &st.db, reqwest::Method::GET, &endpoint, None).await {
        Ok(data) => {
            let fav_set = st.db.all_fav_ids();
            let raw_list = data.get("result").or_else(|| data.get("galleries"))
                .and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let galleries: Vec<Value> = raw_list.iter().map(|item| {
                let mut g = nhentai::normalize_list_item(item, &cdn);
                let id = as_i64(g.get("id"));
                if let Some(m) = g.as_object_mut() {
                    m.insert("is_favorited".into(), Value::Bool(fav_set.contains(&id)));
                }
                g
            }).collect();
            Json(json!({
                "galleries": galleries,
                "page": as_i64(data.get("page")).max(page),
                "num_pages": as_i64(data.get("num_pages")).max(1),
                "per_page": as_i64(data.get("per_page")).max(25),
                "total": as_i64(data.get("total"))
            })).into_response()
        }
        Err(e) => json_err(StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), e.message),
    }
}

async fn api_gallery_random(State(st): State<AppState>) -> Response {
    match nhentai::nh_fetch(&st.client, &st.db, reqwest::Method::GET, "/api/v2/galleries/random", None).await {
        Ok(data) => {
            let id = as_i64(data.get("id"));
            Json(json!({ "id": id })).into_response()
        }
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e.message),
    }
}

async fn api_tags_search(State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Response {
    let raw = q.get("q").or_else(|| q.get("query")).map(|s| s.trim().to_lowercase()).unwrap_or_default();
    if raw.is_empty() {
        return Json(json!({ "tags": [] })).into_response();
    }

    let mut type_filter = q.get("type").map(|s| s.trim().to_string()).unwrap_or_default();
    let mut term = raw.replace('"', "");
    for prefix in ["tag:", "artist:", "parody:", "character:", "group:", "language:", "category:"] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            type_filter = prefix.trim_end_matches(':').to_string();
            term = rest.replace('"', "").trim().to_string();
            break;
        }
    }
    if term.is_empty() {
        return Json(json!({ "tags": [] })).into_response();
    }

    let local_rows = st.db.search_cached_tags(&term, &type_filter);
    let mut remote_rows: Vec<TagRow> = Vec::new();
    if term.len() >= 2 {
        let body = if type_filter.is_empty() {
            json!({ "query": term })
        } else {
            json!({ "query": term, "type": type_filter })
        };
        if let Ok(data) = nhentai::nh_fetch(&st.client, &st.db, reqwest::Method::POST, "/api/v2/tags/search", Some(body)).await {
            let arr = if let Some(a) = data.get("result").and_then(|v| v.as_array()) {
                a.clone()
            } else if let Some(a) = data.as_array() {
                a.clone()
            } else {
                Vec::new()
            };
                .and_then(|v| v.as_array()).cloned().unwrap_or_default();
            remote_rows = arr.iter().take(12).map(|t| TagRow {
                id: as_i64(t.get("id")),
                tag_type: {
                    let ty = as_str(t.get("type"));
                    if !ty.is_empty() { ty } else if !type_filter.is_empty() { type_filter.clone() } else { "tag".into() }
                },
                name: as_str(t.get("name")),
                slug: as_str(t.get("slug")),
                count: as_i64(t.get("count")),
            }).collect();
            st.db.save_tags(&remote_rows);
        }
    }

    let mut seen = std::collections::HashSet::new();
    let mut merged = Vec::new();
    for t in remote_rows.into_iter().chain(local_rows.into_iter()) {
        if !t.name.is_empty() && seen.insert(format!("{}:{}", t.tag_type, t.name)) {
            merged.push(t);
            if merged.len() >= 12 { break; }
        }
    }
    Json(json!({ "tags": merged })).into_response()
}

async fn api_gallery_detail(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let use_cache = q.get("refresh").map(|s| s.as_str()) != Some("true");
    match nhentai::get_gallery_detail(&st.client, &st.db, &st.cdn, id, use_cache).await {
        Ok(detail) => {
            let fav = st.db.get_favorite(id);
            let followed_set: std::collections::HashSet<String> = st
                .db
                .list_followed()
                .map(|(l, _)| l.into_iter().map(|a| a.tag_name.to_lowercase()).collect())
                .unwrap_or_default();

            let creators: Vec<Value> = detail
                .get("tags")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter(|t| {
                            let ty = as_str(t.get("type"));
                            ty == "artist" || ty == "group"
                        })
                        .map(|t| {
                            let name = as_str(t.get("name"));
                            let mut obj = t.clone();
                            if let Some(m) = obj.as_object_mut() {
                                m.insert(
                                    "is_followed".into(),
                                    Value::Bool(followed_set.contains(&name.to_lowercase())),
                                );
                            }
                            obj
                        })
                        .collect()
                })
                .unwrap_or_default();

            Json(json!({
                "gallery": detail,
                "creators": creators,
                "is_favorited": fav.is_some(),
                "favorite_info": fav
            }))
            .into_response()
        }
        Err(e) => json_err(
            StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            e.message,
        ),
    }
}

async fn api_gallery_related(State(st): State<AppState>, AxumPath(id): AxumPath<i64>) -> Response {
    let cdn = nhentai::get_cdn_config(&st.client, &st.db, &st.cdn).await;
    match nhentai::nh_fetch(&st.client, &st.db, reqwest::Method::GET, &format!("/api/v2/galleries/{id}/related"), None).await {
        Ok(data) => {
            let fav_set = st.db.all_fav_ids();
            let raw = data.get("result").or_else(|| data.get("galleries")).and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let list: Vec<Value> = raw.iter().map(|i| {
                let mut g = nhentai::normalize_list_item(i, &cdn);
                let gid = as_i64(g.get("id"));
                if let Some(m) = g.as_object_mut() { m.insert("is_favorited".into(), Value::Bool(fav_set.contains(&gid))); }
                g
            }).collect();
            Json(json!({ "galleries": list })).into_response()
        }
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e.message),
    }
}

async fn api_gallery_download(State(st): State<AppState>, AxumPath(id): AxumPath<i64>) -> Response {
    match downloader::save_gallery_cbz(&st.client, &st.db, &st.cdn, &st.download_root, id).await {
        Ok(info) => Json(info).into_response(),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ---------- FOLLOWING ----------
async fn api_following_list(State(st): State<AppState>) -> Response {
    match st.db.list_followed() {
        Ok((artists, total_new)) => Json(json!({ "artists": artists, "total_new": total_new })).into_response(),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct FollowBody {
    tag_id: Option<i64>,
    tag_type: Option<String>,
    #[serde(alias = "tag_name")]
    name: Option<String>,
}

async fn api_following_add(State(st): State<AppState>, Json(b): Json<FollowBody>) -> Response {
    let id = b.tag_id.unwrap_or(0);
    let ty = b.tag_type.unwrap_or_else(|| "artist".into());
    let name = b.name.unwrap_or_default().trim().to_string();
    if name.is_empty() && id <= 0 {
        return json_err(StatusCode::BAD_REQUEST, "tag_name or tag_id is required");
    }
    match nhentai::sync_followed_tag(&st.client, &st.db, &st.cdn, &name, &ty, id, true).await {
        Ok(_) => Json(json!({ "ok": true, "tag_id": id, "tag_name": name })).into_response(),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e.message),
    }
}

async fn api_following_del(State(st): State<AppState>, AxumPath(key): AxumPath<String>) -> Response {
    match st.db.unfollow_by_key(&key) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn api_following_seen(State(st): State<AppState>, AxumPath(key): AxumPath<String>) -> Response {
    match st.db.mark_seen_by_key(&key) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}
async fn api_following_check(State(st): State<AppState>) -> Json<Value> {
    let (checked, updates) = nhentai::run_following_check(&st.client, &st.db, &st.cdn).await;
    notify_updates(&st.app_handle, &updates);
    Json(json!({ "ok": true, "checked": checked, "updated": updates.len() }))
}

// ---------- FAVORITES + BACKGROUND IMPORT ----------
async fn api_fav_list(State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Response {
    let s = |k: &str| q.get(k).map(|v| v.trim()).unwrap_or("");
    let sort = q.get("sort").map(|v| v.as_str()).unwrap_or("favorited_desc");
    match st.db.list_favorites(s("q"), s("artist"), s("parody"), s("collection"), sort) {
        Ok((favorites, facets)) => Json(json!({ "favorites": favorites, "facets": facets })).into_response(),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn api_fav_account(State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Response {
    if st.db.get_settings().nhentai_api_key.is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "NHENTAI_API_KEY is not set. Open Settings.");
    }
    let page = q.get("page").and_then(|s| s.parse::<i64>().ok()).unwrap_or(1).max(1);
    let cdn = nhentai::get_cdn_config(&st.client, &st.db, &st.cdn).await;
    match nhentai::nh_fetch(&st.client, &st.db, reqwest::Method::GET, &format!("/api/v2/favorites?page={page}"), None).await {
        Ok(data) => {
            let fav_set = st.db.all_fav_ids();
            let raw = data.get("result").or_else(|| data.get("galleries")).and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let list: Vec<Value> = raw.iter().map(|i| {
                let mut g = nhentai::normalize_list_item(i, &cdn);
                let gid = as_i64(g.get("id"));
                if let Some(m) = g.as_object_mut() { m.insert("is_favorited".into(), Value::Bool(fav_set.contains(&gid))); }
                g
            }).collect();
            Json(json!({ "galleries": list, "page": as_i64(data.get("page")).max(page), "num_pages": as_i64(data.get("num_pages")).max(1), "total": as_i64(data.get("total")) })).into_response()
        }
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e.message),
    }
}

async fn api_fav_import_status(State(st): State<AppState>) -> Json<Value> {
    let j = st.import_job.lock().unwrap().clone();
    let now_ms = chrono::Utc::now().timestamp_millis();
    let wait_left = if j.wait_until_ms > now_ms { (j.wait_until_ms - now_ms + 999) / 1000 } else { 0 };
    let next_p = st.db.get_meta("fav_import_next_page", "1").parse::<i64>().unwrap_or(1).max(1);
    Json(json!({
        "running": j.running, "page": j.page, "num_pages": j.num_pages,
        "imported": j.imported, "skipped": j.skipped, "wait_seconds_left": wait_left,
        "message": j.message, "error": j.error, "saved_next_page": next_p
    }))
}

async fn api_fav_import_stop(State(st): State<AppState>) -> Json<Value> {
    let mut j = st.import_job.lock().unwrap();
    if j.running { j.cancel_requested = true; j.message = "Stopping import...".into(); }
    Json(json!({ "ok": true }))
}

async fn api_fav_sync_latest(State(st): State<AppState>) -> Response {
    if st.db.get_settings().nhentai_api_key.is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "NHENTAI_API_KEY is not set. Open Settings.");
    }
    let cdn = nhentai::get_cdn_config(&st.client, &st.db, &st.cdn).await;
    let anchor = chrono::Utc::now().timestamp();
    let (mut added, mut checked_pages) = (0i64, 0i64);
    let existing = st.db.all_fav_ids();

    for page in 1..=5 {
        let Ok(data) = nhentai::nh_fetch(&st.client, &st.db, reqwest::Method::GET, &format!("/api/v2/favorites?page={page}"), None).await else { break };
        checked_pages += 1;
        let raw = data.get("result").or_else(|| data.get("galleries")).and_then(|v| v.as_array()).cloned().unwrap_or_default();
        if raw.is_empty() { break; }
        let per_page = as_i64(data.get("per_page")).max(25);
        let mut new_here = 0;
        for (idx, r) in raw.iter().enumerate() {
            let item = nhentai::normalize_list_item(r, &cdn);
            let gid = as_i64(item.get("id"));
            if existing.contains(&gid) { continue; }
            let tids: Vec<i64> = item.get("tag_ids").and_then(|v| v.as_array()).map(|a| a.iter().map(|x| as_i64(Some(x))).collect()).unwrap_or_default();
            let tags = tags_from_cached_or_ids(&st.db, gid, &tids);
            let langs = item.get("languages").and_then(|v| v.as_array()).map(|a| a.iter().map(|x| as_str(Some(x))).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            let lt = join_tag_type(&tags, "language");
            let row = FavoriteRow {
                gallery_id: gid, media_id: as_str(item.get("media_id")), title: as_str(item.get("title")),
                japanese_title: as_str(item.get("japanese_title")), thumb_url: as_str(item.get("thumb_url")),
                num_pages: as_i64(item.get("num_pages")), artist_tags: join_tag_type(&tags, "artist"),
                group_tags: join_tag_type(&tags, "group"), parody_tags: join_tag_type(&tags, "parody"),
                character_tags: join_tag_type(&tags, "character"), language_tags: if lt.is_empty() { langs } else { lt },
                all_tags: tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", "),
                collection_name: "Imported from nHentai".into(), note: String::new(), upload_date: 0,
                favorited_at: Some(anchor_fav_at(anchor, (page - 1) * per_page + idx as i64)),
            };
            if st.db.upsert_favorite(&row, true).unwrap_or(false) { added += 1; new_here += 1; }
        }
        if new_here == 0 { break; }
        tokio::time::sleep(Duration::from_millis(800)).await;
    }
    Json(json!({ "ok": true, "added": added, "checked_pages": checked_pages })).into_response()
}

#[derive(Deserialize)]
struct ImportBody { start_page: Option<i64>, reset: Option<bool> }

async fn api_fav_import_start(State(st): State<AppState>, body: Option<Json<ImportBody>>) -> Response {
    if st.db.get_settings().nhentai_api_key.is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "NHENTAI_API_KEY is not set. Open Settings.");
    }
    if st.import_job.lock().unwrap().running {
        return Json(json!({ "ok": true, "already_running": true })).into_response();
    }
    let b = body.map(|x| x.0).unwrap_or(ImportBody { start_page: None, reset: None });
    let start_page = b.start_page.filter(|&p| p >= 1).unwrap_or_else(|| {
        if b.reset.unwrap_or(false) { 1 } else { st.db.get_meta("fav_import_next_page", "1").parse::<i64>().unwrap_or(1).max(1) }
    });

    let job = st.import_job.clone();
    let db = st.db.clone();
    let client = st.client.clone();
    let cdn_c = st.cdn.clone();
    {
        let mut j = job.lock().unwrap();
        *j = ImportJob { running: true, page: start_page, num_pages: start_page, message: format!("Starting import from page {start_page}..."), ..Default::default() };
    }

    tauri::async_runtime::spawn(async move {
        let mut anchor = db.get_meta("fav_import_anchor_sec", "0").parse::<i64>().unwrap_or(0);
        if start_page == 1 || anchor == 0 {
            anchor = chrono::Utc::now().timestamp();
            let _ = db.set_meta("fav_import_anchor_sec", &anchor.to_string());
        }
        let cdn = nhentai::get_cdn_config(&client, &db, &cdn_c).await;
        let (mut page, mut num_pages) = (start_page, start_page);

        while page <= num_pages && !job.lock().unwrap().cancel_requested {
            { let mut j = job.lock().unwrap(); j.page = page; j.message = format!("Fetching page {page}/{num_pages}..."); }
            match nhentai::nh_fetch(&client, &db, reqwest::Method::GET, &format!("/api/v2/favorites?page={page}"), None).await {
                Ok(data) => {
                    num_pages = as_i64(data.get("num_pages")).max(1);
                    let per_page = as_i64(data.get("per_page")).max(25);
                    job.lock().unwrap().num_pages = num_pages;
                    let raw = data.get("result").or_else(|| data.get("galleries")).and_then(|v| v.as_array()).cloned().unwrap_or_default();
                    if raw.is_empty() { let _ = db.set_meta("fav_import_next_page", "1"); break; }
                    for (idx, r) in raw.iter().enumerate() {
                        let item = nhentai::normalize_list_item(r, &cdn);
                        let gid = as_i64(item.get("id"));
                        let tids: Vec<i64> = item.get("tag_ids").and_then(|v| v.as_array()).map(|a| a.iter().map(|x| as_i64(Some(x))).collect()).unwrap_or_default();
                        let tags = tags_from_cached_or_ids(&db, gid, &tids);
                        let langs = item.get("languages").and_then(|v| v.as_array()).map(|a| a.iter().map(|x| as_str(Some(x))).collect::<Vec<_>>().join(", ")).unwrap_or_default();
                        let lt = join_tag_type(&tags, "language");
                        let row = FavoriteRow {
                            gallery_id: gid, media_id: as_str(item.get("media_id")), title: as_str(item.get("title")),
                            japanese_title: as_str(item.get("japanese_title")), thumb_url: as_str(item.get("thumb_url")),
                            num_pages: as_i64(item.get("num_pages")), artist_tags: join_tag_type(&tags, "artist"),
                            group_tags: join_tag_type(&tags, "group"), parody_tags: join_tag_type(&tags, "parody"),
                            character_tags: join_tag_type(&tags, "character"), language_tags: if lt.is_empty() { langs } else { lt },
                            all_tags: tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", "),
                            collection_name: "Imported from nHentai".into(), note: String::new(), upload_date: 0,
                            favorited_at: Some(anchor_fav_at(anchor, (page - 1) * per_page + idx as i64)),
                        };
                        match db.upsert_favorite(&row, true) {
                            Ok(true) => job.lock().unwrap().imported += 1,
                            _ => job.lock().unwrap().skipped += 1,
                        }
                    }
                    page += 1;
                    let next_p = if page <= num_pages { page.to_string() } else { "1".to_string() };
                    let _ = db.set_meta("fav_import_next_page", &next_p);
                    if page <= num_pages && !job.lock().unwrap().cancel_requested { tokio::time::sleep(Duration::from_millis(1800)).await; }
                }
                Err(e) if e.status == 429 => {
                    let wait = e.retry_after.max(60) + 30;
                    let until = chrono::Utc::now().timestamp_millis() + (wait as i64) * 1000;
                    { let mut j = job.lock().unwrap(); j.wait_until_ms = until; j.message = format!("Rate limited at page {page}/{num_pages}. Waiting {wait}s..."); }
                    while chrono::Utc::now().timestamp_millis() < until && !job.lock().unwrap().cancel_requested {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    job.lock().unwrap().wait_until_ms = 0;
                }
                Err(e) => {
                    let mut j = job.lock().unwrap();
                    j.error = e.message.clone();
                    j.message = format!("Stopped at page {page}: {}", e.message);
                    break;
                }
            }
        }
        let mut j = job.lock().unwrap();
        if j.error.is_empty() {
            if j.cancel_requested { j.message = format!("Stopped at page {}. (New: {}, Synced: {})", j.page, j.imported, j.skipped); }
            else { let _ = db.set_meta("fav_import_next_page", "1"); j.message = format!("Import complete! New: {}, Synced: {}", j.imported, j.skipped); }
        }
        j.running = false;
        j.wait_until_ms = 0;
    });
    Json(json!({ "ok": true, "started": true, "start_page": start_page })).into_response()
}

#[derive(Deserialize)]
struct SaveFavBody { gallery: Option<Value>, collection_name: Option<String>, note: Option<String>, sync_remote: Option<bool> }

async fn api_fav_save(State(st): State<AppState>, Json(b): Json<SaveFavBody>) -> Response {
    let Some(g) = b.gallery else { return json_err(StatusCode::BAD_REQUEST, "Invalid gallery payload"); };
    let id = as_i64(g.get("id"));
    if id <= 0 { return json_err(StatusCode::BAD_REQUEST, "Invalid gallery id"); }
    let tags: Vec<TagRow> = g.get("tags").and_then(|v| v.as_array()).map(|a| a.iter().map(|t| TagRow {
        id: as_i64(t.get("id")), tag_type: as_str(t.get("type")), name: as_str(t.get("name")), slug: as_str(t.get("slug")), count: as_i64(t.get("count")),
    }).collect()).unwrap_or_default();
    let title = g.get("title").map(|t| if t.is_string() { as_str(Some(t)) } else {
        let p = as_str(t.get("pretty")); if !p.is_empty() { p } else { as_str(t.get("english")) }
    }).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("Gallery #{id}"));
    let jp = g.get("title").map(|t| as_str(t.get("japanese"))).filter(|s| !s.is_empty()).unwrap_or_else(|| as_str(g.get("japanese_title")));
    let col = b.collection_name.unwrap_or_else(|| "Uncategorized".into()).trim().to_string();
    let row = FavoriteRow {
        gallery_id: id, media_id: as_str(g.get("media_id")), title, japanese_title: jp,
        thumb_url: as_str(g.get("thumb_url")), num_pages: as_i64(g.get("num_pages")),
        artist_tags: join_tag_type(&tags, "artist"), group_tags: join_tag_type(&tags, "group"),
        parody_tags: join_tag_type(&tags, "parody"), character_tags: join_tag_type(&tags, "character"),
        language_tags: join_tag_type(&tags, "language"),
        all_tags: tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", "),
        collection_name: if col.is_empty() { "Uncategorized".into() } else { col },
        note: b.note.unwrap_or_default(), upload_date: as_i64(g.get("upload_date")), favorited_at: None,
    };
    if let Err(e) = st.db.upsert_favorite(&row, false) { return json_err(StatusCode::INTERNAL_SERVER_ERROR, e); }
    let mut remote_synced = false;
    let mut remote_error = String::new();
    if b.sync_remote.unwrap_or(false) && !st.db.get_settings().nhentai_api_key.is_empty() {
        match nhentai::nh_fetch(&st.client, &st.db, reqwest::Method::POST, &format!("/api/v2/galleries/{id}/favorite"), None).await {
            Ok(_) => remote_synced = true,
            Err(e) => remote_error = e.message,
        }
    }
    Json(json!({ "ok": true, "remote_synced": remote_synced, "remote_error": remote_error })).into_response()
}

async fn api_fav_del(State(st): State<AppState>, AxumPath(id): AxumPath<i64>, Query(q): Query<HashMap<String, String>>) -> Response {
    let _ = st.db.delete_favorite(id);
    let mut remote_synced = false;
    let mut remote_error = String::new();
    if q.get("sync_remote").map(|s| s.as_str()) == Some("true") && !st.db.get_settings().nhentai_api_key.is_empty() {
        match nhentai::nh_fetch(&st.client, &st.db, reqwest::Method::DELETE, &format!("/api/v2/galleries/{id}/favorite"), None).await {
            Ok(_) => remote_synced = true,
            Err(e) => remote_error = e.message,
        }
    }
    Json(json!({ "ok": true, "remote_synced": remote_synced, "remote_error": remote_error })).into_response()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = dotenvy::dotenv();
    let pref_port = std::env::var("PORT").ok().and_then(|s| s.parse::<u16>().ok()).unwrap_or(8001);
    let std_listener = TcpListener::bind(("127.0.0.1", pref_port))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .expect("Failed to bind local server");
    std_listener.set_nonblocking(true).expect("nonblocking");
    let bound_port = std_listener.local_addr().unwrap().port();

    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .manage(AppPort(bound_port))
        .invoke_handler(tauri::generate_handler![get_api_base, export_backup])
        .setup(move |app| {
            if let Ok(PermissionState::Prompt) = app.notification().permission_state() {
                let _ = app.notification().request_permission();
            }
            let (db_path, download_root) = if PathBuf::from("local_nh.db").exists() {
                (PathBuf::from("local_nh.db"), PathBuf::from("Download"))
            } else {
                let dir = app.path().app_data_dir()?;
                std::fs::create_dir_all(&dir)?;
                (dir.join("local_nh.db"), dir.join("Download"))
            };
            let _ = std::fs::create_dir_all(&download_root);

            let db = Arc::new(Db::open(&db_path).expect("SQLite open failed"));
            db.seed_env_if_empty(
                &std::env::var("NHENTAI_API_KEY").unwrap_or_default(),
                &std::env::var("SAUCENAO_API_KEY").unwrap_or_default(),
                &std::env::var("USER_AGENT").unwrap_or_default(),
                std::env::var("POLL_INTERVAL_MINUTES").ok().and_then(|s| s.parse().ok()),
            );

            let client = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(45))
                .build()
                .expect("HTTP client");
            let cdn = Arc::new(CdnCache::new());

            let state = AppState {
                db: db.clone(),
                client: client.clone(),
                cdn: cdn.clone(),
                download_root,
                app_handle: app.handle().clone(),
                import_job: Arc::new(Mutex::new(ImportJob::default())),
            };

            let router = Router::new()
                .route("/api/system/info", get(routes_media::api_system_info))
                .route("/api/system/settings", post(routes_media::api_save_settings))
                .route("/api/system/test-notification", post(routes_media::api_test_notification))
                .route("/api/backup/export", get(routes_media::api_backup_export))
                .route("/api/backup/import", post(routes_media::api_backup_import))
                .route("/api/proxy", get(routes_media::api_proxy))
                .route("/api/reverse", post(routes_media::api_reverse))
                .route("/api/reverse/url", post(routes_media::api_reverse))
                .route("/api/library", get(routes_library::api_library_list).delete(routes_library::api_library_delete))
                .route("/api/library/info", get(routes_library::api_library_info))
                .route("/api/library/page", get(routes_library::api_library_page))
                .route("/api/library/download", get(routes_library::api_library_download))
                .route("/api/galleries", get(api_galleries))
                .route("/api/galleries/random", get(api_gallery_random))
                .route("/api/galleries/tags", get(api_tags_search))
                .route("/api/tags/search", get(api_tags_search))
                .route("/api/galleries/{id}", get(api_gallery_detail))
                .route("/api/galleries/{id}/related", get(api_gallery_related))
                .route("/api/galleries/{id}/download", post(api_gallery_download))
                .route("/api/following", get(api_following_list).post(api_following_add))
                .route("/api/following/check-updates", post(api_following_check))
                .route("/api/following/{id}", delete(api_following_del))
                .route("/api/following/{id}/seen", post(api_following_seen))
                .route("/api/favorites", get(api_fav_list).post(api_fav_save))
                .route("/api/favorites/account", get(api_fav_account))
                .route("/api/favorites/sync-latest", post(api_fav_sync_latest))
                .route("/api/favorites/import-status", get(api_fav_import_status))
                .route("/api/favorites/import-stop", post(api_fav_import_stop))
                .route("/api/favorites/import-account", post(api_fav_import_start))
                .route("/api/favorites/{id}", delete(api_fav_del))
                .route("/api/galleries/{id}/download-cbz", get(api_gallery_download).post(api_gallery_download))
                .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
                .layer(CorsLayer::permissive())
                .with_state(state);

            tauri::async_runtime::spawn(async move {
                let listener = tokio::net::TcpListener::from_std(std_listener).expect("tokio listener");
                let _ = axum::serve(listener, router).await;
            });

            let poll_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    let mins = db.get_settings().poll_minutes.max(1);
                    tokio::time::sleep(Duration::from_secs(mins * 60)).await;
                    let (_, updates) = nhentai::run_following_check(&client, &db, &cdn).await;
                    notify_updates(&poll_handle, &updates);
                }
            });

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
