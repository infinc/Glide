mod browser;
mod downloads;
mod ipc;
mod menu;
mod platform;
mod security;
mod smoke;
mod storage;
mod tabs;
mod url_input;

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::platform::macos::WindowBuilderExtMacOS;
use tao::window::{WindowBuilder, WindowId};

use browser::{AppEvent, Browser, Flow, UserEvent};
use platform::macos::content::Downloads;
use storage::Storage;

/// 休止候補タブを調べる間隔
const IDLE_CHECK: Duration = Duration::from_secs(60);
/// ダウンロードの進捗を更新する間隔
const DOWNLOAD_TICK: Duration = Duration::from_millis(300);

struct App {
    windows: HashMap<WindowId, Browser>,
    focused: Option<WindowId>,
    proxy: EventLoopProxy<AppEvent>,
    store: Rc<Storage>,
    downloads: Rc<Downloads>,
}

impl App {
    fn open_window(&mut self, target: &EventLoopWindowTarget<AppEvent>, private: bool) -> Option<&mut Browser> {
        let offset = 28.0 * (self.windows.len() % 8) as f64;
        let mut builder = WindowBuilder::new()
            .with_title("Glide")
            .with_inner_size(LogicalSize::new(1280.0, 820.0))
            .with_min_inner_size(LogicalSize::new(560.0, 400.0))
            .with_titlebar_transparent(true)
            .with_title_hidden(true)
            .with_fullsize_content_view(true)
            .with_traffic_light_inset(LogicalPosition::new(16.0, 19.0));
        if !self.windows.is_empty() {
            builder = builder.with_position(LogicalPosition::new(120.0 + offset, 80.0 + offset));
        }
        let window = match builder.build(target) {
            Ok(w) => w,
            Err(e) => {
                eprintln!("[glide] ウィンドウ作成に失敗: {e}");
                return None;
            }
        };
        let id = window.id();
        // プライベートウィンドウのダウンロードは、ほかのウィンドウの一覧に出さない
        let downloads = if private { Rc::default() } else { self.downloads.clone() };
        match Browser::new(window, self.proxy.clone(), self.store.clone(), downloads, private) {
            Ok(b) => {
                self.focused = Some(id);
                Some(self.windows.entry(id).or_insert(b))
            }
            Err(e) => {
                eprintln!("[glide] UI の作成に失敗: {e}");
                None
            }
        }
    }

    /// 前回のウィンドウを戻す。無ければ新しいウィンドウを開く。
    fn start(&mut self, target: &EventLoopWindowTarget<AppEvent>) {
        let saved = if self.store.restore_session_enabled() { self.store.session() } else { Vec::new() };
        for w in saved.iter().filter(|w| !w.tabs.is_empty()) {
            if let Some(b) = self.open_window(target, false) {
                b.restore(w);
            }
        }
        if self.windows.is_empty() {
            if let Some(b) = self.open_window(target, false) {
                b.open_first_tab();
            }
        }
    }

    fn dispatch(&mut self, target: &EventLoopWindowTarget<AppEvent>, e: AppEvent) {
        let id = e.window.or(self.focused).filter(|i| self.windows.contains_key(i));
        let Some(id) = id.or_else(|| if e.window.is_none() { self.windows.keys().next().copied() } else { None }) else {
            return;
        };
        let Some(browser) = self.windows.get_mut(&id) else { return };
        match browser.handle(e.event) {
            Flow::Continue => {}
            Flow::CloseWindow => self.close_window(id),
            Flow::OpenWindow { private } => {
                if let Some(b) = self.open_window(target, private) {
                    b.open_first_tab();
                }
            }
        }
    }

    fn close_window(&mut self, id: WindowId) {
        // 最後のウィンドウを閉じたときは、次回戻せるように直前の保存内容を残す
        let last_normal = self.windows.values().filter(|b| !b.is_private()).count() == 1
            && self.windows.get(&id).is_some_and(|b| !b.is_private());
        let closed = self.windows.remove(&id);
        if !last_normal && closed.is_some_and(|b| !b.is_private()) {
            self.save_session();
        }
        if self.focused == Some(id) {
            self.focused = None;
        }
    }

    fn save_session(&self) {
        let windows: Vec<_> =
            self.windows.values().filter(|b| !b.is_private()).map(|b| b.session()).filter(|s| !s.tabs.is_empty()).collect();
        storage::ok(self.store.save_session(&windows));
    }

    fn save_session_if_changed(&mut self) {
        let changed = self.windows.values_mut().fold(false, |c, b| b.take_session_change() | c);
        if changed {
            self.save_session();
        }
    }
}

/// `~/Library/Application Support/Glide` に保存する。開けなければメモリ上だけで動かす。
fn open_storage() -> Storage {
    let dir = smoke::data_dir().unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Library/Application Support/Glide")
    });
    let open = || -> Result<Storage, Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&dir)?;
        // 閲覧履歴なので、ほかのユーザーから読めないようにする
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let file = dir.join("glide.sqlite3");
        let store = Storage::open(&file)?;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
        Ok(store)
    };
    open().unwrap_or_else(|e| {
        eprintln!("[glide] データを開けないため、今回は保存されません: {e}");
        Storage::in_memory().expect("メモリ上の DB を作れません")
    })
}

fn main() {
    let event_loop = EventLoopBuilder::<AppEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let menu = menu::build().expect("メニュー作成に失敗");
    let menu_proxy = proxy.clone();
    muda::MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: muda::MenuEvent| {
        let _ = menu_proxy.send_event(AppEvent { window: None, event: UserEvent::Menu(e.id().0.clone()) });
    })));
    if smoke::enabled() {
        smoke::spawn(proxy.clone());
    }

    let mut app = App {
        windows: HashMap::new(),
        focused: None,
        proxy,
        store: Rc::new(open_storage()),
        downloads: Rc::default(),
    };
    let mut next_idle = Instant::now() + IDLE_CHECK;
    let mut next_tick: Option<Instant> = None;

    event_loop.run(move |event, target, control_flow| {
        match event {
            Event::NewEvents(StartCause::Init) => {
                menu.init_for_nsapp();
                app.start(target);
            }
            Event::WindowEvent { event, window_id, .. } => match event {
                WindowEvent::CloseRequested => app.close_window(window_id),
                WindowEvent::Focused(true) => app.focused = Some(window_id),
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                    if let Some(b) = app.windows.get(&window_id) {
                        b.push_state();
                    }
                }
                _ => {}
            },
            Event::UserEvent(e) => {
                let download = matches!(e.event, UserEvent::Tab(_, browser::TabEvent::DownloadsChanged { started: true }));
                app.dispatch(target, e);
                if download {
                    next_tick = Some(Instant::now() + DOWNLOAD_TICK);
                }
            }
            _ => {}
        }
        app.save_session_if_changed();

        let now = Instant::now();
        if now >= next_idle {
            app.windows.values().for_each(|b| b.check_idle_tabs());
            next_idle = now + IDLE_CHECK;
        }
        if next_tick.is_some_and(|t| now >= t) {
            let active = app.windows.values().fold(false, |a, b| b.send_downloads() | a);
            next_tick = active.then(|| now + DOWNLOAD_TICK);
        }
        *control_flow = if app.windows.is_empty() {
            ControlFlow::Exit
        } else {
            ControlFlow::WaitUntil(next_tick.map_or(next_idle, |t| t.min(next_idle)))
        };
    });
}
