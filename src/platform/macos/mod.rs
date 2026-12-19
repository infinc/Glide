//! WebKit / AppKit に直接触るコードはこの下だけに置く。

pub mod content;
mod delegate;
mod dialogs;
mod trust;

use std::path::Path;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSEvent, NSEventModifierFlags, NSEventType, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState,
    NSVisualEffectView, NSWindow, NSWindowOrderingMode, NSWorkspace,
};
use objc2_foundation::{NSArray, NSDate, NSPoint, NSProcessInfo, NSSet, NSString, NSURL};
use objc2_web_kit::{
    WKWebsiteDataStore, WKWebsiteDataTypeDiskCache, WKWebsiteDataTypeFetchCache, WKWebsiteDataTypeMemoryCache,
};
use tao::platform::macos::WindowExtMacOS;
use tao::window::Window;

pub type DataStore = Retained<WKWebsiteDataStore>;

pub fn ns_window(window: &Window) -> Option<Retained<NSWindow>> {
    // tao が持つ有効な NSWindow を retain して借りる
    unsafe { Retained::retain(window.ns_window().cast::<NSWindow>()) }
}

/// ウィンドウの一番奥に、背景が透けるすりガラスのビューを敷く。
pub fn install_vibrancy(window: &Window) {
    let (Some(mtm), Some(w)) = (MainThreadMarker::new(), ns_window(window)) else { return };
    let Some(content) = w.contentView() else { return };
    let v = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), content.bounds());
    v.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
    v.setMaterial(NSVisualEffectMaterial::Sidebar);
    v.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    v.setState(NSVisualEffectState::FollowsWindowActiveState);
    content.addSubview_positioned_relativeTo(&v, NSWindowOrderingMode::Below, None);
}

/// `view` を `above` のすぐ下に並べ替える。
fn place_below(view: &NSView, above: &NSView) {
    if let Some(parent) = unsafe { above.superview() } {
        parent.addSubview_positioned_relativeTo(view, NSWindowOrderingMode::Below, Some(above));
    }
}

/// メモリ上だけの Cookie・キャッシュ保存先 (プライベートウィンドウ用)。
pub fn private_data_store() -> Option<DataStore> {
    Some(unsafe { WKWebsiteDataStore::nonPersistentDataStore(MainThreadMarker::new()?) })
}

/// `since` (UNIX 秒) 以降のサイトデータを消し、終わったら `done` を呼ぶ。
pub fn clear_site_data(store: Option<&DataStore>, cookies: bool, cache: bool, since: i64, done: impl Fn() + 'static) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    unsafe {
        let store = store.cloned().unwrap_or_else(|| WKWebsiteDataStore::defaultDataStore(mtm));
        let caches = [WKWebsiteDataTypeDiskCache, WKWebsiteDataTypeMemoryCache, WKWebsiteDataTypeFetchCache];
        let types: Vec<Retained<NSString>> = WKWebsiteDataStore::allWebsiteDataTypes(mtm)
            .iter()
            .filter(|t| if caches.iter().any(|c| t.isEqualToString(c)) { cache } else { cookies })
            .collect();
        let types = NSSet::from_retained_slice(&types);
        let date = NSDate::dateWithTimeIntervalSince1970(since as f64);
        store.removeDataOfTypes_modifiedSince_completionHandler(&types, &date, &RcBlock::new(done));
    }
}

pub fn reveal_in_finder(path: &Path) {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_slice(&[&*url]));
}

/// URL を開く外部アプリの名前。対応アプリが無ければ None。
fn external_app_name(url: &NSURL) -> Option<String> {
    let app = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(url)?;
    let name = app.lastPathComponent()?.to_string();
    Some(name.trim_end_matches(".app").to_string())
}

/// マウスクリックをウィンドウに送る (動作確認用)。
pub fn click(window: &Window, x: f64, y: f64, cmd: bool) {
    let Some(w) = ns_window(window) else { return };
    let Some(content) = w.contentView() else { return };
    let at = NSPoint::new(x, content.bounds().size.height - y);
    let flags = if cmd { NSEventModifierFlags::Command } else { NSEventModifierFlags::empty() };
    let time = NSProcessInfo::processInfo().systemUptime();
    for (kind, pressure) in [(NSEventType::LeftMouseDown, 1.0), (NSEventType::LeftMouseUp, 0.0)] {
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind, at, flags, time, w.windowNumber(), None, 0, 1, pressure,
        );
        if let Some(e) = event {
            w.sendEvent(&e);
        }
    }
}
