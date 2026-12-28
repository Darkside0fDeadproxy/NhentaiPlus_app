use crate::db::Db;
use crate::nhentai::{self, as_str, CdnCache};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;
use tokio::io::AsyncWriteExt;
use url::Url;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

const BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub fn sanitize_path_part(name: &str, max_len: usize, fallback: &str) -> String {
    let mut cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 0x20
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    cleaned = cleaned.trim_end_matches(|c| c == '.' || c == ' ').to_string();
    cleaned = cleaned.chars().take(max_len).collect();
    cleaned = cleaned.trim().trim_end_matches(|c| c == '.' || c == ' ').to_string();
    let low = cleaned.to_ascii_lowercase();
    if matches!(low.as_str(), "con" | "prn" | "aux" | "nul")
        || (low.len() == 4
            && (low.starts_with("com") || low.starts_with("lpt"))
            && low.chars().nth(3).is_some_and(|c| ('1'..='9').contains(&c)))
    {
        cleaned = format!("_{cleaned}");
    }
    if cleaned.is_empty() { fallback.to_string() } else { cleaned }
}

fn get_artist_folder(detail: &Value) -> String {
    let tags = detail.get("tags").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let collect_type = |ty: &str| -> Vec<String> {
        tags.iter()
            .filter(|t| as_str(t.get("type")) == ty)
            .map(|t| as_str(t.get("name")))
            .filter(|s| !s.is_empty())
            .collect()
    };
    let artists = collect_type("artist");
    if !artists.is_empty() {
        return sanitize_path_part(&artists.join(", "), 80, "Unknown Artist");
    }
    let groups = collect_type("group");
    if !groups.is_empty() {
        return sanitize_path_part(&groups.join(", "), 80, "Unknown Artist");
    }
    "Unknown Artist".into()
}

fn get_ext(url: &str) -> String {
    let clean = url.split('?').next().unwrap_or(url);
    clean
        .rsplit('.')
        .next()
        .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_else(|| "jpg".into())
}

fn build_candidate_urls(page: &Value) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut list = Vec::new();
    let push_unique = |list: &mut Vec<String>, seen: &mut HashSet<String>, u: String| {
        if !u.is_empty() && seen.insert(u.clone()) {
            list.push(u);
        }
    };
    if let Some(arr) = page.get("alt_urls").and_then(|v| v.as_array()) {
        for v in arr {
            push_unique(&mut list, &mut seen, as_str(Some(v)));
        }
    } else {
        push_unique(&mut list, &mut seen, as_str(page.get("url")));
    }
    let bases = list.clone();
    for base in bases {
        if let Ok(u) = Url::parse(&base) {
            let host = u.host_str().unwrap_or_default().to_ascii_lowercase();
            if host.len() == 14 && host.starts_with('i') && host.ends_with(".nhentai.net") {
                for h in ["i1.nhentai.net", "i2.nhentai.net", "i3.nhentai.net", "i4.nhentai.net"] {
                    let mut alt = u.clone();
                    let _ = alt.set_host(Some(h));
                    push_unique(&mut list, &mut seen, alt.to_string());
                }
            }
        }
    }
    list
}

async fn fetch_page_to_file(
    client: &reqwest::Client,
    page: &Value,
    page_num: usize,
    dst: &Path,
) -> Result<(), String> {
    let urls = build_candidate_urls(page);
    if urls.is_empty() {
        return Err(format!("Page {page_num} has no image URL"));
    }
    let start_idx = page_num.saturating_sub(1) % urls.len();
    let mut last_err = String::new();

    for attempt in 0..(urls.len() * 2) {
        let target = &urls[(start_idx + attempt) % urls.len()];
        let res = client
            .get(target)
            .header("Referer", "https://nhentai.net/")
            .header("User-Agent", BROWSER_UA)
            .header("Accept", "image/avif,image/webp,image/apng,image/*,*/*;q=0.8")
            .send()
            .await;

        match res {
            Ok(resp) if resp.status().is_success() => {
                let mut f = tokio::fs::File::create(dst).await.map_err(|e| e.to_string())?;
                let mut stream = resp.bytes_stream();
                let mut ok = true;
                while let Some(chunk) = stream.next().await {
                    match chunk {
                        Ok(b) => {
                            if let Err(e) = f.write_all(&b).await {
                                last_err = e.to_string();
                                ok = false;
                                break;
                            }
                        }
                        Err(e) => {
                            last_err = e.to_string();
                            ok = false;
                            break;
                        }
                    }
                }
                if ok && f.flush().await.is_ok() {
                    return Ok(());
                }
                let _ = tokio::fs::remove_file(dst).await;
            }
            Ok(resp) => last_err = format!("HTTP {}", resp.status()),
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!("Page {page_num} failed on all CDN nodes: {last_err}"))
}

pub async fn save_gallery_cbz(
    client: &reqwest::Client,
    db: &Db,
    cdn_cache: &CdnCache,
    download_root: &Path,
    gallery_id: i64,
) -> Result<Value, String> {
    let start = Instant::now();
    let detail = nhentai::get_gallery_detail(client, db, cdn_cache, gallery_id, true)
        .await
        .map_err(|e| e.message)?;
    let pages = detail.get("pages").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if pages.is_empty() {
        return Err("Gallery has no image pages".into());
    }

    let artist_folder = get_artist_folder(&detail);
    let artist_dir = download_root.join(&artist_folder);
    tokio::fs::create_dir_all(&artist_dir).await.map_err(|e| e.to_string())?;

    let raw_title = detail
        .get("title")
        .map(|t| {
            let p = as_str(t.get("pretty"));
            if !p.is_empty() { p } else { as_str(t.get("english")) }
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("gallery-{gallery_id}"));
    let safe_title = sanitize_path_part(&raw_title, 110, &format!("gallery-{gallery_id}"));
    let file_name = format!("[{gallery_id}] {safe_title}.cbz");
    let final_path = artist_dir.join(&file_name);

    let tmp_dir = std::env::temp_dir().join(format!("nh_cbz_{gallery_id}_{}", chrono::Utc::now().timestamp_millis()));
    tokio::fs::create_dir_all(&tmp_dir).await.map_err(|e| e.to_string())?;

    let digits = pages.len().to_string().len().max(3);
    let jobs: Vec<(usize, String, PathBuf, Value)> = pages
        .into_iter()
        .enumerate()
        .map(|(i, pg)| {
            let ext = get_ext(&as_str(pg.get("url")));
            let entry_name = format!("{:0width$}.{}", i + 1, ext, width = digits);
            let p_file = tmp_dir.join(&entry_name);
            (i + 1, entry_name, p_file, pg)
        })
        .collect();

    let first_err = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
    futures_util::stream::iter(jobs.clone())
        .for_each_concurrent(4, |(num, _, p_file, pg)| {
            let client = client.clone();
            let err_slot = first_err.clone();
            async move {
                if err_slot.lock().unwrap().is_some() {
                    return;
                }
                if let Err(e) = fetch_page_to_file(&client, &pg, num, &p_file).await {
                    let mut slot = err_slot.lock().unwrap();
                    if slot.is_none() { *slot = Some(e); }
                }
            }
        })
        .await;

    let err_msg = first_err.lock().unwrap().take();
    if let Some(e) = err_msg {
        let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
        return Err(e);
    }

    let final_tmp = final_path.with_extension("cbz.tmp");
    let final_tmp_c = final_tmp.clone();
    let final_path_c = final_path.clone();
    let pack_res = tokio::task::spawn_blocking(move || -> Result<u64, String> {
        let out_file = std::fs::File::create(&final_tmp_c).map_err(|e| e.to_string())?;
        let mut zip = ZipWriter::new(out_file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (_, entry_name, p_file, _) in jobs {
            zip.start_file(entry_name, opts).map_err(|e| e.to_string())?;
            let data = std::fs::read(&p_file).map_err(|e| e.to_string())?;
            zip.write_all(&data).map_err(|e| e.to_string())?;
        }
        zip.finish().map_err(|e| e.to_string())?;
        if final_path_c.exists() {
            let _ = std::fs::remove_file(&final_path_c);
        }
        std::fs::rename(&final_tmp_c, &final_path_c).map_err(|e| e.to_string())?;
        Ok(std::fs::metadata(&final_path_c).map(|m| m.len()).unwrap_or(0))
    })
    .await
    .map_err(|e| e.to_string())?;

    let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
    let file_size = pack_res?;

    #[cfg(target_os = "android")]
    {
        let src_s = final_path.to_string_lossy().to_string();
        let fn_s = file_name.clone();
        let sub_s = artist_folder.clone();
        let _ = tokio::task::spawn_blocking(move || android_copy_to_downloads(&src_s, &fn_s, "application/zip", &sub_s)).await;
    }

    let mb = ((file_size as f64) / (1024.0 * 1024.0) * 100.0).round() / 100.0;
    let sec = (start.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    let rel = format!("Download/{artist_folder}/{file_name}");

    Ok(json!({
        "ok": true,
        "filename": file_name,
        "artist_folder": artist_folder,
        "relative_path": rel,
        "size_mb": mb,
        "duration_sec": sec
    }))
}

#[cfg(target_os = "android")]
fn android_copy_to_downloads(src: &str, file_name: &str, mime: &str, sub: &str) -> Result<String, String> {
    let ctx_info = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx_info.vm().cast()) };
    let ctx_ptr = ctx_info.context();
    vm.attach_current_thread(|env| -> jni::errors::Result<String> {
        let ctx_obj = std::mem::ManuallyDrop::new(unsafe {
            jni::objects::JObject::from_raw(env, ctx_ptr.cast())
        });
        let loader = env.call_method(&*ctx_obj, jni::jni_str!("getClassLoader"), jni::jni_sig!("()Ljava/lang/ClassLoader;"), &[])?.l()?;
        let cls_name = env.new_string("com.nhentaiplus.app.MediaSaver")?;
        let cls_obj = env.call_method(&loader, jni::jni_str!("loadClass"), jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"), &[jni::objects::JValue::Object(&cls_name)])?.l()?;
        let cls = jni::objects::JClass::cast_local(env, cls_obj)?;
        let j_src = env.new_string(src)?;
        let j_fn = env.new_string(file_name)?;
        let j_mime = env.new_string(mime)?;
        let j_sub = env.new_string(sub)?;
        let res = env.call_static_method(
            cls,
            jni::jni_str!("saveFileToDownloads"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
            &[
                jni::objects::JValue::Object(&*ctx_obj),
                jni::objects::JValue::Object(&j_src),
                jni::objects::JValue::Object(&j_fn),
                jni::objects::JValue::Object(&j_mime),
                jni::objects::JValue::Object(&j_sub),
            ],
        )?.l()?;
        if res.is_null() { return Ok("ERR:null".into()); }
        let jstr = unsafe { jni::objects::JString::from_raw(env, res.into_raw()) };
        jstr.try_to_string(env)
    })
    .map_err(|e| e.to_string())
}
