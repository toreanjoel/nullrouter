// nr's page: shows the state the server streams and answers what it asks.
// Everything is put in as text; only replies are HTML, and those are
// rendered by nr, with any HTML the model wrote escaped.
"use strict";

const $ = (id) => document.getElementById(id);
const KEY = "nr-key";
let key = localStorage.getItem(KEY) || "";
let entries = [];
let now = { live: "", ask: null, status: {}, ended: "" };
let shownAsk = 0;      // the question the sheet is showing
let busySince = 0;
let follow = true;     // keep the end in view until the user scrolls up
let lastChats = null;

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}

function icon(name) {
  const ns = "http://www.w3.org/2000/svg";
  const s = document.createElementNS(ns, "svg");
  const u = document.createElementNS(ns, "use");
  u.setAttribute("href", "#i-" + name);
  s.append(u);
  return s;
}

/* ---------------------------------------------------------------- server */

async function call(path, body) {
  const o = { headers: { Authorization: "Bearer " + key }, cache: "no-store" };
  if (body !== undefined) {
    o.method = "POST";
    o.body = JSON.stringify(body);
  }
  const r = await fetch(path, o);
  if (!r.ok) {
    const e = new Error((await r.text()).trim() || r.statusText);
    e.status = r.status;
    throw e;
  }
  return r.json();
}

function fail(e) {
  $("err").textContent = e ? e.message : "";
  $("err").hidden = !e;
}

async function answer(text, images) {
  const a = now.ask;
  if (!a) return false;
  try {
    await call("/answer", { id: a.id, text, images });
    fail(null);
    return true;
  } catch (e) {
    fail(e);
    return false;
  }
}

const idle = () => !!now.ask && now.ask.kind === "chat";

// command runs a slash command, when nr is waiting for a message.
async function command(text) {
  if (!idle()) return;
  document.body.classList.remove("side-open");
  follow = true;
  await answer(text);
}

function stop() {
  call("/stop", {}).catch(fail);
}

async function listen() {
  let wait = 300;
  for (;;) {
    const quit = new AbortController();
    let dog;
    // nr sends something every five seconds; silence means it is gone, or
    // the phone slept and the connection with it.
    const pet = () => { clearTimeout(dog); dog = setTimeout(() => quit.abort(), 13000); };
    try {
      pet();
      const r = await fetch("/events", {
        headers: { Authorization: "Bearer " + key }, cache: "no-store", signal: quit.signal,
      });
      if (r.status === 401) {
        clearTimeout(dog);
        localStorage.removeItem(KEY);
        login("");
        return;
      }
      if (!r.ok) throw new Error(r.statusText);
      wait = 300;
      const rd = r.body.pipeThrough(new TextDecoderStream()).getReader();
      let buf = "";
      for (;;) {
        const { value, done } = await rd.read();
        if (done) break;
        pet();
        buf += value;
        const parts = buf.split("\n");
        buf = parts.pop();
        for (const p of parts) if (p) take(JSON.parse(p));
        if (now.ended) { clearTimeout(dog); quit.abort(); return; }
      }
    } catch (e) { /* tried again below */ }
    clearTimeout(dog);
    link("waiting", "Reconnecting");
    if (wait > 2000) {
      link("closed", "nr not reachable");
      fail(new Error("nr is not answering. If it has stopped, start it again."));
    }
    await new Promise((ok) => setTimeout(ok, wait));
    wait = Math.min(wait * 2, 4000);
  }
}

function take(e) {
  if (e.type === "entry") {
    entries[e.at] = e.entry;
    draw();
    return;
  }
  if (e.type === "all") {
    entries = e.entries || [];
    fail(null);
  }
  now = { live: e.live, ask: e.ask, status: e.status || now.status, ended: e.ended || "" };
  state();
  draw();
}

/* ---------------------------------------------------------- conversation */

function diff(text) {
  const pre = el("pre", "nr-diff");
  const code = el("code");
  for (const l of text.replace(/\n$/, "").split("\n")) {
    const c = l[0];
    if (c === "+" || c === "-") {
      const d = el("span", "d-line " + (c === "+" ? "d-add" : "d-del"));
      d.append(el("span", "d-sign", c), l.slice(1));
      code.append(d);
    } else {
      code.append(el("span", "d-line d-hunk", l));
    }
  }
  pre.append(code);
  return pre;
}

const isStep = (e) => e.kind === "line" && /^\s+· /.test(e.text);
const step = (e) => e.text.replace(/^\s+· /, "");

// groups joins neighbouring steps, and neighbouring lines, into one block.
function groups() {
  const out = [];
  for (const e of entries) {
    if (!e || (e.kind === "line" && !e.text.trim() && !out.length)) continue;
    // The terminal's greeting, and the note after a cancelled list, say
    // what the page shows already.
    if (e.kind === "line" && /^(nr · .* · \/help|error: no (model|folder) picked)$/.test(e.text)) continue;
    const kind = isStep(e) ? "steps" : e.kind === "line" ? "lines" : e.kind;
    const last = out[out.length - 1];
    if ((kind === "steps" || kind === "lines") && last && last.kind === kind) last.of.push(e);
    else out.push({ kind, of: [e] });
  }
  return out;
}

function clock(t) {
  const d = new Date(t);
  return d.getFullYear() < 2000 ? "" : d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
}

function message(cls, who, ic, e) {
  const box = el("div", "entry msg " + cls);
  const av = el("div", "avatar");
  av.append(icon(ic));
  const body = el("div", "body");
  const head = el("div", "nr-head");
  head.append(el("span", "nr-who", who));
  if (clock(e.when)) head.append(el("time", "", clock(e.when)));
  const prose = el("div", "prose");
  body.append(head, prose);
  box.append(av, body);
  return [box, prose];
}

function html(into, h) {
  into.innerHTML = h;
  for (const a of into.querySelectorAll("a")) {
    a.target = "_blank";
    a.rel = "noopener noreferrer";
  }
  for (const t of into.querySelectorAll("table")) {
    const w = el("div", "nr-table");
    t.replaceWith(w);
    w.append(t);
  }
}

function block(g) {
  const e = g.of[0];
  if (g.kind === "user" && !e.pics && /^\/\w+( \w+)?$/.test(e.text)) return el("div", "entry k-answer", e.text);
  if (g.kind === "user") {
    const [box, prose] = message("k-user", "You", "person", e);
    if (e.text) prose.append(el("p", "typed", e.text));
    if (e.pics) prose.append(shots(e.pics));
    return box;
  }
  if (g.kind === "reply") {
    const [box, prose] = message("k-assistant", "nullrouter", "wave", e);
    html(prose, e.html);
    return box;
  }
  if (g.kind === "steps") {
    const d = el("details", "entry k-steps");
    const s = el("summary");
    s.append(el("b", "", g.of.length === 1 ? "1 step" : g.of.length + " steps"), el("span", "", step(g.of[g.of.length - 1])));
    d.append(s, ...g.of.map((x) => el("div", "", step(x))));
    return d;
  }
  if (g.kind === "change") {
    const c = el("div", "entry k-change" + (e.ok ? " ok" : ""));
    const top = el("div", "top");
    top.append(el("span", "", e.text), el("b", "", e.ok ? "allowed" : "refused"));
    c.append(top);
    if (e.diff) c.append(diff(e.diff));
    return c;
  }
  if (g.kind === "answer") return el("div", "entry k-answer", e.text);
  const l = el("div", "entry k-lines");
  for (const x of g.of) {
    if (/^error: .*\bstopped$/.test(x.text)) { l.append(el("div", "", "Stopped.")); continue; }
    l.append(el("div", /^(error:|nr: )/.test(x.text) ? "err" : /^\s+✓/.test(x.text) ? "tick" : "", x.text || " "));
  }
  return l;
}

const loaded = new Map(); // image id: its blob URL, once fetched

// shots shows a message's images. They need the key, so they are fetched
// here and not by the img itself.
function shots(pics) {
  const box = el("div", "shots");
  for (const p of pics) {
    const s = el("span", "", p.label);
    box.append(s);
    if (!p.id) continue;
    if (!loaded.has(p.id)) {
      loaded.set(p.id, fetch("/image/" + p.id, { headers: { Authorization: "Bearer " + key } })
        .then((r) => { if (!r.ok) throw new Error(r.statusText); return r.blob(); })
        .then((b) => URL.createObjectURL(b)));
    }
    loaded.get(p.id).then((u) => {
      const i = el("img");
      i.alt = i.title = p.label;
      i.onload = () => { if (follow) toEnd(); };
      i.src = u;
      s.replaceWith(i);
    }, () => loaded.delete(p.id)); // the label stays
  }
  return box;
}

let drawn = []; // what each block on the page was made from

function draw() {
  const box = $("entries");
  const gs = groups();
  document.body.classList.toggle("empty", !gs.length && !now.live && idle());
  gs.forEach((g, i) => {
    const sig = JSON.stringify(g);
    if (drawn[i] === sig) return;
    const n = block(g);
    const old = box.children[i];
    if (i < drawn.length) {
      if (old.open) n.open = true;
      n.classList.add("still");
      old.replaceWith(n);
    } else {
      box.insertBefore(n, box.children[drawn.length] || null);
    }
    drawn[i] = sig;
  });
  while (drawn.length > gs.length) box.children[--drawn.length].remove();

  let live = $("live");
  if (now.live) {
    if (!live) {
      const [b] = message("k-assistant live", "nullrouter", "wave", { when: 0 });
      live = b;
      live.id = "live";
      box.append(live);
    }
    html(live.querySelector(".prose"), now.live);
  } else if (live) {
    live.remove();
  }

  let w = $("working");
  const busy = !now.ask && !now.ended;
  if (busy && !w) {
    w = el("div", "entry");
    w.id = "working";
    const dots = el("span", "thinking");
    dots.append(el("i"), el("i"), el("i"));
    w.append(dots, el("span", "for"));
  }
  if (busy) box.append(w);
  else if (w) w.remove();
  tick();
  if (follow) toEnd();
}

function tick() {
  const w = $("working");
  if (w && busySince) w.lastChild.textContent = Math.round((Date.now() - busySince) / 1000) + "s";
}

function toEnd() {
  const s = $("scroll");
  s.scrollTop = s.scrollHeight;
}

/* ---------------------------------------------------------------- status */

function link(st, label) {
  $("status").dataset.state = st;
  $("status").querySelector(".label").textContent = label;
}

const short = (n) => (n < 1000 ? "" + n : (n / 1000).toFixed(n < 100000 ? 1 : 0).replace(/\.0$/, "") + "k");

function state() {
  const s = now.status;
  if (now.ended) {
    link("closed", "Stopped");
    fail(new Error(now.ended + " Start it again to go on."));
  } else {
    link("live", idle() ? "Ready" : now.ask ? "Waiting for you" : "Working");
  }
  if (now.ask) busySince = 0;
  else if (!busySince) busySince = Date.now();

  $("title").textContent = s.title || "";
  $("where").textContent = s.folder ? "nr works in " + s.folder : "Chat only: no files or commands.";
  $("p-folder").hidden = !s.folder;
  $("p-folder").lastChild.textContent = (s.folder || "").split(/[\\/]/).filter(Boolean).pop() || s.folder || "";
  $("p-model").hidden = !s.model;
  $("p-model").lastChild.textContent = s.model || "";
  const t = $("p-tunnel");
  t.hidden = !s.tunnel;
  t.className = "pill " + (s.tunnel === "WG up" ? "up" : "down");
  t.lastChild.textContent = (s.tunnel || "").replace("WG", "Tunnel");
  const full = s.window ? Math.round((100 * s.used) / s.window) : 0;
  $("s-used").textContent = s.used ? `ctx ${full}%` : "";
  $("s-used").title = `${short(s.used || 0)} of ${short(s.window || 0)} tokens of the model's context used`;
  $("s-used").classList.toggle("full", full >= 60);
  $("s-speed").textContent = s.speed ? Math.round(s.speed) + " tok/s" : "";
  $("terse").textContent = s.terse ? "on" : "off";

  for (const b of document.querySelectorAll("[data-cmd], #new, #p-folder, #p-model, #p-tunnel")) b.disabled = !idle();
  sendButton();
  sheet();
  if (idle()) chats();
}

function sendButton() {
  const b = $("send");
  const working = !idle() && !now.ended && !!now.status.model;
  b.classList.toggle("stop", working);
  b.setAttribute("aria-label", working ? "Stop" : "Send");
  b.firstElementChild.firstElementChild.setAttribute("href", working ? "#i-stop" : "#i-send");
  b.disabled = working ? false : sending || !idle() || (!$("input").value.trim() && !tray.length);
}

/* ----------------------------------------------------------------- sheet */

function button(label, cls, act) {
  const b = el("button", "btn " + cls, label);
  b.type = "button";
  b.onclick = act;
  return b;
}

// once sends an answer and locks the sheet, so a second tap cannot answer
// the next question.
async function once(text) {
  for (const b of $("prompt").querySelectorAll("button, input")) b.disabled = true;
  if (!(await answer(text))) for (const b of $("prompt").querySelectorAll("button, input")) b.disabled = false;
}

function sheet() {
  const p = $("prompt");
  const a = now.ask;
  const asking = !!a && a.kind !== "chat";
  $("composer").hidden = asking;
  if (!asking) {
    if (shownAsk) { p.hidden = true; p.replaceChildren(); shownAsk = 0; }
    return;
  }
  if (shownAsk === a.id) return;
  shownAsk = a.id;
  p.hidden = false;
  p.replaceChildren();
  const cancel = () => button("Cancel", "quiet", stop);

  if (a.kind === "approve") {
    const cmd = a.prompt.startsWith("run: ");
    p.append(el("p", "p-kicker", cmd ? "Run this command?" : "Make this change?"));
    p.append(el("p", "p-question" + (cmd ? " cmd" : ""), cmd ? a.prompt.slice(5) : a.prompt));
    if (a.diff) p.append(diff(a.diff));
    const row = el("div", "p-row");
    const all = button("Allow everything until nr stops", "quiet wide", () => {
      if (all.dataset.sure) { once("a"); return; }
      all.dataset.sure = "1";
      all.textContent = "Sure? nr will not ask again before edits or commands";
      all.classList.add("danger");
    });
    row.append(button("No", "", () => once("n")), button("Yes", "yes", () => once("y")), all);
    p.append(row);
  } else if (a.kind === "yesno") {
    p.append(el("p", "p-question", a.prompt));
    const row = el("div", "p-row");
    row.append(button("No", "", () => once("n")), button("Yes", "yes", () => once("y")));
    p.append(row);
  } else if (a.kind === "choose") {
    p.append(el("p", "p-question", a.prompt));
    const list = el("div", "p-list");
    a.options.forEach((o, i) => {
      const b = el("button", "", o);
      b.type = "button";
      b.onclick = () => once(String(i + 1));
      list.append(b);
    });
    if (a.options.length > 8) {
      const f = el("input", "p-other");
      f.placeholder = "Filter " + a.options.length;
      f.setAttribute("aria-label", "Filter");
      f.oninput = () => {
        const q = f.value.toLowerCase();
        for (const b of list.children) b.hidden = !b.textContent.toLowerCase().includes(q);
      };
      p.append(f);
    }
    p.append(list);
    if (a.cancel) p.append(cancel());
  } else {
    p.append(el("p", "p-question", a.prompt));
    const f = el("form");
    const i = el("input", "p-other");
    i.type = a.kind === "secret" ? "password" : "text";
    i.autocomplete = "off";
    i.autocapitalize = "off";
    i.spellcheck = false;
    i.placeholder = a.default || "";
    i.setAttribute("aria-label", a.prompt);
    const row = el("div", "p-row");
    const ok = el("button", "btn yes", "Continue");
    if (a.cancel) row.append(cancel()); else ok.classList.add("wide");
    row.append(ok);
    f.append(i, row);
    f.onsubmit = (ev) => { ev.preventDefault(); once(i.value); };
    p.append(f);
    i.focus();
  }
  if (follow) requestAnimationFrame(toEnd);
}

/* ----------------------------------------------------------------- chats */

async function chats() {
  let list;
  try { list = await call("/chats"); } catch (e) { return; }
  const sig = JSON.stringify([list, now.status.chat]);
  if (sig === lastChats) return;
  lastChats = sig;
  const nav = $("threads");
  nav.replaceChildren();
  if (!list.length) nav.append(el("p", "t-none", "No saved chats in this folder yet."));
  let day = "";
  for (const c of list) {
    const d = new Date(c.when);
    const label = d.toDateString() === new Date().toDateString() ? "Today" : d.toLocaleDateString([], { day: "numeric", month: "short", year: "numeric" });
    if (label !== day) { day = label; nav.append(el("div", "t-group", label)); }
    const b = el("button", "t-item");
    b.type = "button";
    if (c.id === now.status.chat) b.setAttribute("aria-current", "true");
    b.append(el("span", "t-title", c.title || "Untitled"), el("span", "t-meta", clock(c.when)));
    b.onclick = () => command("/resume " + c.id);
    nav.append(b);
  }
}

/* ----------------------------------------------------------------- login */

function login(err) {
  $("login").hidden = false;
  $("login-err").textContent = err;
}

async function enter(code) {
  try {
    const r = await fetch("/login", { method: "POST", body: JSON.stringify({ code }) });
    if (!r.ok) throw new Error((await r.text()).trim());
    key = (await r.json()).key;
    localStorage.setItem(KEY, key);
    $("login").hidden = true;
    listen();
  } catch (e) {
    login(e.message);
  }
}

/* ---------------------------------------------------------------- images */

const MAX_IMAGES = 6, MAX_MB = 8; // as nr checks them
const tray = []; // to go with the next message: { file, url }
let sending = false;

function attach(files) {
  let bad = "";
  for (const file of files) {
    if (!/^image\/(png|jpeg|gif|webp)$/.test(file.type)) bad = file.name + " is not a PNG, JPEG, GIF or WebP image.";
    else if (file.size > MAX_MB << 20) bad = `${file.name} is over ${MAX_MB} MB.`;
    else if (tray.length === MAX_IMAGES) bad = `At most ${MAX_IMAGES} images a message.`;
    else tray.push({ file, url: URL.createObjectURL(file) });
  }
  fail(bad ? new Error(bad) : null);
  drawTray();
}

function drawTray() {
  $("tray").hidden = !tray.length;
  $("tray").replaceChildren(...tray.map((t) => {
    const d = el("div");
    const i = el("img");
    i.src = t.url;
    i.alt = i.title = t.file.name;
    const x = el("button", "", "×");
    x.type = "button";
    x.setAttribute("aria-label", "Remove " + t.file.name);
    x.onclick = () => { drop([t]); $("input").focus(); };
    d.append(i, x);
    return d;
  }));
  sendButton();
}

function drop(gone) {
  for (const t of gone) {
    const at = tray.indexOf(t);
    if (at < 0) continue;
    tray.splice(at, 1);
    URL.revokeObjectURL(t.url);
  }
  drawTray();
}

const base64 = (file) => new Promise((ok, no) => {
  const r = new FileReader();
  r.onload = () => ok(r.result.slice(r.result.indexOf(",") + 1));
  r.onerror = () => no(new Error("Could not read " + file.name));
  r.readAsDataURL(file);
});

$("attach").onclick = () => $("files").click();
$("files").onchange = () => { attach($("files").files); $("files").value = ""; };
$("input").addEventListener("paste", (ev) => {
  const c = ev.clipboardData;
  // Text copied from an office program brings a picture of itself along; a
  // copied file only its name.
  if (!c.files.length || (c.getData("text/plain") && c.getData("text/html"))) return;
  ev.preventDefault();
  attach(c.files);
});
const dragged = (ev) => ev.dataTransfer && ev.dataTransfer.types.includes("Files");
document.addEventListener("dragover", (ev) => {
  if (!dragged(ev)) return;
  ev.preventDefault(); // or the browser opens the file in place of the page
  document.body.classList.add("dropping");
});
document.addEventListener("dragleave", (ev) => { if (!ev.relatedTarget) document.body.classList.remove("dropping"); });
document.addEventListener("drop", (ev) => {
  if (!dragged(ev)) return;
  ev.preventDefault();
  document.body.classList.remove("dropping");
  attach(ev.dataTransfer.files);
});

/* ------------------------------------------------------------------ keys */

function grow() {
  const i = $("input");
  i.style.height = "auto";
  i.style.height = i.scrollHeight + "px";
}

$("composer").onsubmit = async (ev) => {
  ev.preventDefault();
  if (!idle()) { if (now.status.model) stop(); return; }
  const text = $("input").value;
  const pics = [...tray];
  if (sending || (!text.trim() && !pics.length)) return;
  follow = true;
  sending = true;
  sendButton();
  try {
    const images = await Promise.all(pics.map(async (t) => ({ name: t.file.name, data: await base64(t.file) })));
    if (await answer(text, images)) {
      if ($("input").value === text) $("input").value = ""; // kept if typed on meanwhile
      drop(pics);
      grow();
    }
  } catch (e) {
    fail(e);
  }
  sending = false;
  sendButton();
};
$("input").oninput = () => { grow(); sendButton(); };
$("input").onkeydown = (ev) => {
  // On a touch keyboard Enter is a new line; the button sends.
  if (ev.key === "Enter" && !ev.shiftKey && !ev.isComposing && !matchMedia("(hover: none)").matches) {
    ev.preventDefault();
    if (idle()) $("composer").requestSubmit();
  }
};
document.addEventListener("keydown", (ev) => {
  if (ev.key !== "Escape") return;
  if (document.body.classList.contains("side-open")) document.body.classList.remove("side-open");
  else if (!idle() && now.status.model && !now.ended) stop();
});
document.addEventListener("click", (ev) => {
  const c = ev.target.closest(".nr-copy");
  if (!c) return;
  navigator.clipboard.writeText(c.closest(".nr-code").querySelector("pre").textContent).then(() => {
    c.textContent = "copied";
    setTimeout(() => { c.textContent = "copy"; }, 1200);
  }, () => { c.textContent = "could not copy"; });
});
$("menu").onclick = () => document.body.classList.toggle("side-open");
$("scrim").onclick = () => document.body.classList.remove("side-open");
$("new").onclick = () => command("/clear");
for (const b of document.querySelectorAll("[data-cmd]")) b.onclick = () => command(b.dataset.cmd);
$("p-folder").onclick = () => command("/folder");
$("p-model").onclick = () => command("/model");
$("p-tunnel").onclick = () => command(now.status.tunnel === "WG up" ? "/wg down" : "/wg up");
$("scroll").onscroll = () => {
  const s = $("scroll");
  follow = s.scrollHeight - s.scrollTop - s.clientHeight < 60;
  $("latest").hidden = follow;
};
$("latest").onclick = () => { follow = true; toEnd(); };
new ResizeObserver(() => { if (follow) toEnd(); }).observe($("scroll"));
setInterval(tick, 1000);

$("login-form").onsubmit = (ev) => {
  ev.preventDefault();
  enter($("code").value.trim().replace(/^.*#/, ""));
};
// A link opened in a tab that already has the page only changes the hash.
function fromLink() {
  const code = location.hash.slice(1);
  if (!code) return false;
  history.replaceState(null, "", "/");
  enter(code);
  return true;
}
window.addEventListener("hashchange", () => { if (location.hash) location.reload(); });
if (!fromLink()) {
  if (key) listen();
  else login("");
}
