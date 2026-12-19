//! UI WebView ⇔ Rust 本体のメッセージ。
//!
//! 信頼境界: UI WebView (`glide://localhost/`) からのメッセージだけを受け付ける。
//! 受け取れるのは下の `UiCommand` だけで、ファイルパス・SQL・任意 JS は受け取らない。

use serde::{Deserialize, Serialize};

use crate::tabs::{PageError, TabId};

/// UI ページの配信元。これ以外から来た IPC は破棄する。
pub const UI_ORIGIN: &str = "glide://localhost/";

/// アドレスバー入力の上限。巨大な文字列で本体を詰まらせないため。
pub const MAX_INPUT_LEN: usize = 8 * 1024;

// 引数なしの命令も `{}` 付きの構造体にしているのは、余分なフィールドを
// `deny_unknown_fields` で確実に拒否するため (unit variant だと素通りする)。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum UiCommand {
    Ready {},
    Navigate { tab_id: TabId, input: String },
    Back { tab_id: TabId },
    Forward { tab_id: TabId },
    Reload { tab_id: TabId },
    Stop { tab_id: TabId },
    NewTab {},
    CloseTab { tab_id: TabId },
    SelectTab { tab_id: TabId },
    NewWindow {},
    NewPrivateWindow {},
    /// アドレスバーで Esc / Enter 後にページへフォーカスを戻す
    FocusContent {},
    /// タブバーの空き領域でウィンドウをドラッグ
    DragWindow {},
    /// タブバーのダブルクリック
    ToggleMaximize {},
    /// 候補やパネルを表示する間、UI WebView をウィンドウ全体に広げる
    SetOverlay { open: bool },
    Suggest { query: String },

    GetHistory { query: String },
    DeleteHistory { url: String },
    GetBookmarks {},
    ToggleBookmark { tab_id: TabId },
    RemoveBookmark { id: i64 },

    GetSettings {},
    SetSearchEngine { engine: String },
    SetRestoreSession { enabled: bool },
    RemovePermission { id: i64 },
    ClearData { history: bool, cookies: bool, cache: bool, range: ClearRange },

    Find { text: String, backwards: bool },
    CloseFind {},
    ResetZoom { tab_id: TabId },

    CancelDownload { id: u64 },
    RevealDownload { id: u64 },
    ClearDownloads {},

    /// 証明書エラーの画面で、ユーザーが危険を承知で続行を選んだ
    ProceedInsecure { tab_id: TabId },
}

impl UiCommand {
    /// 宛先タブ。存在しないタブ宛ての命令は実行前に捨てる。
    pub fn target(&self) -> Option<TabId> {
        use UiCommand::*;
        match self {
            Navigate { tab_id, .. }
            | Back { tab_id }
            | Forward { tab_id }
            | Reload { tab_id }
            | Stop { tab_id }
            | CloseTab { tab_id }
            | SelectTab { tab_id }
            | ToggleBookmark { tab_id }
            | ResetZoom { tab_id }
            | ProceedInsecure { tab_id } => Some(*tab_id),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClearRange {
    Hour,
    Day,
    All,
}

impl ClearRange {
    /// この時刻 (UNIX 秒) 以降のデータを消す。
    pub fn since(self, now: i64) -> i64 {
        match self {
            ClearRange::Hour => now - 3600,
            ClearRange::Day => now - 86400,
            ClearRange::All => 0,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum IpcError {
    UntrustedOrigin,
    TooLarge,
    Malformed,
}

/// IPC メッセージを検証してパースする。
pub fn parse(origin: &str, body: &str) -> Result<UiCommand, IpcError> {
    if !origin.starts_with(UI_ORIGIN) {
        return Err(IpcError::UntrustedOrigin);
    }
    if body.len() > MAX_INPUT_LEN + 256 {
        return Err(IpcError::TooLarge);
    }
    let cmd: UiCommand = serde_json::from_str(body).map_err(|_| IpcError::Malformed)?;
    if let UiCommand::Navigate { input, .. } = &cmd {
        if input.len() > MAX_INPUT_LEN {
            return Err(IpcError::TooLarge);
        }
    }
    Ok(cmd)
}

/// UI へ送るウィンドウの状態。
#[derive(Debug, Serialize)]
pub struct UiState<'a> {
    pub tabs: Vec<TabView<'a>>,
    pub active: Option<TabId>,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub bookmarked: bool,
    pub private: bool,
    pub fullscreen: bool,
    pub security: Security,
}

/// アドレスバーに出す接続の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Security {
    None,
    Secure,
    /// HTTPS だが一部が暗号化されていない
    Mixed,
    Insecure,
    /// 証明書エラーを無視して開いている
    CertificateException,
}

#[derive(Debug, Serialize)]
pub struct TabView<'a> {
    pub id: TabId,
    pub title: &'a str,
    pub url: &'a str,
    pub loading: bool,
    pub progress: f64,
    pub suspended: bool,
    pub favicon: Option<&'a str>,
    pub error: Option<&'a PageError>,
    pub zoom: u32,
}

/// UI WebView で `glide.<method>(<data>)` を呼ぶ JS を作る。
/// JSON は JS のリテラルとしてそのまま使えるので、ページ由来の文字列が混ざっても安全。
pub fn call_script(method: &'static str, data: &impl Serialize) -> String {
    let json = serde_json::to_string(data).unwrap_or_else(|_| "null".into());
    format!("window.glide && window.glide.{method}({json});")
}

#[cfg(test)]
mod tests {
    use super::*;

    const O: &str = "glide://localhost/index.html";

    #[test]
    fn parses_known_commands() {
        assert_eq!(parse(O, r#"{"type":"NewTab"}"#), Ok(UiCommand::NewTab {}));
        assert_eq!(
            parse(O, r#"{"type":"Navigate","tab_id":3,"input":"example.com"}"#),
            Ok(UiCommand::Navigate {
                tab_id: 3,
                input: "example.com".into()
            })
        );
    }

    #[test]
    fn rejects_other_origins() {
        assert_eq!(
            parse("https://evil.example/", r#"{"type":"NewTab"}"#),
            Err(IpcError::UntrustedOrigin)
        );
        assert_eq!(
            parse("glide://localhost.evil/", r#"{"type":"NewTab"}"#),
            Err(IpcError::UntrustedOrigin)
        );
        assert_eq!(
            parse("about:blank", r#"{"type":"NewTab"}"#),
            Err(IpcError::UntrustedOrigin)
        );
    }

    #[test]
    fn rejects_malformed_and_unknown() {
        for body in [
            "",
            "not json",
            "{}",
            r#"{"type":"DeleteFile","path":"/"}"#,
            r#"{"type":"NewTab","extra":1}"#,
            r#"{"type":"CloseTab","tab_id":-1}"#,
            r#"{"type":"CloseTab","tab_id":"1"}"#,
            r#"{"type":"Navigate","tab_id":1}"#,
        ] {
            assert_eq!(parse(O, body), Err(IpcError::Malformed), "{body}");
        }
    }

    #[test]
    fn rejects_oversized_input() {
        let big = "a".repeat(MAX_INPUT_LEN + 1);
        let body = format!(r#"{{"type":"Navigate","tab_id":1,"input":"{big}"}}"#);
        assert_eq!(parse(O, &body), Err(IpcError::TooLarge));
    }

    #[test]
    fn scripts_escape_strings() {
        let js = call_script("setState", &["</script>\"'\n\u{2028}"]);
        assert!(js.contains(r#"\"'\n"#));
        assert!(!js.contains('\n'));
    }

    #[test]
    fn strict_argument_types() {
        for body in [
            r#"{"type":"ClearData","history":true,"cookies":true,"cache":true,"range":"forever"}"#,
            r#"{"type":"RevealDownload","id":"/etc/passwd"}"#,
            r#"{"type":"RevealDownload","path":"/etc/passwd"}"#,
            r#"{"type":"SetOverlay","open":1}"#,
            r#"[{"type":"NewTab"}]"#,
            r#"{"type":"NewTab"}{"type":"NewTab"}"#,
            r#"{"type":"newtab"}"#,
        ] {
            assert_eq!(parse(O, body), Err(IpcError::Malformed), "{body}");
        }
    }

    /// 正しいメッセージをランダムに壊しても、パニックせず、許可した命令以外は生まれないこと。
    #[test]
    fn fuzz_never_panics() {
        let seeds = [
            r#"{"type":"Navigate","tab_id":3,"input":"example.com"}"#,
            r#"{"type":"ClearData","history":true,"cookies":false,"cache":true,"range":"all"}"#,
            r#"{"type":"CloseTab","tab_id":18446744073709551615}"#,
        ];
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut rnd = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        for i in 0..20_000 {
            let mut b = seeds[i % seeds.len()].as_bytes().to_vec();
            for _ in 0..=rnd(4) {
                if b.is_empty() {
                    break;
                }
                let at = rnd(b.len());
                match rnd(4) {
                    0 => b[at] = rnd(256) as u8,
                    1 => {
                        b.remove(at);
                    }
                    2 => b.insert(at, b"{}[]\",:0-\\"[rnd(10)]),
                    _ => b.truncate(at),
                }
            }
            let _ = parse(O, &String::from_utf8_lossy(&b));
        }
        let deep = "[".repeat(8000);
        assert_eq!(parse(O, &deep), Err(IpcError::Malformed));
    }
}
