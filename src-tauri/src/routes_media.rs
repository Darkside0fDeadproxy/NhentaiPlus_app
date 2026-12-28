use crate::{db, saucenao, AppState};
use axum::{
    body::{Body, Bytes},
    extract::{FromRequest, Multipart, Query, Request, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Cursor;
use url::Url;

const BROWSER_UA: &str =
    "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

fn json_err(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

pub async fn api_system_info(State(st): State<AppState>) -> Json<Value> {
    let s = st.db.get_settings();
    Json(json!({
        "has_nh_key": !s.nhentai_api_key.is_empty(),
        "has_saucenao_key": !s.saucenao_api_key.is_empty(),
        "poll_minutes": s.poll_minutes,
        "user_agent": s.user_agent,
        "sharp_enabled": true
    }))
}

#[derive(Deserialize)]
pub struct SettingsBody {
    nhentai_api_key: Option<String>,
    saucenao_api_key: Option<String>,
    user_agent: Option<String>,
    poll_minutes: Option<u64>,
}

pub async fn api_save_settings(State(st): State<AppState>, Json(b): Json<SettingsBody>) -> Response {
    if let Some(k) = b.nhentai_api_key { let _ = st.db.set_meta("nhentai_api_key", k.trim()); }
    if let Some(k) = b.saucenao_api_key { let _ = st.db.set_meta("saucenao_api_key", k.trim()); }
    if let Some(u) = b.user_agent { let _ = st.db.set_meta("user_agent", u.trim()); }
    if let Some(p) = b.poll_minutes { let _ = st.db.set_meta("poll_minutes", &p.clamp(1, 1440).to_string()); }
    Json(json!({ "ok": true })).into_response()
}

pub async fn api_test_notification(State(st): State<AppState>) -> Json<Value> {
    use tauri_plugin_notification::NotificationExt;
    let ok = st
        .app_handle
        .notification()
        .builder()
        .title("nHentai+ Notifications Ready")
        .body("You will be notified when followed creators upload new galleries.")
        .show()
        .is_ok();
    Json(json!({ "ok": ok }))
}

fn cdn_candidates(target: &str) -> Vec<String> {
    let mut out = vec![target.to_string()];
    if let Ok(u) = Url::parse(target) {
        let h = u.host_str().unwrap_or_default().to_ascii_lowercase();
        let pool: &[&str] = if h.starts_with('i') && h.ends_with(".nhentai.net") {
            &["i1.nhentai.net", "i2.nhentai.net", "i3.nhentai.net", "i4.nhentai.net"]
        } else if h.starts_with('t') && h.ends_with(".nhentai.net") {
            &["t1.nhentai.net", "t2.nhentai.net", "t3.nhentai.net"]
        } else {
            &[]
        };
        for host in pool {
            if *host != h {
                let mut alt = u.clone();
                if alt.set_host(Some(host)).is_ok() {
                    out.push(alt.to_string());
                }
            }
        }
    }
    out
}

pub async fn api_proxy(
    State(st): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    req_headers: HeaderMap,
) -> Response {
    let Some(target) = q.get("url").cloned() else {
        return (StatusCode::BAD_REQUEST, "Missing url").into_response();
    };
    let Ok(parsed) = Url::parse(&target) else {
        return (StatusCode::BAD_REQUEST, "Invalid url").into_response();
    };
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let allowed = host == "nhentai.net" || host.ends_with(".nhentai.net")
        || host == "saucenao.com" || host.ends_with(".saucenao.com");
    if !allowed {
        return (StatusCode::FORBIDDEN, "Forbidden domain").into_response();
    }

    let scale = q.get("scale").and_then(|s| s.parse::<f64>().ok());
    let wants_resize = scale.is_some_and(|s| (10.0..100.0).contains(&s));
    let candidates = cdn_candidates(&target);

    let mut upstream_opt = None;
    for url in candidates {
        let mut req = st.client.get(&url).header("User-Agent", BROWSER_UA);
        if host.contains("nhentai.net") { req = req.header("Referer", "https://nhentai.net/"); }
        if !wants_resize {
            if let Some(r) = req_headers.get(header::RANGE) { req = req.header(header::RANGE, r); }
        }
        if let Ok(resp) = req.send().await {
            if resp.status().is_success() || resp.status() == StatusCode::PARTIAL_CONTENT {
                upstream_opt = Some(resp);
                break;
            }
        }
    }
    let Some(upstream) = upstream_opt else {
        return StatusCode::BAD_GATEWAY.into_response();
    };

    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::OK);
    let ct = upstream.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
    let is_static = ["image/jpeg", "image/jpg", "image/png", "image/webp", "image/avif"].iter().any(|t| ct.contains(t));

        if wants_resize && is_static {
            let pct = scale.unwrap_or(100.0);
            let Ok(bytes) = upstream.bytes().await else {
                return StatusCode::BAD_GATEWAY.into_response();
            };
            let raw = bytes.to_vec();
            let ctc = ct.clone();
            if let Ok(Some((buf, out_ct))) = tokio::task::spawn_blocking(move || {
                let img = image::load_from_memory(&raw).ok()?;
                if img.width() <= 1 { return Some((raw, ctc)); }
                let tw = ((img.width() as f64) * (pct / 100.0)).round().max(1.0) as u32;
                let th = ((img.height() as f64) * (tw as f64 / img.width() as f64)).round().max(1.0) as u32;
                let res = img.resize(tw, th, image::imageops::FilterType::Triangle);
                let mut out = Vec::new();
                if res.color().has_alpha() {
                    res.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).ok()?;
                    Some((out, "image/png".to_string()))
                } else {
                    image::DynamicImage::ImageRgb8(res.to_rgb8())
                        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Jpeg).ok()?;
                    Some((out, "image/jpeg".to_string()))
                }
            }).await {
                return Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, out_ct)
                    .header(header::CONTENT_LENGTH, buf.len().to_string())
                    .header(header::CACHE_CONTROL, "public, max-age=86400")
                    .body(Body::from(buf))
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
            return StatusCode::BAD_GATEWAY.into_response();
        }
    }

    let mut b = Response::builder().status(status);
    if !ct.is_empty() { b = b.header(header::CONTENT_TYPE, ct); }
    if let Some(len) = upstream.headers().get(header::CONTENT_LENGTH) { b = b.header(header::CONTENT_LENGTH, len); }
    if let Some(cr) = upstream.headers().get(header::CONTENT_RANGE) { b = b.header(header::CONTENT_RANGE, cr); }
    b.header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "public, max-age=86400")
        .body(Body::from_stream(upstream.bytes_stream()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub async fn api_reverse(State(st): State<AppState>, req: Request) -> Response {
    let ct = req.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
    if ct.starts_with("multipart/form-data") {
        let Ok(mut mp) = Multipart::from_request(req, &st).await else {
            return json_err(StatusCode::BAD_REQUEST, "Invalid multipart upload");
        };
        while let Ok(Some(field)) = mp.next_field().await {
            if field.name() == Some("image") || field.name() == Some("file") {
                let fname = field.file_name().unwrap_or("upload.png").to_string();
                let mime = field.content_type().unwrap_or("image/png").to_string();
                if let Ok(bytes) = field.bytes().await {
                    return match saucenao::search_by_bytes(&st.client, &st.db, bytes.to_vec(), fname, mime).await {
                        Ok(v) => Json(v).into_response(),
                        Err(e) => json_err(StatusCode::BAD_REQUEST, e),
                    };
                }
            }
        }
        return json_err(StatusCode::BAD_REQUEST, "No image file provided");
    }

    let Ok(bytes) = axum::body::to_bytes(req.into_body(), 1024 * 1024).await else {
        return json_err(StatusCode::BAD_REQUEST, "Invalid request body");
    };
    let val: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let img_url = val.get("url").or_else(|| val.get("image_url")).and_then(|v| v.as_str()).unwrap_or("").trim();
    if img_url.is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "Image URL is required");
    }
    match saucenao::search_by_url(&st.client, &st.db, img_url).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => json_err(StatusCode::BAD_REQUEST, e),
    }
}

pub async fn api_backup_export(State(st): State<AppState>) -> Response {
    match st.db.export_backup() {
        Ok(bundle) => match serde_json::to_vec_pretty(&bundle) {
            Ok(json) => Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_DISPOSITION, "attachment; filename=\"nhentai_backup.json\"")
                .body(Body::from(json))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
            Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        },
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn api_backup_import(State(st): State<AppState>, bytes: Bytes) -> Response {
    if bytes.is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "Empty backup file");
    }
    let db = st.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<(usize, usize), String> {
        let bundle = if bytes.starts_with(b"SQLite format 3\0") {
            let tmp = std::env::temp_dir().join(format!("nh_import_{}.db", chrono::Utc::now().timestamp_millis()));
            std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
            let loaded = db::Db::read_sqlite_as_bundle(&tmp);
            let _ = std::fs::remove_file(&tmp);
            loaded?
        } else {
            serde_json::from_slice::<db::BackupBundle>(&bytes).map_err(|e| format!("Invalid JSON backup: {e}"))?
        };
        db.merge_backup(bundle)
    })
    .await;

    match res {
        Ok(Ok((a, f))) => Json(json!({ "ok": true, "added_artists": a, "added_favorites": f })).into_response(),
        Ok(Err(e)) => json_err(StatusCode::BAD_REQUEST, e),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
