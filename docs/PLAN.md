# Glide プラン v2（レビュー反映版）

## Context
- `CLAUDE.md` の依頼：①既存ブラウザの仕組みリサーチ ②Rust vs Swift のメリデメ ③基本ブラウザ作成のフェーズ別プラン。
- v1 へのレビュー（総合78点）を反映。主な修正：Rust採用理由の明記 / WebView構成をPhase 1で試作検証 / Cookie・セッション管理 / セキュリティ設計の独立フェーズ化 / 機能の網羅 / 署名・公証 / 現実的な工数。
- リポジトリ現状：`CLAUDE.md` / `README.md` / `.gitignore` のみ。`VERSION`・`graphify-out/` 未作成。`cargo` 未インストール。
- 対象：macOS arm64 のみ。

---

## 1. 既存ブラウザの仕組み（要点）

| ブラウザ | エンジン | UI層 | プロセス構造 |
|---|---|---|---|
| Safari | WebKit | AppKit/Swift | UI / WebContent / Network / GPU 分離 |
| Chrome / Arc / Brave | Chromium | C++（Arc は Swift） | Browser / Renderer(タブ毎) / GPU / Network |
| Firefox | Gecko | C++/Rust/JS | Parent / Content 複数 / GPU / Socket |
| Orion | WebKit | Swift | Safari 系 |
| Servo | Servo(Rust) | 実験的 | 未成熟 |

共通構造：①エンジン（自作しない）②外枠UI（タブ・アドレスバー）③プロセス分離とサンドボックス ④永続化（SQLite・WebsiteDataStore）。

**結論：WKWebView（WebKit）を埋め込み、外枠を Rust で作る。** プロセス分離・サンドボックスは WebKit が担う。

---

## 2. Rust vs Swift と最終判断

| 項目 | Rust | Swift |
|---|---|---|
| メモリ安全 | コンパイル時保証（所有権） | ARC（安全だが循環参照に注意） |
| 速度 | 高速 | 高速 |
| macOS API / WKWebView | `wry` / `objc2` 経由（一部 `unsafe`） | 標準API で直接 |
| UI開発 | 難しめ（SwiftUI不可） | SwiftUI / AppKit |
| ビルド | Cargo（Xcode不要） | Xcode / SwiftPM |
| Apple新API追従 | 間接的・遅れる | 即時 |
| 将来の他OS | 容易 | 困難 |
| 資産 | `adblock-rust`, `rusqlite`, `url` | SQLite.swift 等 |

**最終判断：Rust を採用**（`CLAUDE.md` の要件）。理由を `README.md` に明記する：
1. 履歴・Cookie・ダウンロード・URL解析・広告ブロックなど「信頼できない入力を扱う本体ロジック」をメモリ安全に書ける
2. `adblock-rust`（Brave製）を直接使える
3. ロジック層を OS 非依存に保てる（将来の移植余地）
4. Cargo 単体でビルド・CI が完結

**代償として受け入れること**：macOS統合部分は `objc2` で冗長になる、新API追従が遅れる。→ macOS依存コードは `src/platform/macos/` に隔離する。

---

## 3. アーキテクチャ

### 3.1 ライブラリと責任範囲
| ライブラリ | 担当 | 備考 |
|---|---|---|
| `tao` | ウィンドウ・イベントループ | `wry`/`muda` と同じ Tauri 製で統合しやすいため採用。`winit` は wry 公式例でも使えるが、メニュー・macOS固有設定は tao の方が揃っている（Phase 1 で一度比較メモを残す） |
| `wry` | WebView 生成、ナビゲーション、IPC、ダウンロード（`with_download_started_handler` 等）、新規ウィンドウ要求、カスタムプロトコル | **まず wry の API で実現できるか確認するのが原則** |
| `objc2-web-kit` / `objc2-app-kit` | wry に無いものだけ：`WKWebsiteDataStore`（Cookie/データ削除・非永続ストア）、`WKUIDelegate` の権限要求、ページ内検索、ズーム、`NSVisualEffectView`、印刷 | `wry` の `WebViewExtMacOS` から `WKWebView` を取得して操作 |
| `muda` | メニューバー・ショートカット | |
| `rusqlite` | 履歴・ブックマーク・セッション | |
| `serde` / `toml` | IPCメッセージ、設定 | |
| `url` | URL判定・正規化 | |

### 3.2 UI方式
| 方式 | メリット | デメリット |
|---|---|---|
| AppKit ネイティブ | macOS親和性最高 | UI構築が重い（Rustだと特に） |
| **HTML/CSS の UI WebView ＋ コンテンツ WebView（採用）** | デザイン自由度が高い、Arc的UI | 複数WebViewのフォーカス・重なり・リサイズが複雑 |
| 単一WebView中心 | 構造が単純 | ブラウザUIとWebページの信頼境界が混ざる（不採用） |

**リスク対策：Phase 1 で「UI WebView 1枚＋コンテンツ WebView 3枚」の切替・リサイズ・フォーカスを試作検証**。問題が出たらアドレスバーだけ AppKit (`NSTextField`) に寄せる案に切替。

### 3.3 信頼境界（重要）
```
[UI WebView]  glide:// カスタムプロトコルのローカルHTMLのみ。IPC 有効。外部URLへ遷移禁止。
     │ JSON（型付き enum、serde で厳密パース）
[Rust 本体]   すべての命令を検証してから実行
     │
[コンテンツ WebView]  外部サイト。IPC 無効。UI用 JS ブリッジを一切注入しない。
```
- IPC は `enum UiCommand { Navigate{tab_id, input}, NewTab, CloseTab{tab_id}, ... }` に限定。ファイルパス・SQL・任意JSを UI から受け取らない。
- 未知の命令・存在しない `tab_id` は破棄してログ。

### 3.4 タブとメモリ
- `Tab { id, url, title, favicon, load_state, progress, webview: Option<WebView> }`
- 閉じたら WebView を drop（参照を残さない）。
- 一定時間非アクティブなタブは WebView を破棄し URL だけ保持（サスペンド）→ 選択時に再読込。

### 3.5 ディレクトリ
```
glide/
  Cargo.toml  Cargo.lock  VERSION  package.sh
  src/main.rs
  src/app.rs          # 状態管理
  src/tabs.rs         # Tab, サスペンド
  src/ipc.rs          # UiCommand / UiEvent と検証
  src/storage.rs      # SQLite
  src/security.rs     # URLスキーム判定、ダウンロード名検証
  src/platform/macos/ # objc2 を使うコードはここだけ
  ui/                 # タブバー・アドレスバー HTML/CSS/JS
  assets/Info.plist  assets/Glide.entitlements  assets/icon.icns
```

---

## 4. フェーズ別プラン（各フェーズ末に動くものが1つ増える）

### Phase 0：環境構築（0.5日）
1. `rustup` 導入、`aarch64-apple-darwin` 確認、`rust-toolchain.toml` でバージョン固定
2. `cargo init`、`VERSION` に `v0.1.0`、`.gitignore` に `target/` `*.dmg`
3. `README.md` に Rust 採用理由（§2）を記載
- ✅ `cargo run` で Hello World

### Phase 1：WKWebView表示＋構成の試作（0.5〜1日）
1. `tao` ウィンドウ + `wry` で `https://example.com` 表示
2. 試作：UI WebView 1枚＋コンテンツ WebView 3枚を切替・リサイズ・フォーカス
3. tao vs winit の比較メモを `docs/decisions.md` に残す
- ✅ Webページ表示、複数WebView切替で破綻しないことを確認

### Phase 2：アドレスバー・戻る/進む/再読込（1〜2日）
1. `glide://ui` で UI を配信、型付き IPC（§3.3）
2. URL入力→遷移、非URLは検索エンジンへ
3. URL・タイトル・読み込み状態を UI へ通知
- ✅ URLを打って移動・戻れる

### Phase 3：タブ管理（2〜3日）
1. `Tab` 構造体（URL/タイトル/状態/進捗/favicon）
2. 新規・閉じる・切替（`Cmd+T/W/1..9`）、バックグラウンド読み込み
3. 読み込み失敗ページ、WebContent プロセス終了時の再読込
4. 閉じたタブの WebView 破棄、非アクティブタブのサスペンド
- ✅ 20タブ開いて切替・閉じてもメモリが戻る

### Phase 4：UIデザイン・macOS統合（1〜2日、Phase 3 と並行可）
1. `muda` メニュー・ショートカット
2. 透過・角丸・タイトルバー統合、ダークモード追従
3. 全画面表示
- ✅ Safari並みに自然なウィンドウ

### Phase 5：履歴・ブックマーク・Cookie・セッション（2日）
1. 履歴（SQLite）とアドレスバー候補、履歴削除
2. ブックマーク
3. Cookie永続化は `WKWebsiteDataStore.default`、サイトデータ/キャッシュ削除UI
4. プライベートウィンドウ：`WKWebsiteDataStore.nonPersistent` ＋ 履歴を書かない
5. 前回セッション復元
- ✅ 再起動でログイン状態・タブが残る。プライベートは残らない

### Phase 6：ダウンロード・検索・ズーム・基本操作（3〜5日）
1. ダウンロード管理（wry の download ハンドラ優先）、進捗表示
2. `Cmd+F` ページ内検索、`Cmd +/-/0` ズーム
3. ファイルアップロード（`<input type=file>`）
4. コンテキストメニュー（リンクを新規タブで開く等）
5. 印刷
- ✅ 落とす・探す・上げる・右クリックが動く

### Phase 7：ポップアップ・権限・外部リンク（1〜2日）
1. `window.open` / `target=_blank` を新規タブで開く（wry の new_window_req_handler）
2. カメラ・マイク・位置情報の権限ダイアログ、サイト毎に記憶
3. `mailto:` `zoom:` 等の外部スキームは確認ダイアログ後 `NSWorkspace` で開く
- ✅ OAuthポップアップのログイン、Meet のカメラ許可が動く

### Phase 8：セキュリティ・プライバシー（1〜2日）
1. 証明書エラーページ（既定はブロック、続行は明示操作）
2. HTTPS優先（http は警告表示）
3. ダウンロード：ファイル名サニタイズ（`/`・`..` 除去）、保存先を `~/Downloads` 配下に固定、quarantine 属性付与
4. IPC の fuzz 的な単体テスト（不正JSON・未知コマンド・偽 tab_id）
5. UI WebView から外部URLへの遷移禁止を検証
- ✅ §3.3 の信頼境界がテストで保証される

### Phase 9：広告ブロック（任意・2〜3日）
- `adblock-rust` で EasyList を変換 → `WKContentRuleList` に登録

### Phase 10：パッケージング・署名・公証（1日）
1. `package.sh`：`cargo build --release --target aarch64-apple-darwin` → `Glide.app/Contents/{Info.plist, MacOS/glide, Resources/icon.icns}` 組み立て
2. entitlements（Hardened Runtime、`com.apple.security.device.camera` / `audio-input`、ネットワーク）
3. 署名：開発時は ad-hoc（`codesign -s -`）。配布時は Developer ID 署名＋`notarytool` 公証＋`stapler`（アカウント情報は環境変数から読む。スクリプトに書かない）
4. `hdiutil` で `Glide-<VERSION>.dmg`（例 `Glide-v0.1.0.dmg`）
5. 将来：GitHub Actions で build / test / clippy / VERSION確認 / dmg生成 / リリース
- ✅ dmg から入れて起動できる

**合計目安：Phase 0〜8 + 10 で 約13〜20日**（Rust/wry 経験で変動）。Phase 9 は別途 2〜3日。

---

## 5. 変更・作成するファイル（実装時）
- 新規：`Cargo.toml`, `rust-toolchain.toml`, `VERSION`, `src/**`, `ui/*`, `assets/*`, `package.sh`, `docs/decisions.md`
- 更新：`.gitignore`, `README.md`（Rust採用理由）
- 個人情報は書かない。Bundle ID は汎用名（例 `app.glide.browser`）。署名IDは環境変数。

## 6. 検証方法
- 各フェーズの ✅ を `cargo run` で手動確認
- `cargo clippy -- -D warnings` / `cargo test`（URL判定・IPC検証・ダウンロード名サニタイズ・DB層）
- メモリ：Activity Monitor で 20 タブ開閉前後の使用量比較（Phase 3）
- Phase 10：`./package.sh` → dmg マウント → `/Applications` にコピー → 起動、`file` で `arm64` 確認、`codesign --verify --deep`、`spctl -a -vv`（公証時）
