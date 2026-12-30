"use strict";
const $ = (s, of = document) => of.querySelector(s);
const view = $("#view"), sheet = $("#sheet");
let S = null;          // how things are, from the program
let T = TEXTS.en;
let at = 0;            // drive being looked at
let mode = "auto";     // auto, setup, busy, ready, measured, removed
let busy = null;       // what is being done: { do, letter, force, ... }
let failure = null;
let pick = {};         // choices of the setup
let report = null;      // the last measurement
let welcomed = false;   // the first page was read
let removal = false;    // Windows asked to remove everything
let shown = "";        // to draw again only what changed

const send = (m) => window.chrome.webview.postMessage(m);
const t = (k, ...v) => T[k].replace(/\{(\d)\}/g, (_, n) => v[n]);
const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);
const said = (m) => T.messages.reduce((s, [from, to]) => s.replace(from, to), m.trim().replace(/\r/g, "")).replace(/(\d)\.(\d GB)/g, S.lang === "it" ? "$1,$2" : "$&");
const GB = 2 ** 30;
function human(b) {
  const f = (n, d) => n.toLocaleString(S.lang, { minimumFractionDigits: d, maximumFractionDigits: d });
  return b < 2 ** 20 ? `${f(b / 1024, 0)} KB` : b < GB ? `${f(b / 2 ** 20, 0)} MB` : `${f(b / GB, b < 100 * GB ? 1 : 0)} GB`;
}

const GEAR = `<svg width="20" height="20" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" aria-hidden="true"><path d="M3 6h7m4 0h3M3 14h3m4 0h7"/><circle cx="12" cy="6" r="2"/><circle cx="8" cy="14" r="2"/></svg>`;
const BACK = `<svg width="20" height="20" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 4l-6 6 6 6"/></svg>`;

// A tyre seen from the side. Each piece of the band is a part of what was read: warm if it came from
// the SSD.
const PIECES = 48;
function tyre(small, number, under) {
  const c = 150, point = (r, a) => `${(c + r * Math.sin(a)).toFixed(2)} ${(c - r * Math.cos(a)).toFixed(2)}`;
  let band = "";
  for (let i = 0; i < PIECES; i++) {
    const a = (2 * Math.PI * (i + 0.09)) / PIECES, b = (2 * Math.PI * (i + 0.91)) / PIECES;
    band += `<path class="unlit" d="M${point(105, a)}L${point(129, a)}A129 129 0 0 1 ${point(129, b)}L${point(105, b)}A105 105 0 0 0 ${point(105, a)}z"/>`;
  }
  return `<svg class="tyre ${small ? "small" : ""}" viewBox="0 0 300 300" role="img"><circle cx="150" cy="150" r="149" fill="var(--rubber)"/><circle cx="150" cy="150" r="141" fill="var(--side)"/><g>${band}</g><circle cx="150" cy="150" r="93" fill="var(--rubber)"/><circle cx="150" cy="150" r="86" fill="var(--cover)"/>${small ? `<circle cx="150" cy="150" r="17" fill="var(--rubber)"/>` : `<text class="number" x="150" y="${under ? 160 : 167}"></text><text class="under" x="150" y="184"></text>`}</svg>`;
}
function heat(share, slowly) {
  const all = view.querySelectorAll(".tyre g path"), lit = share > 0 ? Math.max(1, Math.floor(share * PIECES + 0.001)) : 0;
  all.forEach((p, i) => {
    p.style.transitionDelay = slowly ? `${i * 14}ms` : "0ms";
    p.setAttribute("class", i < lit ? "lit" : "unlit");
  });
}
let warming = 0, n = 0;
/** Pieces get warm one after the other, for as long as it takes. */
function warmUp(goOn) {
  clearInterval(warming);
  if (!goOn) n = 0;
  heat(n / PIECES);
  warming = setInterval(() => { if (mode !== "busy") return clearInterval(warming); heat(n / PIECES); n = n >= PIECES ? 0 : n + 1; }, 90);
}

// ---------------------------------------------------------------- choosing the size

/** A slider in hundredths of the SSD, that also says how many GB they are. */
function sizes(room, ssd, hdd, now) {
  const part = (b) => Math.floor((b / ssd.size) * 100);
  const most = Math.max(1, part(room.most)), good = Math.min(most, Math.max(1, Math.round((room.good / ssd.size) * 100)));
  return { most, good, value: Math.min(most, now ? Math.max(1, Math.round((now / ssd.size) * 100)) : good), room, ssd, hdd };
}
const bytes = (z) => (z.value === z.good ? z.room.good : Math.min(z.room.most, (z.value / 100) * z.ssd.size));
function slider(z) {
  const p = ((z.good - 1) / 99) * 100;
  const side = p < 22 ? "left" : p > 78 ? "right" : "";
  return `<div class="size"><span id="how">${t("size")}</span><div class="value"><b></b><span></span></div>
    <div class="track"><input type="range" min="1" max="100" value="${z.value}" aria-labelledby="how"><button class="mark ${side}" data-do="good" style="left:calc(10px + (100% - 20px) * ${p / 100}${side === "left" ? " - 10px" : side === "right" ? " + 10px" : ""})" tabindex="-1">${t("good", z.good)}</button>${z.most < 75 && z.good < 45 ? `<span class="taken">${t("taken")}</span>` : ""}</div><p class="hint"></p></div>`;
}
function slid(z, of) {
  const b = bytes(z), input = $("input[type=range]", of);
  input.value = z.value;
  // Where the thumb is, that never goes out of the track.
  const at = (v) => `calc(10px + (100% - 20px) * ${(v - 1) / 99})`;
  input.style.setProperty("--at", at(z.value));
  input.style.setProperty("--most", z.most < 95 ? at(z.most) : "100%");
  input.setAttribute("aria-valuetext", `${z.value}%, ${human(b)}`);
  $(".value b", of).textContent = `${z.value}%`;
  $(".value span", of).textContent = human(b);
  $(".size .hint", of).textContent = z.ssd.system && z.value > z.good ? t("much") : b < z.hdd.least * GB ? t("little", z.hdd.least) : b > z.hdd.most * GB * 1.05 ? t("waste", z.hdd.most) : "";
}

// ---------------------------------------------------------------- the pages

const letter = () => S.disks[at]?.letters.split(" ")[0] || "";
function notice(text, buttons = "", bad = true) {
  return `<div class="notice ${bad ? "bad" : ""}" role="${bad ? "alert" : "status"}"><p>${esc(text)}</p>${buttons ? `<div class="row">${buttons}</div>` : ""}</div>`;
}
function failed(again = true) {
  if (!failure) return "";
  const inUse = / is in use/.test(failure.text);
  const why = failure.refused ? t("refused") : said(failure.text);
  return notice(why, `${again ? `<button class="link" data-do="retry">${t("retry")}</button>` : ""}${inUse ? `<button class="link danger" data-do="force" title="${esc(t("force_text"))}">${t("force")}</button>` : ""}`) + (inUse ? `<p class="hint">${t("force_text")}</p>` : "");
}

/** The first page of who has just downloaded it. */
function welcome() {
  return `${tyre(true)}<h1>${t("welcome")}</h1><p style="margin-top:6px">${t("setup_text")}</p><ul style="margin-top:14px">${[1, 2, 3].map((n) => `<li><h2>${t(`welcome_${n}`)}</h2><p>${t(`welcome_${n}t`)}</p></li>`).join("")}</ul><div class="end"><button class="go" style="width:100%" data-do="begin">${t("begin")}</button></div>`;
}
function setup() {
  const { hdds, ssds } = S.drives || { hdds: [], ssds: [] };
  if (!S.drives) return "";
  const back = S.disks.length || !S.installed ? `<button class="icon" data-do="home" aria-label="${t("back")}" style="margin:0 0 0 -10px">${BACK}</button>` : "";
  if (!hdds.length || !ssds.length) {
    const k = hdds.length ? "no_ssd" : "no_hdd";
    return `${back}${tyre(true)}<h1>${t(k)}</h1><p style="margin-top:6px">${t(`${k}_text`)}</p><div class="end"><button class="plain" data-do="look">${t("again")}</button></div>`;
  }
  const h = hdds.find((d) => d.number === pick.hdd) || hdds[0];
  const s = ssds.find((d) => d.letter === pick.ssd) || ssds[0];
  if (pick.hdd !== h.number || pick.ssd !== s.letter || !pick.z) pick = { hdd: h.number, ssd: s.letter, z: sizes(s.rooms[h.number], s, h) };
  const option = (v, on, label) => `<option value="${esc(v)}" ${on ? "selected" : ""}>${esc(label)}</option>`;
  return `${back}${tyre(true)}<h1>${t(S.installed ? "setup" : "choose")}</h1>${S.installed ? `<p style="margin-top:6px">${t("setup_text")}</p>` : ""}
    <label class="field"><span>${t("hdd")}</span><select data-pick="hdd">${hdds.map((d) => option(d.number, d === h, `${d.letters} ${d.label ? d.label + ", " : ""}${d.model}, ${human(d.size)}`)).join("")}</select></label>
    <label class="field"><span>${t("ssd")}</span><select data-pick="ssd">${ssds.map((d) => option(d.letter, d === s, `${d.letter} ${d.label ? d.label + ", " : ""}${d.model}, ${human(d.size)}`)).join("")}</select></label>
    <p class="hint">${t(s.system ? "system" : "dedicated")}</p>${slider(pick.z)}${failed(false)}
    <div class="end"><button class="go" style="width:100%" data-do="attach">${t(S.installed ? "start" : "install")}</button><p class="hint" style="text-align:center">${t("permission")}</p></div>`;
}

function drive() {
  const d = S.disks[at], s = d.stats;
  const tabs = S.disks.length > 1 ? `<div class="tabs" role="tablist">${S.disks.map((x, i) => `<button role="tab" aria-selected="${i === at}" data-tab="${i}">${esc(x.letters)}</button>`).join("")}</div>` : "";
  const head = `${tabs}<header><div><h1>${esc(d.letters)} ${esc(d.label || "")}</h1><p>${esc(d.model)}, ${human(d.size)}</p></div><button class="icon" data-do="settings" aria-label="${t("settings")}" title="${t("settings")}">${GEAR}</button></header>`;
  const news = (d.problem ? notice(said(d.problem)) : "") + (s?.broken ? notice(t("broken", d.letters)) : "") + (d.waiting?.stuck ? notice(t("fast_stuck")) : "") + (d.forgotten ? notice(t("forgotten", d.forgotten), "", false) : "") + (s?.damaged ? notice(t("damaged", s.damaged), "", false) : "") + (S.update ? notice(t("update"), `<button class="link" data-do="update">${t("update_yes")}</button>`, false) : "") + failed();
  if (!s) return `${head}${tyre(false, "", "")}${news}`;
  return `${head}${tyre(false, "", "x")}
    <div class="reads"><div><i style="background:var(--warm)"></i><span>${t("ssd_reads")}</span><b data-ssd></b></div><div><i style="background:var(--cold)"></i><span>${t("hdd_reads")}</span><b data-hdd></b></div></div>${news}
    <section><div class="row"><h2>${t("cache")}</h2><span class="amount" data-used></span></div><div class="meter"><i></i></div></section>
    <section><div class="row"><h2 id="fast">${t("fast")}</h2><input type="checkbox" role="switch" class="switch" aria-labelledby="fast" data-do="fast"></div><p data-fast></p></section>
    <div class="end row" style="justify-content:space-between"><button class="link" data-do="measure" ${s.broken ? "disabled" : ""}>${t("measure")}</button><button class="link" data-do="empty">${t("empty")}</button></div>`;
}
/** What changes every second, without touching the rest. */
function numbers() {
  const d = S.disks[at], s = d?.stats;
  if (!s || !$("[data-used]")) return;
  const read = s.ssd_read + s.hdd_read, share = read ? s.ssd_read / read : 0;
  // Never all, if it is not all.
  const whole = share < 1 ? Math.min(99, Math.round(share * 100)) : 100;
  $(".number").textContent = read ? `${whole}%` : "0";
  $(".under").textContent = t(read ? "from_ssd" : "nothing_yet");
  $(".tyre").setAttribute("aria-label", read ? `${whole}% ${t("from_ssd")}` : t("nothing_yet"));
  heat(share, view.dataset.fresh === "1");
  view.dataset.fresh = "0";
  $("[data-ssd]").textContent = human(s.ssd_read);
  $("[data-hdd]").textContent = human(s.hdd_read);
  $("[data-used]").textContent = t("of", human(s.used), human(s.capacity));
  $(".meter i").style.width = `${(s.used / s.capacity) * 100}%`;
  const w = d.waiting, box = $("[data-do=fast]");
  if (!busy) box.checked = !!w && !w.leaving;
  box.disabled = s.broken || busy?.do === "fast";
  $("[data-fast]").textContent = !w ? t("fast_text") : w.leaving ? t("fast_leaving", human(w.bytes)) : w.bytes ? t("fast_waiting", human(w.bytes)) : t("fast_done");
}

function ready() {
  const l = letter();
  return `${tyre(true)}<h1>${t("ready", esc(l))}</h1><ul style="margin-top:14px">${[1, 2, 3].map((n) => `<li><h2>${t(`ready_${n}`)}</h2><p>${t(`ready_${n}t`)}</p></li>`).join("")}</ul><div class="end"><button class="go" style="width:100%" data-do="home">${t("understood")}</button></div>`;
}
function working() {
  return `<div class="progress" style="margin:auto 0">${tyre(false)}<h1>${t(`working_${busy.do}`, esc(busy.letter || ""))}</h1><p>${!busy.asked ? t("asking") : busy.said ? esc(said(busy.said)) : busy.letter ? t("working_text", esc(busy.letter)) : ""}</p></div>`;
}
/** The band gets warm as the measurement goes on: this one has an end. */
function measuring() {
  return `<div class="progress" style="margin:auto 0">${tyre(false, "", "x")}<h1>${t("measuring", esc(busy.letter))}</h1><p>${t("measuring_text", esc(busy.letter))}</p></div><button class="plain" data-do="stop" ${busy.stopping ? "disabled" : ""}>${t("stop")}</button>`;
}
function measured() {
  const r = report, most = Math.max(...r.rounds.map((x) => x.seconds)), n = (v) => v.toLocaleString(S.lang, { minimumFractionDigits: 1, maximumFractionDigits: 1 });
  const bar = (x) => `<div class="bar ${x.kind}"><span>${t(`round_${x.kind}`)}</span><b>${n(x.seconds)} s</b><i style="width:${(x.seconds / most) * 100}%"></i></div>`;
  const last = r.rounds.at(-1);
  return `<button class="icon" data-do="home" aria-label="${t("back")}" style="margin:0 0 0 -10px">${BACK}</button>
    <h1>${r.gain >= 1.15 ? t("times", n(r.gain)) : t("no_times")}</h1><p style="margin-top:6px">${t("measured_text", esc(r.game))}</p>
    <div class="bars">${r.rounds.map(bar).join("")}</div>${last.ssd < 90 ? `<p class="hint">${t("few", last.ssd)}</p>` : ""}
    <div class="end">${S.reports === null ? `<p style="margin-bottom:12px">${t("share_text")}</p><div class="two"><button class="plain" data-do="copy">${t("copy")}</button><button class="go" data-do="share">${t("share")}</button></div>`
      : `<p style="margin-bottom:12px">${t("send_text")}</p><button class="go" style="width:100%" data-do="send" ${r.sent ? "disabled" : ""}>${t(r.sent ? `send_${r.sent}` : "send")}</button><div class="row" style="justify-content:space-between;margin-top:8px"><button class="link" data-do="share">${t("share")}</button><button class="link" data-do="copy">${t("copy")}</button></div>`}</div>`;
}
function stopped() {
  return `${tyre(true)}<h1>${t("stopped")}</h1><p style="margin-top:6px">${t("stopped_text")}</p>${failed()}<div class="end"><button class="go" data-do="restart">${t("restart")}</button></div>`;
}

function draw() {
  if (!S) return;
  at = Math.min(at, Math.max(0, S.disks.length - 1));
  const page = mode === "busy" ? (busy.do === "bench" ? measuring : working) : mode === "measured" && report ? measured : mode === "removed" ? () => `${tyre(true)}<h1>${t("removed")}</h1><p style="margin-top:6px">${t("removed_text")}</p><div class="end"><button class="plain" data-do="close">${t("close")}</button></div>`
    : mode === "ready" && S.disks.length ? ready : S.installed && !S.running ? stopped : !S.installed && !welcomed ? welcome : mode === "setup" || !S.disks.length ? setup : drive;
  const html = page();
  if (page === setup && !html) return send({ do: "look" });
  if (html !== shown) {
    const e = document.activeElement, held = e?.type === "range" ? "[type=range]" : ["do", "pick", "tab"].filter((k) => e?.dataset?.[k]).map((k) => `[data-${k}="${e.dataset[k]}"]`)[0], fresh = view.dataset.page !== page.name + at;
    view.innerHTML = shown = html;
    view.dataset.page = page.name + at;
    view.dataset.fresh = "1";
    if (fresh) view.scrollTop = 0;
    else if (held) $(held, view)?.focus();
    if (failure) $(".notice.bad", view)?.scrollIntoView({ block: "end" });
    if (page === working) warmUp(!fresh);
    if (page === ready) requestAnimationFrame(() => heat(1, true));
  }
  if (page === setup && pick.z && $("input[type=range]", view)) slid(pick.z, view);
  if (page === drive) numbers();
  if (page === measuring) {
    $(".number").textContent = `${busy.n || 0}%`;
    $(".under").textContent = t(`phase_${Math.min(2, Math.floor((busy.n || 0) / 33.4))}`);
    heat((busy.n || 0) / 100);
  }
}

// ---------------------------------------------------------------- sheets over the page

let before = null;
function open(html, ask) {
  before = document.activeElement;
  sheet.className = ask ? "ask" : "";
  sheet.innerHTML = `<div class="sheet" role="dialog" aria-modal="true">${html}</div>`;
  sheet.hidden = false;
  view.inert = true;
  (sheet.querySelector("[autofocus]") || sheet.querySelector("button")).focus();
}
function shut() {
  sheet.hidden = true;
  view.inert = false;
  before?.focus?.();
}
function ask(title, text, yes, action, danger) {
  open(`<h1>${title}</h1><p>${text}</p><div class="two"><button class="plain" data-do="shut" autofocus>${t("cancel")}</button><button class="${danger ? "plain danger" : "go"}" data-do="${action}">${yes}</button></div>`, true);
}
function measure() {
  const l = letter();
  open(`<h1>${t("measure_ask", esc(l))}</h1><p>${t("measure_text", esc(l))}</p><label class="field" style="margin:4px 0"><span>${t("game")}</span><select data-game autofocus><option value="">${t("any_game")}</option></select></label><div class="two"><button class="plain" data-do="shut">${t("cancel")}</button><button class="go" data-do="bench">${t("measure_yes")}</button></div>`, true);
  send({ do: "games", letter: l });
}
function copy(b) {
  const area = document.createElement("textarea");
  area.value = report.text;
  document.body.append(area);
  area.select();
  if (document.execCommand("copy")) b.textContent = t("copied");
  area.remove();
}
let resizing = null;
function settings() {
  const d = S.disks[at], l = esc(letter());
  resizing = d.ssd ? sizes(d.ssd.room, d.ssd, d, d.cache_size) : null;
  open(`<div class="row" style="margin-left:-10px;gap:4px;margin-bottom:8px"><button class="icon" data-do="shut" aria-label="${t("back")}" style="margin:0">${BACK}</button><h1>${t("settings")}</h1></div>
    ${resizing ? `<section><h2>${t("resize")}</h2><p>${t("resize_text")}</p>${slider(resizing).replace(`<span id="how">${t("size")}</span>`, "")}<button class="plain" data-do="resize" disabled>${t("apply")}</button></section>` : ""}
    ${S.reports !== null ? `<section><div class="row"><h2 id="reports">${t("reports")}</h2><input type="checkbox" role="switch" class="switch" aria-labelledby="reports" data-do="reports" ${S.reports ? "checked" : ""}></div><p>${t("reports_text")}</p><button class="link" data-do="preview">${t("preview")}</button></section>` : ""}
    ${S.more ? `<section><button class="link" data-do="other">${t("other")}</button></section>` : ""}
    <section><button class="link" data-do="ask-detach">${t("detach", l)}</button><p>${t("detach_text")}</p></section>
    <section><button class="link danger" data-do="ask-uninstall">${t("uninstall")}</button><p>${t("uninstall_text")}</p></section>
    <p class="hint end">TyreWarmer ${esc(S.version)}</p>`);
  if (resizing) slid(resizing, sheet);
}

// ---------------------------------------------------------------- what the user does

/** Starts something that takes a while. The elevated ones change page until they end. */
function run(action) {
  failure = null;
  if (action.do === "bench") report = null;
  busy = action;
  if (action.do !== "fast" && action.do !== "empty") mode = "busy";
  shut();
  send(action);
  draw();
}
const size = (z) => Math.floor(bytes(z) / 2 ** 20);
const actions = {
  attach: () => run({ do: "attach", letter: S.drives.hdds.find((d) => d.number === pick.hdd).letters.split(" ")[0], cache: pick.ssd, size: pick.z.value === pick.z.good ? null : size(pick.z) }),
  resize: () => run({ do: "resize", letter: letter(), size: size(resizing) }),
  detach: () => run({ do: "detach", letter: letter() }),
  uninstall: () => run({ do: "uninstall" }),
  update: () => run({ do: "update" }),
  restart: () => run({ do: "update" }),
  fast: (e) => run({ do: "fast", letter: letter(), on: e.checked }),
  "empty-yes": () => run({ do: "empty", letter: letter() }),
  empty: () => ask(t("empty_ask", esc(letter())), t("empty_text"), t("empty_yes"), "empty-yes"),
  "ask-detach": () => ask(t("detach_ask", esc(letter())), t("detach_text"), t("detach_yes"), "detach"),
  "ask-uninstall": () => ask(t("uninstall_ask"), t("uninstall_text"), t("uninstall_yes"), "uninstall", true),
  measure, copy,
  bench: () => { const v = $("[data-game]", sheet).value; run({ do: "bench", letter: letter(), game: v === "" ? null : +v }); },
  stop: () => { busy.stopping = true; send({ do: "stop" }); draw(); },
  share: () => send({ do: "share" }),
  send: () => { report.sent = "going"; send({ do: "send" }); draw(); },
  reports: (e) => { S.reports = e.checked; send({ do: "reports", on: e.checked }); },
  preview: () => send({ do: "preview" }),
  retry: () => run({ ...failure.action, force: false, asked: false, said: "" }),
  force: () => run({ ...failure.action, force: true, asked: false, said: "" }),
  good: () => { const z = sheet.hidden ? pick.z : resizing; z.value = z.good; slide(z); },
  settings, shut,
  other: () => { shut(); mode = "setup"; pick = {}; failure = null; S.drives = null; draw(); },
  home: () => { mode = "auto"; failure = null; welcomed = false; draw(); },
  begin: () => { welcomed = true; draw(); },
  look: () => { S.drives = null; send({ do: "look" }); },
  close: () => send({ do: "close" }),
};
function slide(z) {
  slid(z, sheet.hidden ? view : sheet);
  const apply = $("[data-do=resize]", sheet);
  if (apply && !sheet.hidden) apply.disabled = Math.abs(bytes(z) - S.disks[at].cache_size) < z.ssd.size / 200;
}
document.addEventListener("click", (e) => {
  const b = e.target.closest("[data-do], [data-tab]");
  if (!b || b.disabled) return;
  if (b.dataset.tab) { at = +b.dataset.tab; failure = null; return draw(); }
  actions[b.dataset.do]?.(b);
});
document.addEventListener("input", (e) => {
  if (e.target.type !== "range") return;
  const z = sheet.hidden ? pick.z : resizing;
  z.value = Math.min(z.most, +e.target.value);
  slide(z);
});
document.addEventListener("change", (e) => {
  const what = e.target.dataset.pick;
  if (what) { pick = { ...pick, [what]: what === "hdd" ? +e.target.value : e.target.value, z: null }; draw(); }
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && !sheet.hidden) shut();
});

/** From the list of installed programs: the question comes when the page knows how things are. */
function asked() {
  if (!removal || !S?.installed || busy) return;
  removal = false;
  actions["ask-uninstall"]();
}

window.chrome.webview.addEventListener("message", ({ data: m }) => {
  if (m.type === "state") {
    // The list of drives comes only when it is asked for.
    const drives = m.drives || S?.drives;
    S = { ...m, drives };
    T = TEXTS[S.lang];
    document.documentElement.lang = S.lang;
    draw();
    asked();
  } else if (m.type === "progress") {
    if (!busy) return;
    busy.asked = true;
    // How much is left. How it ended has a page of its own.
    if (/ to go$| goes to the hard drive now/.test(m.text)) busy.said = m.text;
    draw();
  } else if (m.type === "remove") {
    removal = true;
    asked();
  } else if (m.type === "measured") {
    if (busy) busy.n = m.n;
    draw();
  } else if (m.type === "sent") {
    report.sent = m.ok ? "done" : "";
    draw();
    if (!m.ok) $("[data-do=send]", view)?.replaceChildren(t("send_failed"));
  } else if (m.type === "preview") {
    if (!sheet.hidden) open(`<div class="row" style="margin-left:-10px;gap:4px;margin-bottom:8px"><button class="icon" data-do="settings" aria-label="${t("back")}" style="margin:0">${BACK}</button><h1>${t("preview")}</h1></div><p>${t("preview_text")}</p><pre>${esc(m.text)}</pre>`);
  } else if (m.type === "report") {
    report = m;
  } else if (m.type === "games") {
    const list = $("[data-game]", sheet);
    if (!sheet.hidden && list && m.letter === letter()) list.append(...m.names.map((name, i) => new Option(name, i)));
  } else if (m.type === "done") {
    const was = busy;
    busy = null;
    failure = m.ok ? null : { text: m.text, refused: m.refused, action: was };
    if (mode === "busy") mode = m.ok ? { attach: "ready", uninstall: "removed", bench: "measured" }[was.do] || "auto" : was.do === "attach" && S.disks.length ? "setup" : "auto";
    if (m.ok && was.do !== "attach") S.drives = null;
    draw();
  }
});
send({ do: "ready" });
