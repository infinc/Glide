# Glide

macOS (arm64) 専用の、UI が綺麗で速く安全なブラウザ。Rust 製。WebKit (WKWebView) を埋め込み、外枠を Rust で実装する。

- 開発プラン: [docs/PLAN.md](docs/PLAN.md)
- バージョン: [VERSION](VERSION)

## なぜ Rust か（macOS 専用なのに Swift ではない理由）

1. 履歴・Cookie・ダウンロード・URL 解析・広告ブロックなど「信頼できない入力を扱う本体ロジック」をコンパイル時のメモリ安全保証つきで書ける
2. Brave 製の `adblock-rust` を直接使える
3. ロジック層を OS 非依存に保てる（将来の移植余地）
4. Cargo 単体でビルド・CI が完結する（Xcode プロジェクト不要）

受け入れる代償: macOS API は `objc2` 経由で冗長になり、Apple の新 API への追従は Swift より遅れる。macOS 依存コードは `src/platform/macos/` に隔離する。

## 開発

```bash
cargo run
```

```bash
cargo test                      # 単体テスト (URL 判定・IPC 検証・保存・ファイル名など)
cargo clippy --all-targets -- -D warnings
```

`GLIDE_SMOKE=1 cargo run` で、標準入力から操作できる自動テスト用モードになる (開発ビルドのみ。命令は [src/smoke.rs](src/smoke.rs))。`GLIDE_DATA_DIR` を指定すると、履歴とダウンロードの保存先をそのフォルダに変えられる。

### dmg の作成

```bash
./package.sh
```

`Glide-<VERSION>.dmg` ができる。配布用の署名は `CODESIGN_IDENTITY` を指定する (未指定なら ad-hoc 署名で、ほかの Mac では開く際に警告が出る)。

### ショートカット

| 操作 | キー |
|---|---|
| 新規タブ / 閉じる / 選択 / 前後 | ⌘T / ⌘W / ⌘1–9 / ⇧⌘[ ⇧⌘] |
| 新規ウインドウ / プライベート | ⌘N / ⇧⌘N |
| アドレスバー / 再読込 / 中止 | ⌘L / ⌘R / ⌘. |
| 戻る / 進む | ⌘[ / ⌘] |
| ページ内検索 / 次 / 前 | ⌘F / ⌘G / ⇧⌘G |
| 拡大 / 縮小 / 元に戻す | ⌘+ / ⌘- / ⌘0 |
| ブックマークに追加 / 一覧 | ⌘D / ⌥⌘B |
| 履歴 / ダウンロード / 設定 / プリント | ⌘Y / ⌥⌘L / ⌘, / ⌘P |

### データの保存場所

- 履歴・ブックマーク・設定・前回のタブ: `~/Library/Application Support/Glide/glide.sqlite3`
- Cookie とキャッシュ: macOS の WebKit が管理 (設定画面から消去できる)
- プライベートウインドウ: 履歴・Cookie・サイトの権限は保存しない

### 進捗

Phase 0〜8 を実装済み。未対応: 位置情報 (macOS の WKWebView に公開 API が無い)、Phase 9 の広告ブロック、Phase 10 の公証。
