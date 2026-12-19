//! Web ページを表示するビュー。生成は wry に任せ、デリゲートは Glide 独自のものに差し替える。

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Deref;
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{msg_send, sel, ClassType, MainThreadMarker};
use objc2_app_kit::{NSEvent, NSMenu, NSUserInterfaceItemIdentification, NSWindow};
use objc2_foundation::{
    ns_string, NSBundle, NSError, NSKeyValueObservingOptions, NSObjectNSKeyValueObserverRegistration, NSString,
    NSURLRequest, NSURL,
};
use objc2_web_kit::{
    WKDownload, WKFindConfiguration, WKFindResult, WKMediaCaptureState, WKMediaPlaybackState, WKWebView,
    WKWebViewConfiguration,
};
use tao::event_loop::EventLoopProxy;
use tao::window::{Window, WindowId};
use wry::{Rect, WebView, WebViewBuilder, WebViewBuilderExtMacos, WebViewExtMacOS};

use super::delegate::{DownloadDelegate, TabDelegate, OBSERVED};
use super::DataStore;
use crate::browser::{AppEvent, TabEvent, UserEvent};
use crate::downloads;
use crate::storage::Storage;
use crate::tabs::TabId;

/// 1 ウィンドウ内の全タブとデリゲートが共有するもの。
pub struct Ctx {
    pub window: Rc<Window>,
    pub proxy: EventLoopProxy<AppEvent>,
    pub store: Rc<Storage>,
    pub private: bool,
    /// プライベートウィンドウ専用の保存先。通常は None (= 既定の永続ストア)
    pub data_store: Option<DataStore>,
    pub downloads: Rc<Downloads>,
    /// ページが開いたポップアップ。WebKit へ同期で返した後、ブラウザ側がタブにする
    pub popups: RefCell<HashMap<TabId, ContentView>>,
    /// 直近に見た証明書と、ユーザーが許可した例外 (`host:port` → DER)。終了すると消える
    pub seen_certs: RefCell<HashMap<String, Vec<u8>>>,
    pub cert_exceptions: RefCell<HashMap<String, Vec<u8>>>,
    /// プライベートウィンドウのサイト権限 (保存しない)
    pub session_permissions: RefCell<HashMap<(String, &'static str), bool>>,
}

impl Ctx {
    pub fn window_id(&self) -> WindowId {
        self.window.id()
    }

    pub fn emit(&self, tab: TabId, event: TabEvent) {
        let _ = self.proxy.send_event(AppEvent { window: Some(self.window_id()), event: UserEvent::Tab(tab, event) });
    }

    pub fn ns_window(&self) -> Option<Retained<NSWindow>> {
        super::ns_window(&self.window)
    }

    pub fn permission(&self, origin: &str, kind: &'static str) -> Option<bool> {
        if self.private {
            self.session_permissions.borrow().get(&(origin.to_string(), kind)).copied()
        } else {
            self.store.permission(origin, kind)
        }
    }

    pub fn remember_permission(&self, origin: &str, kind: &'static str, allow: bool) {
        if self.private {
            self.session_permissions.borrow_mut().insert((origin.to_string(), kind), allow);
        } else {
            crate::storage::ok(self.store.set_permission(origin, kind, allow));
        }
    }

    /// 最後に失敗した証明書を、このアプリの実行中だけ許可する。
    pub fn allow_certificate(&self, host_port: &str) -> bool {
        let Some(cert) = self.seen_certs.borrow().get(host_port).cloned() else { return false };
        self.cert_exceptions.borrow_mut().insert(host_port.to_string(), cert);
        true
    }
}

type Running = (Retained<WKDownload>, Retained<DownloadDelegate>);

/// ダウンロード一覧と、進行中の WebKit オブジェクト。元のタブを閉じても続く。
#[derive(Default)]
pub struct Downloads {
    pub list: RefCell<downloads::List>,
    pub(super) running: RefCell<HashMap<u64, Running>>,
    /// 保存先が決まる前のもの (キーは WKDownload のアドレス)
    pub(super) pending: RefCell<HashMap<usize, Running>>,
}

impl Downloads {
    pub fn cancel(&self, id: u64) {
        self.list.borrow_mut().finish(id, downloads::State::Cancelled);
        let running = self.running.borrow_mut().remove(&id);
        if let Some((d, _)) = running {
            unsafe { d.cancel(None) };
        }
    }

    /// 進捗を読み直す。進行中のものがあれば true。
    pub fn refresh(&self) -> bool {
        use objc2_foundation::NSProgressReporting;
        let mut list = self.list.borrow_mut();
        for (id, (d, _)) in self.running.borrow().iter() {
            if let Some(item) = list.get_mut(*id) {
                let p = d.progress();
                item.received = p.completedUnitCount();
                item.total = p.totalUnitCount();
            }
        }
        list.any_active()
    }
}

pub struct ContentView {
    // 上から順に破棄される
    web: Retained<WKWebView>,
    delegate: Retained<TabDelegate>,
    wry: WebView,
}

impl Deref for ContentView {
    type Target = WebView;
    fn deref(&self) -> &WebView {
        &self.wry
    }
}

impl ContentView {
    /// `config` はポップアップのとき WebKit から渡される設定 (開いた側のページとつながる)。
    pub fn new(
        ctx: &Rc<Ctx>,
        tab: TabId,
        bounds: Rect,
        config: Option<Retained<WKWebViewConfiguration>>,
    ) -> wry::Result<Self> {
        let mtm = MainThreadMarker::new().ok_or(wry::Error::NotMainThread)?;
        let config = config.unwrap_or_else(|| new_configuration(mtm, ctx));
        // コンテンツ WebView には IPC ハンドラを付けない (Web ページから本体を操作させない)
        let wry = WebViewBuilder::new()
            .with_bounds(bounds)
            .with_visible(false)
            .with_back_forward_navigation_gestures(true)
            .with_accept_first_mouse(true)
            .with_devtools(cfg!(debug_assertions))
            .with_webview_configuration(config)
            .build_as_child(&*ctx.window)?;

        let web: Retained<WKWebView> = Retained::into_super(wry.webview());
        localize_context_menu(&web);
        let delegate = TabDelegate::new(mtm, ctx.clone(), tab);
        unsafe {
            web.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            web.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            for key in OBSERVED {
                web.addObserver_forKeyPath_options_context(
                    &delegate,
                    &NSString::from_str(key),
                    NSKeyValueObservingOptions::New,
                    std::ptr::null_mut(),
                );
            }
        }
        Ok(Self { web, delegate, wry })
    }

    pub fn web(&self) -> Retained<WKWebView> {
        self.web.clone()
    }

    pub fn place_below(&self, above: &WebView) {
        super::place_below(&self.web, &above.webview());
    }

    pub fn load(&self, url: &str) {
        if let Some(u) = NSURL::URLWithString(&NSString::from_str(url)) {
            unsafe { self.web.loadRequest(&NSURLRequest::requestWithURL(&u)) };
        }
    }

    pub fn stop(&self) {
        unsafe { self.web.stopLoading() };
    }

    /// 状態を読む。以後の変化は改めて `TabEvent::Changed` で届く。
    pub fn snapshot(&self) -> Snapshot {
        self.delegate.ack();
        unsafe {
            Snapshot {
                url: self.web.URL().and_then(|u| u.absoluteString()).map(|s| s.to_string()).unwrap_or_default(),
                title: self.web.title().map(|s| s.to_string()).unwrap_or_default(),
                loading: self.web.isLoading(),
                progress: self.web.estimatedProgress(),
                secure: self.web.hasOnlySecureContent(),
            }
        }
    }

    pub fn can_go(&self) -> (bool, bool) {
        unsafe { (self.web.canGoBack(), self.web.canGoForward()) }
    }

    /// 戻る/進むの履歴やスクロール位置を含む状態。休止したタブの復元に使う。
    pub fn interaction_state(&self) -> Option<Retained<AnyObject>> {
        unsafe { self.web.interactionState() }
    }

    pub fn restore(&self, state: &AnyObject) {
        unsafe { self.web.setInteractionState(Some(state)) };
    }

    pub fn find(&self, text: &str, backwards: bool, done: impl Fn(bool) + 'static) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        unsafe {
            let config = WKFindConfiguration::new(mtm);
            config.setBackwards(backwards);
            config.setWraps(true);
            config.setCaseSensitive(false);
            let handler = RcBlock::new(move |r: std::ptr::NonNull<WKFindResult>| done(r.as_ref().matchFound()));
            self.web.findString_withConfiguration_completionHandler(
                &NSString::from_str(text),
                Some(&config),
                &handler,
            );
        }
    }

    /// 音声・動画を再生中、またはカメラ・マイク使用中でなければ `TabEvent::Idle` を送る。
    pub fn check_idle(&self, ctx: &Rc<Ctx>, tab: TabId) {
        unsafe {
            let capturing = self.web.cameraCaptureState() != WKMediaCaptureState::None
                || self.web.microphoneCaptureState() != WKMediaCaptureState::None;
            if capturing {
                return;
            }
            let ctx = ctx.clone();
            let handler = RcBlock::new(move |s: WKMediaPlaybackState| {
                if s != WKMediaPlaybackState::Playing {
                    ctx.emit(tab, TabEvent::Idle);
                }
            });
            self.web.requestMediaPlaybackStateWithCompletionHandler(&handler);
        }
    }

    /// ページを動かしているプロセス (動作確認用)。
    pub fn process_id(&self) -> i32 {
        if cfg!(debug_assertions) {
            unsafe { msg_send![&self.web, _webProcessIdentifier] }
        } else {
            0
        }
    }

    pub fn eval(&self, js: &str, done: impl Fn(Option<String>) + 'static) {
        let handler = RcBlock::new(move |value: *mut AnyObject, _err: *mut NSError| {
            let text = unsafe { value.as_ref() }.map(|v| {
                let d: Retained<NSString> = unsafe { msg_send![v, description] };
                d.to_string()
            });
            done(text);
        });
        unsafe { self.web.evaluateJavaScript_completionHandler(&NSString::from_str(js), Some(&handler)) };
    }

    /// ページが指定する favicon を調べる。
    pub fn fetch_favicon(&self, ctx: &Rc<Ctx>, tab: TabId) {
        const JS: &str = "(() => { const l = [...document.querySelectorAll('link[rel~=\"icon\" i]')]; \
            const i = l.find(x => /svg|32x32/.test(x.type + x.sizes)) || l[0]; \
            return i ? String(i.href) : location.origin + '/favicon.ico'; })()";
        let ctx = ctx.clone();
        self.eval(JS, move |url| {
            // ページが返す値なので、http(s) の URL だけを UI に渡す
            let url = url.filter(|u| u.len() < 4096 && (u.starts_with("https://") || u.starts_with("http://")));
            ctx.emit(tab, TabEvent::Favicon(url));
        });
    }
}

impl Drop for ContentView {
    fn drop(&mut self) {
        unsafe {
            for key in OBSERVED {
                self.web.removeObserver_forKeyPath(&self.delegate, &NSString::from_str(key));
            }
            self.web.stopLoading();
            self.web.setNavigationDelegate(None);
            self.web.setUIDelegate(None);
        }
    }
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub progress: f64,
    pub secure: bool,
}

fn new_configuration(mtm: MainThreadMarker, ctx: &Ctx) -> Retained<WKWebViewConfiguration> {
    unsafe {
        let config = WKWebViewConfiguration::new(mtm);
        if let Some(store) = &ctx.data_store {
            config.setWebsiteDataStore(store);
        }
        // クリックなどの操作を伴わないポップアップは WebKit にブロックさせる
        config.preferences().setJavaScriptCanOpenWindowsAutomatically(false);
        if crate::smoke::enabled() {
            // テストでは本物のカメラ・マイクの代わりに WebKit の模擬デバイスを使う
            let _: () = msg_send![&config.preferences(), _setMockCaptureDevicesEnabled: true];
        }
        // 既定の UA には "Safari" が含まれず、非対応ブラウザ扱いするサイトがある
        let ua = format!("Version/{} Safari/605.1.15", safari_version());
        config.setApplicationNameForUserAgent(Some(&NSString::from_str(&ua)));
        config
    }
}

/// この Mac の WebKit に対応する Safari のバージョン。
fn safari_version() -> String {
    NSBundle::bundleWithPath(ns_string!("/Applications/Safari.app"))
        .and_then(|b| b.objectForInfoDictionaryKey(ns_string!("CFBundleShortVersionString")))
        .and_then(|v| v.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "18.0".into())
}

/// 右クリックメニューの「新規ウインドウで開く」を、実際の動作に合わせて「新規タブ」にする。
fn localize_context_menu(web: &WKWebView) {
    static ONCE: std::sync::Once = std::sync::Once::new();

    extern "C-unwind" fn will_open_menu(this: &AnyObject, _cmd: Sel, menu: &NSMenu, event: &NSEvent) {
        for item in menu.itemArray().iter() {
            let id = item.identifier().map(|i| i.to_string()).unwrap_or_default();
            let title = match id.as_str() {
                "WKMenuItemIdentifierOpenLinkInNewWindow" => "リンクを新規タブで開く",
                "WKMenuItemIdentifierOpenImageInNewWindow" => "画像を新規タブで開く",
                "WKMenuItemIdentifierOpenMediaInNewWindow" => "ビデオを新規タブで開く",
                "WKMenuItemIdentifierOpenFrameInNewWindow" => "フレームを新規タブで開く",
                _ => continue,
            };
            item.setTitle(&NSString::from_str(title));
        }
        let this = unsafe { &*(this as *const AnyObject).cast::<WKWebView>() };
        unsafe {
            let _: () = msg_send![super(this, WKWebView::class()), willOpenMenu: menu, withEvent: event];
        }
    }

    ONCE.call_once(|| unsafe {
        let class: *const objc2::runtime::AnyClass = web.class();
        let imp: objc2::runtime::Imp = std::mem::transmute(
            will_open_menu as extern "C-unwind" fn(&AnyObject, Sel, &NSMenu, &NSEvent),
        );
        objc2::ffi::class_addMethod(class.cast_mut(), sel!(willOpenMenu:withEvent:), imp, c"v@:@@".as_ptr());
    });
}
