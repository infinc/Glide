//! ウィンドウ 1 枚分のブラウザ: UI WebView 1 枚 + タブごとのコンテンツ WebView。

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use serde::Serialize;
use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event_loop::EventLoopProxy;
use tao::window::{Window, WindowId};
use wry::http::{header, Request, Response, StatusCode};
use wry::{NewWindowResponse, Rect, WebView, WebViewBuilder};

use crate::ipc::{self, Security, TabView, UiCommand, UiState, UI_ORIGIN};
use crate::menu::id as menu_id;
use crate::platform::macos::content::{ContentView, Ctx, Downloads};
use crate::platform::macos as mac;
use crate::security;
use crate::storage::{self, ok, SessionTab, SessionWindow, Storage};
use crate::tabs::{ErrorKind, PageError, TabId, Tabs};
use crate::{smoke, url_input};

/// タブバー (38) + ツールバー (44)
const CHROME_HEIGHT: f64 = 82.0;
const FIND_HEIGHT: f64 = 40.0;
const BLANK: &str = "about:blank";
const ZOOM_STEPS: &[f64] = &[0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];

/// 宛先ウィンドウ付きのイベント。`window` が None なら最前面のウィンドウ宛て。
#[derive(Debug)]
pub struct AppEvent {
    pub window: Option<WindowId>,
    pub event: UserEvent,
}

#[derive(Debug)]
pub enum UserEvent {
    Ui(UiCommand),
    Menu(String),
    Tab(TabId, TabEvent),
    FindResult(bool),
    DataCleared,
    Smoke(smoke::Probe),
}

/// WebKit のデリゲートから届く、タブごとの出来事。
#[derive(Debug)]
pub enum TabEvent {
    /// URL・タイトル・進捗などが変わった
    Changed,
    Started,
    Committed,
    Finished,
    Failed { url: String, certificate: bool, detail: String },
    Crashed,
    /// ページが `window.close()` を呼んだ
    CloseRequested,
    OpenTab { url: String },
    Popup { id: TabId, background: bool },
    Favicon(Option<String>),
    BecameDownload,
    DownloadsChanged { started: bool },
    /// 音声再生中などではないので休止してよい
    Idle,
}

/// イベント処理の結果、アプリ側にしてほしいこと。
#[derive(Debug, PartialEq, Eq)]
pub enum Flow {
    Continue,
    CloseWindow,
    OpenWindow { private: bool },
}

pub struct Browser {
    // 上から順に破棄されるので、WebView をウィンドウより先に置く
    views: HashMap<TabId, ContentView>,
    ui: WebView,
    ctx: Rc<Ctx>,
    tabs: Tabs,
    /// 休止したタブの戻る/進む履歴など
    states: HashMap<TabId, Retained<AnyObject>>,
    overlay: bool,
    find: Option<String>,
    session_dirty: bool,
}

impl Browser {
    pub fn new(
        window: Window,
        proxy: EventLoopProxy<AppEvent>,
        store: Rc<Storage>,
        downloads: Rc<Downloads>,
        private: bool,
    ) -> wry::Result<Self> {
        mac::install_vibrancy(&window);
        let ui = build_ui_view(&window, &proxy, private)?;
        let ctx = Rc::new(Ctx {
            window: Rc::new(window),
            proxy,
            store,
            private,
            data_store: if private { mac::private_data_store() } else { None },
            downloads,
            popups: Default::default(),
            seen_certs: Default::default(),
            cert_exceptions: Default::default(),
            session_permissions: Default::default(),
        });
        Ok(Self {
            views: HashMap::new(),
            ui,
            ctx,
            tabs: Tabs::new(),
            states: HashMap::new(),
            overlay: false,
            find: None,
            session_dirty: true,
        })
    }

    pub fn is_private(&self) -> bool {
        self.ctx.private
    }

    // ---------- レイアウト ----------

    fn chrome_height(&self) -> f64 {
        CHROME_HEIGHT + if self.find.is_some() { FIND_HEIGHT } else { 0.0 }
    }

    /// 新しいタブやエラーの画面は UI WebView が描くので、その間はウィンドウ全体を覆う。
    fn ui_covers_window(&self) -> bool {
        self.overlay || self.shows_ui_page()
    }

    fn shows_ui_page(&self) -> bool {
        self.tabs
            .active_id()
            .and_then(|id| self.tabs.get(id))
            .is_some_and(|t| t.error.is_some() || (t.url == BLANK && !t.loading))
    }

    fn rects(&self) -> (Rect, Rect) {
        let s: LogicalSize<f64> = self.ctx.window.inner_size().to_logical(self.ctx.window.scale_factor());
        let top = self.chrome_height().min(s.height);
        let ui_height = if self.ui_covers_window() { s.height } else { top };
        let rect = |y: f64, h: f64| Rect {
            position: LogicalPosition::new(0.0, y).into(),
            size: LogicalSize::new(s.width, h).into(),
        };
        (rect(0.0, ui_height), rect(top, s.height - top))
    }

    pub fn layout(&self) {
        let (ui, content) = self.rects();
        let _ = self.ui.set_bounds(ui);
        for view in self.views.values() {
            let _ = view.set_bounds(content);
        }
        if let Some(v) = self.active_view() {
            let _ = v.set_visible(!self.shows_ui_page());
        }
    }

    // ---------- タブ操作 ----------

    /// タブを開く。`foreground` なら選択する。背景タブもその場で読み込みを始める。
    pub fn open_tab(&mut self, url: &str, after: Option<TabId>, foreground: bool) -> TabId {
        let id = self.tabs.add(url, after, Instant::now());
        if self.create_view(id) && url != BLANK {
            if let Some(v) = self.views.get(&id) {
                v.load(url);
            }
        }
        self.after_open(id, foreground);
        id
    }

    fn after_open(&mut self, id: TabId, foreground: bool) {
        self.session_dirty = true;
        if foreground || self.tabs.active_id().is_none() {
            self.select_tab(id);
        } else {
            self.push_state();
        }
    }

    /// 保存してあったタブを、読み込まずに並べる (選んだときに読み込む)。
    pub fn restore(&mut self, saved: &SessionWindow) {
        let ids: Vec<TabId> = saved
            .tabs
            .iter()
            .map(|t| {
                let id = self.tabs.add(&t.url, None, Instant::now());
                if let Some(tab) = self.tabs.get_mut(id) {
                    tab.title = t.title.clone();
                    tab.suspended = true;
                    tab.loading = false;
                }
                id
            })
            .collect();
        if let Some(id) = ids.get(saved.active).or(ids.first()) {
            self.select_tab(*id);
        }
    }

    /// 次回起動時に戻すためのタブ一覧。前回の取得から変化がなければ None。
    pub fn take_session_change(&mut self) -> bool {
        std::mem::take(&mut self.session_dirty) && !self.ctx.private
    }

    pub fn session(&self) -> SessionWindow {
        let tabs: Vec<_> = self.tabs.iter().filter(|t| t.url != BLANK).collect();
        SessionWindow {
            active: tabs.iter().position(|t| Some(t.id) == self.tabs.active_id()).unwrap_or(0),
            tabs: tabs.iter().map(|t| SessionTab { url: t.url.clone(), title: t.title.clone() }).collect(),
        }
    }

    fn create_view(&mut self, id: TabId) -> bool {
        match ContentView::new(&self.ctx, id, self.rects().1, None) {
            Ok(view) => {
                self.adopt(id, view);
                true
            }
            Err(e) => {
                eprintln!("[glide] WebView 作成失敗 tab={id}: {e}");
                if let Some(t) = self.tabs.get_mut(id) {
                    t.suspended = true;
                    t.loading = false;
                }
                false
            }
        }
    }

    fn adopt(&mut self, id: TabId, view: ContentView) {
        let _ = view.set_bounds(self.rects().1);
        view.place_below(&self.ui);
        if let Some(t) = self.tabs.get(id) {
            let _ = view.zoom(t.zoom);
        }
        self.views.insert(id, view);
    }

    pub fn select_tab(&mut self, id: TabId) {
        let changed = self.tabs.active_id() != Some(id);
        if !self.tabs.select(id, Instant::now()) {
            return;
        }
        self.wake(id);
        for (tid, view) in &self.views {
            if *tid != id {
                let _ = view.set_visible(false);
            }
        }
        if changed {
            self.find = None;
            self.session_dirty = true;
        }
        self.push_state();
        if self.shows_ui_page() {
            if self.tabs.get(id).is_some_and(|t| t.error.is_none()) {
                self.send_new_tab();
            }
        } else if let Some(view) = self.views.get(&id) {
            let _ = view.focus();
        }
    }

    /// 休止中のタブなら WebView を作り直す。
    fn wake(&mut self, id: TabId) {
        let Some(url) = self.tabs.get(id).filter(|t| t.suspended).map(|t| t.url.clone()) else { return };
        if !self.create_view(id) {
            return;
        }
        if let Some(tab) = self.tabs.get_mut(id) {
            tab.suspended = false;
            tab.loading = url != BLANK;
        }
        if let Some(view) = self.views.get(&id) {
            match self.states.remove(&id) {
                Some(state) => view.restore(&state),
                None if url != BLANK => view.load(&url),
                None => {}
            }
        }
    }

    pub fn close_tab(&mut self, id: TabId) -> Flow {
        if self.tabs.get(id).is_none() {
            return Flow::Continue;
        }
        self.session_dirty = true;
        // drop で NSView から外れ、WebContent プロセスも解放される
        self.views.remove(&id);
        self.states.remove(&id);
        let next = self.tabs.close(id);
        if self.tabs.len() == 0 {
            return Flow::CloseWindow;
        }
        match next {
            Some(n) if Some(n) != self.tabs.active_id() => self.select_tab(n),
            _ => self.push_state(),
        }
        Flow::Continue
    }

    /// しばらく使われていないタブを調べる。再生中でなければ `TabEvent::Idle` が返ってくる。
    pub fn check_idle_tabs(&self) {
        for id in self.tabs.suspend_candidates(smoke::now()) {
            if let Some(view) = self.views.get(&id) {
                view.check_idle(&self.ctx, id);
            }
        }
    }

    fn suspend(&mut self, id: TabId) {
        // 確認の間に選ばれた・使われた場合は休止しない
        if !self.tabs.suspend_candidates(smoke::now()).contains(&id) {
            return;
        }
        if let Some(state) = self.views.remove(&id).and_then(|v| v.interaction_state()) {
            self.states.insert(id, state);
        }
        if let Some(t) = self.tabs.get_mut(id) {
            t.suspended = true;
            t.loading = false;
        }
        self.push_state();
    }

    fn active_view(&self) -> Option<&ContentView> {
        self.tabs.active_id().and_then(|id| self.views.get(&id))
    }

    fn navigate(&mut self, id: TabId, input: &str) {
        let engine = self.ctx.store.setting("search_engine").unwrap_or_default();
        let url = url_input::resolve(input, url_input::search_url(&engine));
        self.load(id, &url);
    }

    fn load(&mut self, id: TabId, url: &str) {
        self.wake(id);
        if let (Some(view), Some(tab)) = (self.views.get(&id), self.tabs.get_mut(id)) {
            tab.error = None;
            if url != BLANK {
                tab.url = url.to_string();
                tab.loading = true;
                view.load(url);
            }
        }
        self.push_state();
    }

    fn back(&mut self, id: TabId) {
        // エラー画面からの「戻る」は、直前に表示していたページに戻すだけでよい
        let had_error = self.tabs.get_mut(id).and_then(|t| t.error.take()).is_some();
        if had_error && self.views.get(&id).is_some_and(|v| !v.snapshot().url.is_empty()) {
            self.sync(id);
            return;
        }
        self.with_view(id, |v| {
            let _ = v.go_back();
        });
    }

    fn reload(&mut self, id: TabId) {
        match self.tabs.get(id).and_then(|t| t.error.as_ref()).map(|e| e.url.clone()) {
            Some(url) => self.load(id, &url),
            None => self.with_view(id, |v| {
                let _ = v.reload();
            }),
        }
    }

    /// 進む・再読込など。休止中なら起こしてから (起こすと読み込み直すので操作は不要)。
    fn with_view(&mut self, id: TabId, f: impl FnOnce(&ContentView)) {
        let was_suspended = self.tabs.get(id).is_some_and(|t| t.suspended);
        self.wake(id);
        if !was_suspended {
            if let Some(view) = self.views.get(&id) {
                f(view);
            }
        }
        self.push_state();
    }

    fn new_tab(&mut self) {
        let after = self.tabs.active_id();
        self.open_tab(BLANK, after, true);
        self.focus_address();
    }

    pub fn open_first_tab(&mut self) {
        self.open_tab(BLANK, None, true);
        self.focus_address();
    }

    fn zoom(&mut self, id: TabId, step: i32) {
        let Some(tab) = self.tabs.get_mut(id) else { return };
        tab.zoom = match step {
            0 => 1.0,
            1 => ZOOM_STEPS.iter().copied().find(|z| *z > tab.zoom + 0.001).unwrap_or(tab.zoom),
            _ => ZOOM_STEPS.iter().rev().copied().find(|z| *z < tab.zoom - 0.001).unwrap_or(tab.zoom),
        };
        if let Some(v) = self.views.get(&id) {
            let _ = v.zoom(tab.zoom);
        }
        self.push_state();
    }

    // ---------- UI への送信 ----------

    fn call_ui(&self, method: &'static str, data: &impl Serialize) {
        let _ = self.ui.evaluate_script(&ipc::call_script(method, data));
    }

    fn focus_address(&self) {
        let _ = self.ui.focus();
        self.call_ui("focusAddress", &());
    }

    fn security_of(&self, url: &str, all_secure: bool) -> Security {
        if url.starts_with("https://") {
            let exception = security::host_port(url).is_some_and(|h| self.ctx.cert_exceptions.borrow().contains_key(&h));
            match (exception, all_secure) {
                (true, _) => Security::CertificateException,
                (_, true) => Security::Secure,
                _ => Security::Mixed,
            }
        } else if url.starts_with("http://") {
            Security::Insecure
        } else {
            Security::None
        }
    }

    pub fn push_state(&self) {
        let active = self.tabs.active_id().and_then(|id| self.tabs.get(id));
        let (mut back, forward) = self.active_view().map(|v| v.can_go()).unwrap_or((false, false));
        if active.is_some_and(|t| t.error.is_some()) {
            back |= self.active_view().is_some_and(|v| v.url().is_ok_and(|u| !u.is_empty()));
        }
        let state = UiState {
            tabs: self
                .tabs
                .iter()
                .map(|t| TabView {
                    id: t.id,
                    title: t.display_title(),
                    url: &t.url,
                    loading: t.loading,
                    progress: t.progress,
                    suspended: t.suspended,
                    favicon: t.favicon.as_deref(),
                    error: t.error.as_ref(),
                    zoom: (t.zoom * 100.0).round() as u32,
                })
                .collect(),
            active: active.map(|t| t.id),
            can_go_back: back,
            can_go_forward: forward,
            bookmarked: active.is_some_and(|t| ok(self.ctx.store.is_bookmarked(&t.url))),
            private: self.ctx.private,
            fullscreen: self.ctx.window.fullscreen().is_some(),
            security: active
                .filter(|t| t.error.is_none())
                .map_or(Security::None, |t| self.security_of(&t.url, t.secure || t.loading)),
        };
        if smoke::enabled() {
            println!("[state] {}", serde_json::to_string(&state).unwrap_or_default());
        }
        self.call_ui("setState", &state);
        self.ctx.window.set_title(active.map_or("Glide", |t| t.display_title()));
        self.layout();
    }

    fn send_new_tab(&self) {
        #[derive(Serialize)]
        struct Data {
            bookmarks: Vec<storage::Bookmark>,
            top: Vec<storage::Page>,
        }
        let s = &self.ctx.store;
        self.call_ui(
            "setNewTab",
            &Data {
                bookmarks: ok(s.bookmarks()).into_iter().take(12).collect(),
                // プライベートウィンドウには普段の閲覧履歴を出さない
                top: if self.ctx.private { Vec::new() } else { ok(s.top_sites(8)) },
            },
        );
    }

    fn send_history(&self, query: &str) {
        self.call_ui("setHistory", &ok(self.ctx.store.history(query, 200)));
    }

    fn send_bookmarks(&self) {
        self.call_ui("setBookmarks", &ok(self.ctx.store.bookmarks()));
    }

    fn send_settings(&self) {
        #[derive(Serialize)]
        struct Data {
            engines: Vec<(&'static str, &'static str)>,
            engine: String,
            restore_session: bool,
            permissions: Vec<storage::Permission>,
        }
        let s = &self.ctx.store;
        self.call_ui(
            "setSettings",
            &Data {
                engines: url_input::ENGINES.iter().map(|e| (e.0, e.1)).collect(),
                engine: s.setting("search_engine").unwrap_or_else(|| url_input::ENGINES[0].0.into()),
                restore_session: s.restore_session_enabled(),
                permissions: ok(s.permissions()),
            },
        );
    }

    /// ダウンロードの進捗を UI に送る。進行中のものがあれば true。
    pub fn send_downloads(&self) -> bool {
        let active = self.ctx.downloads.refresh();
        self.call_ui("setDownloads", &self.ctx.downloads.list.borrow().items);
        active
    }

    // ---------- イベント ----------

    pub fn handle(&mut self, event: UserEvent) -> Flow {
        match event {
            UserEvent::Ui(cmd) => return self.handle_ui(cmd),
            UserEvent::Menu(id) => return self.handle_menu(&id),
            UserEvent::Tab(id, e) => return self.handle_tab(id, e),
            UserEvent::FindResult(found) => self.call_ui("setFindResult", &found),
            UserEvent::DataCleared => self.call_ui("dataCleared", &()),
            UserEvent::Smoke(probe) => self.probe(probe),
        }
        Flow::Continue
    }

    fn probe(&self, probe: smoke::Probe) {
        match probe {
            smoke::Probe::UiJs(js) => {
                let _ = self.ui.evaluate_script_with_callback(&js, |r| println!("[uijs] {r}"));
            }
            smoke::Probe::Click { x, y, cmd } => mac::click(&self.ctx.window, x, y, cmd),
            smoke::Probe::Idle => self.check_idle_tabs(),
            smoke::Probe::Js(js) => {
                if let Some(v) = self.active_view() {
                    v.eval(&js, |r| println!("[js] {}", r.unwrap_or_else(|| "null".into())));
                }
            }
            smoke::Probe::Pid => {
                if let Some(v) = self.active_view() {
                    println!("[pid] {}", v.process_id());
                }
            }
        }
    }

    /// WebView の状態をタブに写す。
    fn sync(&mut self, id: TabId) {
        let (Some(view), Some(tab)) = (self.views.get(&id), self.tabs.get_mut(id)) else { return };
        let s = view.snapshot();
        tab.loading = s.loading;
        tab.progress = s.progress;
        tab.secure = s.secure;
        // エラー表示中は、失敗した URL をアドレスバーに残す
        if tab.error.is_none() && !s.url.is_empty() {
            let url_changed = tab.url != s.url;
            if url_changed {
                tab.url = s.url;
                self.session_dirty = true;
            }
            if tab.title != s.title && (!s.title.is_empty() || url_changed) {
                tab.title = s.title;
                self.session_dirty = true;
                if !self.ctx.private && !tab.title.is_empty() {
                    ok(self.ctx.store.update_title(&tab.url, &tab.title));
                }
            }
        }
        self.push_state();
    }

    fn handle_tab(&mut self, id: TabId, event: TabEvent) -> Flow {
        // ダウンロードは元のタブを閉じた後も続く
        if let TabEvent::DownloadsChanged { started } = event {
            self.send_downloads();
            if started {
                self.call_ui("downloadStarted", &());
            }
            return Flow::Continue;
        }
        if self.tabs.get(id).is_none() {
            if let TabEvent::Popup { id, .. } = event {
                self.ctx.popups.borrow_mut().remove(&id);
            }
            return Flow::Continue;
        }
        match event {
            TabEvent::Changed => self.sync(id),
            TabEvent::Started => {
                if let Some(t) = self.tabs.get_mut(id) {
                    t.error = None;
                }
                self.sync(id);
            }
            TabEvent::Committed => {
                if let Some(t) = self.tabs.get_mut(id) {
                    t.favicon = None;
                    t.popup = false;
                }
                self.sync(id);
            }
            TabEvent::Finished => {
                self.sync(id);
                let (Some(view), Some(tab)) = (self.views.get(&id), self.tabs.get(id)) else {
                    return Flow::Continue;
                };
                if tab.url.starts_with("http") {
                    view.fetch_favicon(&self.ctx, id);
                    if !self.ctx.private {
                        ok(self.ctx.store.record_visit(&tab.url, &tab.title, storage::now()));
                    }
                }
            }
            TabEvent::Failed { url, certificate, detail } => {
                if let Some(t) = self.tabs.get_mut(id) {
                    let url = if url.is_empty() { t.url.clone() } else { url };
                    t.url = url.clone();
                    t.favicon = None;
                    let kind = if certificate { ErrorKind::Certificate } else { ErrorKind::Network };
                    t.error = Some(PageError { kind, url, detail });
                }
                self.sync(id);
            }
            TabEvent::Crashed => {
                let Some(t) = self.tabs.get_mut(id) else { return Flow::Continue };
                let again = t.last_crash.is_some_and(|c| c.elapsed() < Duration::from_secs(30));
                t.last_crash = Some(Instant::now());
                if again {
                    // 繰り返し落ちるページを無限に読み込み直さない
                    t.error = Some(PageError { kind: ErrorKind::Crash, url: t.url.clone(), detail: String::new() });
                    self.push_state();
                } else if let Some(v) = self.views.get(&id) {
                    let _ = v.reload();
                }
            }
            TabEvent::CloseRequested => return self.close_tab(id),
            TabEvent::OpenTab { url } => {
                self.open_tab(&url, Some(id), false);
            }
            TabEvent::Popup { id: new, background } => {
                let view = self.ctx.popups.borrow_mut().remove(&new);
                if let Some(view) = view {
                    self.tabs.add_with_id(new, BLANK, Some(id), Instant::now());
                    if let Some(t) = self.tabs.get_mut(new) {
                        t.popup = true;
                        t.loading = true;
                    }
                    self.adopt(new, view);
                    self.after_open(new, !background);
                    self.sync(new);
                }
            }
            TabEvent::Favicon(url) => {
                if let Some(t) = self.tabs.get_mut(id) {
                    t.favicon = url;
                }
                self.push_state();
            }
            TabEvent::BecameDownload => {
                // ダウンロードのためだけに開いた空のタブは残さない
                if self.tabs.get(id).is_some_and(|t| t.popup) && self.tabs.len() > 1 {
                    return self.close_tab(id);
                }
                self.sync(id);
            }
            TabEvent::Idle => self.suspend(id),
            TabEvent::DownloadsChanged { .. } => {}
        }
        Flow::Continue
    }

    fn handle_ui(&mut self, cmd: UiCommand) -> Flow {
        // tab_id を持つ命令は、存在するタブ宛てのものだけ実行する
        if cmd.target().is_some_and(|id| self.tabs.get(id).is_none()) {
            eprintln!("[glide] 存在しないタブへの命令を破棄しました");
            return Flow::Continue;
        }
        let store = self.ctx.store.clone();
        match cmd {
            UiCommand::Ready {} => {
                self.push_state();
                self.send_new_tab();
                self.send_downloads();
                if self.shows_ui_page() {
                    self.focus_address();
                }
            }
            UiCommand::Navigate { tab_id, input } => self.navigate(tab_id, &input),
            UiCommand::Back { tab_id } => self.back(tab_id),
            UiCommand::Forward { tab_id } => self.with_view(tab_id, |v| {
                let _ = v.go_forward();
            }),
            UiCommand::Reload { tab_id } => self.reload(tab_id),
            UiCommand::Stop { tab_id } => {
                if let Some(v) = self.views.get(&tab_id) {
                    v.stop();
                }
                self.sync(tab_id);
            }
            UiCommand::NewTab {} => self.new_tab(),
            UiCommand::CloseTab { tab_id } => return self.close_tab(tab_id),
            UiCommand::SelectTab { tab_id } => self.select_tab(tab_id),
            UiCommand::NewWindow {} => return Flow::OpenWindow { private: false },
            UiCommand::NewPrivateWindow {} => return Flow::OpenWindow { private: true },
            UiCommand::FocusContent {} => {
                if let Some(v) = self.active_view().filter(|_| !self.shows_ui_page()) {
                    let _ = v.focus();
                }
            }
            UiCommand::DragWindow {} => {
                let _ = self.ctx.window.drag_window();
            }
            UiCommand::ToggleMaximize {} => self.ctx.window.set_maximized(!self.ctx.window.is_maximized()),
            UiCommand::SetOverlay { open } => {
                self.overlay = open;
                self.layout();
            }
            UiCommand::Suggest { query } => {
                let q = query.trim();
                // プライベートウィンドウでは普段の履歴を候補に出さない
                let list = if q.is_empty() || self.ctx.private { Vec::new() } else { ok(store.suggest(q, 6)) };
                self.call_ui("setSuggestions", &(query, list));
            }
            UiCommand::GetHistory { query } => self.send_history(&query),
            UiCommand::DeleteHistory { url } => ok(store.delete_history(&url)),
            UiCommand::GetBookmarks {} => self.send_bookmarks(),
            UiCommand::ToggleBookmark { tab_id } => self.toggle_bookmark(tab_id),
            UiCommand::RemoveBookmark { id } => {
                ok(store.remove_bookmark(id));
                self.send_bookmarks();
                self.send_new_tab();
                self.push_state();
            }
            UiCommand::GetSettings {} => self.send_settings(),
            UiCommand::SetSearchEngine { engine } => {
                if url_input::ENGINES.iter().any(|e| e.0 == engine) {
                    ok(store.set_setting("search_engine", &engine));
                }
            }
            UiCommand::SetRestoreSession { enabled } => {
                ok(store.set_setting("restore_session", if enabled { "1" } else { "0" }));
                self.session_dirty = true;
            }
            UiCommand::RemovePermission { id } => {
                ok(store.remove_permission(id));
                self.send_settings();
            }
            UiCommand::ClearData { history, cookies, cache, range } => {
                let since = range.since(storage::now());
                if history {
                    ok(store.clear_history(since));
                }
                let ctx = self.ctx.clone();
                let data_store = self.ctx.data_store.as_ref();
                mac::clear_site_data(data_store, cookies, cache, since, move || {
                    let _ = ctx
                        .proxy
                        .send_event(AppEvent { window: Some(ctx.window_id()), event: UserEvent::DataCleared });
                });
            }
            UiCommand::Find { text, backwards } => self.run_find(Some(text), backwards),
            UiCommand::CloseFind {} => {
                self.find = None;
                self.layout();
                if let Some(v) = self.active_view() {
                    let _ = v.focus();
                }
            }
            UiCommand::ResetZoom { tab_id } => self.zoom(tab_id, 0),
            UiCommand::CancelDownload { id } => {
                self.ctx.downloads.cancel(id);
                self.send_downloads();
            }
            UiCommand::RevealDownload { id } => {
                let path = self.ctx.downloads.list.borrow().get(id).map(|d| d.path.clone());
                if let Some(p) = path.filter(|p| p.exists()) {
                    mac::reveal_in_finder(&p);
                }
            }
            UiCommand::ClearDownloads {} => {
                self.ctx.downloads.list.borrow_mut().clear_finished();
                self.send_downloads();
            }
            UiCommand::ProceedInsecure { tab_id } => {
                // 証明書エラーを表示しているタブの、その接続先だけを許可する
                let url = self
                    .tabs
                    .get(tab_id)
                    .and_then(|t| t.error.as_ref())
                    .filter(|e| e.kind == ErrorKind::Certificate)
                    .map(|e| e.url.clone());
                if let Some(url) = url {
                    if security::host_port(&url).is_some_and(|h| self.ctx.allow_certificate(&h)) {
                        self.load(tab_id, &url);
                    }
                }
            }
        }
        Flow::Continue
    }

    fn toggle_bookmark(&mut self, id: TabId) {
        if let Some(t) = self.tabs.get(id).filter(|t| t.url.starts_with("http")) {
            ok(self.ctx.store.toggle_bookmark(&t.url, t.display_title()));
            self.push_state();
        }
    }

    fn run_find(&mut self, text: Option<String>, backwards: bool) {
        if let Some(t) = text {
            self.find = Some(t);
        }
        let Some(text) = self.find.clone().filter(|t| !t.is_empty()) else { return };
        if let Some(v) = self.active_view() {
            let ctx = self.ctx.clone();
            v.find(&text, backwards, move |found| {
                let _ = ctx
                    .proxy
                    .send_event(AppEvent { window: Some(ctx.window_id()), event: UserEvent::FindResult(found) });
            });
        }
    }

    fn show_panel(&self, name: &str) {
        let _ = self.ui.focus();
        self.call_ui("openPanel", &name);
    }

    fn handle_menu(&mut self, id: &str) -> Flow {
        match id {
            menu_id::NEW_TAB => self.new_tab(),
            menu_id::NEW_WINDOW => return Flow::OpenWindow { private: false },
            menu_id::NEW_PRIVATE => return Flow::OpenWindow { private: true },
            menu_id::FOCUS_ADDRESS => self.focus_address(),
            menu_id::SHOW_HISTORY => self.show_panel("history"),
            menu_id::SHOW_BOOKMARKS => self.show_panel("bookmarks"),
            menu_id::SHOW_DOWNLOADS => self.show_panel("downloads"),
            menu_id::SHOW_SETTINGS => self.show_panel("settings"),
            menu_id::FIND if !self.shows_ui_page() => {
                self.find.get_or_insert_default();
                self.layout();
                let _ = self.ui.focus();
                self.call_ui("openFind", &());
            }
            menu_id::FIND_NEXT => self.run_find(None, false),
            menu_id::FIND_PREV => self.run_find(None, true),
            menu_id::NEXT_TAB | menu_id::PREV_TAB => {
                let delta = if id == menu_id::NEXT_TAB { 1 } else { -1 };
                if let Some(n) = self.tabs.neighbor(delta) {
                    self.select_tab(n);
                }
            }
            _ => {
                if let Some(active) = self.tabs.active_id() {
                    return self.handle_tab_menu(id, active);
                }
            }
        }
        Flow::Continue
    }

    /// アクティブなタブに対するメニュー操作。
    fn handle_tab_menu(&mut self, id: &str, active: TabId) -> Flow {
        match id {
            menu_id::CLOSE_TAB => return self.close_tab(active),
            menu_id::RELOAD => self.reload(active),
            menu_id::STOP => return self.handle_ui(UiCommand::Stop { tab_id: active }),
            menu_id::BACK => self.back(active),
            menu_id::FORWARD => self.with_view(active, |v| {
                let _ = v.go_forward();
            }),
            menu_id::ZOOM_IN => self.zoom(active, 1),
            menu_id::ZOOM_OUT => self.zoom(active, -1),
            menu_id::ZOOM_RESET => self.zoom(active, 0),
            menu_id::TOGGLE_BOOKMARK => self.toggle_bookmark(active),
            menu_id::PRINT if !self.shows_ui_page() => {
                if let Some(v) = self.active_view() {
                    let _ = v.print();
                }
            }
            other => {
                let n = other.strip_prefix(menu_id::TAB_PREFIX).and_then(|n| n.parse::<usize>().ok());
                if let Some(n) = n.filter(|n| (1..=9).contains(n)) {
                    let index = if n == 9 { usize::MAX } else { n - 1 };
                    if let Some(tid) = self.tabs.id_at(index) {
                        self.select_tab(tid);
                    }
                }
            }
        }
        Flow::Continue
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        // 続行中のダウンロードがウィンドウを参照し続けることがあるので、先に画面から消す
        self.ctx.window.set_visible(false);
    }
}

// ---------- UI WebView ----------

fn build_ui_view(window: &Window, proxy: &EventLoopProxy<AppEvent>, private: bool) -> wry::Result<WebView> {
    let size: LogicalSize<f64> = window.inner_size().to_logical(window.scale_factor());
    let (p, id) = (proxy.clone(), window.id());
    WebViewBuilder::new()
        .with_bounds(Rect {
            position: LogicalPosition::new(0.0, 0.0).into(),
            size: LogicalSize::new(size.width, CHROME_HEIGHT).into(),
        })
        .with_transparent(true)
        // favicon の取得で Cookie やキャッシュを残さない
        .with_incognito(private)
        .with_custom_protocol("glide".into(), |_id, req| serve_ui(&req))
        .with_url(format!("{UI_ORIGIN}index.html"))
        .with_ipc_handler(move |req: Request<String>| {
            let origin = req.uri().to_string();
            match ipc::parse(&origin, req.body()) {
                Ok(cmd) => {
                    let _ = p.send_event(AppEvent { window: Some(id), event: UserEvent::Ui(cmd) });
                }
                Err(e) => eprintln!("[glide] IPC 拒否 ({e:?})"),
            }
        })
        // UI WebView は自分のページ以外に遷移させない
        .with_navigation_handler(|url| url.starts_with(UI_ORIGIN))
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_permission_handler(|_| wry::PermissionResponse::Deny)
        .with_download_started_handler(|_, _| false)
        .with_accept_first_mouse(true)
        .with_devtools(cfg!(debug_assertions))
        .build_as_child(window)
}

// ---------- UI の配信 (glide://localhost/...) ----------

const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' https: http: data:; \
                   base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

fn serve_ui(req: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let (body, mime): (&'static [u8], &str) = match req.uri().path() {
        "/" | "/index.html" => (include_bytes!("../ui/index.html"), "text/html; charset=utf-8"),
        "/style.css" => (include_bytes!("../ui/style.css"), "text/css; charset=utf-8"),
        "/app.js" => (include_bytes!("../ui/app.js"), "text/javascript; charset=utf-8"),
        _ => {
            return Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Cow::Borrowed(&b"not found"[..]))
                .expect("static response");
        }
    };
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_SECURITY_POLICY, CSP)
        .header(header::REFERRER_POLICY, "no-referrer")
        .body(Cow::Borrowed(body))
        .expect("static response")
}
