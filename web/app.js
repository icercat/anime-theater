"use strict";
// ---- helpers ----
const $ = (s, r = document) => r.querySelector(s);
/** Build an element. Text is always inserted as text, so release titles cannot inject HTML. */
function h(tag, props = {}, ...children) {
  const [name, ...cls] = tag.split(".");
  const el = document.createElement(name || "div");
  if (cls.length) el.className = cls.join(" ");
  for (const [k, v] of Object.entries(props)) {
    if (v == null || v === false) continue;
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k in el && k !== "list") el[k] = v;
    else el.setAttribute(k, v === true ? "" : v);
  }
  el.append(...children.flat().filter((c) => c != null && c !== false));
  return el;
}
class ApiError extends Error {
  constructor(status, code, message) { super(message); this.status = status; this.code = code; }
}
async function api(path, { method = "GET", body, signal } = {}) {
  let res;
  try {
    res = await fetch("/api" + path, {
      method, signal, credentials: "same-origin",
      headers: body ? { "content-type": "application/json" } : {},
      body: body ? JSON.stringify(body) : undefined,
    });
  } catch (e) {
    if (e.name === "AbortError") throw e;
    throw new ApiError(0, "offline", "連不上伺服器，請檢查網路");
  }
  const data = await res.json().catch(() => null);
  if (res.ok) return data;
  const err = new ApiError(res.status, data?.error ?? "http", data?.message ?? `伺服器發生錯誤（${res.status}）`);
  if (err.code === "login_required") { state.me = null; closePlayer(); render(); }
  if (err.code === "password_change_required" && state.me) { state.me.must_change_password = true; location.hash = "#settings"; render(); }
  throw err;
}
let toastTimer;
function toast(text) {
  const t = $("#toast");
  t.textContent = text;
  t.classList.add("on");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.classList.remove("on"), 3500);
}
const attempt = (fn) => async (...a) => { try { return await fn(...a); } catch (e) { if (e.name !== "AbortError") toast(e.message); } };
function size(n) {
  if (n == null) return "";
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < 4) { n /= 1024; i++; }
  return `${i >= 3 ? n.toFixed(1) : Math.round(n)} ${u[i]}`;
}
function clock(s) {
  s = Math.max(0, Math.floor(s || 0));
  const p = (n) => String(n).padStart(2, "0"), hr = Math.floor(s / 3600);
  return (hr ? hr + ":" : "") + p(Math.floor(s / 60) % 60) + ":" + p(s % 60);
}

/** Fansub titles pack facts into brackets. Pull out the useful ones and dim the rest. */
function readTitle(title) {
  const marks = [];
  const find = (re) => title.match(re)?.[0];
  const q = find(/2160p|4K(?![a-z])|1080p|720p|480p|1920x1080|3840x2160|1280x720/i);
  if (q) marks.push(["q", { "1920x1080": "1080p", "3840x2160": "4K", "2160p": "4K", "4k": "4K", "1280x720": "720p" }[q.toLowerCase()] ?? q.toLowerCase()]);
  const both = /繁[體体]?[日]|CHT.?JP|BIG5.?JP|繁日/i.test(title), simp = /简|簡|GB|CHS/i.test(title.replace(/\d+(\.\d+)?\s*GB/gi, ""));
  const trad = /繁|CHT|BIG5/i.test(title);
  if (both) marks.push(["sub", "繁日雙語"]);
  else if (trad && simp) marks.push(["sub", "繁簡字幕"]);
  else if (trad) marks.push(["sub", "繁體字幕"]);
  else if (simp) marks.push(["sub", "簡體字幕"]);
  if (/HEVC|x265|H\.?265/i.test(title)) marks.push(["", "HEVC"]);
  if (/\bAV1\b/i.test(title)) marks.push(["", "AV1"]);
  if (/BD.?Rip|BDMV|Blu-?ray/i.test(title)) marks.push(["", "藍光"]);
  // Keep the brackets, but only the first ones that look like a name stay bright.
  const parts = title.split(/(\[[^\]]*\]|【[^】]*】|\([^)]*\))/).filter(Boolean);
  const technical = /\d{3,4}p|x26[45]|HEVC|AVC|AAC|FLAC|OPUS|MKV|MP4|BIG5|GB\b|CH[ST]|[繁简簡]|字幕|Rip|WEB|10.?bit|Raws|Sub|組|组|社|新番|招募|v\d\b/i;
  const plain = parts.some((p) => !/^[\[【(]/.test(p) && p.trim().length > 3);
  const nodes = parts.map((p) => (/^[\[【(]/.test(p) && (plain || technical.test(p)) ? h("span.aside", {}, p) : p));
  return { nodes, marks };
}

// ---- state ----
const state = { me: undefined, q: "", target: "torrent", source: "", sort: "date", res: null, busy: false, sources: [], open: new Set(), picks: {}, limit: 60, sq: "", seasons: null };
let poll, searching;

const TABS = [["#search", "搜尋"], ["#season", "全季"], ["#library", "我的影片"], ["#albums", "我的專輯"], ["#settings", "設定"]];
const route = () => location.hash.startsWith("#albums/") ? "#albums" : (TABS.some(([k]) => k === location.hash) ? location.hash : "#search");
window.addEventListener("hashchange", () => { closePlayer(); render(); });

function render() {
  clearTimeout(poll);
  Albums.leave();
  const app = $("#app");
  if (!state.me) return app.replaceChildren(loginView());
  const here = state.me.must_change_password ? "#settings" : route();
  const main = h("main");
  app.replaceChildren(h(".wrap", {},
    h("header.bar", {},
      h("div.brand", {}, h("img", { src: "/icon.svg", alt: "" }), h("span", {}, "放映室")),
      h("nav.tabs", {}, TABS.map(([k, t]) => h("a", { href: k, "aria-current": k === here ? "page" : null }, t)))),
    state.me.default_password && h("p.notice", {}, state.me.must_change_password
      ? "你正從外網連線，而且密碼還是預設的 admin。請先換一組新密碼，才能繼續使用。"
      : ["目前使用預設密碼，任何知道網址的人都能登入。", here !== "#settings" && h("a", { href: "#settings" }, "更改密碼")]),
    main));
  ({ "#search": searchView, "#season": seasonView, "#library": libraryView, "#albums": Albums.view, "#settings": settingsView })[here](main);
}

// ---- login ----
function loginView() {
  const error = h("p.error", { role: "alert" });
  const button = h("button.btn.main", { type: "submit" }, "登入");
  const form = h("form", {
    onsubmit: async (e) => {
      e.preventDefault();
      button.disabled = true; error.textContent = "";
      const f = new FormData(form);
      try {
        await api("/login", { method: "POST", body: { username: f.get("username").trim(), password: f.get("password") } });
        state.me = await api("/me");
        await loadSources();
        render();
      } catch (err) { error.textContent = err.message; button.disabled = false; }
    },
  },
    h("div.brand", {}, h("img", { src: "/icon.svg", alt: "" }), "放映室"),
    h("label.stack", {}, "帳號", h("input.field", { name: "username", autocomplete: "username", autocapitalize: "none", required: true, autofocus: true })),
    h("label.stack", {}, "密碼", h("input.field", { name: "password", type: "password", autocomplete: "current-password", required: true })),
    error, button);
  return h("div.login", {}, form);
}

// ---- search ----
const loadSources = attempt(async () => { if (!state.me?.must_change_password) state.sources = await api("/sources"); });

function searchView(main) {
  const input = h("input.field", { type: "search", value: state.q, placeholder: "作品名稱、字幕組或集數", "aria-label": "搜尋文字", enterKeyHint: "search" });
  const results = h("section", { id: "results" });
  const go = (e) => { e?.preventDefault(); state.q = input.value.trim(); if (/^(magnet:|https?:\/\/)/.test(state.q)) return addLink(state.q); runSearch(); input.blur(); };
  main.append(
    h("form.search", { onsubmit: go, role: "search" }, input, h("button.btn.main", { type: "submit" }, "搜尋")),
    h("div.tools", {},
      h("select.field", { "aria-label": "搜尋範圍", onchange: (e) => { state.target = e.target.value; state.res = null; render(); runSearch(); } },
        [["torrent", "搜尋 Torrent"], ["library", "搜尋我的影片"]].map(([v, t]) => h("option", { value: v, selected: v === state.target }, t))),
      state.target === "torrent" && [["", "全部來源"], ...state.sources.filter((s) => s.enabled).map((s) => [s.id, s.name, s.description])].map(([id, name, description]) =>
        h("button.chip", { type: "button", title: description, "aria-pressed": String(state.source === id), onclick: () => { state.source = id; render(); runSearch(); } }, name)),
      state.target === "torrent" && h("select.field.push", { "aria-label": "排序", onchange: (e) => { state.sort = e.target.value; drawResults(); } },
        [["date", "最新的在前"], ["seeders", "做種多的在前"], ["size", "檔案小的在前"]].map(([v, t]) => h("option", { value: v, selected: v === state.sort }, t)))),
    results);
  drawResults();
  if (!state.res && !state.busy) runSearch();
}

const runSearch = attempt(async () => {
  searching?.abort();
  const ctl = (searching = new AbortController());
  state.busy = true; state.limit = 60; drawResults();
  try {
    const p = new URLSearchParams({ q: state.q, target: state.target, source: state.source });
    state.res = await api("/search?" + p, { signal: ctl.signal });
  } catch (e) {
    if (e.name !== "AbortError") state.res = { results: [], errors: [], failed: e.message };
  } finally {
    if (searching === ctl) { state.busy = false; drawResults(); }
  }
});

function drawResults() {
  const box = $("#results");
  if (!box) return;
  if (state.busy) return box.replaceChildren(h("p.empty.busy", {}, state.target === "library" ? "正在搜尋我的影片" : "正在詢問各個來源，通常需要幾秒"));
  const r = state.res;
  if (!r) return box.replaceChildren();
  if (r.failed) return box.replaceChildren(h("p.empty.error", {}, r.failed));
  if (r.library) {
    return box.replaceChildren(...(r.library.length ? r.library.map((t) => itemView(t)) : [h("p.empty", {}, h("strong", {}, "我的影片裡沒有符合的項目"), "把搜尋範圍改成 Torrent，就能找新的影片。")]));
  }
  const nodes = [];
  if (r.errors.length) nodes.push(h("p.notice.small", {}, `部分來源沒有回應：${r.errors.map((e) => `${e.source}（${e.message}）`).join("、")}`));
  if (!r.results.length) nodes.push(h("p.empty", {}, h("strong", {}, "找不到符合的結果"), "試試作品的日文或英文名稱，或只輸入一部分文字。"));
  const by = { date: (a, b) => (b.date ?? 0) - (a.date ?? 0), seeders: (a, b) => (b.seeders ?? -1) - (a.seeders ?? -1), size: (a, b) => (a.size ?? 1e18) - (b.size ?? 1e18) }[state.sort];
  const list = [...r.results].sort(by);
  let day;
  for (const x of list.slice(0, state.limit)) {
    const d = x.date ? new Date(x.date * 1000) : null;
    if (state.sort === "date") {
      const label = d ? dayName(d) : "日期不明";
      if (label !== day) nodes.push(h("h2.day", {}, (day = label)));
    }
    nodes.push(resultView(x, d));
  }
  if (list.length > state.limit) nodes.push(h("p", { style: "padding:20px 0" }, h("button.btn", { onclick: () => { state.limit += 60; drawResults(); } }, `再顯示 ${Math.min(60, list.length - state.limit)} 筆`)));
  box.replaceChildren(...nodes);
}
function dayName(d) {
  const mid = (x) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const n = Math.round((mid(new Date()) - mid(d)) / 864e5);
  const date = d.toLocaleDateString("zh-TW", { year: d.getFullYear() === new Date().getFullYear() ? undefined : "numeric", month: "long", day: "numeric", weekday: "short" });
  return n === 0 ? `今天，${date}` : n === 1 ? `昨天，${date}` : date;
}
function resultView(x, d) {
  const { nodes, marks } = readTitle(x.title);
  const when = !d ? "" : state.sort === "date" ? d.toLocaleTimeString("zh-TW", { hour: "2-digit", minute: "2-digit", hour12: false }) : `${d.getMonth() + 1}/${d.getDate()}`;
  return h("article.row", {},
    h("time", {}, when),
    h("div", {}, h("div.title", {}, nodes),
      h("div.marks", {}, marks.map(([c, t]) => h("span" + (c ? "." + c : ""), {}, t)),
        x.size && h("span", {}, size(x.size)),
        x.seeders != null && h("span", { className: x.seeders ? "seed" : "none" }, x.seeders ? `${x.seeders} 人做種` : "無人做種"),
        x.page ? h("a", { href: x.page, target: "_blank", rel: "noreferrer noopener" }, x.sources.join("、")) : h("span", {}, x.sources.join("、")))),
    h("button.btn.main", { onclick: (e) => addLink(x.link, x.title, x.sources[0], e.target) }, "下載"));
}
const addLink = attempt(async (link, title = "", source = "", button) => {
  if (button) button.disabled = true;
  try {
    const t = await api("/torrents", { method: "POST", body: { link, title, source } });
    state.open.add(t.id);
    if (button) { button.textContent = "已加入"; toast("已加入「我的影片」"); } else { state.q = ""; location.hash = "#library"; }
  } catch (e) { if (button) button.disabled = false; throw e; }
});

// ---- whole seasons ----
function seasonView(main) {
  const input = h("input.field", { type: "search", value: state.sq, placeholder: "作品名稱", "aria-label": "要找整季的作品", enterKeyHint: "search" });
  const box = h("section");
  const load = attempt(async () => {
    searching?.abort();
    const ctl = (searching = new AbortController());
    box.replaceChildren(h("p.empty.busy", {}, "正在找整季的資源，通常需要幾秒"));
    try { state.seasons = await api("/seasons?" + new URLSearchParams({ q: state.sq }), { signal: ctl.signal }); draw(); } catch (e) {
      if (e.name !== "AbortError") box.replaceChildren(h("p.empty.error", {}, e.message));
    }
  });
  const draw = () => {
    const { packs, sets, errors } = state.seasons, nodes = [];
    if (errors.length) nodes.push(h("p.notice.small", {}, `部分來源沒有回應：${errors.map((e) => e.source).join("、")}`));
    if (!packs.length && !sets.length) nodes.push(h("p.empty", {}, h("strong", {}, "找不到整季的資源"), "試試作品的日文或英文名稱。還在播出的作品，可以到「搜尋」逐集下載。"));
    if (packs.length) nodes.push(h("h2.day", {}, "整季合集"), ...packs.slice(0, 60).map(packView));
    if (sets.length) nodes.push(h("h2.day", {}, "由單集湊成"), h("p.soft", {}, "同一個字幕組的單集，一次全部加入，會自動排隊下載。"), ...sets.map(setView));
    box.replaceChildren(...nodes);
  };
  main.append(h("form.search", { role: "search", onsubmit: (e) => { e.preventDefault(); state.sq = input.value.trim(); input.blur(); load(); } }, input, h("button.btn.main", { type: "submit" }, "找全季")), box);
  state.seasons ? draw() : load();
}
function packView(x) {
  const { nodes, marks } = readTitle(x.title);
  return h("article.row.wide", {}, h("div", {}, h("div.title", {}, nodes), h("div.marks", {}, marks.map(([c, t]) => h("span" + (c ? "." + c : ""), {}, t)), x.size && h("span", {}, size(x.size)),
    x.seeders != null && h("span", { className: x.seeders ? "seed" : "none" }, x.seeders ? `${x.seeders} 人做種` : "無人做種"),
    x.date && h("span", {}, new Date(x.date * 1000).toLocaleDateString("zh-TW")), x.page ? h("a", { href: x.page, target: "_blank", rel: "noreferrer noopener" }, x.sources.join("、")) : h("span", {}, x.sources.join("、")))),
    h("button.btn.main", { onclick: (e) => addSeason(e.target, x.size, () => api("/torrents", { method: "POST", body: { link: x.link, title: x.title, source: x.sources[0], all: true } })) }, "下載全季"));
}
function setView(x) {
  const { nodes, marks } = readTitle(x.title);
  return h("article.row.wide", {}, h("div", {}, h("div.title", {}, nodes), h("div.marks", {}, marks.map(([c, t]) => h("span" + (c ? "." + c : ""), {}, t)), h("span.sub", {}, `共 ${x.count} 集`),
    x.missing.length > 0 && h("span.none", {}, `缺第 ${x.missing.slice(0, 8).join("、")}${x.missing.length > 8 ? " 等" : ""} 集`), x.size > 0 && h("span", {}, size(x.size)),
    x.seeders != null && h("span", { className: x.seeders ? "seed" : "none" }, `最少 ${x.seeders} 人做種`), h("span", {}, x.sources.join("、")))),
    h("button.btn.main", { onclick: (e) => addSeason(e.target, x.size, async () => {
      const r = await api("/seasons", { method: "POST", body: { title: x.title, episodes: x.episodes } });
      if (r.failed.length) toast(`已加入 ${r.added} 集，${r.failed.length} 集失敗：${r.failed[0]}`);
    }) }, "下載全季"));
}
const addSeason = attempt(async (button, bytes, run) => {
  if (bytes > 20 * 2 ** 30 && !confirm(`這一季大約 ${size(bytes)}，確定要全部下載嗎？`)) return;
  button.disabled = true; button.textContent = "加入中";
  try { await run(); button.textContent = "已加入"; if (!$("#toast.on")) toast("已加入「我的影片」"); } catch (e) { button.disabled = false; button.textContent = "下載全季"; throw e; }
});

// ---- library ----
const STATES = { queued: "排隊中", resolving: "正在尋找來源", choose: "請選擇要下載的集數", checking: "正在檢查檔案", downloading: "下載中", paused: "已暫停", done: "已完成", error: "發生錯誤" };

function libraryView(main) {
  const box = h("section", {}, h("p.empty.busy", {}, "載入中"));
  const link = h("input.field", { placeholder: "貼上磁力連結或 .torrent 網址", "aria-label": "磁力連結或種子網址" });
  main.append(h("form.search", { onsubmit: (e) => { e.preventDefault(); if (link.value.trim()) { addLink(link.value.trim()).then(() => { link.value = ""; refresh(); }); } } }, link, h("button.btn", { type: "submit" }, "加入")), box);
  const refresh = async () => {
    clearTimeout(poll);
    if (!box.isConnected) return;
    try {
      const list = document.hidden ? null : await api("/torrents");
      if (list) {
        const detail = await Promise.all(list.filter((t) => state.open.has(t.id)).map((t) => api("/torrents/" + t.id).catch(() => null)));
        const files = Object.fromEntries(detail.filter(Boolean).map((d) => [d.id, d.files ?? []]));
        const focus = document.activeElement?.dataset?.key;
        let season;
        const heading = (t) => (t.season === season ? [] : ((season = t.season), season ? [h("h2.day", {}, readTitle(season).nodes, h("span.small.soft", {}, `　共 ${list.filter((x) => x.season === season).length} 集`))] : []));
        box.replaceChildren(...(list.length ? list.flatMap((t) => [...heading(t), itemView(t, files[t.id], refresh)]) : [h("p.empty", {}, h("strong", {}, "還沒有影片"), "到「搜尋」找一部作品，按下載後就會出現在這裡。下載途中就能開始看。")]));
        if (focus) box.querySelector(`[data-key="${CSS.escape(focus)}"]`)?.focus();
      }
    } catch (e) { if (state.me) toast(e.message); }
    if (box.isConnected) poll = setTimeout(refresh, 3000);
  };
  refresh();
}

function itemView(t, files, refresh) {
  const act = (fn) => attempt(async () => { await fn(); refresh ? refresh() : render(); });
  const pct = t.size ? Math.min(100, (t.done / t.size) * 100) : 0;
  const info = [
    h("span", { className: t.state === "error" ? "none" : t.state === "done" ? "seed" : "sub" }, STATES[t.state]),
    t.state === "downloading" && h("span", {}, `${pct.toFixed(pct < 10 ? 1 : 0)}%，每秒 ${size(t.down_bps)}，${t.peers} 個連線`),
    t.size > 0 && h("span", {}, t.state === "done" ? size(t.size) : `${size(t.done)} / ${size(t.size)}`),
    t.videos > 1 && h("span", {}, `${t.videos} 部影片`),
    t.error && h("span.none", {}, t.error),
  ];
  const toggle = () => { state.open.has(t.id) ? state.open.delete(t.id) : state.open.add(t.id); refresh ? refresh() : (location.hash = "#library"); };
  const single = t.videos === 1 && !["resolving", "error", "choose"].includes(t.state);
  return h("article.item", {},
    h("div", {}, h("button.title", { onclick: toggle, "aria-expanded": String(!!files), "data-key": "t" + t.id }, readTitle(t.title).nodes), h("div.marks", {}, info)),
    h("div.acts", {},
      single && h("button.btn.main", { "data-key": "p" + t.id, onclick: attempt(async () => { const d = await api("/torrents/" + t.id); openPlayer(d, d.files.find((f) => f.kind === "video").index); }) }, "播放"),
      t.videos > 1 && h("button.btn" + (t.state === "choose" ? ".main" : ""), { onclick: toggle, "data-key": "o" + t.id }, files ? "收合" : "選擇集數"),
      ["downloading", "checking"].includes(t.state) && h("button.btn", { "data-key": "s" + t.id, onclick: act(() => api(`/torrents/${t.id}/pause`, { method: "POST" })) }, "暫停"),
      ["paused", "queued"].includes(t.state) && h("button.btn", { "data-key": "s" + t.id, onclick: act(() => api(`/torrents/${t.id}/resume`, { method: "POST" })) }, t.state === "queued" ? "立即下載" : "繼續"),
      h("button.btn.danger", { "data-key": "d" + t.id, onclick: act(async () => { if (confirm(`刪除「${t.title}」和已下載的檔案？\n刪除後無法復原。`)) await api(`/torrents/${t.id}?files=true`, { method: "DELETE" }); }) }, "刪除")),
    ["downloading", "paused", "queued", "done", "checking"].includes(t.state) && h("div", { className: "meter" + (t.state === "done" ? " done" : ""), role: "progressbar", "aria-valuenow": Math.round(pct), "aria-label": "下載進度" }, h("i", { style: `width:${pct}%` })),
    files && filesView(t, files, refresh));
}

function filesView(t, files, refresh) {
  const picks = (state.picks[t.id] ??= new Set());
  const shown = files.filter((f) => f.kind === "video" || files.length < 4);
  const go = h("button.btn.main", { disabled: !picks.size, onclick: attempt(async () => { await api(`/torrents/${t.id}/files`, { method: "POST", body: { files: [...picks] } }); picks.clear(); toast("開始下載"); refresh?.(); }) }, "下載選取的檔案");
  const rows = shown.map((f) => {
    const seen = f.watched && f.watched.duration && f.watched.position / f.watched.duration > 0.9;
    const pct = f.size ? (f.done / f.size) * 100 : 100;
    return h("div", { className: "file" + (seen ? " seen" : "") },
      h("input", { type: "checkbox", checked: f.selected || picks.has(f.index), disabled: f.selected, "aria-label": "選取 " + f.path, "data-key": `c${t.id}${f.index}`, onchange: (e) => { e.target.checked ? picks.add(f.index) : picks.delete(f.index); go.disabled = !picks.size; } }),
      h("div", {}, h("div.name", {}, f.path.split("/").pop()),
        h("div.small.soft", {}, [!f.selected ? "未下載" : pct >= 100 ? "已完成" : `已下載 ${pct.toFixed(0)}%`, f.watched && !seen && `看到 ${clock(f.watched.position)}`, seen && "已看完"].filter(Boolean).join("，"))),
      h("span.size.small.soft", {}, size(f.size)),
      f.kind === "video" ? h("button.btn", { "data-key": `v${t.id}${f.index}`, onclick: attempt(async () => { if (!f.selected) await api(`/torrents/${t.id}/files`, { method: "POST", body: { files: [f.index] } }); openPlayer({ ...t, files }, f.index); }) }, "播放") : h("span"));
  });
  const rest = shown.filter((f) => !f.selected);
  return h("div.files", {}, rows, rest.length > 0 && h("div.acts", { style: "justify-content:flex-start;padding-top:12px" }, go,
    rest.length > 1 && h("button.btn", { onclick: () => { rest.forEach((f) => picks.add(f.index)); refresh?.(); } }, "全選")));
}

// ---- settings ----
function settingsView(main) {
  const msg = h("p.error", { role: "alert" });
  const pw = h("form", {
    onsubmit: async (e) => {
      e.preventDefault(); msg.textContent = "";
      const f = new FormData(pw);
      if (f.get("new") !== f.get("again")) return (msg.textContent = "兩次輸入的新密碼不一樣");
      try {
        await api("/password", { method: "POST", body: { current: f.get("current"), new: f.get("new"), username: f.get("username") } });
        state.me = await api("/me"); await loadSources(); render(); toast("密碼已更改，其他裝置需要重新登入");
      } catch (err) { msg.textContent = err.message; }
    },
  },
    h("label.stack", {}, "帳號", h("input.field", { name: "username", value: state.me.user, autocomplete: "username", required: true })),
    h("label.stack", {}, "目前的密碼", h("input.field", { name: "current", type: "password", autocomplete: "current-password", required: true })),
    h("label.stack", {}, "新密碼（至少 8 個字元）", h("input.field", { name: "new", type: "password", autocomplete: "new-password", minLength: 8, required: true })),
    h("label.stack", {}, "再輸入一次新密碼", h("input.field", { name: "again", type: "password", autocomplete: "new-password", required: true })),
    msg, h("div", {}, h("button.btn.main", { type: "submit" }, "更改密碼")));
  main.append(h("section.set", {}, h("h2", {}, "帳號與密碼"), pw));
  if (!state.me.must_change_password) {
    const src = h("div.body"), sys = h("div.body", {}, h("p.busy.soft", {}, "載入中"));
    const draw = () => {
      const add = h("form", { onsubmit: attempt(async (e) => { e.preventDefault(); const f = new FormData(add); await api("/sources", { method: "POST", body: { name: f.get("name"), url: f.get("url") } }); await loadSources(); draw(); toast("已加入來源"); }) },
        h("label.stack", {}, "自訂來源名稱", h("input.field", { name: "name", required: true, maxLength: 40 })),
        h("label.stack", {}, "RSS 或 Torznab 網址，用 {query} 代表搜尋文字", h("input.field", { name: "url", required: true, placeholder: "https://example.com/rss?q={query}" })),
        h("div", {}, h("button.btn", { type: "submit" }, "加入來源")));
      src.replaceChildren(h("div", {}, state.sources.map((s) => h("div.check", {},
        h("label.check", {}, h("input", { type: "checkbox", checked: s.enabled, onchange: attempt(async (e) => { await api("/sources/" + s.id, { method: "PUT", body: { enabled: e.target.checked } }); await loadSources(); if (!state.sources.some(src => src.enabled && src.id === state.source)) { state.source = ""; state.res = null; } }) }),
          h("span", {}, s.name, s.description && h("span.small.soft", {}, "　", s.description))),
        !s.builtin && h("button.btn.danger", { onclick: attempt(async () => { await api("/sources/" + s.id, { method: "DELETE" }); await loadSources(); draw(); }) }, "移除")))), add);
    };
    draw();
    main.append(h("section.set", {}, h("h2", {}, "搜尋來源"), src), h("section.set", {}, h("h2", {}, "系統"), sys));
    const tick = async () => {
      if (!sys.isConnected) return;
      try {
        const s = await api("/status");
        sys.replaceChildren(
          h("p", {}, `伺服器記憶體：${size(s.memory)}`, s.ffmpeg_memory ? `，播放轉換另用 ${size(s.ffmpeg_memory)}` : ""),
          h("p", {}, `硬碟剩餘：${size(s.disk_free)}，共 ${size(s.disk_total)}`), h("p.soft", {}, `版本 ${s.version}`));
      } catch { /* shown by the next tick */ }
      poll = setTimeout(tick, 5000);
    };
    tick();
  }
  main.append(h("section.set", {}, h("h2", {}, "這台裝置"), h("div.body", {}, h("div", {}, h("button.btn", { onclick: attempt(async () => { await api("/logout", { method: "POST" }); state.me = null; state.res = null; render(); }) }, "登出")))));
}

// ---- start ----
(async () => {
  try { state.me = await api("/me"); await loadSources(); } catch (e) { state.me = null; if (e.status === 0) toast(e.message); }
  render();
})();
