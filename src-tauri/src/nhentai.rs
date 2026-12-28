use crate::db::{Db, PreviewItem, TagRow};
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct NhError {
    pub status: u16,
    pub retry_after: u64,
    pub message: String,
}

impl NhError {
    fn msg(s: impl Into<String>) -> Self {
        Self { status: 500, retry_after: 0, message: s.into() }
    }
}

#[derive(Clone)]
pub struct CdnConfig {
    pub image_servers: Vec<String>,
    pub thumb_servers: Vec<String>,
    updated_at: Option<Instant>,
}

impl Default for CdnConfig {
    fn default() -> Self {
        Self {
            image_servers: vec![
                "https://i1.nhentai.net".into(),
                "https://i2.nhentai.net".into(),
                "https://i3.nhentai.net".into(),
                "https://i4.nhentai.net".into(),
            ],
            thumb_servers: vec![
                "https://t1.nhentai.net".into(),
                "https://t2.nhentai.net".into(),
                "https://t3.nhentai.net".into(),
            ],
            updated_at: None,
        }
    }
}

pub struct CdnCache(Mutex<CdnConfig>);

impl CdnCache {
    pub fn new() -> Self {
        Self(Mutex::new(CdnConfig::default()))
    }
}

pub fn as_i64(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

pub fn as_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn ensure_https(raw: &str) -> String {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() { return String::new(); }
    if s.starts_with("https://") { s.to_string() }
    else if let Some(rest) = s.strip_prefix("http://") { format!("https://{rest}") }
    else { format!("https://{s}") }
}

fn djb2_hash(s: &str) -> usize {
    let mut hash: i32 = 5381;
    for ch in s.encode_utf16() {
        hash = (hash.wrapping_shl(5)).wrapping_add(hash).wrapping_add(ch as i32);
    }
    hash.unsigned_abs() as usize
}

fn clean_asset_path(raw: &str, media_id: &str) -> String {
    let mut p = raw.trim().to_string();
    if p.is_empty() { return p; }
    if p.starts_with("http://") || p.starts_with("https://") { return ensure_https(&p); }
    p = p.trim_start_matches('/').to_string();
    if !media_id.is_empty() {
        let dup = format!("galleries/{media_id}/galleries/{media_id}/");
        if p.starts_with(&dup) {
            p = p[format!("galleries/{media_id}/").len()..].to_string();
        }
        if !p.starts_with("galleries/") {
            p = format!("galleries/{media_id}/{p}");
        }
    }
    p
}

pub fn build_asset_url(servers: &[String], raw: &str, media_id: &str, offset: usize) -> String {
    let clean = clean_asset_path(raw, media_id);
    if clean.is_empty() { return String::new(); }
    if clean.starts_with("https://") { return clean; }
    let fallback = "https://i1.nhentai.net".to_string();
    let idx = if servers.is_empty() { 0 } else { (djb2_hash(&clean) + offset) % servers.len() };
    let host = servers.get(idx).unwrap_or(&fallback);
    format!("{host}/{clean}")
}

pub async fn nh_fetch(
    client: &reqwest::Client,
    db: &Db,
    method: reqwest::Method,
    endpoint: &str,
    body: Option<Value>,
) -> Result<Value, NhError> {
    let settings = db.get_settings();
    let url = format!("https://nhentai.net{endpoint}");
    let mut req = client
        .request(method, &url)
        .header("User-Agent", settings.user_agent)
        .header("Accept", "application/json");

    if !settings.nhentai_api_key.is_empty() {
        req = req.header("Authorization", format!("Key {}", settings.nhentai_api_key));
    }
    if let Some(b) = body {
        req = req.json(&b);
    }

    let res = req.send().await.map_err(|e| NhError::msg(format!("Network error: {e}")))?;
    let status = res.status().as_u16();
    let retry_after = res
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(60);
    let text = res.text().await.map_err(|e| NhError::msg(e.to_string()))?;

    if status == 429 {
        return Err(NhError {
            status: 429,
            retry_after,
            message: format!("nHentai rate limit (429), retry in {retry_after} seconds"),
        });
    }
    if status < 200 || status >= 300 {
        return Err(NhError {
            status,
            retry_after: 0,
            message: format!("nHentai HTTP {status}"),
        });
    }
    if status == 204 || text.trim().is_empty() {
        return Ok(json!({ "ok": true }));
    }
    serde_json::from_str::<Value>(&text)
        .map_err(|_| NhError::msg(format!("Invalid JSON response from {endpoint}")))
}

pub async fn get_cdn_config(
    client: &reqwest::Client,
    db: &Db,
    cache: &CdnCache,
) -> CdnConfig {
    {
        let c = cache.0.lock().unwrap();
        if let Some(ts) = c.updated_at {
            if ts.elapsed() < Duration::from_secs(3600) {
                return c.clone();
            }
        }
    }
    if let Ok(data) = nh_fetch(client, db, reqwest::Method::GET, "/api/v2/cdn", None).await {
        let imgs: Vec<String> = data.get("image_servers")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().map(|x| ensure_https(&as_str(Some(x)))).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        let thms: Vec<String> = data.get("thumb_servers")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().map(|x| ensure_https(&as_str(Some(x)))).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        let mut c = cache.0.lock().unwrap();
        if !imgs.is_empty() { c.image_servers = imgs; }
        if !thms.is_empty() { c.thumb_servers = thms; }
        c.updated_at = Some(Instant::now());
        return c.clone();
    }
    cache.0.lock().unwrap().clone()
}

pub fn normalize_list_item(item: &Value, cdn: &CdnConfig) -> Value {
    let id = as_i64(item.get("id"));
    let media_id = as_str(item.get("media_id"));
    let thumb_path = match item.get("thumbnail") {
        Some(Value::String(s)) => s.clone(),
        Some(obj) => as_str(obj.get("path")),
        None => String::new(),
    };
    let tag_ids: Vec<i64> = item.get("tag_ids")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(|x| as_i64(Some(x))).collect())
        .unwrap_or_default();
    let languages: Vec<&str> = tag_ids.iter().filter_map(|&tid| match tid {
        12227 => Some("english"),
        6346 => Some("japanese"),
        29963 => Some("chinese"),
        _ => None,
    }).collect();

    let title = ["english_title", "japanese_title"]
        .iter().map(|k| as_str(item.get(*k)))
        .find(|s| !s.is_empty())
        .or_else(|| {
            item.get("title").and_then(|t| {
                let e = as_str(t.get("english"));
                if !e.is_empty() { Some(e) } else { Some(as_str(t.get("pretty"))) }.filter(|s| !s.is_empty())
            })
        })
        .unwrap_or_else(|| format!("Gallery #{id}"));

    let jp_title = {
        let j = as_str(item.get("japanese_title"));
        if !j.is_empty() { j } else { item.get("title").map(|t| as_str(t.get("japanese"))).unwrap_or_default() }
    };

    json!({
        "id": id,
        "media_id": media_id,
        "title": title,
        "japanese_title": jp_title,
        "thumb_url": build_asset_url(&cdn.thumb_servers, &thumb_path, &media_id, 0),
        "num_pages": as_i64(item.get("num_pages")),
        "tag_ids": tag_ids,
        "languages": languages,
        "blacklisted": item.get("blacklisted").and_then(|v| v.as_bool()).unwrap_or(false)
    })
}

pub fn normalize_detail(raw: &Value, db: &Db, cdn: &CdnConfig) -> Value {
    let id = as_i64(raw.get("id"));
    let media_id = as_str(raw.get("media_id"));
    let thumb_path = match raw.get("thumbnail") {
        Some(Value::String(s)) => s.clone(),
        Some(obj) => as_str(obj.get("path")),
        None => String::new(),
    };
    let tags: Vec<TagRow> = raw.get("tags")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(|t| TagRow {
            id: as_i64(t.get("id")),
            tag_type: { let ty = as_str(t.get("type")); if ty.is_empty() { "tag".into() } else { ty } },
            name: as_str(t.get("name")),
            slug: as_str(t.get("slug")),
            count: as_i64(t.get("count")),
        }).collect())
        .unwrap_or_default();
    db.save_tags(&tags);

    let pages: Vec<Value> = raw.get("pages")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().enumerate().map(|(idx, pg)| {
            let p_path = if pg.is_string() { as_str(Some(pg)) } else { as_str(pg.get("path")) };
            let t_path = if pg.is_object() {
                let tp = as_str(pg.get("thumbnail"));
                if !tp.is_empty() { tp } else { p_path.clone() }
            } else { p_path.clone() };
            let alt_urls: Vec<String> = (0..cdn.image_servers.len().max(1))
                .map(|off| build_asset_url(&cdn.image_servers, &p_path, &media_id, off))
                .collect();
            let page_num = {
                let n = as_i64(pg.get("number"));
                if n > 0 { n } else { (idx + 1) as i64 }
            };
            json!({
                "number": page_num,
                "url": alt_urls.first().cloned().unwrap_or_default(),
                "alt_urls": alt_urls,
                "thumb_url": build_asset_url(&cdn.thumb_servers, &t_path, &media_id, 0),
                "width": as_i64(pg.get("width")),
                "height": as_i64(pg.get("height"))
            })
        }).collect())
        .unwrap_or_default();

    let title_eng = raw.get("title").map(|t| as_str(t.get("english"))).filter(|s| !s.is_empty())
        .unwrap_or_else(|| { let e = as_str(raw.get("english_title")); if !e.is_empty() { e } else { format!("Gallery #{id}") } });
    let title_jp = raw.get("title").map(|t| as_str(t.get("japanese"))).filter(|s| !s.is_empty())
        .unwrap_or_else(|| as_str(raw.get("japanese_title")));
    let title_pretty = raw.get("title").map(|t| as_str(t.get("pretty"))).filter(|s| !s.is_empty())
        .unwrap_or_else(|| title_eng.clone());
    let num_pages = { let n = as_i64(raw.get("num_pages")); if n > 0 { n } else { pages.len() as i64 } };

    json!({
        "id": id,
        "media_id": media_id,
        "title": { "english": title_eng, "japanese": title_jp, "pretty": title_pretty },
        "thumb_url": build_asset_url(&cdn.thumb_servers, &thumb_path, &media_id, 0),
        "num_pages": num_pages,
        "num_favorites": as_i64(raw.get("num_favorites")),
        "upload_date": as_i64(raw.get("upload_date")),
        "tags": tags,
        "pages": pages
    })
}

pub async fn get_gallery_detail(
    client: &reqwest::Client,
    db: &Db,
    cdn_cache: &CdnCache,
    gallery_id: i64,
    use_cache: bool,
) -> Result<Value, NhError> {
    if use_cache {
        if let Some(json_str) = db.get_cached_gallery(gallery_id, 6 * 3600) {
            if let Ok(val) = serde_json::from_str::<Value>(&json_str) {
                return Ok(val);
            }
        }
    }
    let cdn = get_cdn_config(client, db, cdn_cache).await;
    let raw = nh_fetch(client, db, reqwest::Method::GET, &format!("/api/v2/galleries/{gallery_id}"), None).await?;
    let normalized = normalize_detail(&raw, db, &cdn);
    if let Ok(s) = serde_json::to_string(&normalized) {
        db.save_cached_gallery(gallery_id, &s);
    }
    Ok(normalized)
}

pub async fn resolve_tag_by_name(
    client: &reqwest::Client,
    db: &Db,
    name: &str,
    preferred: &str,
) -> Option<TagRow> {
    let clean = name.trim().to_lowercase();
    let slug: String = clean.chars().map(|c| {
        if c.is_whitespace() { '-' }
        else if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c }
        else { '\0' }
    }).filter(|&c| c != '\0').collect();
    if slug.is_empty() { return None; }

    if let Some(cached) = db.find_cached_tag(&clean, &slug, preferred) {
        return Some(cached);
    }
    let mut tries = vec![preferred];
    for t in ["artist", "group", "parody", "character", "tag"] {
        if !tries.contains(&t) { tries.push(t); }
    }
    for t in tries {
        let ep = format!("/api/v2/tags/{}/{}", urlencoding_seg(t), urlencoding_seg(&slug));
        if let Ok(data) = nh_fetch(client, db, reqwest::Method::GET, &ep, None).await {
            let id = as_i64(data.get("id"));
            if id > 0 {
                let row = TagRow {
                    id,
                    tag_type: { let ty = as_str(data.get("type")); if ty.is_empty() { t.into() } else { ty } },
                    name: as_str(data.get("name")),
                    slug: { let s = as_str(data.get("slug")); if s.is_empty() { slug.clone() } else { s } },
                    count: as_i64(data.get("count")),
                };
                db.save_tags(&[row.clone()]);
                return Some(row);
            }
        }
    }
    None
}

pub fn urlencoding_seg(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>().replace('+', "%20")
}

pub async fn sync_followed_tag(
    client: &reqwest::Client,
    db: &Db,
    cdn_cache: &CdnCache,
    tag_name: &str,
    tag_type: &str,
    tag_id: i64,
    initial: bool,
) -> Result<i64, NhError> {
    let cdn = get_cdn_config(client, db, cdn_cache).await;
    let mut resolved_id = tag_id;
    let mut resolved_type = if tag_type.trim().is_empty() { "artist".to_string() } else { tag_type.to_string() };

    if resolved_id <= 0 {
        if let Some(found) = resolve_tag_by_name(client, db, tag_name, &resolved_type).await {
            resolved_id = found.id;
            resolved_type = found.tag_type;
        }
    }

    let endpoint = if resolved_id > 0 {
        format!("/api/v2/galleries/tagged?tag_id={resolved_id}&page=1")
    } else {
        let q = format!("{resolved_type}:\"{tag_name}\"");
        format!("/api/v2/search?query={}&sort=date&page=1", urlencoding_seg(&q))
    };

    let data = nh_fetch(client, db, reqwest::Method::GET, &endpoint, None).await?;
    let raw_list = data.get("result").or_else(|| data.get("galleries")).and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let list: Vec<Value> = raw_list.iter().map(|i| normalize_list_item(i, &cdn)).collect();
    let ids: Vec<i64> = list.iter().map(|i| as_i64(i.get("id"))).collect();
    let latest_id = ids.iter().copied().max().unwrap_or(0);
    let previews: Vec<PreviewItem> = list.iter().take(5).map(|i| PreviewItem {
        id: as_i64(i.get("id")),
        thumb_url: as_str(i.get("thumb_url")),
    }).collect();
    let pj = serde_json::to_string(&previews).unwrap_or_else(|_| "[]".into());
    db.upsert_followed_sync(tag_name, resolved_id, &resolved_type, latest_id, &ids, &pj, initial)
        .map_err(NhError::msg)
}

pub async fn run_following_check(
    client: &reqwest::Client,
    db: &Db,
    cdn_cache: &CdnCache,
) -> (usize, Vec<(String, i64)>) {
    let Ok((list, _)) = db.list_followed() else { return (0, Vec::new()) };
    let total = list.len();
    let mut updates = Vec::new();
    for a in list {
        if let Ok(newly) = sync_followed_tag(client, db, cdn_cache, &a.tag_name, &a.tag_type, a.tag_id, false).await {
            if newly > 0 { updates.push((a.tag_name, newly)); }
        }
        tokio::time::sleep(Duration::from_millis(1100)).await;
    }
    (total, updates)
}
