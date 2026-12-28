use crate::AppState;
use axum::{
    body::Body,
    extract::{Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use zip::ZipArchive;

fn is_image_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    !low.starts_with("__macosx/")
        && [".jpg", ".jpeg", ".png", ".webp", ".gif", ".avif"]
            .iter()
            .any(|ext| low.ends_with(ext))
}

fn image_mime(name: &str) -> &'static str {
    let low = name.to_ascii_lowercase();
    if low.ends_with(".png") { "image/png" }
    else if low.ends_with(".webp") { "image/webp" }
    else if low.ends_with(".gif") { "image/gif" }
    else if low.ends_with(".avif") { "image/avif" }
    else { "image/jpeg" }
}

fn safe_resolve(root: &Path, raw: &str) -> Option<PathBuf> {
    let rel = raw.trim().trim_start_matches('/').replace('\\', "/");
    if rel.is_empty() || rel.contains("..") { return None; }
    let trimmed = rel.strip_prefix("Download/").unwrap_or(&rel);
    let cand = root.join(trimmed);
    let canon_root = std::fs::canonicalize(root).ok()?;
    let canon_cand = std::fs::canonicalize(&cand).ok()?;
    if canon_cand.starts_with(&canon_root) && canon_cand.is_file() {
        Some(canon_cand)
    } else {
        None
    }
}

fn list_cbz_entries(path: &Path) -> Result<Vec<(usize, String)>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut archive = ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index(i) {
            if let Ok(name_cow) = entry.name() {
                let name = name_cow.as_ref();
                if !entry.is_dir() && is_image_name(name) {
                    entries.push((i, name.to_string()));
                }
            }
        }
    }
    entries.sort_by(|a, b| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()));
    Ok(entries)
}

fn scan_dir(root: &Path, cur: &Path, out: &mut Vec<Value>) {
    let Ok(rd) = std::fs::read_dir(cur) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            scan_dir(root, &p, out);
        } else if p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("cbz")) {
            let Ok(rel) = p.strip_prefix(root) else { continue };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            let artist = rel
                .parent()
                .and_then(|par| par.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("Unknown Artist")
                .to_string();
            let filename = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            let meta = std::fs::metadata(&p).ok();
            let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let size_mb = ((size_bytes as f64) / (1024.0 * 1024.0) * 100.0).round() / 100.0;
            let page_count = list_cbz_entries(&p).map(|v| v.len()).unwrap_or(0);
            let modified = meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            out.push(json!({
                "artist": artist,
                "filename": filename,
                "relative_path": rel_str,
                "size_mb": size_mb,
                "page_count": page_count,
                "modified_at": modified
            }));
        }
    }
}

pub async fn api_library_list(State(st): State<AppState>) -> Json<Value> {
    let root = st.download_root.clone();
    let mut items = tokio::task::spawn_blocking(move || {
        let mut v = Vec::new();
        scan_dir(&root, &root, &mut v);
        v.sort_by(|a, b| {
            b.get("modified_at").and_then(|x| x.as_u64()).unwrap_or(0)
                .cmp(&a.get("modified_at").and_then(|x| x.as_u64()).unwrap_or(0))
        });
        v
    })
    .await
    .unwrap_or_default();
    let total = items.len();
    Json(json!({ "items": items.drain(..).collect::<Vec<_>>(), "total": total }))
}

pub async fn api_library_info(
    State(st): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let raw = q.get("file").or_else(|| q.get("path")).map(|s| s.as_str()).unwrap_or("");
    let Some(full) = safe_resolve(&st.download_root, raw) else {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "CBZ file not found" }))).into_response();
    };
    let filename = full.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    match tokio::task::spawn_blocking(move || list_cbz_entries(&full)).await {
        Ok(Ok(entries)) => {
            let pages: Vec<Value> = entries
                .iter()
                .enumerate()
                .map(|(i, (_, name))| json!({ "index": i, "name": name }))
                .collect();
            Json(json!({ "filename": filename, "page_count": pages.len(), "pages": pages })).into_response()
        }
        Ok(Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))).into_response(),
    }
}

pub async fn api_library_page(
    State(st): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let raw = q.get("file").or_else(|| q.get("path")).map(|s| s.as_str()).unwrap_or("");
    let idx = q.get("index").or_else(|| q.get("page")).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
    let Some(full) = safe_resolve(&st.download_root, raw) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let res = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, &'static str), String> {
        let entries = list_cbz_entries(&full)?;
        let Some((zip_idx, name)) = entries.get(idx).cloned() else {
            return Err("Page out of range".into());
        };
        let file = std::fs::File::open(&full).map_err(|e| e.to_string())?;
        let mut archive = ZipArchive::new(file).map_err(|e| e.to_string())?;
        let mut entry = archive.by_index(zip_idx).map_err(|e| e.to_string())?;
        let mut buf = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
        Ok((buf, image_mime(&name)))
    })
    .await;

    match res {
        Ok(Ok((buf, mime))) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(header::CONTENT_LENGTH, buf.len().to_string())
            .header(header::CACHE_CONTROL, "public, max-age=86400")
            .body(Body::from(buf))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn api_library_download(
    State(st): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let raw = q.get("file").or_else(|| q.get("path")).map(|s| s.as_str()).unwrap_or("");
    let Some(full) = safe_resolve(&st.download_root, raw) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let name = full.file_name().and_then(|n| n.to_str()).unwrap_or("archive.cbz").replace('"', "");
    match tokio::fs::read(&full).await {
        Ok(buf) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/zip")
            .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))
            .header(header::CONTENT_LENGTH, buf.len().to_string())
            .body(Body::from(buf))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn api_library_delete(
    State(st): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let raw = q.get("file").or_else(|| q.get("path")).map(|s| s.as_str()).unwrap_or("");
    let Some(full) = safe_resolve(&st.download_root, raw) else {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "File not found" }))).into_response();
    };
    let _ = tokio::fs::remove_file(&full).await;
    if let Some(par) = full.parent() {
        if par != st.download_root {
            if let Ok(mut rd) = std::fs::read_dir(par) {
                if rd.next().is_none() { let _ = std::fs::remove_dir(par); }
            }
        }
    }
    Json(json!({ "ok": true })).into_response()
}
