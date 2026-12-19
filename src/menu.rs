//! メニューバーとショートカット。WebView にフォーカスがあってもショートカットが効くよう、
//! すべてメニューのアクセラレータとして登録する。

use muda::accelerator::{Accelerator, Code, Modifiers};
use muda::{Menu, MenuItem, PredefinedMenuItem, Submenu};

pub mod id {
    pub const NEW_WINDOW: &str = "new_window";
    pub const NEW_PRIVATE: &str = "new_private";
    pub const PRINT: &str = "print";
    pub const FIND: &str = "find";
    pub const FIND_NEXT: &str = "find_next";
    pub const FIND_PREV: &str = "find_prev";
    pub const ZOOM_IN: &str = "zoom_in";
    pub const ZOOM_OUT: &str = "zoom_out";
    pub const ZOOM_RESET: &str = "zoom_reset";
    pub const STOP: &str = "stop";
    pub const SHOW_HISTORY: &str = "show_history";
    pub const SHOW_BOOKMARKS: &str = "show_bookmarks";
    pub const SHOW_DOWNLOADS: &str = "show_downloads";
    pub const SHOW_SETTINGS: &str = "show_settings";
    pub const TOGGLE_BOOKMARK: &str = "toggle_bookmark";
    pub const NEW_TAB: &str = "new_tab";
    pub const CLOSE_TAB: &str = "close_tab";
    pub const FOCUS_ADDRESS: &str = "focus_address";
    pub const RELOAD: &str = "reload";
    pub const BACK: &str = "back";
    pub const FORWARD: &str = "forward";
    pub const NEXT_TAB: &str = "next_tab";
    pub const PREV_TAB: &str = "prev_tab";
    pub const TAB_PREFIX: &str = "tab_";
}

fn item(id: &str, text: &str, mods: Modifiers, code: Code) -> MenuItem {
    MenuItem::with_id(id, text, true, Some(Accelerator::new(mods, code)))
}

pub fn build() -> muda::Result<Menu> {
    let cmd = Modifiers::META;
    let cmd_shift = Modifiers::META | Modifiers::SHIFT;
    let cmd_alt = Modifiers::META | Modifiers::ALT;
    let sep = PredefinedMenuItem::separator;

    let app = Submenu::with_items(
        "Glide",
        true,
        &[
            &PredefinedMenuItem::about(Some("Glide について"), None),
            &sep(),
            &item(id::SHOW_SETTINGS, "設定…", cmd, Code::Comma),
            &sep(),
            &PredefinedMenuItem::services(Some("サービス")),
            &sep(),
            &PredefinedMenuItem::hide(Some("Glide を隠す")),
            &PredefinedMenuItem::hide_others(Some("ほかを隠す")),
            &PredefinedMenuItem::show_all(Some("すべてを表示")),
            &sep(),
            &PredefinedMenuItem::quit(Some("Glide を終了")),
        ],
    )?;

    let file = Submenu::with_items(
        "ファイル",
        true,
        &[
            &item(id::NEW_TAB, "新規タブ", cmd, Code::KeyT),
            &item(id::NEW_WINDOW, "新規ウインドウ", cmd, Code::KeyN),
            &item(id::NEW_PRIVATE, "新規プライベートウインドウ", cmd_shift, Code::KeyN),
            &item(id::FOCUS_ADDRESS, "場所を開く…", cmd, Code::KeyL),
            &sep(),
            &item(id::CLOSE_TAB, "タブを閉じる", cmd, Code::KeyW),
            &sep(),
            &item(id::PRINT, "プリント…", cmd, Code::KeyP),
        ],
    )?;

    // 標準の編集メニューが無いと WebView 内で ⌘C / ⌘V が効かない
    let edit = Submenu::with_items(
        "編集",
        true,
        &[
            &PredefinedMenuItem::undo(Some("取り消す")),
            &PredefinedMenuItem::redo(Some("やり直す")),
            &sep(),
            &PredefinedMenuItem::cut(Some("カット")),
            &PredefinedMenuItem::copy(Some("コピー")),
            &PredefinedMenuItem::paste(Some("ペースト")),
            &PredefinedMenuItem::select_all(Some("すべてを選択")),
            &sep(),
            &item(id::FIND, "ページ内を検索…", cmd, Code::KeyF),
            &item(id::FIND_NEXT, "次を検索", cmd, Code::KeyG),
            &item(id::FIND_PREV, "前を検索", cmd_shift, Code::KeyG),
        ],
    )?;

    let view = Submenu::with_items(
        "表示",
        true,
        &[
            &item(id::RELOAD, "ページを再読み込み", cmd, Code::KeyR),
            &item(id::STOP, "読み込みを中止", cmd, Code::Period),
            &sep(),
            &item(id::ZOOM_RESET, "実際のサイズ", cmd, Code::Digit0),
            &item(id::ZOOM_IN, "拡大", cmd, Code::Equal),
            &item(id::ZOOM_OUT, "縮小", cmd, Code::Minus),
            &sep(),
            &item(id::SHOW_DOWNLOADS, "ダウンロード", cmd_alt, Code::KeyL),
            &sep(),
            &PredefinedMenuItem::fullscreen(Some("フルスクリーンにする")),
        ],
    )?;

    let history = Submenu::with_items(
        "履歴",
        true,
        &[
            &item(id::BACK, "戻る", cmd, Code::BracketLeft),
            &item(id::FORWARD, "進む", cmd, Code::BracketRight),
            &sep(),
            &item(id::SHOW_HISTORY, "すべての履歴を表示", cmd, Code::KeyY),
        ],
    )?;

    let bookmarks = Submenu::with_items(
        "ブックマーク",
        true,
        &[
            &item(id::TOGGLE_BOOKMARK, "このページをブックマーク", cmd, Code::KeyD),
            &item(id::SHOW_BOOKMARKS, "ブックマークを表示", cmd_alt, Code::KeyB),
        ],
    )?;

    let digits = [
        Code::Digit1,
        Code::Digit2,
        Code::Digit3,
        Code::Digit4,
        Code::Digit5,
        Code::Digit6,
        Code::Digit7,
        Code::Digit8,
        Code::Digit9,
    ];
    let tab_items: Vec<MenuItem> = digits
        .iter()
        .enumerate()
        .map(|(i, code)| {
            let label = if i == 8 {
                "最後のタブ".to_string()
            } else {
                format!("タブ {}", i + 1)
            };
            item(&format!("{}{}", id::TAB_PREFIX, i + 1), &label, cmd, *code)
        })
        .collect();

    let window = Submenu::with_items(
        "ウインドウ",
        true,
        &[
            &PredefinedMenuItem::minimize(Some("しまう")),
            &PredefinedMenuItem::maximize(Some("拡大／縮小")),
            &PredefinedMenuItem::separator(),
            &item(
                id::NEXT_TAB,
                "次のタブを表示",
                cmd_shift,
                Code::BracketRight,
            ),
            &item(id::PREV_TAB, "前のタブを表示", cmd_shift, Code::BracketLeft),
            &PredefinedMenuItem::separator(),
        ],
    )?;
    for t in &tab_items {
        window.append(t)?;
    }

    Menu::with_items(&[&app, &file, &edit, &view, &history, &bookmarks, &window])
}
