//! WebKit からの通知・問い合わせを受けるデリゲート。
//!
//! completion handler は必ず 1 回呼ぶこと (呼ばないと WebKit が例外で落とす)。

use std::cell::Cell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::rc::Rc;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{NSEventModifierFlags, NSModalResponse, NSModalResponseOK, NSOpenPanel, NSWorkspace};
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSError, NSObjectProtocol, NSString, NSURLAuthenticationChallenge,
    NSURLAuthenticationMethodServerTrust, NSURLCredential, NSURLResponse, NSURLSessionAuthChallengeDisposition, NSURL,
};
use objc2_web_kit::*;

use super::content::{ContentView, Ctx};
use super::dialogs::{self, Dialog};
use super::{external_app_name, trust};
use crate::browser::TabEvent;
use crate::downloads::State;
use crate::security::{self, NavDecision};
use crate::tabs::{self, TabId};

/// 変化を監視する WKWebView のプロパティ。
pub const OBSERVED: &[&str] =
    &["title", "URL", "estimatedProgress", "loading", "canGoBack", "canGoForward", "hasOnlySecureContent"];

pub struct TabIvars {
    ctx: Rc<Ctx>,
    tab: TabId,
    /// `Changed` を送ったがまだ処理されていない (連続する通知を 1 回にまとめる)
    notified: Cell<bool>,
    /// 今のページが出した JS ダイアログの数と、抑止が選ばれたか
    dialogs: Cell<u32>,
    dialogs_blocked: Cell<bool>,
    /// 外部アプリの確認を表示中
    asking_external: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "GlideTabDelegate"]
    #[ivars = TabIvars]
    pub struct TabDelegate;

    unsafe impl NSObjectProtocol for TabDelegate {}

    impl TabDelegate {
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe(
            &self,
            _key: Option<&NSString>,
            _object: Option<&AnyObject>,
            _change: Option<&NSDictionary<NSString, AnyObject>>,
            _context: *mut c_void,
        ) {
            if !self.ivars().notified.replace(true) {
                self.emit(TabEvent::Changed);
            }
        }

        // 右クリックの「リンク先のファイルをダウンロード」(WebKit の非公開デリゲート)
        #[unsafe(method(_webView:contextMenuDidCreateDownload:))]
        fn context_menu_download(&self, _web: &WKWebView, download: &WKDownload) {
            self.start_download(download);
        }
    }

    unsafe impl WKNavigationDelegate for TabDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_action(
            &self,
            _web: &WKWebView,
            action: &WKNavigationAction,
            handler: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            handler.call((self.action_policy(action),));
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn decide_response(
            &self,
            _web: &WKWebView,
            response: &WKNavigationResponse,
            handler: &DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            let download = unsafe { !response.canShowMIMEType() || is_attachment(&response.response()) };
            handler.call((if download {
                WKNavigationResponsePolicy::Download
            } else {
                WKNavigationResponsePolicy::Allow
            },));
        }

        #[unsafe(method(webView:navigationAction:didBecomeDownload:))]
        fn action_download(&self, _web: &WKWebView, _action: &WKNavigationAction, download: &WKDownload) {
            self.start_download(download);
        }

        #[unsafe(method(webView:navigationResponse:didBecomeDownload:))]
        fn response_download(&self, _web: &WKWebView, _response: &WKNavigationResponse, download: &WKDownload) {
            self.start_download(download);
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn did_start(&self, _web: &WKWebView, _nav: Option<&WKNavigation>) {
            self.emit(TabEvent::Started);
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn did_commit(&self, _web: &WKWebView, _nav: Option<&WKNavigation>) {
            self.ivars().dialogs.set(0);
            self.ivars().dialogs_blocked.set(false);
            self.emit(TabEvent::Committed);
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _web: &WKWebView, _nav: Option<&WKNavigation>) {
            self.emit(TabEvent::Finished);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail(&self, _web: &WKWebView, _nav: Option<&WKNavigation>, error: &NSError) {
            let (domain, code) = (error.domain().to_string(), error.code());
            // 中断 (-999) と、ダウンロードや遷移拒否による中断 (102) はエラーではない
            if code == -999 || (domain == "WebKitErrorDomain" && code == 102) {
                return;
            }
            let url = failing_url(error);
            self.emit(TabEvent::Failed {
                url,
                // NSURLErrorSecureConnectionFailed 〜 ClientCertificateRequired のうち証明書そのものの問題
                certificate: domain == "NSURLErrorDomain" && (-1204..=-1201).contains(&code),
                detail: error.localizedDescription().to_string(),
            });
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn did_crash(&self, _web: &WKWebView) {
            self.emit(TabEvent::Crashed);
        }

        #[unsafe(method(webView:didReceiveAuthenticationChallenge:completionHandler:))]
        fn challenge(
            &self,
            _web: &WKWebView,
            challenge: &NSURLAuthenticationChallenge,
            handler: &DynBlock<dyn Fn(NSURLSessionAuthChallengeDisposition, *mut NSURLCredential)>,
        ) {
            let space = challenge.protectionSpace();
            let is_trust = space.authenticationMethod().isEqualToString(unsafe { NSURLAuthenticationMethodServerTrust });
            if is_trust {
                let key = format!("{}:{}", space.host(), space.port());
                if let Some(cert) = trust::leaf_certificate(&space) {
                    // 例外は、ユーザーが許可したときと同じ証明書にだけ適用する
                    let excepted = self.ctx().cert_exceptions.borrow().get(&key) == Some(&cert);
                    self.ctx().seen_certs.borrow_mut().insert(key, cert);
                    if excepted {
                        if let Some(c) = trust::credential(&space) {
                            handler.call((NSURLSessionAuthChallengeDisposition::UseCredential, Retained::as_ptr(&c).cast_mut()));
                            return;
                        }
                    }
                }
            }
            handler.call((NSURLSessionAuthChallengeDisposition::PerformDefaultHandling, null_mut()));
        }
    }

    unsafe impl WKUIDelegate for TabDelegate {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            _web: &WKWebView,
            config: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            self.open_popup(config, action)
        }

        #[unsafe(method(webViewDidClose:))]
        fn did_close(&self, _web: &WKWebView) {
            self.emit(TabEvent::CloseRequested);
        }

        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn js_alert(&self, _web: &WKWebView, message: &NSString, frame: &WKFrameInfo, handler: &DynBlock<dyn Fn()>) {
            let handler = handler.copy();
            self.js_dialog(message, None, &["OK"], frame, move |_| handler.call(()));
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn js_confirm(
            &self,
            _web: &WKWebView,
            message: &NSString,
            frame: &WKFrameInfo,
            handler: &DynBlock<dyn Fn(Bool)>,
        ) {
            let handler = handler.copy();
            self.js_dialog(message, None, &["OK", "キャンセル"], frame, move |a| handler.call((Bool::new(a.is_some()),)));
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn js_prompt(
            &self,
            _web: &WKWebView,
            message: &NSString,
            default: Option<&NSString>,
            frame: &WKFrameInfo,
            handler: &DynBlock<dyn Fn(*mut NSString)>,
        ) {
            let handler = handler.copy();
            let default = default.map(|d| d.to_string()).unwrap_or_default();
            self.js_dialog(message, Some(&default), &["OK", "キャンセル"], frame, move |a| match a {
                Some(text) => handler.call((Retained::as_ptr(&NSString::from_str(&text)).cast_mut(),)),
                None => handler.call((null_mut(),)),
            });
        }

        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn open_panel(
            &self,
            _web: &WKWebView,
            params: &WKOpenPanelParameters,
            _frame: &WKFrameInfo,
            handler: &DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
        ) {
            let Some(window) = self.ctx().ns_window() else {
                handler.call((null_mut(),));
                return;
            };
            let panel = NSOpenPanel::openPanel(self.mtm());
            let directories = unsafe { params.allowsDirectories() };
            panel.setAllowsMultipleSelection(unsafe { params.allowsMultipleSelection() });
            panel.setCanChooseDirectories(directories);
            panel.setCanChooseFiles(true);
            let (handler, held) = (handler.copy(), panel.clone());
            let done = RcBlock::new(move |r: NSModalResponse| {
                if r == NSModalResponseOK {
                    handler.call((Retained::as_ptr(&held.URLs()).cast_mut(),));
                } else {
                    handler.call((null_mut(),));
                }
            });
            panel.beginSheetModalForWindow_completionHandler(&window, &done);
        }

        #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
        fn media_permission(
            &self,
            _web: &WKWebView,
            origin: &WKSecurityOrigin,
            _frame: &WKFrameInfo,
            kind: WKMediaCaptureType,
            handler: &DynBlock<dyn Fn(WKPermissionDecision)>,
        ) {
            let (kinds, label): (&'static [&'static str], &str) = match kind {
                WKMediaCaptureType::Camera => (&["camera"], "カメラ"),
                WKMediaCaptureType::Microphone => (&["microphone"], "マイク"),
                WKMediaCaptureType::CameraAndMicrophone => (&["camera", "microphone"], "カメラとマイク"),
                _ => {
                    handler.call((WKPermissionDecision::Deny,));
                    return;
                }
            };
            let origin = origin_string(origin);
            let saved: Vec<_> = kinds.iter().map(|k| self.ctx().permission(&origin, k)).collect();
            if saved.contains(&Some(false)) {
                handler.call((WKPermissionDecision::Deny,));
                return;
            }
            if saved.iter().all(|s| *s == Some(true)) {
                handler.call((WKPermissionDecision::Grant,));
                return;
            }
            let Some(window) = self.ctx().ns_window() else {
                handler.call((WKPermissionDecision::Deny,));
                return;
            };
            let (handler, ctx, site) = (handler.copy(), self.ctx().clone(), origin.clone());
            dialogs::show(
                &window,
                Dialog {
                    title: &format!("“{origin}” に{label}の使用を許可しますか？"),
                    text: "選択はこのサイトに記憶されます。設定の「サイトの権限」でいつでも取り消せます。",
                    buttons: &["許可", "許可しない"],
                    input: None,
                    suppression: None,
                    critical: false,
                },
                move |a| {
                    let allow = a.button == 0;
                    for k in kinds {
                        ctx.remember_permission(&site, k, allow);
                    }
                    handler.call((if allow { WKPermissionDecision::Grant } else { WKPermissionDecision::Deny },));
                },
            );
        }
    }
);

impl TabDelegate {
    pub fn new(mtm: MainThreadMarker, ctx: Rc<Ctx>, tab: TabId) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TabIvars {
            ctx,
            tab,
            notified: Cell::new(false),
            dialogs: Cell::new(0),
            dialogs_blocked: Cell::new(false),
            asking_external: Cell::new(false),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn ctx(&self) -> &Rc<Ctx> {
        &self.ivars().ctx
    }

    fn emit(&self, event: TabEvent) {
        self.ctx().emit(self.ivars().tab, event);
    }

    pub fn ack(&self) {
        self.ivars().notified.set(false);
    }

    fn action_policy(&self, action: &WKNavigationAction) -> WKNavigationActionPolicy {
        let url = action_url(action);
        // targetFrame が無いのは新しいウィンドウへの遷移 (create_web_view で扱う)
        let target = unsafe { action.targetFrame() };
        let main = target.as_ref().is_none_or(|f| unsafe { f.isMainFrame() });
        match security::classify(&url, main) {
            NavDecision::Block => {
                eprintln!("[glide] 遷移をブロックしました");
                return WKNavigationActionPolicy::Cancel;
            }
            NavDecision::External => {
                // target が無い場合は create_web_view 側で 1 回だけ確認する
                if target.is_some() {
                    self.ask_external(&url);
                    return WKNavigationActionPolicy::Cancel;
                }
            }
            NavDecision::Allow => {}
        }
        if unsafe { action.shouldPerformDownload() } {
            return WKNavigationActionPolicy::Download;
        }
        let clicked = unsafe { action.navigationType() } == WKNavigationType::LinkActivated;
        if clicked && target.is_some() && wants_background(action) {
            self.emit(TabEvent::OpenTab { url });
            return WKNavigationActionPolicy::Cancel;
        }
        WKNavigationActionPolicy::Allow
    }

    /// ページが開こうとした新しいウィンドウを、タブとして用意する。
    fn open_popup(&self, config: &WKWebViewConfiguration, action: &WKNavigationAction) -> Option<Retained<WKWebView>> {
            let url = action_url(action);
            if !url.is_empty() {
                match security::classify(&url, true) {
                    NavDecision::Allow => {}
                    NavDecision::External => {
                        self.ask_external(&url);
                        return None;
                    }
                    NavDecision::Block => return None,
                }
            }
            let id = tabs::next_id();
            let bounds = wry::Rect::default();
            match ContentView::new(self.ctx(), id, bounds, Some(config.into())) {
                Ok(view) => {
                    let web = view.web();
                    self.ctx().popups.borrow_mut().insert(id, view);
                    self.emit(TabEvent::Popup { id, background: wants_background(action) });
                    Some(web)
                }
                Err(e) => {
                    eprintln!("[glide] ポップアップ作成失敗: {e}");
                    None
                }
            }
    }

    /// 外部アプリで開く前に必ず確認する。確認中の重複要求は捨てる。
    fn ask_external(&self, url: &str) {
        let Some(nsurl) = NSURL::URLWithString(&NSString::from_str(url)) else { return };
        let Some(app) = external_app_name(&nsurl) else { return };
        let Some(window) = self.ctx().ns_window() else { return };
        if self.ivars().asking_external.replace(true) {
            return;
        }
        let this = self.retain();
        dialogs::show(
            &window,
            Dialog {
                title: &format!("“{app}” を開きますか？"),
                text: &format!("このページが外部のアプリを開こうとしています。\n\n{}", url.chars().take(300).collect::<String>()),
                buttons: &["開く", "キャンセル"],
                input: None,
                suppression: None,
                critical: false,
            },
            move |a| {
                this.ivars().asking_external.set(false);
                if a.button == 0 && !crate::smoke::enabled() {
                    NSWorkspace::sharedWorkspace().openURL(&nsurl);
                }
            },
        );
    }

    /// `done` には OK なら入力文字列、キャンセルなら None を渡す。
    fn js_dialog(
        &self,
        message: &NSString,
        input: Option<&str>,
        buttons: &[&str],
        frame: &WKFrameInfo,
        done: impl Fn(Option<String>) + 'static,
    ) {
        let iv = self.ivars();
        let window = self.ctx().ns_window();
        let (Some(window), false) = (window, iv.dialogs_blocked.get()) else {
            done(None);
            return;
        };
        let count = iv.dialogs.get() + 1;
        iv.dialogs.set(count);
        let origin = origin_string(&*unsafe { frame.securityOrigin() });
        let this = self.retain();
        dialogs::show(
            &window,
            Dialog {
                title: &format!("{origin} からのメッセージ"),
                text: &message.to_string(),
                buttons,
                input,
                // 2 回目からは、ダイアログの連発を止められるようにする
                suppression: (count > 1).then_some("このページに今後ダイアログを表示させない"),
                critical: false,
            },
            move |a| {
                if a.suppress {
                    this.ivars().dialogs_blocked.set(true);
                }
                done((a.button == 0).then_some(a.input));
            },
        );
    }

    fn start_download(&self, download: &WKDownload) {
        let ctx = self.ctx();
        let delegate = DownloadDelegate::new(self.mtm(), ctx.clone(), self.ivars().tab);
        unsafe { download.setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        let key = download as *const WKDownload as usize;
        ctx.downloads.pending.borrow_mut().insert(key, (download.retain(), delegate));
        self.emit(TabEvent::BecameDownload);
    }
}

pub struct DownloadIvars {
    ctx: Rc<Ctx>,
    tab: TabId,
    id: Cell<u64>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "GlideDownloadDelegate"]
    #[ivars = DownloadIvars]
    pub struct DownloadDelegate;

    unsafe impl NSObjectProtocol for DownloadDelegate {}

    unsafe impl WKDownloadDelegate for DownloadDelegate {
        #[unsafe(method(download:decideDestinationUsingResponse:suggestedFilename:completionHandler:))]
        fn decide_destination(
            &self,
            download: &WKDownload,
            response: &NSURLResponse,
            suggested: &NSString,
            handler: &DynBlock<dyn Fn(*mut NSURL)>,
        ) {
            let downloads = &self.ivars().ctx.downloads;
            let dir = downloads_dir();
            if let Err(e) = std::fs::create_dir_all(&dir) {
                eprintln!("[glide] 保存先を作れません: {e}");
                handler.call((null_mut(),));
                return;
            }
            // 保存先は必ずダウンロードフォルダの直下。サーバーの提案はファイル名としてだけ使う
            let path = security::unique_path(&dir, &suggested.to_string(), |p| {
                downloads.list.borrow().items.iter().any(|d| d.state == State::Active && d.path == p)
            });
            let host = response.URL().and_then(|u| u.host()).map(|h| h.to_string()).unwrap_or_default();
            let id = downloads.list.borrow_mut().add(path.clone(), host, response.expectedContentLength());
            self.ivars().id.set(id);
            let entry = downloads.pending.borrow_mut().remove(&(download as *const WKDownload as usize));
            if let Some(entry) = entry {
                downloads.running.borrow_mut().insert(id, entry);
            }
            self.ivars().ctx.emit(self.ivars().tab, TabEvent::DownloadsChanged { started: true });
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            handler.call((Retained::as_ptr(&url).cast_mut(),));
        }

        #[unsafe(method(downloadDidFinish:))]
        fn did_finish(&self, download: &WKDownload) {
            let path = self.ivars().ctx.downloads.list.borrow().get(self.ivars().id.get()).map(|d| d.path.clone());
            if let Some(Err(e)) = path.map(|p| security::set_quarantine(&p)) {
                eprintln!("[glide] 検疫属性を付けられません: {e}");
            }
            self.end(download, State::Done);
        }

        #[unsafe(method(download:didFailWithError:resumeData:))]
        fn did_fail(&self, download: &WKDownload, _error: &NSError, _resume: Option<&NSData>) {
            self.end(download, State::Failed);
        }
    }
);

impl DownloadDelegate {
    fn new(mtm: MainThreadMarker, ctx: Rc<Ctx>, tab: TabId) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DownloadIvars { ctx, tab, id: Cell::new(0) });
        unsafe { msg_send![super(this), init] }
    }

    fn end(&self, download: &WKDownload, state: State) {
        // 一覧から外すと自分自身が解放されうるので、処理が終わるまで保持する
        let _this = self.retain();
        let iv = self.ivars();
        let downloads = &iv.ctx.downloads;
        downloads.refresh();
        downloads.list.borrow_mut().finish(iv.id.get(), state);
        let running = downloads.running.borrow_mut().remove(&iv.id.get());
        let pending = downloads.pending.borrow_mut().remove(&(download as *const WKDownload as usize));
        iv.ctx.emit(iv.tab, TabEvent::DownloadsChanged { started: false });
        drop((running, pending));
    }
}

fn downloads_dir() -> PathBuf {
    if let Some(dir) = crate::smoke::data_dir() {
        return dir.join("Downloads");
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Downloads")
}

fn action_url(action: &WKNavigationAction) -> String {
    unsafe { action.request() }.URL().and_then(|u| u.absoluteString()).map(|s| s.to_string()).unwrap_or_default()
}

/// 読み込みに失敗した URL。エラーの種類によって NSURL か文字列のどちらかで入っている。
fn failing_url(error: &NSError) -> String {
    let info = error.userInfo();
    let get = |key: &str| info.objectForKey(&NSString::from_str(key));
    let url = get("NSErrorFailingURLKey").and_then(|u| u.downcast::<NSURL>().ok()).and_then(|u| u.absoluteString());
    url.or_else(|| get("NSErrorFailingURLStringKey").and_then(|u| u.downcast::<NSString>().ok()))
        .map(|u| u.to_string())
        .unwrap_or_default()
}

/// ⌘クリックまたは中クリックか。
fn wants_background(action: &WKNavigationAction) -> bool {
    unsafe { action.modifierFlags().contains(NSEventModifierFlags::Command) || action.buttonNumber() == 4 }
}

fn origin_string(o: &WKSecurityOrigin) -> String {
    unsafe { security::origin_of(&o.protocol().to_string(), &o.host().to_string(), o.port() as i64) }
}

/// `Content-Disposition: attachment` の応答か。
fn is_attachment(response: &NSURLResponse) -> bool {
    response
        .downcast_ref::<objc2_foundation::NSHTTPURLResponse>()
        .and_then(|r| r.valueForHTTPHeaderField(&NSString::from_str("Content-Disposition")))
        .is_some_and(|v| v.to_string().trim_start().to_ascii_lowercase().starts_with("attachment"))
}
