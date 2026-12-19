//! 履歴・ブックマーク・設定・サイト権限・セッションの保存 (SQLite)。

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension, Result};
use serde::{Deserialize, Serialize};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS history(
  url TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', visits INTEGER NOT NULL DEFAULT 1, last_visit INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS history_last ON history(last_visit DESC);
CREATE TABLE IF NOT EXISTS bookmarks(
  id INTEGER PRIMARY KEY, url TEXT NOT NULL UNIQUE, title TEXT NOT NULL, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS permissions(
  id INTEGER PRIMARY KEY, origin TEXT NOT NULL, kind TEXT NOT NULL, allow INTEGER NOT NULL, UNIQUE(origin, kind));
";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Page {
    pub url: String,
    pub title: String,
    pub time: i64,
    pub bookmarked: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Bookmark {
    pub id: i64,
    pub url: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Permission {
    pub id: i64,
    pub origin: String,
    pub kind: String,
    pub allow: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionWindow {
    pub tabs: Vec<SessionTab>,
    pub active: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionTab {
    pub url: String,
    pub title: String,
}

pub struct Storage {
    db: Connection,
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// 失敗しても閲覧は続けられる操作用: ログに出して既定値を返す。
pub fn ok<T: Default>(r: Result<T>) -> T {
    r.unwrap_or_else(|e| {
        eprintln!("[glide] DB エラー: {e}");
        T::default()
    })
}

fn like(q: &str) -> String {
    let esc = q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
    format!("%{esc}%")
}

impl Storage {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(db: Connection) -> Result<Self> {
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA secure_delete=ON;")?;
        db.execute_batch(SCHEMA)?;
        Ok(Self { db })
    }

    // ---------- 履歴 ----------

    pub fn record_visit(&self, url: &str, title: &str, at: i64) -> Result<()> {
        if url.len() > 4096 {
            return Ok(());
        }
        self.db.execute(
            "INSERT INTO history(url,title,last_visit) VALUES(?1,?2,?3)
             ON CONFLICT(url) DO UPDATE SET visits=visits+1, last_visit=?3,
               title=CASE WHEN ?2='' THEN title ELSE ?2 END",
            params![url, title, at],
        )?;
        Ok(())
    }

    pub fn update_title(&self, url: &str, title: &str) -> Result<()> {
        self.db.execute("UPDATE history SET title=?2 WHERE url=?1", params![url, title])?;
        Ok(())
    }

    pub fn history(&self, query: &str, limit: u32) -> Result<Vec<Page>> {
        self.pages(
            "SELECT url,title,last_visit,EXISTS(SELECT 1 FROM bookmarks b WHERE b.url=h.url) FROM history h
             WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\' ORDER BY last_visit DESC LIMIT ?2",
            query,
            limit,
        )
    }

    /// アドレスバー候補: ブックマークと訪問回数の多いページを優先する。
    pub fn suggest(&self, query: &str, limit: u32) -> Result<Vec<Page>> {
        self.pages(
            "SELECT url,title,0,max(bm) FROM (
               SELECT url,title,visits,0 AS bm FROM history
               UNION ALL SELECT url,title,5,1 FROM bookmarks)
             WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
             GROUP BY url ORDER BY max(bm) DESC, sum(visits) DESC, length(url) LIMIT ?2",
            query,
            limit,
        )
    }

    pub fn top_sites(&self, limit: u32) -> Result<Vec<Page>> {
        self.pages(
            "SELECT url,title,last_visit,0 FROM history WHERE url LIKE ?1 ESCAPE '\\'
             ORDER BY visits DESC, last_visit DESC LIMIT ?2",
            "",
            limit,
        )
    }

    fn pages(&self, sql: &str, query: &str, limit: u32) -> Result<Vec<Page>> {
        let mut st = self.db.prepare_cached(sql)?;
        let rows = st.query_map(params![like(query), limit], |r| {
            Ok(Page { url: r.get(0)?, title: r.get(1)?, time: r.get(2)?, bookmarked: r.get(3)? })
        })?;
        rows.collect()
    }

    pub fn delete_history(&self, url: &str) -> Result<()> {
        self.db.execute("DELETE FROM history WHERE url=?1", [url])?;
        Ok(())
    }

    pub fn clear_history(&self, since: i64) -> Result<()> {
        self.db.execute("DELETE FROM history WHERE last_visit>=?1", [since])?;
        // WAL に残った削除済みデータも消す
        self.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
    }

    // ---------- ブックマーク ----------

    pub fn bookmarks(&self) -> Result<Vec<Bookmark>> {
        let mut st = self.db.prepare_cached("SELECT id,url,title FROM bookmarks ORDER BY created, id")?;
        let rows = st.query_map([], |r| Ok(Bookmark { id: r.get(0)?, url: r.get(1)?, title: r.get(2)? }))?;
        rows.collect()
    }

    pub fn is_bookmarked(&self, url: &str) -> Result<bool> {
        self.db.prepare_cached("SELECT 1 FROM bookmarks WHERE url=?1")?.exists([url])
    }

    /// 付け外しし、付いた状態なら true を返す。
    pub fn toggle_bookmark(&self, url: &str, title: &str) -> Result<bool> {
        if self.db.execute("DELETE FROM bookmarks WHERE url=?1", [url])? > 0 {
            return Ok(false);
        }
        self.db.execute("INSERT INTO bookmarks(url,title,created) VALUES(?1,?2,?3)", params![url, title, now()])?;
        Ok(true)
    }

    pub fn remove_bookmark(&self, id: i64) -> Result<()> {
        self.db.execute("DELETE FROM bookmarks WHERE id=?1", [id])?;
        Ok(())
    }

    // ---------- 設定 ----------

    pub fn setting(&self, key: &str) -> Option<String> {
        ok(self.db.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0)).optional())
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=?2",
            [key, value],
        )?;
        Ok(())
    }

    pub fn restore_session_enabled(&self) -> bool {
        self.setting("restore_session").as_deref() != Some("0")
    }

    pub fn session(&self) -> Vec<SessionWindow> {
        self.setting("session").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save_session(&self, windows: &[SessionWindow]) -> Result<()> {
        self.set_setting("session", &serde_json::to_string(windows).unwrap_or_else(|_| "[]".into()))
    }

    // ---------- サイト権限 ----------

    pub fn permission(&self, origin: &str, kind: &str) -> Option<bool> {
        ok(self
            .db
            .query_row("SELECT allow FROM permissions WHERE origin=?1 AND kind=?2", [origin, kind], |r| r.get(0))
            .optional())
    }

    pub fn set_permission(&self, origin: &str, kind: &str, allow: bool) -> Result<()> {
        self.db.execute(
            "INSERT INTO permissions(origin,kind,allow) VALUES(?1,?2,?3)
             ON CONFLICT(origin,kind) DO UPDATE SET allow=?3",
            params![origin, kind, allow],
        )?;
        Ok(())
    }

    pub fn permissions(&self) -> Result<Vec<Permission>> {
        let mut st = self.db.prepare_cached("SELECT id,origin,kind,allow FROM permissions ORDER BY origin,kind")?;
        let rows = st.query_map([], |r| {
            Ok(Permission { id: r.get(0)?, origin: r.get(1)?, kind: r.get(2)?, allow: r.get(3)? })
        })?;
        rows.collect()
    }

    pub fn remove_permission(&self, id: i64) -> Result<()> {
        self.db.execute("DELETE FROM permissions WHERE id=?1", [id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Storage {
        Storage::in_memory().unwrap()
    }

    #[test]
    fn history_counts_searches_and_clears() {
        let s = db();
        s.record_visit("https://a.example/", "Alpha", 100).unwrap();
        s.record_visit("https://b.example/", "Beta 100%", 200).unwrap();
        s.record_visit("https://a.example/", "", 300).unwrap();
        let all = s.history("", 10).unwrap();
        assert_eq!(all.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["Alpha", "Beta 100%"]);
        assert_eq!(s.history("100%", 10).unwrap().len(), 1);
        assert_eq!(s.history("_", 10).unwrap().len(), 0);
        assert_eq!(s.top_sites(1).unwrap()[0].url, "https://a.example/");
        s.clear_history(250).unwrap();
        assert_eq!(s.history("", 10).unwrap().len(), 1);
        s.delete_history("https://b.example/").unwrap();
        assert!(s.history("", 10).unwrap().is_empty());
    }

    #[test]
    fn queries_are_not_sql() {
        let s = db();
        s.record_visit("https://a.example/", "A", 1).unwrap();
        assert!(s.history("'; DROP TABLE history; --", 10).unwrap().is_empty());
        assert_eq!(s.history("", 10).unwrap().len(), 1);
    }

    #[test]
    fn bookmarks_toggle_and_rank_first() {
        let s = db();
        for _ in 0..9 {
            s.record_visit("https://often.example/", "Often", 1).unwrap();
        }
        assert!(s.toggle_bookmark("https://mark.example/", "Mark").unwrap());
        assert!(s.is_bookmarked("https://mark.example/").unwrap());
        let sug = s.suggest("example", 5).unwrap();
        assert_eq!(sug[0].url, "https://mark.example/");
        assert!(sug[0].bookmarked && !sug[1].bookmarked);
        assert!(!s.toggle_bookmark("https://mark.example/", "Mark").unwrap());
        assert!(s.bookmarks().unwrap().is_empty());
    }

    #[test]
    fn settings_session_permissions() {
        let s = db();
        assert!(s.restore_session_enabled());
        s.set_setting("restore_session", "0").unwrap();
        assert!(!s.restore_session_enabled());

        let w = vec![SessionWindow { tabs: vec![SessionTab { url: "https://x/".into(), title: "X".into() }], active: 0 }];
        s.save_session(&w).unwrap();
        assert_eq!(s.session(), w);
        s.set_setting("session", "broken").unwrap();
        assert!(s.session().is_empty());

        assert_eq!(s.permission("https://m.example", "camera"), None);
        s.set_permission("https://m.example", "camera", true).unwrap();
        s.set_permission("https://m.example", "camera", false).unwrap();
        assert_eq!(s.permission("https://m.example", "camera"), Some(false));
        s.remove_permission(s.permissions().unwrap()[0].id).unwrap();
        assert!(s.permissions().unwrap().is_empty());
    }
}
