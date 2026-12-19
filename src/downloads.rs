//! ダウンロード一覧。通常ウィンドウは全体で 1 つ、プライベートはウィンドウごとに持つ。

use std::path::PathBuf;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Active,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct Download {
    pub id: u64,
    pub name: String,
    pub host: String,
    #[serde(skip)]
    pub path: PathBuf,
    pub received: i64,
    /// 不明なら 0 以下
    pub total: i64,
    pub state: State,
}

#[derive(Debug, Default)]
pub struct List {
    pub items: Vec<Download>,
    next: u64,
}

impl List {
    pub fn add(&mut self, path: PathBuf, host: String, total: i64) -> u64 {
        self.next += 1;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.items.push(Download { id: self.next, name, host, path, received: 0, total, state: State::Active });
        self.next
    }

    pub fn get(&self, id: u64) -> Option<&Download> {
        self.items.iter().find(|d| d.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Download> {
        self.items.iter_mut().find(|d| d.id == id)
    }

    /// 進行中のものだけ状態を変える (取り消し後に届く失敗通知で上書きしない)。
    pub fn finish(&mut self, id: u64, state: State) {
        if let Some(d) = self.get_mut(id).filter(|d| d.state == State::Active) {
            d.state = state;
            if state == State::Done {
                d.received = d.received.max(d.total);
            }
        }
    }

    pub fn clear_finished(&mut self) {
        self.items.retain(|d| d.state == State::Active);
    }

    pub fn any_active(&self) -> bool {
        self.items.iter().any(|d| d.state == State::Active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle() {
        let mut l = List::default();
        let a = l.add("/d/a.zip".into(), "x".into(), 10);
        let b = l.add("/d/b.zip".into(), "x".into(), 0);
        assert_eq!(l.get(a).unwrap().name, "a.zip");
        l.finish(a, State::Cancelled);
        l.finish(a, State::Failed);
        assert_eq!(l.get(a).unwrap().state, State::Cancelled);
        assert!(l.any_active());
        l.clear_finished();
        assert_eq!(l.items.len(), 1);
        l.finish(b, State::Done);
        assert!(!l.any_active());
        // UI へは保存先のフルパスを渡さない
        assert!(!serde_json::to_string(l.get(b).unwrap()).unwrap().contains("/d/"));
    }
}
