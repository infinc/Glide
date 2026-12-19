//! 開発ビルド専用の自動テスト用の口。`GLIDE_SMOKE=1` のとき標準入力から 1 行 1 命令を受け、
//! UI やメニューと同じイベント経路に流す。リリースビルドでは常に無効。
//!
//! - `ui <json>`    UI WebView からの IPC と同じ検証を通して実行
//! - `menu <id>`    メニュー項目を実行
//! - `js <code>`    アクティブなページで実行し、結果を `[js]` で出力
//! - `uijs <code>`  UI WebView で実行し、結果を `[uijs]` で出力
//! - `answer <n>`   以後のダイアログで n 番目のボタンを押す (`answer off` で本物を表示)
//! - `pid`          アクティブなページのプロセス番号を `[pid]` で出力
//! - `click <x> <y> [cmd]`  ウィンドウ左上からの位置を本物のマウスイベントでクリック
//! - `idle`         1 時間たったことにして、休止候補のタブを調べる

use std::io::BufRead;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tao::event_loop::EventLoopProxy;

use crate::browser::{AppEvent, UserEvent};
use crate::ipc;

static ANSWER: AtomicUsize = AtomicUsize::new(0);
static SKIPPED_SECS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum Probe {
    Js(String),
    UiJs(String),
    Pid,
    Idle,
    Click { x: f64, y: f64, cmd: bool },
}

/// 現在時刻。テスト中は `idle` で進められる。
pub fn now() -> Instant {
    Instant::now() + Duration::from_secs(SKIPPED_SECS.load(Ordering::Relaxed))
}

pub fn enabled() -> bool {
    cfg!(debug_assertions) && std::env::var_os("GLIDE_SMOKE").is_some()
}

/// テスト中は本物のデータやダウンロードフォルダを触らない。
pub fn data_dir() -> Option<PathBuf> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var_os("GLIDE_DATA_DIR").map(PathBuf::from)
}

pub fn dialog_answer(title: &str, text: &str) -> Option<usize> {
    if !enabled() {
        return None;
    }
    let n = ANSWER.load(Ordering::Relaxed);
    if n == usize::MAX {
        return None;
    }
    println!("[dialog] {title} | {} -> {n}", text.replace('\n', " "));
    Some(n)
}

pub fn spawn(proxy: EventLoopProxy<AppEvent>) {
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let (cmd, rest) = line.split_once(' ').unwrap_or((&line, ""));
            let event = match cmd {
                "ui" => match ipc::parse(ipc::UI_ORIGIN, rest) {
                    Ok(c) => UserEvent::Ui(c),
                    Err(e) => {
                        println!("[ipc] {e:?}");
                        continue;
                    }
                },
                "menu" => UserEvent::Menu(rest.into()),
                "js" => UserEvent::Smoke(Probe::Js(rest.into())),
                "uijs" => UserEvent::Smoke(Probe::UiJs(rest.into())),
                "pid" => UserEvent::Smoke(Probe::Pid),
                "click" => {
                    let mut a = rest.split(' ');
                    let mut num = || a.next().and_then(|n| n.parse().ok()).unwrap_or(0.0);
                    let (x, y) = (num(), num());
                    UserEvent::Smoke(Probe::Click { x, y, cmd: rest.ends_with("cmd") })
                }
                "idle" => {
                    SKIPPED_SECS.fetch_add(3600, Ordering::Relaxed);
                    UserEvent::Smoke(Probe::Idle)
                }
                "answer" => {
                    ANSWER.store(rest.parse().unwrap_or(usize::MAX), Ordering::Relaxed);
                    continue;
                }
                _ => continue,
            };
            let _ = proxy.send_event(AppEvent { window: None, event });
        }
    });
}
