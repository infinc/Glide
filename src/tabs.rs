//! タブの状態管理 (WebView 本体は持たない。テストしやすくするため)。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;

pub type TabId = u64;

/// 全ウィンドウで重複しないタブ id を払い出す。
pub fn next_id() -> TabId {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Network,
    Certificate,
    Crash,
}

/// ページの代わりに UI 側で表示するエラー。Web ページからは偽装できない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PageError {
    pub kind: ErrorKind,
    pub url: String,
    pub detail: String,
}

/// この時間アクティブにならなかったタブは WebView を破棄してメモリを返す。
pub const SUSPEND_AFTER: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone)]
pub struct Tab {
    pub id: TabId,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub progress: f64,
    pub favicon: Option<String>,
    pub error: Option<PageError>,
    pub zoom: f64,
    /// すべてのリソースが HTTPS で読み込まれたか
    pub secure: bool,
    /// ページが開いたポップアップ (空のまま終わったら閉じる)
    pub popup: bool,
    pub last_crash: Option<Instant>,
    /// WebView を破棄済み。選択されたら `url` から作り直す。
    pub suspended: bool,
    pub last_active: Instant,
}

impl Tab {
    pub fn display_title(&self) -> &str {
        if self.error.is_some() {
            &self.url
        } else if !self.title.trim().is_empty() {
            &self.title
        } else if self.url == "about:blank" || self.url.is_empty() {
            "新しいタブ"
        } else {
            &self.url
        }
    }
}

#[derive(Debug, Default)]
pub struct Tabs {
    tabs: Vec<Tab>,
    active: Option<TabId>,
}

impl Tabs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Tab> {
        self.tabs.iter()
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn active_id(&self) -> Option<TabId> {
        self.active
    }

    pub fn get(&self, id: TabId) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn get_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    /// タブを追加する。`after` があればその右隣、無ければ末尾。
    pub fn add(&mut self, url: &str, after: Option<TabId>, now: Instant) -> TabId {
        self.add_with_id(next_id(), url, after, now)
    }

    pub fn add_with_id(&mut self, id: TabId, url: &str, after: Option<TabId>, now: Instant) -> TabId {
        let tab = Tab {
            id,
            url: url.to_string(),
            title: String::new(),
            loading: url != "about:blank",
            progress: 0.0,
            favicon: None,
            error: None,
            zoom: 1.0,
            secure: true,
            popup: false,
            last_crash: None,
            suspended: false,
            last_active: now,
        };
        let pos = after
            .and_then(|a| self.index_of(a))
            .map(|i| i + 1)
            .unwrap_or(self.tabs.len());
        self.tabs.insert(pos, tab);
        id
    }

    /// アクティブタブを変える。存在しない id なら false。
    pub fn select(&mut self, id: TabId, now: Instant) -> bool {
        if let Some(prev) = self.active.and_then(|p| self.get_mut(p)) {
            prev.last_active = now;
        }
        match self.get_mut(id) {
            Some(tab) => {
                tab.last_active = now;
                self.active = Some(id);
                true
            }
            None => false,
        }
    }

    /// タブを閉じ、次にアクティブにすべきタブを返す (Safari と同じく右隣、無ければ左隣)。
    pub fn close(&mut self, id: TabId) -> Option<TabId> {
        let idx = self.index_of(id)?;
        self.tabs.remove(idx);
        if self.active == Some(id) {
            self.active = None;
            let next = self
                .tabs
                .get(idx)
                .or_else(|| self.tabs.last())
                .map(|t| t.id);
            return next;
        }
        self.active
    }

    /// 0 始まりの位置でタブ id を得る。`usize::MAX` は最後のタブ。
    pub fn id_at(&self, index: usize) -> Option<TabId> {
        if index == usize::MAX {
            return self.tabs.last().map(|t| t.id);
        }
        self.tabs.get(index).map(|t| t.id)
    }

    /// アクティブタブから `delta` 個ずらしたタブ (端で折り返す)。
    pub fn neighbor(&self, delta: isize) -> Option<TabId> {
        let idx = self.active.and_then(|a| self.index_of(a))? as isize;
        let n = self.tabs.len() as isize;
        let next = (idx + delta).rem_euclid(n) as usize;
        self.tabs.get(next).map(|t| t.id)
    }

    /// 休止させるべきタブ (非アクティブで、`SUSPEND_AFTER` 以上触られていない)。
    pub fn suspend_candidates(&self, now: Instant) -> Vec<TabId> {
        self.tabs
            .iter()
            .filter(|t| Some(t.id) != self.active && !t.suspended)
            .filter(|t| now.duration_since(t.last_active) >= SUSPEND_AFTER)
            .map(|t| t.id)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(n: usize) -> (Tabs, Vec<TabId>, Instant) {
        let now = Instant::now();
        let mut t = Tabs::new();
        let ids = (0..n).map(|_| t.add("about:blank", None, now)).collect();
        (t, ids, now)
    }

    #[test]
    fn ids_are_unique_and_ordered() {
        let (t, ids, _) = setup(3);
        assert!(ids.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(t.iter().map(|x| x.id).collect::<Vec<_>>(), ids);
    }

    #[test]
    fn add_after_inserts_next_to_opener() {
        let (mut t, ids, now) = setup(3);
        let new = t.add("https://a.example", Some(ids[0]), now);
        assert_eq!(
            t.iter().map(|x| x.id).collect::<Vec<_>>(),
            vec![ids[0], new, ids[1], ids[2]]
        );
        assert!(t.get(new).unwrap().loading);
    }

    #[test]
    fn close_active_picks_right_then_left() {
        let (mut t, ids, now) = setup(3);
        t.select(ids[1], now);
        assert_eq!(t.close(ids[1]), Some(ids[2]));
        t.select(ids[2], now);
        assert_eq!(t.close(ids[2]), Some(ids[0]));
        t.select(ids[0], now);
        assert_eq!(t.close(ids[0]), None);
        assert_eq!(t.len(), 0);
    }

    #[test]
    fn close_inactive_keeps_active() {
        let (mut t, ids, now) = setup(3);
        t.select(ids[0], now);
        assert_eq!(t.close(ids[2]), Some(ids[0]));
        assert_eq!(t.close(u64::MAX), None);
    }

    #[test]
    fn select_unknown_fails() {
        let (mut t, _, now) = setup(1);
        assert!(!t.select(u64::MAX, now));
    }

    #[test]
    fn neighbor_wraps() {
        let (mut t, ids, now) = setup(3);
        t.select(ids[2], now);
        assert_eq!(t.neighbor(1), Some(ids[0]));
        assert_eq!(t.neighbor(-1), Some(ids[1]));
        assert_eq!(t.id_at(usize::MAX), Some(ids[2]));
        assert_eq!(t.id_at(7), None);
    }

    #[test]
    fn suspends_only_old_inactive_tabs() {
        let (mut t, ids, now) = setup(3);
        t.select(ids[0], now);
        let later = now + SUSPEND_AFTER + Duration::from_secs(1);
        assert_eq!(t.suspend_candidates(later), vec![ids[1], ids[2]]);
        t.get_mut(ids[1]).unwrap().suspended = true;
        assert_eq!(t.suspend_candidates(later), vec![ids[2]]);
        assert!(t.suspend_candidates(now).is_empty());
    }

    #[test]
    fn display_title_fallbacks() {
        let (mut t, ids, _) = setup(1);
        assert_eq!(t.get(ids[0]).unwrap().display_title(), "新しいタブ");
        t.get_mut(ids[0]).unwrap().url = "https://x.example/".into();
        assert_eq!(t.get(ids[0]).unwrap().display_title(), "https://x.example/");
        t.get_mut(ids[0]).unwrap().title = "X".into();
        assert_eq!(t.get(ids[0]).unwrap().display_title(), "X");
    }
}
