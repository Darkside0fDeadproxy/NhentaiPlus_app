use crate::db::Db;
use crate::nhentai::{as_i64, as_str};
use reqwest::multipart::{Form, Part};
use serde_json::{json, Value};

fn extract_nh_id_from_url(url: &str) -> Option<i64> {
    let low = url.to_ascii_lowercase();
    let idx = low.find("nhentai.net/g/")?;
    let rest = &url[idx + "nhentai.net/g/".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() { None } else { digits.parse::<i64>().ok() }
}

fn parse_saucenao_response(data: &Value) -> Value {
    let header = data.get("header").cloned().unwrap_or_else(|| json!({}));
    let raw_results = data.get("results").and_then(|v| v.as_array()).cloned().unwrap_or_default();

    let mut results: Vec<Value> = raw_results
        .into_iter()
        .map(|item| {
            let h = item.get("header").unwrap_or(&Value::Null);
            let d = item.get("data").unwrap_or(&Value::Null);
            let sim_str = as_str(h.get("similarity"));
            let similarity = sim_str.parse::<f64>().unwrap_or_else(|_| {
                h.get("similarity").and_then(|v| v.as_f64()).unwrap_or(0.0)
            });
            let ext_urls: Vec<String> = d
                .get("ext_urls")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().map(|u| as_str(Some(u))).filter(|s| !s.is_empty()).collect())
                .unwrap_or_default();

            let mut nh_id: Option<i64> = None;
            for u in &ext_urls {
                if let Some(id) = extract_nh_id_from_url(u) {
                    nh_id = Some(id);
                    break;
                }
            }
            if nh_id.is_none() {
                let src = as_str(d.get("source"));
                nh_id = extract_nh_id_from_url(&src);
            }

            let title = ["title", "eng_name", "jp_name", "source"]
                .iter()
                .map(|k| as_str(d.get(*k)))
                .find(|s| !s.is_empty())
                .unwrap_or_default();

            json!({
                "similarity": similarity,
                "index_name": as_str(h.get("index_name")),
                "thumbnail": as_str(h.get("thumbnail")),
                "title": title,
                "ext_urls": ext_urls,
                "nh_id": nh_id
            })
        })
        .collect();

    results.sort_by(|a, b| {
        let sa = a.get("similarity").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let sb = b.get("similarity").and_then(|v| v.as_f64()).unwrap_or(0.0);
        sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
    });

    json!({
        "ok": true,
        "results": results,
        "header": {
            "short_remaining": as_i64(header.get("short_remaining")),
            "long_remaining": as_i64(header.get("long_remaining")),
            "status": as_i64(header.get("status"))
        }
    })
}

pub async fn search_by_url(client: &reqwest::Client, db: &Db, image_url: &str) -> Result<Value, String> {
    let settings = db.get_settings();
    if settings.saucenao_api_key.is_empty() {
        return Err("SauceNAO API key is not set. Open Settings to configure it.".into());
    }
    let res = client
        .get("https://saucenao.com/search.php")
        .query(&[
            ("output_type", "2"),
            ("numres", "10"),
            ("api_key", settings.saucenao_api_key.as_str()),
            ("url", image_url),
        ])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("SauceNAO HTTP {}", res.status()));
    }
    let data: Value = res.json().await.map_err(|e| e.to_string())?;
    Ok(parse_saucenao_response(&data))
}

pub async fn search_by_bytes(
    client: &reqwest::Client,
    db: &Db,
    bytes: Vec<u8>,
    file_name: String,
    mime_type: String,
) -> Result<Value, String> {
    let settings = db.get_settings();
    if settings.saucenao_api_key.is_empty() {
        return Err("SauceNAO API key is not set. Open Settings to configure it.".into());
    }
    let part = Part::bytes(bytes)
        .file_name(file_name)
        .mime_str(&mime_type)
        .map_err(|e| e.to_string())?;
    let form = Form::new()
        .text("output_type", "2")
        .text("numres", "10")
        .text("api_key", settings.saucenao_api_key)
        .part("file", part);

    let res = client
        .post("https://saucenao.com/search.php")
        .multipart(form)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("SauceNAO HTTP {}", res.status()));
    }
    let data: Value = res.json().await.map_err(|e| e.to_string())?;
    Ok(parse_saucenao_response(&data))
}
