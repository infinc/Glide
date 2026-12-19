"use strict";
// Glide ブラウザ UI。Rust 本体とは window.ipc.postMessage(JSON) だけでやり取りする。
// ページ由来の文字列 (タイトル・URL) は必ず textContent で入れ、HTML として解釈させない。
(() => {
  const $ = (id) => document.getElementById(id);
  const send = (type, args = {}) => window.ipc.postMessage(JSON.stringify({ type, ...args }));

  // 要素を作る。props は DOM プロパティ、文字列の子はテキストになる
  const h = (tag, props = {}, ...children) => {
    const el = document.createElement(tag);
    for (const [k, v] of Object.entries(props)) {
      if (k === "on") for (const [ev, fn] of Object.entries(v)) el.addEventListener(ev, fn);
      else if (k === "aria") el.setAttribute("aria-label", v);
      else el[k] = v;
    }
    el.append(...children.filter((c) => c != null));
    return el;
  };
  const SVG = "http://www.w3.org/2000/svg";
  const icon = (d) => {
    const svg = document.createElementNS(SVG, "svg");
    svg.setAttribute("viewBox", "0 0 16 16");
    const p = document.createElementNS(SVG, "path");
    p.setAttribute("d", d);
    svg.append(p);
    return svg;
  };
  const I = {
    close: "m4 4 8 8M12 4l-8 8",
    search: "M7 2.5a4.5 4.5 0 1 1 0 9 4.5 4.5 0 0 1 0-9M10.5 10.5 14 14",
    clock: "M8 2a6 6 0 1 1 0 12A6 6 0 0 1 8 2M8 5v3.2l2 1.3",
    star: "m8 2 1.8 3.8 4.2.5-3.1 2.9.8 4.1L8 11.3l-3.7 2 .8-4.1L2 6.3l4.2-.5z",
    folder: "M2 4.5h4l1.5 1.5H14v6.5H2z",
    globe: "M8 2a6 6 0 1 1 0 12A6 6 0 0 1 8 2M2 8h12M8 2c2 2 2.5 4 2.5 6S10 12 8 14M8 2C6 4 5.5 6 5.5 8S6 12 8 14",
  };

  let state = { tabs: [], active: null, can_go_back: false, can_go_forward: false, security: "none" };
  let home = { bookmarks: [], top: [] };
  let downloads = [];
  let typing = false;     // アドレスバーを編集中は URL で上書きしない
  let panel = null;       // 開いているパネル名
  let suggestions = [];
  let selected = -1;

  const activeTab = () => state.tabs.find((t) => t.id === state.active) || null;
  const displayUrl = (url) => (url === "about:blank" ? "" : url);
  const isHome = (t) => !!t && t.url === "about:blank" && !t.loading && !t.error;
  const host = (url) => { try { return new URL(url).host; } catch { return url; } };
  const go = (url) => { const t = activeTab(); if (t) send("Navigate", { tab_id: t.id, input: url }); };

  // ---------- タブ ----------
  // クリックの途中で要素が作り直されないよう、既存の要素を更新する
  const tabEls = new Map();

  function makeTab(id) {
    const favicon = h("img", { className: "favicon none", alt: "" });
    favicon.addEventListener("error", () => { favicon.removeAttribute("src"); favicon.classList.add("none"); });
    const title = h("span", { className: "title" });
    const close = h("button", {
      className: "icon close", title: "タブを閉じる (⌘W)", aria: "タブを閉じる", tabIndex: -1,
      on: { click: (e) => { e.stopPropagation(); send("CloseTab", { tab_id: id }); } },
    }, icon(I.close));
    const el = h("div", {
      className: "tab",
      on: {
        mousedown: (e) => { if (e.button === 0 && !e.target.closest(".close")) send("SelectTab", { tab_id: id }); },
        auxclick: (e) => { if (e.button === 1) send("CloseTab", { tab_id: id }); },
      },
    }, h("span", { className: "spinner" }), favicon, title, close);
    el.setAttribute("role", "tab");
    return { el, favicon, title };
  }

  function renderTabs() {
    const ids = new Set(state.tabs.map((t) => t.id));
    for (const [id, t] of tabEls) if (!ids.has(id)) { t.el.remove(); tabEls.delete(id); }
    state.tabs.forEach((tab, i) => {
      if (!tabEls.has(tab.id)) tabEls.set(tab.id, makeTab(tab.id));
      const { el, favicon, title } = tabEls.get(tab.id);
      el.classList.toggle("active", tab.id === state.active);
      el.classList.toggle("loading", tab.loading);
      el.classList.toggle("suspended", tab.suspended);
      el.setAttribute("aria-selected", String(tab.id === state.active));
      el.title = tab.title;
      if (title.textContent !== tab.title) title.textContent = tab.title;
      if (favicon.dataset.url !== (tab.favicon || "")) {
        favicon.dataset.url = tab.favicon || "";
        favicon.classList.toggle("none", !tab.favicon);
        if (tab.favicon) favicon.src = tab.favicon; else favicon.removeAttribute("src");
      }
      if (els.tabs.children[i] !== el) els.tabs.insertBefore(el, els.tabs.children[i] || null);
    });
  }

  // ---------- 全体 ----------
  const els = Object.fromEntries(
    ["tabs", "tabstrip", "back", "forward", "reload", "address", "security", "zoom", "star", "progress",
     "suggestions", "panel", "page", "findbar", "find", "backdrop", "menu", "downloads", "toast"].map((id) => [id, $(id)]));

  const LOCK = "M3 7V5a3 3 0 0 1 6 0v2h.5A1.5 1.5 0 0 1 11 8.5v3A1.5 1.5 0 0 1 9.5 13h-7A1.5 1.5 0 0 1 1 11.5v-3A1.5 1.5 0 0 1 2.5 7zm1.4 0h3.2V5a1.6 1.6 0 0 0-3.2 0z";
  const SECURITY = {
    secure: ["", "安全な接続 (HTTPS)"],
    mixed: ["一部が保護されていません", "ページの一部が暗号化されずに読み込まれました"],
    insecure: ["保護されていない通信", "このページとの通信は暗号化されていません。パスワードなどを入力しないでください"],
    certificate_exception: ["証明書エラー", "証明書の問題を無視して開いています。通信を盗み見られる可能性があります"],
  };

  let shownSecurity = null;
  function renderSecurity() {
    const kind = typing ? "none" : state.security;
    if (kind === shownSecurity) return;
    shownSecurity = kind;
    els.security.className = kind;
    const [label, title] = SECURITY[kind] || ["", ""];
    els.security.title = title;
    if (kind === "secure") {
      const svg = icon(LOCK);
      svg.setAttribute("viewBox", "0 0 12 14");
      els.security.replaceChildren(svg);
    } else els.security.textContent = label;
  }

  function render() {
    renderTabs();
    const tab = activeTab();
    document.body.classList.toggle("private", !!state.private);
    document.body.classList.toggle("fullscreen", !!state.fullscreen);
    $("private-badge").hidden = !state.private;
    els.back.disabled = !state.can_go_back;
    els.forward.disabled = !state.can_go_forward;
    els.reload.disabled = isHome(tab);
    els.reload.classList.toggle("loading", !!tab && tab.loading);
    els.reload.title = tab && tab.loading ? "中止 (⌘.)" : "再読み込み (⌘R)";
    if (!typing) els.address.value = tab ? displayUrl(tab.url) : "";
    renderSecurity();
    els.star.hidden = !tab || !/^https?:/.test(tab.url);
    els.star.classList.toggle("on", !!state.bookmarked);
    els.star.title = state.bookmarked ? "ブックマークを外す (⌘D)" : "ブックマークに追加 (⌘D)";
    els.zoom.hidden = !tab || tab.zoom === 100;
    if (tab) els.zoom.textContent = `${tab.zoom}%`;
    els.progress.classList.toggle("loading", !!tab && tab.loading);
    els.progress.style.width = tab && tab.loading ? `${Math.max(8, tab.progress * 100)}%` : "0";
    renderPage(tab);
  }

  // ---------- 新しいタブ・エラー画面 ----------
  let pageKey = "";
  function renderPage(tab) {
    const key = !tab ? "" : tab.error ? JSON.stringify([tab.id, tab.error]) : isHome(tab) ? JSON.stringify(["home", state.private, home]) : "";
    if (key === pageKey) return;
    pageKey = key;
    els.page.hidden = !key;
    if (key) els.page.replaceChildren(tab.error ? errorPage(tab) : homePage());
  }

  function siteRow(p, kind) {
    return h("button", { className: "row", title: p.url, on: { click: () => go(p.url) } },
      icon(kind), h("span", { className: "main" },
        h("span", { className: "t" }, p.title || p.url), h("span", { className: "u" }, host(p.url))));
  }

  function homePage() {
    const el = h("div", { className: "home" });
    if (state.private) {
      el.append(h("h1", {}, "プライベートウインドウ"),
        h("p", {}, "ここで見たページ、Cookie、サイトの権限は、ウインドウを閉じると消えます。ダウンロードしたファイルと、追加したブックマークは残ります。"));
    }
    if (home.bookmarks.length) el.append(h("h2", {}, "ブックマーク"), h("div", { className: "grid" }, ...home.bookmarks.map((b) => siteRow(b, I.star))));
    if (home.top.length) el.append(h("h2", {}, "よく見るページ"), h("div", { className: "grid" }, ...home.top.map((p) => siteRow(p, I.globe))));
    if (!state.private && !home.bookmarks.length && !home.top.length) {
      el.append(h("h1", {}, "新しいタブ"), h("p", {}, "上のアドレスバーに URL か検索したい言葉を入力してください。ページを ⌘D でブックマークすると、ここに並びます。"));
    }
    return el;
  }

  function errorPage(tab) {
    const { kind, url, detail } = tab.error;
    const site = host(url);
    const retry = h("button", { className: "btn primary", on: { click: () => send("Reload", { tab_id: tab.id }) } }, "再読み込み");
    const back = state.can_go_back
      ? h("button", { className: "btn primary", on: { click: () => send("Back", { tab_id: tab.id }) } }, "前のページに戻る")
      : h("button", { className: "btn primary", on: { click: () => send("CloseTab", { tab_id: tab.id }) } }, "タブを閉じる");
    if (kind === "certificate") {
      return h("div", { className: "error certificate" },
        h("h1", {}, "この接続は安全ではありません"),
        h("p", {}, `${site} の証明書を確認できませんでした。なりすましや、通信を盗み見ようとする第三者の可能性があります。パスワードやカード番号を入力しないでください。`),
        h("p", { className: "detail" }, detail),
        h("div", { className: "actions" }, back,
          h("button", { className: "btn danger", on: { click: () => send("ProceedInsecure", { tab_id: tab.id }) } }, "危険を承知で開く")));
    }
    if (kind === "crash") {
      return h("div", { className: "error" }, h("h1", {}, "ページが繰り返し停止しました"),
        h("p", {}, `${site} の表示中に問題が続いたため、自動の再読み込みを止めました。`),
        h("div", { className: "actions" }, retry));
    }
    const http = url.startsWith("https://")
      ? h("button", { className: "btn", title: "通信は暗号化されません", on: { click: () => go("http://" + url.slice(8)) } }, "暗号化なし (http) で試す") : null;
    return h("div", { className: "error" }, h("h1", {}, `${site} を開けません`),
      h("p", {}, "アドレスの間違いか、サイトの停止、インターネット接続の問題が考えられます。"),
      h("p", { className: "detail" }, detail), h("div", { className: "actions" }, retry, http));
  }

  // ---------- 重ねて表示するもの ----------
  // 開いている間だけ UI WebView をウィンドウ全体に広げてもらう
  let overlay = false;
  function syncOverlay() {
    const open = !!panel || !els.suggestions.hidden || !els.toast.hidden;
    els.backdrop.hidden = !panel && els.suggestions.hidden;
    if (open !== overlay) { overlay = open; send("SetOverlay", { open }); }
  }

  // ---------- アドレスバー ----------
  function hideSuggestions() {
    suggestions = []; selected = -1;
    els.suggestions.hidden = true;
    els.address.setAttribute("aria-expanded", "false");
    syncOverlay();
  }

  function showSuggestions(items) {
    suggestions = items; selected = -1;
    els.suggestions.replaceChildren(...items.map((s, i) => {
      const li = h("li", { on: {
        mousedown: (e) => { e.preventDefault(); submit(s.url); },
        mousemove: () => { if (selected !== i) select(i, false); },
      } }, icon(s.bookmarked ? I.star : I.clock), h("span", { className: "s-title" }, s.title || host(s.url)), h("span", { className: "s-url" }, s.url));
      li.setAttribute("role", "option");
      return li;
    }));
    const r = $("address-form").getBoundingClientRect();
    els.suggestions.style.left = `${r.left}px`;
    els.suggestions.style.width = `${r.width}px`;
    els.suggestions.hidden = !items.length;
    els.address.setAttribute("aria-expanded", String(items.length > 0));
    syncOverlay();
  }

  function select(i, fill = true) {
    selected = i;
    [...els.suggestions.children].forEach((li, n) => { li.classList.toggle("selected", n === i); li.setAttribute("aria-selected", String(n === i)); });
    if (fill && suggestions[i]) els.address.value = suggestions[i].url;
  }

  function submit(text) {
    const tab = activeTab();
    if (!tab || !text.trim()) return;
    typing = false;
    els.address.value = text;
    send("Navigate", { tab_id: tab.id, input: text });
    els.address.blur();
    send("FocusContent");
  }

  $("address-form").addEventListener("submit", (e) => { e.preventDefault(); submit(els.address.value); });
  els.address.addEventListener("focus", () => { typing = true; closePanel(); renderSecurity(); requestAnimationFrame(() => els.address.select()); });
  els.address.addEventListener("blur", () => { typing = false; hideSuggestions(); render(); });
  els.address.addEventListener("input", () => {
    if (els.address.value.trim()) send("Suggest", { query: els.address.value }); else hideSuggestions();
  });
  els.address.addEventListener("keydown", (e) => {
    if (e.isComposing || e.keyCode === 229) return; // 日本語変換中の Enter や矢印は無視
    if (e.key === "Escape") {
      e.preventDefault();
      if (suggestions.length) return hideSuggestions();
      typing = false; els.address.blur(); send("FocusContent");
    } else if ((e.key === "ArrowDown" || e.key === "ArrowUp") && suggestions.length) {
      e.preventDefault();
      const n = suggestions.length;
      select(e.key === "ArrowDown" ? (selected + 1) % n : (selected <= 0 ? n : selected) - 1);
    }
  });

  // ---------- パネル ----------
  const panelHead = (title, ...actions) => h("header", {}, h("h2", {}, title), ...actions,
    h("button", { className: "icon", title: "閉じる (esc)", aria: "閉じる", on: { click: closePanel } }, icon(I.close)));
  const removeButton = (label, fn) => h("button", { className: "icon", title: label, aria: label, on: { click: (e) => { e.stopPropagation(); fn(e); } } }, icon(I.close));
  // 行全体がリンクで、右端に削除ボタンがある
  const linkRow = (p, kind, sub, label, onRemove) => {
    const open = () => { closePanel(); go(p.url); };
    const row = h("div", { className: "row", tabIndex: 0, title: p.url, on: { click: open, keydown: (e) => { if (e.key === "Enter" && e.target === row) open(); } } },
      icon(kind), h("span", { className: "main" }, h("span", { className: "t" }, p.title || p.url), h("span", { className: "u" }, sub)),
      removeButton(label, () => onRemove(row)));
    row.setAttribute("role", "link");
    return row;
  };

  const PANELS = {
    menu() {
      const item = (label, key, fn) => h("button", { className: "row", on: { click: () => { closePanel(); fn(); } } }, h("span", { className: "main" }, label), h("kbd", {}, key));
      return [
        item("新規タブ", "⌘T", () => send("NewTab")),
        item("新規ウインドウ", "⌘N", () => send("NewWindow")),
        item("新規プライベートウインドウ", "⇧⌘N", () => send("NewPrivateWindow")),
        h("div", { className: "sep" }),
        item("履歴", "⌘Y", () => openPanel("history")),
        item("ブックマーク", "⌥⌘B", () => openPanel("bookmarks")),
        item("ダウンロード", "⌥⌘L", () => openPanel("downloads")),
        h("div", { className: "sep" }),
        item("設定", "⌘,", () => openPanel("settings")),
      ];
    },
    history() {
      send("GetHistory", { query: "" });
      return [panelHead("履歴"),
        h("input", { className: "search", placeholder: "履歴を検索", on: { input: (e) => send("GetHistory", { query: e.target.value }) } }),
        h("div", { className: "body" })];
    },
    bookmarks() { send("GetBookmarks"); return [panelHead("ブックマーク"), h("div", { className: "body" })]; },
    downloads() {
      const clear = h("button", { className: "btn", on: { click: () => send("ClearDownloads") } }, "完了分を消す");
      setTimeout(renderDownloads);
      return [panelHead("ダウンロード", clear), h("div", { className: "body" })];
    },
    settings() { send("GetSettings"); return [panelHead("設定"), h("div", { className: "body form" })]; },
  };

  const body = () => els.panel.querySelector(".body");
  const empty = (text) => h("div", { className: "empty" }, text);

  function openPanel(name) {
    if (!PANELS[name]) return;
    hideSuggestions();
    panel = name;
    els.panel.className = name;
    els.panel.replaceChildren(...PANELS[name]());
    els.panel.hidden = false;
    els.menu.classList.toggle("open", name === "menu");
    els.downloads.classList.toggle("open", name === "downloads");
    if (name === "downloads") $("dl-badge").hidden = !downloads.some((d) => d.state === "active");
    syncOverlay();
    const first = els.panel.querySelector("input.search, button.row");
    if (first) first.focus({ preventScroll: true });
  }

  function closePanel() {
    if (!panel) return;
    panel = null;
    els.panel.hidden = true;
    els.menu.classList.remove("open");
    els.downloads.classList.remove("open");
    syncOverlay();
    send("FocusContent");
  }

  const size = (n) => n >= 1e9 ? `${(n / 1e9).toFixed(1)} GB` : n >= 1e6 ? `${(n / 1e6).toFixed(1)} MB` : `${Math.ceil(n / 1e3)} KB`;
  const DL = { done: "完了", failed: "失敗しました", cancelled: "取り消しました" };

  function renderDownloads() {
    if (panel !== "downloads") return;
    body().replaceChildren(...(downloads.length ? [...downloads].reverse().map((d) => {
      const active = d.state === "active";
      const text = active ? (d.total > 0 ? `${size(d.received)} / ${size(d.total)}` : size(d.received)) : `${DL[d.state]}${d.state === "done" ? ` — ${size(d.received)}` : ""}`;
      const bar = active && d.total > 0 ? h("span", { className: "bar" }, h("i")) : null;
      if (bar) { bar.style.display = "block"; bar.firstChild.style.width = `${Math.min(100, d.received / d.total * 100)}%`; }
      return h("div", { className: "row" },
        h("span", { className: "main" }, h("span", { className: "t", title: d.name }, d.name), bar, h("span", { className: "u" }, d.host ? `${text} — ${d.host}` : text)),
        active ? removeButton("ダウンロードを取り消す", () => send("CancelDownload", { id: d.id }))
          : d.state === "done" ? h("button", { className: "icon", title: "Finder に表示", aria: "Finder に表示", on: { click: () => send("RevealDownload", { id: d.id }) } }, icon(I.folder)) : null);
    }) : [empty("ダウンロードしたファイルはここに表示されます")]));
  }

  const KINDS = { camera: "カメラ", microphone: "マイク" };
  function renderSettings(s) {
    if (panel !== "settings") return;
    const engine = h("select", { on: { change: (e) => send("SetSearchEngine", { engine: e.target.value }) } }, ...s.engines.map(([id, name]) => h("option", { value: id, selected: id === s.engine }, name)));
    const check = (label, checked, on = {}) => h("label", {}, h("input", { type: "checkbox", checked, on }), label);
    const what = { history: check("閲覧履歴", true), cookies: check("Cookie とサイトのデータ (ログアウトされます)", false), cache: check("キャッシュ", true) };
    const range = h("select", {}, ...[["hour", "過去 1 時間"], ["day", "過去 24 時間"], ["all", "すべて"]].map(([v, t]) => h("option", { value: v }, t)));
    const clear = h("button", { className: "btn danger", id: "clear-data", on: { click: () => {
      const a = Object.fromEntries(Object.entries(what).map(([k, l]) => [k, l.firstChild.checked]));
      if (!a.history && !a.cookies && !a.cache) return;
      clear.disabled = true; clear.textContent = "消去中…";
      send("ClearData", { ...a, range: range.value });
    } } }, "データを消去");
    body().replaceChildren(
      h("h3", {}, "一般"),
      h("label", { className: "field" }, "検索エンジン", engine),
      h("div", { className: "checks" }, check("起動時に前回のタブを開く", s.restore_session, { change: (e) => send("SetRestoreSession", { enabled: e.target.checked }) })),
      h("h3", {}, "閲覧データの消去"),
      h("div", { className: "checks" }, ...Object.values(what)),
      h("div", { className: "field" }, range, clear),
      h("h3", {}, "サイトの権限"),
      ...(s.permissions.length ? s.permissions.map((p) => h("div", { className: "row" },
        h("span", { className: "main" }, h("span", { className: "t" }, p.origin), h("span", { className: "u" }, `${KINDS[p.kind] || p.kind}: ${p.allow ? "許可" : "拒否"}`)),
        removeButton("この権限を取り消す", () => send("RemovePermission", { id: p.id }))))
        : [h("p", { className: "u" }, "カメラやマイクの許可を求めたサイトがここに並びます。")]));
  }

  // ---------- ページ内検索 ----------
  const runFind = (backwards) => send("Find", { text: els.find.value, backwards });
  function closeFind() { if (els.findbar.hidden) return; els.findbar.hidden = true; $("find-result").textContent = ""; send("CloseFind"); }
  els.findbar.addEventListener("submit", (e) => { e.preventDefault(); runFind(false); });
  els.find.addEventListener("input", () => { $("find-result").textContent = ""; runFind(false); });
  els.find.addEventListener("keydown", (e) => { if (e.key === "Enter" && e.shiftKey && !e.isComposing) { e.preventDefault(); runFind(true); } });
  $("find-prev").addEventListener("click", () => runFind(true));
  $("find-close").addEventListener("click", closeFind);

  let toastTimer = 0;
  function toast(text) {
    els.toast.textContent = text;
    els.toast.hidden = false;
    syncOverlay();
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { els.toast.hidden = true; syncOverlay(); }, 1800);
  }

  // ---------- Rust から呼ばれる API ----------
  window.glide = {
    setState(next) {
      if (next.active !== state.active) { els.findbar.hidden = true; els.address.blur(); typing = false; }
      state = next;
      render();
    },
    setNewTab(d) { home = d; render(); },
    focusAddress() { els.address.focus(); els.address.select(); },
    setSuggestions([query, items]) { if (typing && query === els.address.value) showSuggestions(items); },
    openPanel,
    openFind() { closePanel(); els.findbar.hidden = false; els.find.focus(); els.find.select(); },
    setFindResult(found) { $("find-result").textContent = found || !els.find.value ? "" : "見つかりません"; },
    setHistory(items) {
      if (panel !== "history") return;
      const when = new Intl.DateTimeFormat("ja", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" });
      body().replaceChildren(...(items.length ? items.map((p) => linkRow(p, I.clock, `${when.format(p.time * 1000)} — ${host(p.url)}`, "履歴から削除",
        (row) => { send("DeleteHistory", { url: p.url }); row.remove(); })) : [empty("履歴はありません")]));
    },
    setBookmarks(items) {
      if (panel !== "bookmarks") return;
      body().replaceChildren(...(items.length ? items.map((b) => linkRow(b, I.star, host(b.url), "ブックマークを削除", () => send("RemoveBookmark", { id: b.id })))
        : [empty("ページを開いて ⌘D を押すと、ここに追加されます")]));
    },
    setSettings: renderSettings,
    setDownloads(items) { downloads = items; $("dl-badge").hidden = !items.some((d) => d.state === "active"); renderDownloads(); },
    downloadStarted() { if (panel !== "downloads") openPanel("downloads"); },
    dataCleared() { const b = $("clear-data"); if (b) { b.disabled = false; b.textContent = "データを消去"; } toast("閲覧データを消去しました"); },
  };

  // ---------- ボタン ----------
  const withTab = (type) => () => { const t = activeTab(); if (t) send(type, { tab_id: t.id }); };
  els.back.addEventListener("click", withTab("Back"));
  els.forward.addEventListener("click", withTab("Forward"));
  els.reload.addEventListener("click", () => { const t = activeTab(); if (t) send(t.loading ? "Stop" : "Reload", { tab_id: t.id }); });
  els.star.addEventListener("click", withTab("ToggleBookmark"));
  els.zoom.addEventListener("click", withTab("ResetZoom"));
  $("new-tab").addEventListener("click", () => send("NewTab"));
  for (const b of [els.menu, els.downloads]) b.addEventListener("click", () => (panel === b.dataset.panel ? closePanel() : openPanel(b.dataset.panel)));
  els.backdrop.addEventListener("mousedown", () => { closePanel(); els.address.blur(); });
  document.addEventListener("keydown", (e) => {
    if (e.key !== "Escape" || e.isComposing || e.target === els.address) return;
    if (panel) closePanel(); else closeFind();
  });
  document.addEventListener("contextmenu", (e) => { if (!e.target.closest("input")) e.preventDefault(); });
  document.addEventListener("dragover", (e) => e.preventDefault());
  document.addEventListener("drop", (e) => { if (!e.target.closest("input")) e.preventDefault(); });

  // タブバーの空き領域: ドラッグでウィンドウ移動、ダブルクリックで拡大
  els.tabstrip.addEventListener("mousedown", (e) => {
    if (e.button !== 0 || (e.target !== els.tabstrip && e.target !== els.tabs)) return;
    send(e.detail === 2 ? "ToggleMaximize" : "DragWindow");
  });

  send("Ready");
})();
