//! ウィンドウに付くネイティブのダイアログ (シート)。

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSControlStateValueOn, NSModalResponse, NSTextField, NSWindow,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

pub struct Dialog<'a> {
    pub title: &'a str,
    pub text: &'a str,
    /// 先頭が既定のボタン。最後は Esc でも選ばれる
    pub buttons: &'a [&'a str],
    /// 文字入力欄の初期値 (prompt 用)
    pub input: Option<&'a str>,
    pub suppression: Option<&'a str>,
    pub critical: bool,
}

pub struct Answer {
    pub button: usize,
    pub input: String,
    pub suppress: bool,
}

/// 長すぎる文章で画面を埋められないようにする。
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).chain(['…']).collect()
    }
}

/// シートを表示し、閉じられたら必ず 1 回 `done` を呼ぶ。
pub fn show(window: &NSWindow, d: Dialog, done: impl Fn(Answer) + 'static) {
    let Some(mtm) = MainThreadMarker::new() else { return };

    if let Some(button) = crate::smoke::dialog_answer(d.title, d.text) {
        done(Answer { button, input: d.input.unwrap_or_default().to_string(), suppress: false });
        return;
    }

    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(if d.critical { NSAlertStyle::Critical } else { NSAlertStyle::Informational });
    alert.setMessageText(&NSString::from_str(&clip(d.title, 200)));
    alert.setInformativeText(&NSString::from_str(&clip(d.text, 1500)));
    let last = d.buttons.len() - 1;
    for (i, b) in d.buttons.iter().enumerate() {
        let button = alert.addButtonWithTitle(&NSString::from_str(b));
        if i == last && last > 0 {
            button.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        }
    }
    if let Some(text) = d.suppression {
        alert.setShowsSuppressionButton(true);
        if let Some(b) = alert.suppressionButton() {
            b.setTitle(&NSString::from_str(text));
        }
    }
    let field: Option<Retained<NSTextField>> = d.input.map(|value| {
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(260.0, 24.0));
        let field = NSTextField::initWithFrame(NSTextField::alloc(mtm), frame);
        field.setStringValue(&NSString::from_str(value));
        alert.setAccessoryView(Some(&field));
        alert.window().setInitialFirstResponder(Some(&field));
        field
    });

    let held = alert.clone();
    let handler = RcBlock::new(move |response: NSModalResponse| {
        let index = response - NSAlertFirstButtonReturn;
        done(Answer {
            // 想定外の閉じられ方はキャンセル (最後のボタン) とみなす
            button: if (0..=last as isize).contains(&index) { index as usize } else { last },
            input: field.as_ref().map(|f| f.stringValue().to_string()).unwrap_or_default(),
            suppress: held.suppressionButton().is_some_and(|b| b.state() == NSControlStateValueOn),
        });
    });
    alert.beginSheetModalForWindow_completionHandler(window, Some(&handler));
}
