use rusqlite::{params, params_from_iter, types::Value, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub nhentai_api_key: String,
    pub saucenao_api_key: String,
    pub user_agent: String,
    pub poll_minutes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagRow {
    pub id: i64,
    #[serde(rename = "type")]
    pub tag_type: String,
    pub name: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewItem {
    pub id: i64,
    pub thumb_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FollowedRow {
    #[serde(alias = "name")]
    pub tag_name: String,
    #[serde(default)]
    pub tag_id: i64,
    #[serde(default = "def_artist")]
    pub tag_type: String,
    #[serde(default)]
    pub last_seen_id: i64,
    #[serde(default)]
    pub latest_id: i64,
    #[serde(default)]
    pub new_count: i64,
    #[serde(default = "def_arr")]
    pub previews_json: String,
    #[serde(default)]
    pub followed_at: Option<String>,
    #[serde(default)]
    pub last_checked_at: Option<String>,
    #[serde(default)]
    pub previews: Vec<PreviewItem>,
}

fn def_artist() -> String { "artist".into() }
fn def_arr() -> String { "[]".into() }
fn def_un() -> String { "Uncategorized".into() }
fn def_ver() -> u32 { 1 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FavoriteRow {
    pub gallery_id: i64,
    #[serde(default)]
    pub media_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub japanese_title: String,
    #[serde(default)]
    pub thumb_url: String,
    #[serde(default)]
    pub num_pages: i64,
    #[serde(default)]
    pub artist_tags: String,
    #[serde(default)]
    pub group_tags: String,
    #[serde(default)]
    pub parody_tags: String,
    #[serde(default)]
    pub character_tags: String,
    #[serde(default)]
    pub language_tags: String,
    #[serde(default)]
    pub all_tags: String,
    #[serde(default = "def_un")]
    pub collection_name: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub upload_date: i64,
    #[serde(default)]
    pub favorited_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FavFacets {
    pub artists: Vec<(String, usize)>,
    pub parodies: Vec<(String, usize)>,
    pub collections: Vec<(String, usize)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupBundle {
    #[serde(default = "def_ver")]
    pub version: u32,
    #[serde(default)]
    pub followed_artists: Vec<FollowedRow>,
    #[serde(default)]
    pub favorites: Vec<FavoriteRow>,
    #[serde(default)]
    pub tag_cache: Vec<TagRow>,
}

pub struct Db {
    conn: Mutex<Connection>,
}

fn table_has_col(conn: &Connection, table: &str, col: &str) -> bool {
    let Ok(mut stmt) = conn.prepare(&format!("PRAGMA table_info({table})")) else {
        return false;
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) else {
        return false;
    };
    let found = rows.flatten().any(|c| c == col);
    found
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS followed_artists (
               tag_name TEXT PRIMARY KEY,
               tag_id INTEGER DEFAULT 0,
               tag_type TEXT DEFAULT 'artist',
               last_seen_id INTEGER DEFAULT 0,
               latest_id INTEGER DEFAULT 0,
               new_count INTEGER DEFAULT 0,
               previews_json TEXT DEFAULT '[]',
               followed_at DATETIME DEFAULT CURRENT_TIMESTAMP,
               last_checked_at DATETIME
             );
             CREATE TABLE IF NOT EXISTS favorites (
               gallery_id INTEGER PRIMARY KEY,
               media_id TEXT DEFAULT '',
               title TEXT DEFAULT '',
               japanese_title TEXT DEFAULT '',
               thumb_url TEXT DEFAULT '',
               num_pages INTEGER DEFAULT 0,
               artist_tags TEXT DEFAULT '',
               group_tags TEXT DEFAULT '',
               parody_tags TEXT DEFAULT '',
               character_tags TEXT DEFAULT '',
               language_tags TEXT DEFAULT '',
               all_tags TEXT DEFAULT '',
               collection_name TEXT DEFAULT 'Uncategorized',
               note TEXT DEFAULT '',
               upload_date INTEGER DEFAULT 0,
               favorited_at DATETIME DEFAULT CURRENT_TIMESTAMP
             );
             CREATE TABLE IF NOT EXISTS tag_cache (
               id INTEGER PRIMARY KEY,
               type TEXT NOT NULL,
               name TEXT NOT NULL,
               slug TEXT DEFAULT '',
               count INTEGER DEFAULT 0,
               updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
             );
             CREATE TABLE IF NOT EXISTS gallery_cache (
               id INTEGER PRIMARY KEY,
               data_json TEXT NOT NULL,
               updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
             );
             CREATE TABLE IF NOT EXISTS app_meta (
               key TEXT PRIMARY KEY,
               value TEXT DEFAULT ''
             );",
        )
        .map_err(|e| e.to_string())?;

        // Auto-migrate if an older APK created followed_artists with `name` instead of `tag_name`
        if !table_has_col(&conn, "followed_artists", "tag_name") && table_has_col(&conn, "followed_artists", "name") {
            conn.execute_batch(
                "ALTER TABLE followed_artists RENAME TO followed_artists_old;
                 CREATE TABLE followed_artists (
                   tag_name TEXT PRIMARY KEY,
                   tag_id INTEGER DEFAULT 0,
                   tag_type TEXT DEFAULT 'artist',
                   last_seen_id INTEGER DEFAULT 0,
                   latest_id INTEGER DEFAULT 0,
                   new_count INTEGER DEFAULT 0,
                   previews_json TEXT DEFAULT '[]',
                   followed_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                   last_checked_at DATETIME
                 );
                 INSERT OR IGNORE INTO followed_artists
                   (tag_name, tag_id, tag_type, last_seen_id, latest_id, new_count, previews_json, followed_at, last_checked_at)
                 SELECT name, tag_id, tag_type, last_seen_id, latest_id, new_count, previews_json, followed_at, last_checked_at
                 FROM followed_artists_old;
                 DROP TABLE followed_artists_old;",
            )
            .map_err(|e| e.to_string())?;
        }

        Ok(Self { conn: Mutex::new(conn) })
    }

    pub fn get_meta(&self, key: &str, fallback: &str) -> String {
        let Ok(conn) = self.conn.lock() else { return fallback.into() };
        conn.query_row("SELECT value FROM app_meta WHERE key = ?1", params![key], |r| {
            r.get::<_, Option<String>>(0)
        })
        .optional()
        .ok()
        .flatten()
        .flatten()
        .unwrap_or_else(|| fallback.into())
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO app_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn seed_env_if_empty(&self, nh_key: &str, sauce_key: &str, ua: &str, poll: Option<u64>) {
        if self.get_meta("nhentai_api_key", "").is_empty() && !nh_key.is_empty() {
            let _ = self.set_meta("nhentai_api_key", nh_key);
        }
        if self.get_meta("saucenao_api_key", "").is_empty() && !sauce_key.is_empty() {
            let _ = self.set_meta("saucenao_api_key", sauce_key);
        }
        if self.get_meta("user_agent", "").is_empty() && !ua.is_empty() {
            let _ = self.set_meta("user_agent", ua);
        }
        if let Some(p) = poll {
            if self.get_meta("poll_minutes", "").is_empty() {
                let _ = self.set_meta("poll_minutes", &p.to_string());
            }
        }
    }

    pub fn get_settings(&self) -> AppSettings {
        let ua = self.get_meta("user_agent", "nHentaiPlus/1.0");
        let poll = self.get_meta("poll_minutes", "15").parse::<u64>().unwrap_or(15).clamp(1, 1440);
        AppSettings {
            nhentai_api_key: self.get_meta("nhentai_api_key", ""),
            saucenao_api_key: self.get_meta("saucenao_api_key", ""),
            user_agent: if ua.trim().is_empty() { "nHentaiPlus/1.0".into() } else { ua },
            poll_minutes: poll,
        }
    }

    pub fn save_tags(&self, tags: &[TagRow]) {
        if tags.is_empty() { return; }
        let Ok(mut conn) = self.conn.lock() else { return };
        let Ok(tx) = conn.transaction() else { return };
        if let Ok(mut stmt) = tx.prepare(
            "INSERT INTO tag_cache (id, type, name, slug, count, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, CURRENT_TIMESTAMP)
             ON CONFLICT(id) DO UPDATE SET
               type = excluded.type, name = excluded.name, slug = excluded.slug,
               count = CASE WHEN excluded.count > 0 THEN excluded.count ELSE tag_cache.count END,
               updated_at = CURRENT_TIMESTAMP",
        ) {
            for t in tags {
                if t.id > 0 && !t.name.is_empty() {
                    let _ = stmt.execute(params![t.id, t.tag_type, t.name, t.slug, t.count]);
                }
            }
        }
        let _ = tx.commit();
    }

    pub fn search_cached_tags(&self, q: &str, tag_type: &str) -> Vec<TagRow> {
        let Ok(conn) = self.conn.lock() else { return Vec::new() };
        let pat = format!("%{}%", q.to_lowercase());
        let sql = if tag_type.is_empty() {
            "SELECT id, type, name, slug, count FROM tag_cache
             WHERE LOWER(name) LIKE ?1 OR LOWER(slug) LIKE ?1 ORDER BY count DESC LIMIT 20"
        } else {
            "SELECT id, type, name, slug, count FROM tag_cache
             WHERE type = ?2 AND (LOWER(name) LIKE ?1 OR LOWER(slug) LIKE ?1) ORDER BY count DESC LIMIT 20"
        };
        let Ok(mut stmt) = conn.prepare(sql) else { return Vec::new() };
        let mapper = |r: &rusqlite::Row<'_>| Ok(TagRow {
            id: r.get(0)?,
            tag_type: r.get(1)?,
            name: r.get(2)?,
            slug: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            count: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
        });
        if tag_type.is_empty() {
            stmt.query_map(params![pat], mapper).map(|it| it.flatten().collect()).unwrap_or_default()
        } else {
            stmt.query_map(params![pat, tag_type], mapper).map(|it| it.flatten().collect()).unwrap_or_default()
        }
    }

    pub fn find_cached_tag(&self, name: &str, slug: &str, preferred_type: &str) -> Option<TagRow> {
        let conn = self.conn.lock().ok()?;
        conn.query_row(
            "SELECT id, type, name, slug, count FROM tag_cache
             WHERE (LOWER(name) = ?1 OR slug = ?2) AND type = ?3 LIMIT 1",
            params![name, slug, preferred_type],
            |r| Ok(TagRow {
                id: r.get(0)?,
                tag_type: r.get(1)?,
                name: r.get(2)?,
                slug: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                count: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
            }),
        )
        .optional()
        .ok()
        .flatten()
    }

    pub fn resolve_tag_ids(&self, ids: &[i64]) -> Vec<TagRow> {
        if ids.is_empty() { return Vec::new(); }
        let Ok(conn) = self.conn.lock() else { return Vec::new() };
        let placeholders = vec!["?"; ids.len()].join(",");
        let sql = format!("SELECT id, type, name, slug, count FROM tag_cache WHERE id IN ({placeholders})");
        let Ok(mut stmt) = conn.prepare(&sql) else { return Vec::new() };
        let bind: Vec<Value> = ids.iter().map(|&i| Value::Integer(i)).collect();
        stmt.query_map(params_from_iter(bind), |r| Ok(TagRow {
            id: r.get(0)?,
            tag_type: r.get(1)?,
            name: r.get(2)?,
            slug: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            count: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
        }))
        .map(|it| it.flatten().collect())
        .unwrap_or_default()
    }

    pub fn get_cached_gallery(&self, id: i64, max_age_secs: i64) -> Option<String> {
        let conn = self.conn.lock().ok()?;
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT data_json, updated_at FROM gallery_cache WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        let (json, updated_at) = row?;
        if max_age_secs > 0 {
            let fmt = chrono::NaiveDateTime::parse_from_str(&updated_at, "%Y-%m-%d %H:%M:%S").ok()?;
            let age = (chrono::Utc::now().naive_utc() - fmt).num_seconds();
            if age >= max_age_secs { return None; }
        }
        Some(json)
    }

    pub fn save_cached_gallery(&self, id: i64, json: &str) {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                "INSERT INTO gallery_cache (id, data_json, updated_at) VALUES (?1, ?2, CURRENT_TIMESTAMP)
                 ON CONFLICT(id) DO UPDATE SET data_json = excluded.data_json, updated_at = CURRENT_TIMESTAMP",
                params![id, json],
            );
        }
    }

    pub fn all_fav_ids(&self) -> HashSet<i64> {
        let mut s = HashSet::new();
        let Ok(conn) = self.conn.lock() else { return s };
        if let Ok(mut stmt) = conn.prepare("SELECT gallery_id FROM favorites") {
            if let Ok(rows) = stmt.query_map([], |r| r.get::<_, i64>(0)) {
                for id in rows.flatten() { s.insert(id); }
            }
        }
        s
    }

    pub fn get_favorite(&self, id: i64) -> Option<FavoriteRow> {
        let conn = self.conn.lock().ok()?;
        conn.query_row(
            "SELECT gallery_id, media_id, title, japanese_title, thumb_url, num_pages,
                    artist_tags, group_tags, parody_tags, character_tags, language_tags, all_tags,
                    collection_name, note, upload_date, favorited_at
             FROM favorites WHERE gallery_id = ?1",
            params![id],
            Self::map_fav,
        )
        .optional()
        .ok()
        .flatten()
    }

    pub fn upsert_favorite(&self, r: &FavoriteRow, import_mode: bool) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let exists = conn
            .query_row("SELECT 1 FROM favorites WHERE gallery_id = ?1", params![r.gallery_id], |_| Ok(()))
            .optional()
            .map_err(|e| e.to_string())?
            .is_some();

        if import_mode {
            conn.execute(
                "INSERT INTO favorites (
                    gallery_id, media_id, title, japanese_title, thumb_url, num_pages,
                    artist_tags, group_tags, parody_tags, character_tags, language_tags, all_tags,
                    collection_name, note, upload_date, favorited_at
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,COALESCE(?16, CURRENT_TIMESTAMP))
                 ON CONFLICT(gallery_id) DO UPDATE SET
                   favorited_at = CASE
                     WHEN favorites.collection_name = 'Imported from nHentai' AND favorites.note = ''
                     THEN excluded.favorited_at ELSE favorites.favorited_at
                   END",
                params![
                    r.gallery_id, r.media_id, r.title, r.japanese_title, r.thumb_url, r.num_pages,
                    r.artist_tags, r.group_tags, r.parody_tags, r.character_tags, r.language_tags,
                    r.all_tags, r.collection_name, r.note, r.upload_date, r.favorited_at
                ],
            )
            .map_err(|e| e.to_string())?;
        } else {
            conn.execute(
                "INSERT INTO favorites (
                    gallery_id, media_id, title, japanese_title, thumb_url, num_pages,
                    artist_tags, group_tags, parody_tags, character_tags, language_tags, all_tags,
                    collection_name, note, upload_date
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)
                 ON CONFLICT(gallery_id) DO UPDATE SET
                   collection_name = excluded.collection_name, note = excluded.note",
                params![
                    r.gallery_id, r.media_id, r.title, r.japanese_title, r.thumb_url, r.num_pages,
                    r.artist_tags, r.group_tags, r.parody_tags, r.character_tags, r.language_tags,
                    r.all_tags, r.collection_name, r.note, r.upload_date
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(!exists)
    }

    pub fn delete_favorite(&self, id: i64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute("DELETE FROM favorites WHERE gallery_id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_favorites(
        &self,
        q: &str,
        artist: &str,
        parody: &str,
        collection: &str,
        sort: &str,
    ) -> Result<(Vec<FavoriteRow>, FavFacets), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut sql = String::from(
            "SELECT gallery_id, media_id, title, japanese_title, thumb_url, num_pages,
                    artist_tags, group_tags, parody_tags, character_tags, language_tags, all_tags,
                    collection_name, note, upload_date, favorited_at
             FROM favorites WHERE 1=1",
        );
        let mut bind: Vec<Value> = Vec::new();
        if !q.is_empty() {
            let p = format!("%{}%", q.to_lowercase());
            sql.push_str(" AND (LOWER(title) LIKE ? OR LOWER(japanese_title) LIKE ? OR LOWER(all_tags) LIKE ? OR LOWER(artist_tags) LIKE ? OR LOWER(parody_tags) LIKE ? OR LOWER(note) LIKE ?)");
            for _ in 0..6 { bind.push(Value::Text(p.clone())); }
        }
        if !artist.is_empty() {
            sql.push_str(" AND (', ' || artist_tags || ', ') LIKE ?");
            bind.push(Value::Text(format!("%, {artist}, %")));
        }
        if !parody.is_empty() {
            sql.push_str(" AND (', ' || parody_tags || ', ') LIKE ?");
            bind.push(Value::Text(format!("%, {parody}, %")));
        }
        if !collection.is_empty() {
            sql.push_str(" AND collection_name = ?");
            bind.push(Value::Text(collection.into()));
        }
        let order = match sort {
            "favorited_asc" => "favorited_at ASC, gallery_id ASC",
            "id_desc" => "gallery_id DESC",
            "artist_asc" => "artist_tags ASC, gallery_id DESC",
            _ => "favorited_at DESC, gallery_id DESC",
        };
        sql.push_str(" ORDER BY ");
        sql.push_str(order);

        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let items: Vec<FavoriteRow> = stmt
            .query_map(params_from_iter(bind), Self::map_fav)
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();

        let (mut ac, mut pc, mut cc) = (HashMap::new(), HashMap::new(), HashMap::new());
        if let Ok(mut fs) = conn.prepare("SELECT artist_tags, parody_tags, collection_name FROM favorites") {
            if let Ok(rows) = fs.query_map([], |r| Ok((
                r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            ))) {
                for (at, pt, col) in rows.flatten() {
                    let cn = if col.trim().is_empty() { "Uncategorized".into() } else { col };
                    *cc.entry(cn).or_insert(0) += 1;
                    for a in at.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        *ac.entry(a.to_string()).or_insert(0) += 1;
                    }
                    for p in pt.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        *pc.entry(p.to_string()).or_insert(0) += 1;
                    }
                }
            }
        }
        let sort_map = |m: HashMap<String, usize>| {
            let mut v: Vec<(String, usize)> = m.into_iter().collect();
            v.sort_by(|a, b| b.1.cmp(&a.1));
            v
        };
        Ok((items, FavFacets { artists: sort_map(ac), parodies: sort_map(pc), collections: sort_map(cc) }))
    }

    pub fn list_followed(&self) -> Result<(Vec<FollowedRow>, i64), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        Self::read_followed_from_conn(&conn, "tag_name")
    }

    fn read_followed_from_conn(conn: &Connection, name_col: &str) -> Result<(Vec<FollowedRow>, i64), String> {
        let sql = format!(
            "SELECT {name_col}, tag_id, tag_type, last_seen_id, latest_id, new_count,
                    previews_json, followed_at, last_checked_at
             FROM followed_artists ORDER BY new_count DESC, latest_id DESC"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let list: Vec<FollowedRow> = stmt
            .query_map([], |r| {
                let pj = r.get::<_, Option<String>>(6)?.unwrap_or_else(|| "[]".into());
                let previews: Vec<PreviewItem> = serde_json::from_str(&pj).unwrap_or_default();
                Ok(FollowedRow {
                    tag_name: r.get(0)?,
                    tag_id: r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                    tag_type: r.get::<_, Option<String>>(2)?.unwrap_or_else(def_artist),
                    last_seen_id: r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    latest_id: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    new_count: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    previews_json: pj,
                    followed_at: r.get(7)?,
                    last_checked_at: r.get(8)?,
                    previews,
                })
            })
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        let total_new = list.iter().map(|i| i.new_count).sum();
        Ok((list, total_new))
    }

    pub fn upsert_followed_sync(
        &self,
        tag_name: &str,
        tag_id: i64,
        tag_type: &str,
        latest_id: i64,
        ids: &[i64],
        previews_json: &str,
        initial: bool,
    ) -> Result<i64, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let existing: Option<(i64, i64, i64)> = conn
            .query_row(
                "SELECT last_seen_id, latest_id, tag_id FROM followed_artists WHERE tag_name = ?1",
                params![tag_name],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        if existing.is_none() || initial {
            conn.execute(
                "INSERT INTO followed_artists (tag_name, tag_id, tag_type, last_seen_id, latest_id, new_count, previews_json, last_checked_at)
                 VALUES (?1,?2,?3,?4,?5,0,?6,CURRENT_TIMESTAMP)
                 ON CONFLICT(tag_name) DO UPDATE SET
                   tag_id = CASE WHEN excluded.tag_id > 0 THEN excluded.tag_id ELSE followed_artists.tag_id END,
                   tag_type = excluded.tag_type,
                   latest_id = excluded.latest_id,
                   previews_json = excluded.previews_json,
                   last_checked_at = CURRENT_TIMESTAMP",
                params![tag_name, tag_id, tag_type, latest_id, latest_id, previews_json],
            )
            .map_err(|e| e.to_string())?;
            Ok(0)
        } else {
            let (last_seen, prev_latest, old_tid) = existing.unwrap();
            let unread = ids.iter().filter(|&&id| id > last_seen).count() as i64;
            let newly = ids.iter().filter(|&&id| id > prev_latest).count() as i64;
            let final_tid = if tag_id > 0 { tag_id } else { old_tid };
            conn.execute(
                "UPDATE followed_artists SET tag_id = ?1, latest_id = ?2, new_count = ?3, previews_json = ?4, last_checked_at = CURRENT_TIMESTAMP WHERE tag_name = ?5",
                params![final_tid, latest_id.max(prev_latest), unread, previews_json, tag_name],
            )
            .map_err(|e| e.to_string())?;
            Ok(newly)
        }
    }

    pub fn unfollow_by_key(&self, key: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        if let Ok(id) = key.trim().parse::<i64>() {
            conn.execute("DELETE FROM followed_artists WHERE tag_id = ?1", params![id]).map_err(|e| e.to_string())?;
        } else {
            conn.execute("DELETE FROM followed_artists WHERE LOWER(tag_name) = LOWER(?1)", params![key.trim()]).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn mark_seen_by_key(&self, key: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        if let Ok(id) = key.trim().parse::<i64>() {
            conn.execute("UPDATE followed_artists SET last_seen_id = latest_id, new_count = 0 WHERE tag_id = ?1", params![id]).map_err(|e| e.to_string())?;
        } else {
            conn.execute("UPDATE followed_artists SET last_seen_id = latest_id, new_count = 0 WHERE LOWER(tag_name) = LOWER(?1)", params![key.trim()]).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn export_backup(&self) -> Result<BackupBundle, String> {
        let (followed_artists, _) = self.list_followed()?;
        let (favorites, _) = self.list_favorites("", "", "", "", "favorited_desc")?;
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn.prepare("SELECT id, type, name, slug, count FROM tag_cache").map_err(|e| e.to_string())?;
        let tag_cache = stmt
            .query_map([], |r| Ok(TagRow {
                id: r.get(0)?,
                tag_type: r.get(1)?,
                name: r.get(2)?,
                slug: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                count: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
            }))
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        Ok(BackupBundle { version: 1, followed_artists, favorites, tag_cache })
    }

    pub fn read_sqlite_as_bundle(path: &Path) -> Result<BackupBundle, String> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| e.to_string())?;

        let followed_artists = if table_has_col(&conn, "followed_artists", "tag_name") {
            Self::read_followed_from_conn(&conn, "tag_name")?.0
        } else if table_has_col(&conn, "followed_artists", "name") {
            Self::read_followed_from_conn(&conn, "name")?.0
        } else {
            Vec::new()
        };

        let favorites = if table_has_col(&conn, "favorites", "gallery_id") {
            let mut stmt = conn.prepare(
                "SELECT gallery_id, media_id, title, japanese_title, thumb_url, num_pages,
                        artist_tags, group_tags, parody_tags, character_tags, language_tags, all_tags,
                        collection_name, note, upload_date, favorited_at
                 FROM favorites",
            ).map_err(|e| e.to_string())?;
            let rows = stmt.query_map([], Self::map_fav).map_err(|e| e.to_string())?.flatten().collect();
            rows
        } else {
            Vec::new()
        };

        let tag_cache = if table_has_col(&conn, "tag_cache", "id") {
            let mut stmt = conn.prepare("SELECT id, type, name, slug, count FROM tag_cache").map_err(|e| e.to_string())?;
            let rows = stmt.query_map([], |r| Ok(TagRow {
                id: r.get(0)?,
                tag_type: r.get(1)?,
                name: r.get(2)?,
                slug: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                count: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
            })).map_err(|e| e.to_string())?.flatten().collect();
            rows
        } else {
            Vec::new()
        };

        Ok(BackupBundle { version: 1, followed_artists, favorites, tag_cache })
    }

    pub fn merge_backup(&self, bundle: BackupBundle) -> Result<(usize, usize), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let (mut new_a, mut new_f) = (0usize, 0usize);

        for a in bundle.followed_artists {
            if a.tag_name.trim().is_empty() { continue; }
            let ex: Option<(i64, i64, i64, i64)> = tx
                .query_row(
                    "SELECT last_seen_id, latest_id, new_count, tag_id FROM followed_artists WHERE tag_name = ?1",
                    params![a.tag_name],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional().map_err(|e| e.to_string())?;
            let pj = if a.previews_json.trim().is_empty() {
                serde_json::to_string(&a.previews).unwrap_or_else(|_| "[]".into())
            } else {
                a.previews_json
            };
            if let Some((os, ol, on, otid)) = ex {
                let ms = os.max(a.last_seen_id);
                let ml = ol.max(a.latest_id);
                let mn = if ms >= ml { 0 } else { on.max(a.new_count) };
                let mtid = if otid > 0 { otid } else { a.tag_id };
                if a.latest_id > ol {
                    tx.execute(
                        "UPDATE followed_artists SET tag_id=?1, last_seen_id=?2, latest_id=?3, new_count=?4, previews_json=?5 WHERE tag_name=?6",
                        params![mtid, ms, ml, mn, pj, a.tag_name],
                    ).map_err(|e| e.to_string())?;
                } else {
                    tx.execute(
                        "UPDATE followed_artists SET tag_id=?1, last_seen_id=?2, new_count=?3 WHERE tag_name=?4",
                        params![mtid, ms, mn, a.tag_name],
                    ).map_err(|e| e.to_string())?;
                }
            } else {
                tx.execute(
                    "INSERT INTO followed_artists (tag_name, tag_id, tag_type, last_seen_id, latest_id, new_count, previews_json, followed_at, last_checked_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,COALESCE(?8,CURRENT_TIMESTAMP),?9)",
                    params![a.tag_name, a.tag_id, a.tag_type, a.last_seen_id, a.latest_id, a.new_count, pj, a.followed_at, a.last_checked_at],
                ).map_err(|e| e.to_string())?;
                new_a += 1;
            }
        }

        for f in bundle.favorites {
            let ex = tx.query_row("SELECT 1 FROM favorites WHERE gallery_id = ?1", params![f.gallery_id], |_| Ok(())).optional().map_err(|e| e.to_string())?.is_some();
            if !ex { new_f += 1; }
            tx.execute(
                "INSERT INTO favorites (gallery_id, media_id, title, japanese_title, thumb_url, num_pages, artist_tags, group_tags, parody_tags, character_tags, language_tags, all_tags, collection_name, note, upload_date, favorited_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,COALESCE(?16,CURRENT_TIMESTAMP))
                 ON CONFLICT(gallery_id) DO UPDATE SET
                   collection_name = CASE WHEN favorites.collection_name IN ('','Uncategorized','Imported from nHentai') AND excluded.collection_name NOT IN ('','Uncategorized','Imported from nHentai') THEN excluded.collection_name ELSE favorites.collection_name END,
                   note = CASE WHEN TRIM(COALESCE(favorites.note,''))='' AND TRIM(COALESCE(excluded.note,''))!='' THEN excluded.note ELSE favorites.note END,
                   artist_tags = CASE WHEN TRIM(COALESCE(favorites.artist_tags,''))='' THEN excluded.artist_tags ELSE favorites.artist_tags END",
                params![f.gallery_id, f.media_id, f.title, f.japanese_title, f.thumb_url, f.num_pages, f.artist_tags, f.group_tags, f.parody_tags, f.character_tags, f.language_tags, f.all_tags, f.collection_name, f.note, f.upload_date, f.favorited_at],
            ).map_err(|e| e.to_string())?;
        }

        for t in bundle.tag_cache {
            tx.execute(
                "INSERT INTO tag_cache (id, type, name, slug, count, updated_at) VALUES (?1,?2,?3,?4,?5,CURRENT_TIMESTAMP)
                 ON CONFLICT(id) DO UPDATE SET count=MAX(tag_cache.count,excluded.count)",
                params![t.id, t.tag_type, t.name, t.slug, t.count],
            ).map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok((new_a, new_f))
    }

    fn map_fav(r: &rusqlite::Row<'_>) -> rusqlite::Result<FavoriteRow> {
        Ok(FavoriteRow {
            gallery_id: r.get(0)?,
            media_id: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            title: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            japanese_title: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            thumb_url: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            num_pages: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
            artist_tags: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
            group_tags: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
            parody_tags: r.get::<_, Option<String>>(8)?.unwrap_or_default(),
            character_tags: r.get::<_, Option<String>>(9)?.unwrap_or_default(),
            language_tags: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
            all_tags: r.get::<_, Option<String>>(11)?.unwrap_or_default(),
            collection_name: r.get::<_, Option<String>>(12)?.unwrap_or_else(def_un),
            note: r.get::<_, Option<String>>(13)?.unwrap_or_default(),
            upload_date: r.get::<_, Option<i64>>(14)?.unwrap_or(0),
            favorited_at: r.get(15)?,
        })
    }
}
