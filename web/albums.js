"use strict";

// The library response is shared with the Android clients. Keep the underlying torrent
// and file index intact even if an album combines several independent downloads.
const Albums = (() => {
  const seasonTag = /(?:\bseason[ ._-]*|(?:^|[^a-z])S)(\d{1,2})(?=E|\b|[_ .-])|第\s*([零〇一二三四五六七八九十兩两\d]{1,3})\s*[季期]/i;
  const episodeTag = /(?:S\d{1,2}[ ._-]*E|\bEP?[\s._-]*|第\s*)(\d{1,3})(?:v\d+)?(?:\s*[話话集回])?(?![\da-z])|(?:^|[\[【( _-])(\d{1,3})(?:v\d+)?(?:[集話话]|END)?(?=\]|\)|】|\s|$|[._-])/ig;
  const extra = /(?:^|[\s_\[(/.-])(?:NCOP|NCED|OP|ED|SP|OVA|OAD|PV|TRAILER|SPECIAL|EXTRAS?)\s*\d*(?:$|[\s_\]/.)-])|特典|番外|預告|预告/i;
  const brackets = /\[([^\]]+)\]|【([^】]+)】|\(([^)]+)\)/g;
  const technical = /字幕|漢化|汉化|制作|製作|小組|小组|[社組组]$|subs?$|raws?$|新番|^(?:\d{3,4}p|[hx]26[45]|hevc|avc|aac|flac|web[- .]?dl|bd[- .]?rip|mkv|mp4|繁體|简体|繁日|简日|chs|cht|全集|合集|全季|[0-9.]+[ \-~至]+[0-9.]+|[0-9a-f]{8}\b)/i;
  const norm = s => (s || "").normalize("NFKC");
  const keyOf = s => norm(s).toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");
  function seasonOf(text) {
    const m = norm(text).match(seasonTag);
    if (!m) return null;
    const s = (m[1] || m[2]).replace(/[兩两]/g, "二");
    if (/^\d+$/.test(s)) return Number(s);
    const digit = ch => Math.max(0, "零一二三四五六七八九".indexOf(ch));
    if (!s.includes("十")) return digit(s[0]);
    return (s.startsWith("十") ? 1 : digit(s[0])) * 10 + digit(s.at(-1));
  }
  function episode(text) {
    for (const m of text.matchAll(episodeTag)) {
      const n = Number(m[1] || m[2]);
      if (!n || /season\s*$/i.test(text.slice(0, m.index))) continue;
      if (!m[1] && [264, 265, 480, 720].includes(n)) continue;
      return { n, index: m.index };
    }
  }
  function seriesTitle(raw) {
    const text = norm(raw);
    const end = Math.min(text.match(seasonTag)?.index ?? text.length, episode(text)?.index ?? text.length);
    const front = text.slice(0, end).trim().replace(/[\[【(]+$/, "");
    const plain = front.replace(brackets, " ").replace(/^[ ._-]+|[ ._-]+$/g, "");
    const names = [...front.matchAll(brackets)].map(m => m[1] || m[2] || m[3]).filter(n => !technical.test(n));
    const title = (plain || names.at(-1) || "").replace(/[ _.-]+(?:全集|合集|全季|完結|完结|END|BD|WEB|Blu[- ]?Ray|1080p|720p|2160p|\d{1,3}\s*[-~]\s*\d{1,3}).*$/i, "");
    const parts = title.replace(/_/g, " ").replace(/\s+/g, " ").trim().split(/\s*\/\s*|\s+\|\s+/).filter(Boolean);
    return parts.find(s => /[\u3400-\u9fff]/.test(s) && !/[\u3040-\u30ff]/.test(s)) || parts[0] || "";
  }
  const fraction = e => e.f.watched?.duration > 0 ? Math.min(1, e.f.watched.position / e.f.watched.duration) : 0;
  const seen = e => fraction(e) > .9;
  const resume = e => e.f.watched?.position > 30 && !seen(e);
  const ready = e => e.f.size > 0 && e.f.done >= e.f.size;
  const rank = e => [ready(e), resume(e), e.f.done];
  function prefer(a, b) {
    const left = rank(a), right = rank(b);
    const i = left.findIndex((v, j) => v !== right[j]);
    return i >= 0 && left[i] > right[i];
  }
  function shelf(items) {
    const groups = new Map(), singles = [], albums = [];
    for (const [order, t] of items.entries()) {
      const videos = (t.files || []).filter(f => f.kind === "video" && f.selected);
      const title = t.season?.trim() || t.title;
      for (const f of videos) {
        const stem = norm(f.path.split("/").pop().replace(/\.[^.]+$/, ""));
        const season = seasonOf(f.path) ?? seasonOf(title) ?? 1;
        const n = episode(stem)?.n ?? (videos.length === 1 ? episode(norm(t.title))?.n : null);
        const show = seriesTitle(title) || seriesTitle(stem) || title || stem;
        const key = (keyOf(show) || t.id) + "-" + season;
        const entry = { t, f, order, stem, show, n, id: t.id + "-" + f.index };
        const batch = videos.length > 1 || !!t.season;
        if (extra.test(f.path) || (videos.length === 1 && extra.test(t.title)) || (!batch && !n)) {
          singles.push(entry); continue;
        }
        if (!groups.has(key)) groups.set(key, { key, show, season, tracks: new Map() });
        const group = groups.get(key);
        group.batch ||= batch;
        const prior = group.tracks.get(n || entry.id);
        if (!prior || prefer(entry, prior)) group.tracks.set(n || entry.id, entry);
      }
    }
    for (const group of groups.values()) {
      const episodes = [...group.tracks.values()].sort((a,b) => (a.n ?? Infinity) - (b.n ?? Infinity) ||
        a.stem.localeCompare(b.stem, "zh-Hant", {numeric:true}));
      if (!group.batch && episodes.length === 1) { singles.push(episodes[0]); continue; }
      const next = episodes.find(resume) || episodes.find(e => !seen(e)) || episodes[0];
      albums.push({ ...group, episodes, next, cover: episodes.find(e => e.n === 1) || episodes[0] });
    }
    albums.sort((a,b) => a.show.localeCompare(b.show, "zh-Hant", {numeric:true}) || a.season - b.season);
    return { albums, singles: singles.sort((a,b) => a.order-b.order) };
  }

  // Read locally chosen aliases only. The external catalog is queried after explicit submission.
  function chinese(name) {
    try { return localStorage.getItem("album-name:" + keyOf(name)) || name; } catch { return name; }
  }
  function namesDialog(group, redraw) {
    const field = h("input.field", {value:group.show, required:true, maxLength:80, "aria-label":"作品名稱"});
    const submit = h("button.btn.main", {type:"submit"}, "查詢");
    const body = h(".alias-results", {"aria-live":"polite"});
    const dialog = h("dialog.album-dialog", {"aria-label":"查中文片名"},
      h(".album-head", {}, h("h2", {}, "查中文片名"), h("button.btn", {onclick:()=>dialog.close()}, "關閉")),
      h("p.small.soft", {}, "按查詢後，只會將輸入的片名送往 Bangumi。選取名稱即可在此瀏覽器更改顯示。"),
      h("form.search", {onsubmit:lookup}, field, submit), body);
    function pick(name) {
      try {
        const key = "album-name:" + keyOf(group.show);
        if (name) localStorage.setItem(key, name); else localStorage.removeItem(key);
      } catch { return toast("瀏覽器未允許儲存片名"); }
      dialog.close(); redraw();
    }
    if (chinese(group.show) !== group.show) dialog.append(h("button.btn", {onclick:()=>pick(null)}, "還原原名"));
    const ctl = new AbortController();
    dialog.onclose = () => { ctl.abort(); dialog.remove(); };
    async function lookup(event) {
      event.preventDefault();
      const keyword = field.value.trim().normalize("NFKC");
      if (!keyword || submit.disabled) return;
      submit.disabled = true; body.textContent = "查詢中…";
      try {
        const data = await api("/album-names", {method:"POST", body:{keyword}, signal:ctl.signal});
        body.replaceChildren();
        for (const row of data) {
          const aliases = new Set([row.name_cn, row.name]);
          for (const info of row.infobox || []) {
            if (!/^(別名|别名|英文名|中文名)$/.test(info.key)) continue;
            if (Array.isArray(info.value)) info.value.forEach(x => aliases.add(x.v));
            else aliases.add(info.value);
          }
          const names = [...aliases].filter(n => typeof n === "string" && n.trim() && n.length <= 100).slice(0,10);
          if (names.length) body.append(h("section", {}, h("strong", {}, names[0], row.date ? " · " + row.date.slice(0,4) : ""),
            h(".acts", {}, names.map(n => h("button.btn", {onclick:()=>pick(n)}, n)))));
        }
        if (!body.childElementCount) body.textContent = "找不到相符的作品，試試其他片名。";
      } catch(e) { if (!ctl.signal.aborted) body.textContent = e.message; }
      finally { submit.disabled = false; }
    }
    document.body.append(dialog); dialog.showModal(); field.select();
  }

  let active, lastAlbum, lastVideo;
  const updates = new Map();
  function saved(id, index, position, duration) {
    updates.set(id + "-" + index, {position, duration, until:Date.now()+4000});
  }
  function leave() {
    active?.abort();
    document.querySelector(".album-dialog")?.close();
    if (!state.me) { updates.clear(); lastAlbum = lastVideo = null; }
  }
  function tile(e, title, meta, count, progress, action, key) {
    const art = h("div.album-art", {},
      h("img.album-icon", {src:"/icon.svg", alt:""}),
      h("span.preview-hint", {}, ready(e) ? "影片預覽" : "下載中"));
    if (ready(e)) {
      art.append(h("img.album-still", {loading:"lazy", decoding:"async", alt:"",
        onload:ev=>ev.currentTarget.classList.add("loaded"), onerror:ev=>ev.currentTarget.remove(),
        src:`/api/media/${e.t.id}/${e.f.index}/cover`}));
    }
    if (count) art.append(h("strong.album-count", {}, count + " 集"));
    else if (e.f.watched?.duration) art.append(h("span.album-time", {}, clock(e.f.watched.duration)));
    if (progress > 0) art.append(h("progress", {value:progress, max:1, "aria-label":"觀看進度"}));
    art.append(h("span.album-play", {"aria-hidden":"true"}, count ? "查看集數" : "▶"));
    const caption = [title, count && count + " 集", meta].filter(Boolean).join("，");
    return h("button.album-card", {"data-album":key, "aria-label":caption, onclick:action, title},
      art, h("strong.album-title", {}, title), h("span.album-meta", {}, meta));
  }
  function videoCard(e, index, list, detail) {
    const label = detail ? `第 ${e.n || index + 1} 集` :
      e.n ? `${chinese(e.show)} 第 ${e.n} 集` : e.stem;
    const note = resume(e) ? "從 " + clock(e.f.watched.position) + " 繼續" : seen(e) ? "已看完" :
      ready(e) ? "已下載 · " + size(e.f.size) : `下載 ${Math.floor(100*e.f.done/Math.max(1,e.f.size))}%`;
    return tile(e, label, note, null, fraction(e), ()=>play(list, index), e.id);
  }
  function play(list, i) {
    const e = list[i];
    lastVideo = e.id;
    openPlayer(e.t, e.f.index, list.slice(i+1));
  }
  function view(main) {
    const ctl = active = new AbortController();
    const selected = location.hash.startsWith("#albums/") ? location.hash.slice(8) : "";
    const box = h("section.albums", {}, h("p.empty.busy", {}, "正在整理片庫"));
    main.append(box);
    let rows = [], firstRender = true, inFlight = false, timer;
    const action = h("button.btn", {onclick:load}, "重新整理");
    const toolbar = h("div.album-head", {}, h("h1", {}, "我的專輯"), action);
    function draw() {
      if (!box.isConnected) return;
      const {albums, singles} = shelf(rows);
      const group = albums.find(a => encodeURIComponent(a.key) === selected);
      const focusKey = firstRender ? (lastVideo || (!group && lastAlbum)) : document.activeElement?.dataset.album;
      const heading = (title, count) => h("h2.album-section", {}, title, h("span", {}, String(count)));
      const cells = h("div.album-grid");
      if (group) {
        const {episodes, next, show, season} = group;
        const i = episodes.indexOf(next);
        const label = resume(next) ? `續看第 ${next.n || i+1} 集 · ${clock(next.f.watched.position)}` :
          episodes.every(seen) ? "從頭播放" : `播放第 ${next.n || i+1} 集`;
        const title = chinese(show);
        const controls = h(".album-head", {}, h("a.btn", {href:"#albums"}, "‹ 我的專輯"),
          h("button.btn", {onclick:()=>namesDialog(group,draw)}, "查中文片名"));
        box.replaceChildren(controls, h("div.album-head.album-info", {}, h("div", {},
          h("h1", {}, title), h("p.soft", {}, `第 ${season} 季 · ${episodes.length} 集`, title !== show && " · " + show)),
          h("button.btn.main", {onclick:()=>play(episodes,i)}, "▶  " + label)), cells);
        episodes.forEach((e,j)=>cells.append(videoCard(e,j,episodes,true)));
      } else {
        const list = [toolbar];
        if (selected) list.push(h("p.notice", {}, "這一季已不在片庫中。", h("a", {href:"#albums"},"返回專輯")));
        if (albums.length) {
          list.push(heading("按季瀏覽", albums.length),cells);
          for (const a of albums) {
            const count = a.episodes.length;
            const done = a.episodes.filter(seen).length;
            const subtitle = done===count ? "已看完" : resume(a.next) ? `續看第 ${a.next.n || a.episodes.indexOf(a.next)+1} 集` :
              done ? `已看 ${done} 集` : `${a.episodes.filter(ready).length} 集已下載`;
            const progress = a.episodes.reduce((sum,e)=>sum+(seen(e)?1:fraction(e)),0)/count;
            cells.append(tile(a.cover, chinese(a.show), `第 ${a.season} 季 · ${subtitle}`,count,progress,()=>{
              lastAlbum = a.key; lastVideo = null;
              location.hash = "#albums/" + encodeURIComponent(a.key);
            },a.key));
          }
        }
        if (singles.length) list.push(heading("散集",singles.length),
          h("div.album-grid", {}, singles.map(e=>videoCard(e,0,[e],false))));
        if (!albums.length && !singles.length) list.push(h("div.empty", {}, h("strong", {}, "還沒有可播放的影片"),
          "在「我的影片」選取集數後，這裡會自動依季整理。", h("a", {href:"#library"}, "前往我的影片")));
        else if (rows.some(t=>["choose","resolving"].includes(t.state)))
          list.push(h("p.soft.album-pending", {}, "尚在解析或未選集的項目，請到", h("a",{href:"#library"},"我的影片"),"查看。"));
        box.replaceChildren(...list);
      }
      if (firstRender && group && !lastVideo) window.scrollTo(0,0);
      const target = [...box.querySelectorAll("[data-album]")].find(x=>x.dataset.album===focusKey);
      if (target) target.focus({preventScroll:!firstRender});
      firstRender = false; lastVideo = null;
    }
    function schedule() {
      if (ctl.signal.aborted || !rows.some(t=>["downloading","checking","queued","resolving"].includes(t.state))) return;
      timer = setTimeout(() => {
        if (document.hidden || current || document.querySelector(".album-dialog")) schedule();
        else load();
      }, 30000);
    }
    async function load() {
      if (inFlight || ctl.signal.aborted) return;
      clearTimeout(timer);
      inFlight = true; action.disabled = true;
      try {
        const result = await api("/torrents?files=true", {signal:ctl.signal});
        if (ctl.signal.aborted) return;
        // A PUT from the player can still be in flight when returning to the shelf.
        for (const t of result) for (const f of t.files || []) {
          const key = t.id + "-" + f.index, saved = updates.get(key);
          if (saved && saved.until > Date.now()) f.watched = saved;
          else updates.delete(key);
        }
        rows = result;
        draw();
      } catch (e) {
        if (!ctl.signal.aborted) box.replaceChildren(toolbar,h("p.empty.error", {}, e.message));
      } finally {
        action.disabled = false; inFlight = false;
        schedule();
      }
    }
    ctl.signal.addEventListener("abort",()=>clearTimeout(timer));
    document.addEventListener("visibilitychange",()=>{ if (!document.hidden && !current) load(); },{signal:ctl.signal});
    load();
  }
  return {view, leave, saved, shelf, seriesTitle};
})();
if (typeof module !== "undefined") module.exports = Albums;
