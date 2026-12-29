"use strict";
// Web player. Files the browser can open are streamed as they are. Everything else goes through a
// short-lived HLS session on the server, which starts at any position the viewer picks.
const ICONS = {
  back: "M20 11H7.8l5.6-5.6L12 4l-8 8 8 8 1.4-1.4L7.8 13H20z", play: "M8 5v14l11-7z", pause: "M6 5h4v14H6zm8 0h4v14h-4z",
  rew: "M12 5V1L7 6l5 5V7a6 6 0 1 1-6 6H4a8 8 0 1 0 8-8z", fwd: "M12 5V1l5 5-5 5V7a6 6 0 1 0 6 6h2a8 8 0 1 1-8-8z",
  next: "M6 18l8.5-6L6 6zM16 6h2v12h-2z", full: "M7 14H5v5h5v-2H7zM5 10h2V7h3V5H5zm12 7h-3v2h5v-5h-2zM14 5v2h3v3h2V5z",
};
function icon(name, label, onclick) {
  const b = h("button.ic", { type: "button", onclick, title: label, "aria-label": label });
  setIcon(b, name);
  return b;
}
function setIcon(b, name) {
  const s = document.createElementNS("http://www.w3.org/2000/svg", "svg"), p = document.createElementNS("http://www.w3.org/2000/svg", "path");
  s.setAttribute("viewBox", "0 0 24 24"); p.setAttribute("d", ICONS[name]); s.append(p); b.replaceChildren(s);
}

const TRADITIONAL = /繁|cht|tc\b|big5|hant|zh-tw/i;
/** Spells out the short codes that release groups use as track names. */
const scriptName = (t) => ({ CHT: "繁體中文", TC: "繁體中文", BIG5: "繁體中文", CHS: "簡體中文", SC: "簡體中文", GB: "簡體中文", JPN: "日文", JP: "日文" })[t?.trim().toUpperCase()] ?? t;

let current = null;
function closePlayer() { current?.close(); }
function openPlayer(torrent, file, queue = null) {
  closePlayer();
  current = new Player(torrent, file, queue);
  current.load();
}

/** Parse complete WebVTT blocks; returns [cues, unfinished rest]. */
function parseVtt(text) {
  const blocks = text.replace(/\r/g, "").split("\n\n"), rest = blocks.pop(), cues = [];
  const sec = (t) => t.split(":").reduce((a, b) => a * 60 + parseFloat(b), 0);
  for (const b of blocks) {
    const lines = b.split("\n"), i = lines.findIndex((l) => l.includes("-->"));
    if (i < 0) continue;
    const [a, z] = lines[i].split("-->").map((x) => x.trim().split(/\s/)[0]);
    const body = lines.slice(i + 1).join("\n").replace(/<[^>]+>/g, "").replace(/\{\\[^}]*\}/g, "").replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&nbsp;/g, " ").replace(/&amp;/g, "&").trim();
    if (body) cues.push({ a: sec(a), z: sec(z), text: body });
  }
  return [cues, rest];
}

class Player {
  constructor(torrent, file, queue) {
    this.t = torrent; this.file = file; this.base = `/media/${torrent.id}/${file}`;
    this.offset = 0; this.cues = []; this.sub = ""; this.audio = 0; this.quality = "auto"; this.run = 0; this.duration = 0;
    this.root = $("#player");
    this.v = h("video", { playsInline: true, onclick: () => (matchMedia("(pointer:coarse)").matches ? this.showUi() : this.toggle()) });
    this.msg = h("div.msg.busy", { role: "status" }, "正在準備影片");
    this.cue = h("div.cue");
    this.playBtn = icon("play", "播放或暫停", () => this.toggle());
    this.seekBar = h("input", { type: "range", min: 0, max: 1, step: 1, value: 0, "aria-label": "播放位置", oninput: () => { this.dragging = true; this.time.textContent = `${clock(this.seekBar.value)} / ${clock(this.duration)}`; }, onchange: () => { this.dragging = false; this.seek(+this.seekBar.value); } });
    this.time = h("span.t", {}, "00:00");
    this.subSel = h("select", { "aria-label": "字幕", onchange: () => { this.sub = this.subSel.value; this.setSubtitle(); } });
    this.audSel = h("select", { "aria-label": "音軌", onchange: () => { this.audio = +this.audSel.value; this.start(this.now()); } });
    this.qSel = h("select", { "aria-label": "畫質", onchange: () => { this.quality = this.qSel.value; this.start(this.now()); } });
    const videos = (torrent.files ?? []).filter((f) => f.kind === "video"), i = videos.findIndex((f) => f.index === file);
    this.queue = queue;
    this.next = queue ? queue[0] : (i >= 0 && videos[i + 1]) || (torrent.next ? { item: torrent.next } : null);
    this.titleEl = h("span", {}, (torrent.files?.find((f) => f.index === file)?.path ?? torrent.title).split("/").pop());
    this.root.replaceChildren(this.v, this.cue, this.msg,
      h("div.top", {}, icon("back", "返回", () => { this.close(); render(); }), this.titleEl),
      h("div.ctl", {}, this.seekBar, h("div.line", {}, this.playBtn, icon("rew", "倒退 10 秒", () => this.seek(this.now() - 10)), icon("fwd", "快轉 10 秒", () => this.seek(this.now() + 10)),
        this.next && icon("next", "下一集", () => this.goNext()), this.time,
        h("input.vol", { type: "range", min: 0, max: 1, step: 0.05, value: 1, "aria-label": "音量", oninput: (e) => (this.v.volume = +e.target.value) }),
        h("span.push"), this.subSel, this.audSel, this.qSel, icon("full", "全螢幕", () => this.fullscreen()))));
    this.root.hidden = false;
    document.body.style.overflow = "hidden";
    this.v.addEventListener("play", () => { setIcon(this.playBtn, "pause"); this.showUi(); });
    this.v.addEventListener("pause", () => { setIcon(this.playBtn, "play"); this.showUi(); this.save(); });
    this.v.addEventListener("waiting", () => this.say("正在緩衝", true));
    this.v.addEventListener("playing", () => this.say(""));
    this.v.addEventListener("ended", () => { if (this.now() > this.duration - 30) { this.save(); this.next && this.goNext(); } });
    this.v.addEventListener("error", () => { if (this.direct && this.v.getAttribute("src")) { this.direct = false; this.noDirect = true; this.start(this.now()); } });
    this.keys = (e) => this.key(e);
    this.moves = () => this.showUi();
    document.addEventListener("keydown", this.keys);
    this.root.addEventListener("pointermove", this.moves);
    this.ticker = setInterval(() => this.tick(), 200);
    this.saver = setInterval(() => !this.v.paused && this.save(), 10000);
    this.showUi();
  }
  now() { return this.pending ?? this.offset + (this.v.currentTime || 0); }
  say(text, busy) { this.msg.hidden = !text; this.msg.className = "msg" + (busy ? " busy" : ""); this.msg.textContent = text; }
  showUi() { this.root.classList.add("ui"); clearTimeout(this.uiTimer); this.uiTimer = setTimeout(() => !this.v.paused && this.root.classList.remove("ui"), 3000); }
  toggle() { this.v.paused ? this.v.play().catch(() => {}) : this.v.pause(); }
  fullscreen() {
    if (document.fullscreenElement) document.exitFullscreen();
    else if (this.root.requestFullscreen) this.root.requestFullscreen().catch(() => {});
    else this.v.webkitEnterFullscreen?.();
  }
  key(e) {
    if (e.target.tagName === "SELECT" || e.ctrlKey || e.metaKey || e.altKey) return;
    const f = { " ": () => this.toggle(), k: () => this.toggle(), ArrowLeft: () => this.seek(this.now() - 10), ArrowRight: () => this.seek(this.now() + 10), f: () => this.fullscreen(), Escape: () => { this.close(); render(); } }[e.key];
    if (!f || (e.key === " " && e.target.tagName === "BUTTON")) return;
    e.preventDefault(); f(); this.showUi();
  }
  async goNext() {
    if (this.queue) return openPlayer(this.next.t, this.next.f.index, this.queue.slice(1));
    if (!this.next.item) return openPlayer(this.t, this.next.index);
    // The next episode of the season is an item of its own.
    const d = await fetch("/api/torrents/" + this.next.item).then((r) => r.json()).catch(() => ({}));
    const v = (d.files ?? []).filter((f) => f.kind === "video"), f = v.find((x) => !x.watched || x.watched.position < x.watched.duration * 0.9) ?? v[0];
    if (f && current === this) openPlayer(d, f.index);
  }

  async load() {
    try {
      for (let n = 0; !this.closed; n++) {
        try { this.info = await api(this.base + "/info"); break; } catch (e) {
          if (e.code !== "buffering" && !(e.status >= 502 && n < 60)) throw e;
          this.say("正在向其他使用者取得影片開頭，做種的人少時會比較久", true);
          await new Promise((r) => setTimeout(r, 2000));
        }
      }
    } catch (e) { return this.say(e.message); }
    if (this.closed) return;
    const p = this.info.probe, lang = (t) => scriptName(t.title) || { chi: "中文", zho: "中文", jpn: "日文", eng: "英文" }[t.language] || t.language || `第 ${t.index + 1} 軌`;
    this.duration = p.duration; this.seekBar.max = Math.max(1, Math.floor(p.duration));
    const subs = p.subtitles.filter((s) => s.text).map((s) => ["e" + s.index, lang(s), s]);
    const stem = (this.t.files?.find((f) => f.index === this.file)?.path ?? "").split("/").pop().replace(/\.[^.]*$/, "").toLowerCase();
    const ext = this.info.external_subtitles.map((s, i) => ["x" + i, "字幕檔：" + (s.name.toLowerCase().startsWith(stem) && s.name.slice(stem.length).replace(/^[ ._-]+/, "") || s.name), { title: s.name.slice(stem.length) }]);
    const all = [...subs, ...ext];
    // A file with exactly the name of the video, or marked as Traditional Chinese, was put there to be
    // used. After that: Traditional Chinese first, then any Chinese, then the default track.
    const score = ([id, name, s]) => (id[0] === "x" ? (/^\.[a-z]+$/i.test(s.title) ? 9 : TRADITIONAL.test(s.title) ? 10 : 0.5) : 0) + (TRADITIONAL.test(name + (s.title ?? "")) ? 4 : /chi|zho|zh/.test(s.language ?? "") || /中|简|chs|\bsc\b/i.test(name) ? 2 : 0) + (s.default ? 1 : 0);
    this.sub = [...all].sort((a, b) => score(b) - score(a))[0]?.[0] ?? "";
    this.subSel.replaceChildren(h("option", { value: "" }, "不顯示字幕"), ...all.map(([v, n]) => h("option", { value: v, selected: v === this.sub }, n)));
    this.subSel.value = this.sub; this.subSel.hidden = !all.length;
    this.audio = p.audio.find((a) => a.default)?.index ?? 0;
    this.audSel.replaceChildren(...p.audio.map((a) => h("option", { value: a.index, selected: a.index === this.audio }, lang(a))));
    this.audSel.hidden = p.audio.length < 2;
    this.canCopy = !!p.video?.mse && !!(window.ManagedMediaSource ?? window.MediaSource)?.isTypeSupported(`video/mp4; codecs="${p.video.mse}"`);
    this.qSel.replaceChildren(h("option", { value: "auto" }, "原始畫質"), h("option", { value: "low" }, "省流量"));
    this.qSel.hidden = !this.info.allow_transcode || !this.canCopy;
    const w = this.info.watched, resume = w && w.position > 30 && w.position <= w.duration * (this.queue ? 0.90 : 0.95) ? w.position : 0;
    await this.start(resume);
    if (resume) toast(`從 ${clock(resume)} 繼續播放`);
  }
  playsDirectly() {
    const p = this.info.probe, a = p.audio[this.audio]?.codec;
    return !this.noDirect && this.quality === "auto" && this.canCopy && this.audio === 0 && !this.sub.startsWith("e") &&
      ((this.info.type === "video/mp4" && [undefined, "aac", "mp3"].includes(a)) || (this.info.type === "video/webm" && [undefined, "opus", "vorbis"].includes(a)));
  }
  /** (Re)start playback at a position of the source file. */
  async start(at) {
    const run = ++this.run;
    this.pending = Math.max(0, Math.min(at, Math.max(0, this.duration - 2)));
    this.stopSession();
    this.cues = this.sub.startsWith("x") ? this.cues : [];
    this.say("正在準備影片", true);
    if (this.playsDirectly()) {
      this.direct = true; this.offset = 0;
      this.v.src = "/api" + this.base + "/stream";
      this.v.currentTime = this.pending; this.pending = null;
      this.v.play().catch(() => this.say(""));
      return this.loadExternal();
    }
    this.direct = false;
    const transcode = this.quality === "low" || !this.canCopy;
    if (transcode && !this.info.allow_transcode) return this.say("這個瀏覽器不支援這部影片的格式，而伺服器關閉了轉檔功能。請改用手機或電視的 App 觀看。");
    try {
      const { session } = await api(this.base + "/hls", { method: "POST", body: { start: this.pending, audio: this.audio, subtitle: this.sub.startsWith("e") ? +this.sub.slice(1) : null, transcode } });
      if (run !== this.run) return void api("/hls/" + session, { method: "DELETE" }).catch(() => {});
      this.session = session;
      let s;
      for (;;) {
        s = await api("/hls/" + session);
        if (run !== this.run) return;
        if (s.error) throw new Error("無法播放這部影片：" + s.error);
        if (s.ready) break;
        await new Promise((r) => setTimeout(r, 700));
      }
      this.offset = s.start; const skip = Math.max(0, this.pending - s.start);
      const url = `/api/hls/${session}/index.m3u8`;
      if (window.Hls?.isSupported()) {
        const hls = (this.hls = new Hls({ startPosition: skip, maxBufferLength: 30, maxMaxBufferLength: 60, backBufferLength: 30, maxBufferSize: 40e6 }));
        hls.on(Hls.Events.ERROR, (_, d) => {
          if (!d.fatal || run !== this.run) return;
          if (d.type === "mediaError" && !this.recovered) { this.recovered = true; hls.recoverMediaError(); }
          else if ((this.retries = (this.retries ?? 0) + 1) <= 5) setTimeout(() => run === this.run && this.start(this.now()), 1500);
          else this.say("播放中斷，請返回後再試一次");
        });
        hls.loadSource(url); hls.attachMedia(this.v);
      } else { this.v.src = url; this.v.currentTime = skip; }
      this.v.addEventListener("loadeddata", () => { if (run === this.run) { this.pending = null; this.retries = 0; } }, { once: true });
      this.v.play().catch(() => this.say(""));
      this.sub.startsWith("e") ? this.followSubtitle(run, session, s.subtitle_start) : this.loadExternal();
    } catch (e) { if (run === this.run) this.say(e.message); }
  }
  seek(t) {
    t = Math.max(0, Math.min(t, this.duration || t));
    const rel = t - this.offset, s = this.v.seekable;
    if (this.pending == null && (this.direct || (rel >= 0 && s.length && rel < s.end(s.length - 1) - 1))) this.v.currentTime = rel;
    else { this.pending = t; clearTimeout(this.seekTimer); this.seekTimer = setTimeout(() => this.start(t), 350); }
    this.tick();
  }
  setSubtitle() {
    this.cues = []; this.cue.textContent = "";
    // Embedded subtitles come with the session, so it has to be restarted.
    if (this.sub.startsWith("e") || this.direct !== this.playsDirectly()) this.start(this.now()); else this.loadExternal();
  }
  async loadExternal() {
    const want = this.sub;
    if (!want.startsWith("x") || this.cues.length) return;
    try {
      const r = await fetch("/api" + this.info.external_subtitles[want.slice(1)].url);
      if (!r.ok) throw 0;
      const [cues] = parseVtt((await r.text()) + "\n\n");
      if (this.sub === want) this.cues = cues;
    } catch { toast("字幕載入失敗"); }
  }
  async followSubtitle(run, session, base) {
    let from = 0, rest = ""; const dec = new TextDecoder();
    while (run === this.run && !this.closed) {
      try {
        const r = await fetch(`/api/hls/${session}/sub.vtt?from=${from}`);
        if (r.ok) {
          const b = await r.arrayBuffer(); from += b.byteLength;
          const [cues, tail] = parseVtt(rest + dec.decode(b, { stream: true })); rest = tail;
          if (run === this.run) this.cues.push(...cues.map((c) => ({ ...c, a: c.a + base, z: c.z + base })));
        }
      } catch { /* try again below */ }
      await new Promise((r) => setTimeout(r, 2500));
    }
  }
  tick() {
    const t = this.now();
    if (!this.dragging) { this.seekBar.value = t; this.time.textContent = `${clock(t)} / ${clock(this.duration)}`; }
    const text = this.sub ? [...new Set(this.cues.filter((c) => c.a <= t && t < c.z).map((c) => c.text))].slice(0, 6).join("\n") : "";
    if (this.cue.textContent !== text) this.cue.textContent = text;
  }
  save() {
    if (this.pending != null || !this.duration || this.now() < 5) return;
    if (this.queue) Albums.saved(this.t.id, this.file, this.now(), this.duration);
    api(this.base + "/progress", { method: "PUT", body: { position: this.now(), duration: this.duration } }).catch(() => {});
  }
  stopSession() {
    this.hls?.destroy(); this.hls = null;
    this.v.removeAttribute("src"); this.v.load();
    if (this.session) api("/hls/" + this.session, { method: "DELETE" }).catch(() => {});
    this.session = null;
  }
  close() {
    if (this.closed) return;
    this.save(); this.closed = true; this.run++;
    clearInterval(this.ticker); clearInterval(this.saver); clearTimeout(this.uiTimer); clearTimeout(this.seekTimer);
    document.removeEventListener("keydown", this.keys); this.root.removeEventListener("pointermove", this.moves);
    this.stopSession();
    if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
    this.root.hidden = true; this.root.replaceChildren(); document.body.style.overflow = "";
    current = null;
  }
}
