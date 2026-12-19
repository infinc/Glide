//! 信頼できない入力 (URL・ファイル名) の安全判定。

use std::path::{Path, PathBuf};

use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavDecision {
    Allow,
    /// 確認してから外部アプリで開く (`mailto:` など)
    External,
    Block,
}

/// 確認ダイアログすら出さずに拒否するスキーム。ローカルファイルや共有マウント、
/// スクリプト実行につながるもの。
const BLOCKED_SCHEMES: &[&str] = &[
    "file", "glide", "javascript", "vbscript", "view-source", "smb", "afp", "nfs", "cifs", "ftp",
    "ssh", "telnet", "x-man-page", "help", "applescript", "shortcuts", "x-apple.systempreferences",
];

/// ページ内の遷移をどう扱うか。
pub fn classify(url: &str, main_frame: bool) -> NavDecision {
    let Ok(u) = Url::parse(url) else { return NavDecision::Block };
    match u.scheme() {
        "http" | "https" | "blob" => NavDecision::Allow,
        "about" if matches!(u.path(), "blank" | "srcdoc") => NavDecision::Allow,
        "about" => NavDecision::Block,
        // data: のトップレベル遷移はフィッシングに使われるので、他のブラウザ同様に拒否する
        "data" if !main_frame => NavDecision::Allow,
        "data" => NavDecision::Block,
        s if BLOCKED_SCHEMES.contains(&s) => NavDecision::Block,
        _ => NavDecision::External,
    }
}

/// 権限や証明書例外を覚える単位。
pub fn origin_of(scheme: &str, host: &str, port: i64) -> String {
    let default = matches!((scheme, port), (_, 0) | ("https", 443) | ("http", 80));
    if default { format!("{scheme}://{host}") } else { format!("{scheme}://{host}:{port}") }
}

/// `host:port` (証明書例外のキー)。
pub fn host_port(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    Some(format!("{}:{}", u.host_str()?, u.port_or_known_default()?))
}

/// サーバーが提案したファイル名を、1 個の安全なファイル名にする。
pub fn sanitize_filename(name: &str) -> String {
    // どちらの区切り文字でも最後の要素だけを使う (`../../x` や `C:\x` 対策)
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = last
        .chars()
        .filter(|c| !c.is_control())
        // 文字の並びを反転させて拡張子を偽装する制御文字など
        .filter(|c| !matches!(*c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'))
        .map(|c| if c == ':' { '-' } else { c })
        .collect();
    // 先頭のドットは隠しファイルになる
    let cleaned = cleaned.trim().trim_start_matches('.').trim();
    if cleaned.is_empty() {
        return "download".into();
    }
    limit_len(cleaned, 200)
}

/// 拡張子を残したままバイト長を制限する。
fn limit_len(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 20 => name.split_at(i),
        _ => (name, ""),
    };
    let mut end = max - ext.len();
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ext}", &stem[..end])
}

/// `dir` の直下で、既存ファイルを上書きしないパスを選ぶ。
pub fn unique_path(dir: &Path, suggested: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let name = sanitize_filename(suggested);
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name.as_str(), ""),
    };
    let mut path = dir.join(&name);
    let mut n = 1;
    // symlink_metadata: 壊れたシンボリックリンクも「存在する」とみなす
    while std::fs::symlink_metadata(&path).is_ok() || taken(&path) {
        path = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    path
}

/// ダウンロードしたファイルに検疫属性を付け、開くときに Gatekeeper の検査を受けさせる。
pub fn set_quarantine(path: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let value = format!("0081;{secs:08x};Glide;");
    let cpath = CString::new(path.as_os_str().as_bytes())?;
    let rc = unsafe {
        libc::setxattr(
            cpath.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_schemes() {
        use NavDecision::*;
        for (url, main, want) in [
            ("https://a.example/", true, Allow),
            ("http://a.example/", true, Allow),
            ("about:blank", true, Allow),
            ("about:srcdoc", false, Allow),
            ("about:config", true, Block),
            ("data:text/html,x", true, Block),
            ("data:text/html,x", false, Allow),
            ("file:///etc/passwd", true, Block),
            ("FILE:///etc/passwd", true, Block),
            ("glide://localhost/index.html", true, Block),
            ("glide://localhost/index.html", false, Block),
            ("javascript:alert(1)", true, Block),
            ("smb://host/share", true, Block),
            ("mailto:a@b.c", true, External),
            ("zoommtg://x", true, External),
            ("not a url", true, Block),
        ] {
            assert_eq!(classify(url, main), want, "{url}");
        }
    }

    #[test]
    fn filenames_cannot_escape() {
        for (input, want) in [
            ("report.pdf", "report.pdf"),
            ("../../etc/passwd", "passwd"),
            ("/etc/passwd", "passwd"),
            ("..\\..\\evil.exe", "evil.exe"),
            ("..", "download"),
            ("", "download"),
            (".zshrc", "zshrc"),
            ("a\0b\n.txt", "ab.txt"),
            ("a:b.txt", "a-b.txt"),
            ("photo\u{202E}gnp.app", "photognp.app"),
            ("資料.pdf", "資料.pdf"),
        ] {
            assert_eq!(sanitize_filename(input), want, "{input:?}");
        }
    }

    #[test]
    fn long_filenames_keep_extension() {
        let s = sanitize_filename(&format!("{}.pdf", "あ".repeat(300)));
        assert!(s.len() <= 200 && s.ends_with(".pdf"));
        assert!(sanitize_filename(&"x".repeat(999)).len() <= 200);
    }

    #[test]
    fn never_overwrites() {
        let dir = std::env::temp_dir().join(format!("glide-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        assert_eq!(unique_path(&dir, "a.txt", |_| false), dir.join("a (1).txt"));
        // 進行中のダウンロードが予約した名前も避ける
        let reserved = dir.join("a (1).txt");
        assert_eq!(unique_path(&dir, "a.txt", |p| p == reserved), dir.join("a (2).txt"));
        assert_eq!(unique_path(&dir, "../b", |_| false), dir.join("b"));
        set_quarantine(&dir.join("a.txt")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn origins() {
        assert_eq!(origin_of("https", "a.example", 0), "https://a.example");
        assert_eq!(origin_of("https", "a.example", 8443), "https://a.example:8443");
        assert_eq!(host_port("https://a.example/x").as_deref(), Some("a.example:443"));
        assert_eq!(host_port("about:blank"), None);
    }
}
