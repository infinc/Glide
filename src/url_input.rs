//! アドレスバー入力の解釈と、コンテンツ WebView に許可する URL スキームの判定。

use url::Url;

/// 選べる検索エンジン (id, 表示名, 検索 URL)。
pub const ENGINES: &[(&str, &str, &str)] = &[
    ("duckduckgo", "DuckDuckGo", "https://duckduckgo.com/?q="),
    ("google", "Google", "https://www.google.com/search?q="),
    ("bing", "Bing", "https://www.bing.com/search?q="),
    ("ecosia", "Ecosia", "https://www.ecosia.org/search?q="),
];

pub fn search_url(engine: &str) -> &'static str {
    ENGINES.iter().find(|e| e.0 == engine).unwrap_or(&ENGINES[0]).2
}

/// アドレスバーから直接開いてよいスキーム。それ以外の入力は検索になる。
const TYPED_SCHEMES: &[&str] = &["http", "https", "about"];

/// アドレスバー入力を、読み込む URL に変換する。
/// - スキーム付きで許可されたもの → そのまま
/// - `example.com` / `localhost:3000` のような形 → `https://` / `http://` を補う
/// - それ以外 → 検索
pub fn resolve(input: &str, search_url: &str) -> String {
    let input = input.trim();
    if input.is_empty() {
        return "about:blank".to_string();
    }

    if let Ok(url) = Url::parse(input) {
        if is_typed_url(&url) && looks_like_explicit_url(input) {
            return url.into();
        }
        // `mailto:x` や `javascript:x` のような未許可スキームは URL として扱わず検索する。
        // ただし `localhost:3000` は「スキーム localhost」と解釈されるので、
        // `:` の後ろがポート番号っぽい場合だけ下のホスト判定に回す。
        let rest = &input[url.scheme().len() + 1..];
        let port_like = rest
            .split('/')
            .next()
            .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        if !port_like {
            return search(input, search_url);
        }
    }

    if !input.contains(char::is_whitespace) {
        let is_local = input.starts_with("localhost")
            || input.starts_with("127.0.0.1")
            || input.starts_with("[::1]");
        let scheme = if is_local { "http" } else { "https" };
        if let Ok(url) = Url::parse(&format!("{scheme}://{input}")) {
            if let Some(host) = url.host_str() {
                let has_dot_tld = host.contains('.') && !host.ends_with('.');
                if is_local || has_dot_tld || url.port().is_some() {
                    return url.into();
                }
            }
        }
    }

    search(input, search_url)
}

fn search(q: &str, search_url: &str) -> String {
    format!("{search_url}{}", encode_query(q))
}

/// `about:blank` のように `:` を含むもの、`http://...` のように `//` を含むものだけ
/// 明示的な URL とみなす (`localhost:3000` を `localhost` スキームと誤認しないため)。
fn looks_like_explicit_url(input: &str) -> bool {
    let lower = input.to_ascii_lowercase();
    lower.contains("://") || lower.starts_with("about:")
}

fn encode_query(q: &str) -> String {
    url::form_urlencoded::byte_serialize(q.as_bytes()).collect()
}

fn is_typed_url(u: &Url) -> bool {
    TYPED_SCHEMES.contains(&u.scheme()) && (u.scheme() != "about" || u.path() == "blank")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH_URL: &str = ENGINES[0].2;

    fn resolve(input: &str) -> String {
        super::resolve(input, SEARCH_URL)
    }

    #[test]
    fn engine_fallback() {
        assert!(search_url("google").contains("google.com"));
        assert_eq!(search_url("nope"), SEARCH_URL);
    }

    #[test]
    fn keeps_full_urls() {
        assert_eq!(
            resolve("https://example.com/a?b=1"),
            "https://example.com/a?b=1"
        );
        assert_eq!(resolve("http://example.com"), "http://example.com/");
        assert_eq!(resolve("about:blank"), "about:blank");
    }

    #[test]
    fn adds_scheme_to_domains() {
        assert_eq!(resolve("example.com"), "https://example.com/");
        assert_eq!(
            resolve("  rust-lang.org/learn "),
            "https://rust-lang.org/learn"
        );
        assert_eq!(resolve("localhost:3000"), "http://localhost:3000/");
        assert_eq!(resolve("127.0.0.1:8080/x"), "http://127.0.0.1:8080/x");
    }

    #[test]
    fn searches_everything_else() {
        assert_eq!(resolve("rust wry"), format!("{SEARCH_URL}rust+wry"));
        assert_eq!(resolve("hello"), format!("{SEARCH_URL}hello"));
        assert_eq!(resolve("a&b=c"), format!("{SEARCH_URL}a%26b%3Dc"));
    }

    #[test]
    fn refuses_dangerous_schemes() {
        for s in [
            "glide://localhost/index.html",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:a@b.c",
            "data:text/html,x",
            "about:config",
        ] {
            assert!(resolve(s).starts_with(SEARCH_URL), "{s}");
        }
    }

    #[test]
    fn empty_is_blank() {
        assert_eq!(resolve("   "), "about:blank");
    }
}
