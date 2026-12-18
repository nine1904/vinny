// Frontend for Vinny'cius. Talks to the Rust backend through Tauri.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);

const RUNNING = new Set(["connecting", "downloading", "processing"]);
const UNFINISHED = new Set(["waiting", "queued", "connecting", "downloading", "processing", "paused", "error"]);
const BADGE = { Compressed: "ZIP", Documents: "DOC", Music: "AUD", Programs: "APP", Video: "VID", Images: "IMG", General: "FILE" };
const STATUS_TEXT = {
  waiting: "In queue", queued: "Starting soon", connecting: "Connecting…", downloading: "",
  processing: "Processing…", paused: "Paused", done: "Complete", error: "Failed",
};

const tasks = new Map();     // id -> task (from Rust)
const live = new Map();      // id -> { speed, eta, percent, segments }
const rows = new Map();      // id -> <tr>
const selected = new Set();
let lastClicked = null;
let filter = "all";
let query = "";
let settings = {};
let engineReady = false;

// ---------- helpers ----------

function fmtBytes(n) {
  if (n == null || isNaN(n)) return "";
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(i === 0 ? 0 : n < 10 ? 2 : 1)} ${u[i]}`;
}

function fmtEta(s) {
  if (s == null || !isFinite(s)) return "";
  s = Math.round(s);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s`;
  const h = Math.floor(m / 60);
  return h < 48 ? `${h}h ${m % 60}m` : `${Math.floor(h / 24)}d`;
}

function fmtDate(ms) {
  if (!ms) return "";
  const d = new Date(ms);
  const today = new Date();
  if (d.toDateString() === today.toDateString()) {
    return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  }
  return d.toLocaleDateString([], { day: "numeric", month: "short", year: d.getFullYear() === today.getFullYear() ? undefined : "numeric" });
}

let toastTimer;
function toast(msg, action) {
  const t = $("toast");
  t.replaceChildren();
  const span = document.createElement("span");
  span.className = "msg";
  span.textContent = msg;
  t.append(span);
  if (action) {
    const b = document.createElement("button");
    b.textContent = action.label;
    b.addEventListener("click", () => { t.hidden = true; action.run(); });
    const x = document.createElement("button");
    x.textContent = "✕";
    x.title = "Dismiss";
    x.addEventListener("click", () => (t.hidden = true));
    t.append(b, x);
  }
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.hidden = true), action ? 9000 : 3500);
}

async function call(cmd, args) {
  try {
    return await invoke(cmd, args);
  } catch (e) {
    toast(String(e));
    throw e;
  }
}

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text != null) e.textContent = text;
  return e;
}

function taskCategory(t) {
  return t.category || (t.kind === "media" ? (t.format === "audio" ? "Music" : "Video") : "General");
}

function taskName(t) {
  return t.fileName || t.url;
}

// ---------- filtering ----------

function matches(t) {
  if (query) {
    const q = query.toLowerCase();
    if (!taskName(t).toLowerCase().includes(q) && !t.url.toLowerCase().includes(q)) return false;
  }
  if (filter === "all") return true;
  if (filter === "unfinished") return UNFINISHED.has(t.status);
  if (filter === "finished") return t.status === "done";
  if (filter === "queue") return t.status === "waiting" || t.status === "queued";
  if (filter.startsWith("cat:")) return taskCategory(t) === filter.slice(4);
  return true;
}

function updateCounts() {
  const all = [...tasks.values()];
  for (const b of document.querySelectorAll(".side-item")) {
    const f = b.dataset.filter;
    const saved = filter;
    filter = f;
    const n = all.filter(matches).length;
    filter = saved;
    b.querySelector(".count").textContent = n || "";
  }
}

// ---------- table ----------

function buildRow(t) {
  const tr = document.createElement("tr");
  tr.dataset.id = t.id;
  tr.innerHTML = `
    <td><div class="name-cell"><span class="badge"></span><span class="nm"></span></div></td>
    <td class="c-size"></td>
    <td class="c-status"><div class="st"><span class="txt"></span><div class="minibar"><div></div></div></div></td>
    <td class="c-speed"></td>
    <td class="c-eta"></td>
    <td class="c-added"></td>`;
  tr.addEventListener("click", (e) => onRowClick(e, t.id));
  tr.addEventListener("dblclick", () => onRowOpen(t.id));
  tr.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    if (!selected.has(t.id)) selectOnly(t.id);
    showMenu(e.clientX, e.clientY);
  });
  return tr;
}

function progressOf(t) {
  const lv = live.get(t.id) || {};
  const total = lv.total ?? t.total;
  const done = lv.downloaded ?? t.downloaded ?? 0;
  let pct = lv.percent;
  if (pct == null && total) pct = (done / total) * 100;
  if (t.status === "done") pct = 100;
  return { total, done, pct, speed: lv.speed, eta: lv.eta };
}

function renderRow(t) {
  let tr = rows.get(t.id);
  if (!tr) {
    tr = buildRow(t);
    rows.set(t.id, tr);
  }
  tr.className = `${t.status}${selected.has(t.id) ? " selected" : ""}`;
  tr.hidden = !matches(t);

  const cat = taskCategory(t);
  const badge = tr.querySelector(".badge");
  badge.className = `badge ${cat}`;
  badge.textContent = BADGE[cat] || "FILE";
  const nm = tr.querySelector(".nm");
  nm.textContent = taskName(t);
  nm.title = t.fileName ? `${t.fileName}\n${t.url}` : t.url;

  const p = progressOf(t);
  const cells = tr.children;
  cells[1].textContent = p.total ? fmtBytes(p.total) : t.status === "done" ? fmtBytes(p.done) : "";

  const txt = tr.querySelector(".st .txt");
  const bar = tr.querySelector(".minibar");
  let label = STATUS_TEXT[t.status] ?? t.status;
  if (t.status === "downloading" || (t.status === "paused" && p.pct != null)) {
    label = p.pct != null ? `${p.pct.toFixed(1)}%` : fmtBytes(p.done);
    if (t.status === "paused") label += " · Paused";
  }
  if (t.status === "processing" && t.message) label = t.message;
  txt.textContent = label;
  txt.title = t.status === "error" ? t.message : "";
  bar.classList.toggle("indeterminate", t.status === "connecting" || t.status === "processing" || (t.status === "downloading" && p.pct == null));
  bar.firstElementChild.style.width = `${p.pct ?? 0}%`;
  bar.hidden = t.status === "done" || t.status === "error" || t.status === "waiting";

  const running = RUNNING.has(t.status);
  cells[3].textContent = running && p.speed ? `${fmtBytes(p.speed)}/s` : "";
  cells[4].textContent = running && p.eta != null ? fmtEta(p.eta) : "";
  cells[5].textContent = fmtDate(t.addedAt);
}

function placeRow(t) {
  // Newest first.
  const tr = rows.get(t.id);
  if (tr.parentNode) return;
  const body = $("rows");
  const after = [...tasks.values()]
    .filter((o) => o.addedAt > t.addedAt && rows.get(o.id)?.parentNode)
    .sort((a, b) => a.addedAt - b.addedAt)[0];
  if (after) rows.get(after.id).after(tr);
  else body.prepend(tr);
}

function renderAll() {
  for (const t of tasks.values()) {
    renderRow(t);
    placeRow(t);
  }
  refreshChrome();
}

function upsert(t) {
  const prev = tasks.get(t.id);
  tasks.set(t.id, t);
  if (prev && !RUNNING.has(t.status)) {
    const lv = live.get(t.id);
    if (lv) { lv.speed = 0; lv.eta = null; }
  }
  if (t.status === "done" || (prev && prev.status !== t.status && t.status === "connecting")) live.delete(t.id);
  renderRow(t);
  placeRow(t);
  refreshChrome();
}

function removeLocal(id) {
  tasks.delete(id);
  live.delete(id);
  selected.delete(id);
  rows.get(id)?.remove();
  rows.delete(id);
  refreshChrome();
}

let chromeQueued = false;
function refreshChrome() {
  if (chromeQueued) return;
  chromeQueued = true;
  requestAnimationFrame(() => {
    chromeQueued = false;
    updateCounts();
    updateToolbar();
    updateStatusbar();
    renderDetails();
    const visible = [...tasks.values()].some(matches);
    $("empty").hidden = visible;
    if (!visible && tasks.size) {
      $("empty").innerHTML = "<p>Nothing here.</p>";
    } else if (!tasks.size) {
      $("empty").innerHTML = `<p><strong>No downloads yet.</strong></p><p>Click <em>Add URL</em>, press <kbd>Ctrl</kbd>+<kbd>V</kbd>, copy a download link anywhere, or use the browser extension.</p>`;
    }
  });
}

// ---------- selection ----------

function visibleIds() {
  return [...$("rows").children].filter((r) => !r.hidden).map((r) => r.dataset.id);
}

function selectOnly(id) {
  selected.clear();
  if (id) selected.add(id);
  lastClicked = id;
  for (const t of tasks.values()) renderRow(t);
  refreshChrome();
}

function onRowClick(e, id) {
  if (e.shiftKey && lastClicked) {
    const ids = visibleIds();
    const [a, b] = [ids.indexOf(lastClicked), ids.indexOf(id)].sort((x, y) => x - y);
    if (!e.ctrlKey) selected.clear();
    for (const x of ids.slice(a, b + 1)) selected.add(x);
  } else if (e.ctrlKey) {
    selected.has(id) ? selected.delete(id) : selected.add(id);
    lastClicked = id;
  } else {
    selected.clear();
    selected.add(id);
    lastClicked = id;
  }
  for (const t of tasks.values()) renderRow(t);
  refreshChrome();
}

function onRowOpen(id) {
  const t = tasks.get(id);
  if (!t) return;
  if (t.status === "done") openFile(t);
  else if (RUNNING.has(t.status)) call("pause_tasks", { ids: [id] }).catch(() => {});
  else call("start_tasks", { ids: [id] }).catch(() => {});
}

function selectedTasks() {
  return [...selected].map((id) => tasks.get(id)).filter(Boolean);
}

function updateToolbar() {
  const sel = selectedTasks();
  $("tbResume").disabled = !sel.some((t) => ["waiting", "paused", "error"].includes(t.status));
  $("tbPause").disabled = !sel.some((t) => RUNNING.has(t.status) || t.status === "queued");
  $("tbDelete").disabled = sel.length === 0;
  const all = [...tasks.values()];
  $("tbStartAll").disabled = !all.some((t) => ["waiting", "paused", "error"].includes(t.status));
  $("tbPauseAll").disabled = !all.some((t) => RUNNING.has(t.status) || t.status === "queued");
}

function updateStatusbar() {
  const running = [...tasks.values()].filter((t) => RUNNING.has(t.status));
  const speed = running.reduce((s, t) => s + (live.get(t.id)?.speed || 0), 0);
  const waiting = [...tasks.values()].filter((t) => t.status === "queued").length;
  $("sbActive").textContent = running.length
    ? `${running.length} downloading${waiting ? `, ${waiting} waiting` : ""}`
    : waiting ? `${waiting} waiting` : "No active downloads";
  $("sbSpeed").textContent = running.length ? `↓ ${fmtBytes(speed)}/s` : "";
  $("sbLimit").textContent = settings.speedLimitKbps > 0 ? `Speed limit ${fmtBytes(settings.speedLimitKbps * 1024)}/s` : "";
  const s = settings.schedule;
  $("sbSchedule").textContent = s && s.enabled ? `Scheduled: ${s.start}${s.stop ? `–${s.stop}` : ""}` : "";
}

// ---------- details pane ----------

function renderDetails() {
  const box = $("details");
  const sel = selectedTasks();
  if (sel.length !== 1) {
    box.hidden = true;
    return;
  }
  const t = sel[0];
  box.hidden = false;
  $("dTitle").textContent = taskName(t);
  $("dUrl").textContent = t.url;
  $("dPath").textContent = t.filePath || (t.saveDir ? t.saveDir : `${settings.outputDir || ""} (default)`);

  const p = progressOf(t);
  const parts = [];
  if (p.total) parts.push(`${fmtBytes(t.status === "done" ? p.total : p.done)} of ${fmtBytes(p.total)}`);
  else if (p.done) parts.push(fmtBytes(p.done));
  if (p.pct != null && t.status !== "done") parts.push(`${p.pct.toFixed(1)}%`);
  const lv = live.get(t.id);
  if (RUNNING.has(t.status) && lv?.segments) parts.push(`${lv.segments.filter((s) => s[2] < s[1]).length} connections`);
  const progress = $("dProgress");
  progress.textContent = t.status === "error" ? t.message : parts.join(" · ") || STATUS_TEXT[t.status];
  progress.className = t.status === "error" ? "err" : "";

  $("dResume").textContent = t.kind === "media"
    ? "Video page: downloaded with yt-dlp, which continues where it stopped."
    : t.total == null && !t.resumable && t.status === "waiting" ? "Checked when the download starts."
    : t.resumable ? "Yes: pause any time, even close the app."
    : "No: this server doesn't support it. Pausing starts over.";

  // Segment bar
  const segbar = $("dSegbar");
  segbar.replaceChildren();
  segbar.classList.toggle("full", t.status === "done");
  const segs = lv?.segments || (t.segments || []).map((s) => [s.start, s.end, s.pos]);
  const total = p.total;
  if (t.status !== "done" && total && segs.length) {
    for (const [start, end, pos] of segs) {
      if (pos > start) {
        const d = el("div");
        d.style.left = `${(start / total) * 100}%`;
        d.style.width = `${((Math.min(pos, end) - start) / total) * 100}%`;
        segbar.append(d);
      }
      if (RUNNING.has(t.status) && pos < end) {
        const c = el("div", "cursor");
        c.style.left = `${(pos / total) * 100}%`;
        segbar.append(c);
      }
    }
  } else if (t.status !== "done" && p.pct != null) {
    const d = el("div");
    d.style.left = "0";
    d.style.width = `${p.pct}%`;
    segbar.append(d);
  }

  const actions = $("dActions");
  actions.replaceChildren();
  const btn = (label, fn) => {
    const b = el("button", "btn btn-ghost small", label);
    b.addEventListener("click", fn);
    actions.append(b);
  };
  if (t.status === "done") {
    btn("Open", () => openFile(t));
    btn("Show in folder", () => call("reveal_path", { path: t.filePath }).catch(() => {}));
  } else if (RUNNING.has(t.status) || t.status === "queued") {
    btn("Pause", () => call("pause_tasks", { ids: [t.id] }).catch(() => {}));
  } else {
    btn(t.status === "error" ? "Retry" : "Resume", () => call("start_tasks", { ids: [t.id] }).catch(() => {}));
  }
}

function openFile(t) {
  call("open_file", { path: t.filePath }).catch(() => {});
}

// ---------- context menu ----------

function showMenu(x, y) {
  const sel = selectedTasks();
  const one = sel.length === 1 ? sel[0] : null;
  const menu = $("menu");
  menu.replaceChildren();
  const item = (label, enabled, fn) => {
    const b = el("button", "", label);
    b.disabled = !enabled;
    b.addEventListener("click", () => { hideMenu(); fn(); });
    menu.append(b);
  };
  const ids = sel.map((t) => t.id);
  item("Open", one?.status === "done", () => openFile(one));
  item("Show in folder", !!one && (one.status === "done" || !!one.filePath), () =>
    call("reveal_path", { path: one.status === "done" ? one.filePath : one.filePath.replace(/[\\/][^\\/]*$/, "") }).catch(() => {}));
  menu.append(el("hr"));
  item("Resume", sel.some((t) => ["waiting", "paused", "error"].includes(t.status)), () => call("start_tasks", { ids }).catch(() => {}));
  item("Pause", sel.some((t) => RUNNING.has(t.status) || t.status === "queued"), () => call("pause_tasks", { ids }).catch(() => {}));
  item("Download again", !!one && !RUNNING.has(one.status), () => call("redownload_task", { id: one.id }).catch(() => {}));
  item("Change address…", !!one && one.kind === "file" && !RUNNING.has(one.status) && one.status !== "done", () => openUrlDialog(one));
  menu.append(el("hr"));
  item("Copy link", sel.length > 0, () => {
    navigator.clipboard.writeText(sel.map((t) => t.url).join("\n")).then(() => toast("Link copied"), () => toast("Couldn't copy"));
  });
  item("Delete…", sel.length > 0, () => openDeleteDialog());

  menu.hidden = false;
  const r = menu.getBoundingClientRect();
  menu.style.left = `${Math.min(x, innerWidth - r.width - 6)}px`;
  menu.style.top = `${Math.min(y, innerHeight - r.height - 6)}px`;
}

function hideMenu() {
  $("menu").hidden = true;
}

document.addEventListener("click", (e) => {
  if (!$("menu").contains(e.target)) hideMenu();
});
window.addEventListener("blur", hideMenu);

// ---------- dialogs ----------

for (const b of document.querySelectorAll("[data-close]")) {
  b.addEventListener("click", () => b.closest("dialog").close());
}

// Add download
const add = { mode: "manual", browserItems: [], saveDir: "", probeSeq: 0 };

const MEDIA_HOSTS = /(^|\.)(youtube\.com|youtu\.be|tiktok\.com|instagram\.com|facebook\.com|fb\.watch|x\.com|twitter\.com|vimeo\.com|dailymotion\.com|twitch\.tv|reddit\.com|soundcloud\.com|bilibili\.com|streamable\.com)$/i;
function looksMedia(url) {
  try { return MEDIA_HOSTS.test(new URL(url).hostname); } catch { return false; }
}

function addKind() {
  return document.querySelector('input[name="addKind"]:checked').value;
}

function addUrls() {
  return $("addUrls").value.split(/\s+/).map((s) => s.trim()).filter(Boolean);
}

function setAddError(msg) {
  $("addError").textContent = msg || "";
  $("addError").hidden = !msg;
}

function refreshAddForm() {
  const browser = add.mode === "browser";
  const urls = browser ? add.browserItems.map((i) => i.url) : addUrls();
  $("addUrls").hidden = browser;
  $("addBrowserList").hidden = !browser;
  $("addTitle").textContent = browser
    ? `Download from browser${add.browserItems.length > 1 ? ` (${add.browserItems.length} links)` : ""}`
    : "Add download";
  $("addNameRow").hidden = urls.length !== 1 || addKind() === "media";
  $("addFolder").textContent = add.saveDir || settings.outputDir;
  $("addFolder").title = add.saveDir || (settings.sortByCategory
    ? `${settings.outputDir}, in a subfolder by type (Video, Music, Programs…)`
    : settings.outputDir);
  // Video options only matter for video pages.
  const kind = addKind();
  $("addMediaOpts").hidden = kind === "file" || (kind === "auto" && add.probedKind !== "media" && !urls.some(looksMedia));
  $("addFolderReset").hidden = !add.saveDir;
  $("addFormat").value = $("addFormat").value || settings.format;
  $("addQuality").disabled = $("addFormat").value === "audio";
}

function openAddDialog(urls = [], opts = {}) {
  add.mode = opts.browserItems ? "browser" : "manual";
  add.browserItems = opts.browserItems || [];
  add.saveDir = "";
  add.probedKind = "";
  $("addUrls").value = urls.join("\n");
  $("addName").value = add.browserItems.length === 1 ? add.browserItems[0].fileName || "" : "";
  $("addInfo").textContent = "";
  const kind = opts.kind || (add.browserItems.length === 1 ? add.browserItems[0].kind : "") || "auto";
  const radio = document.querySelector(`input[name="addKind"][value="${kind}"]`) || document.querySelector('input[name="addKind"][value="auto"]');
  radio.checked = true;
  $("addFormat").value = settings.format || "video";
  $("addQuality").value = settings.quality || "best";
  setAddError("");

  const list = $("addBrowserList");
  list.replaceChildren();
  for (const it of add.browserItems) {
    const label = el("label");
    const cb = el("input");
    cb.type = "checkbox";
    cb.checked = true;
    cb.dataset.token = it.token;
    const span = el("span", "", it.fileName || it.url);
    span.title = it.url;
    label.append(cb, span);
    list.append(label);
  }

  refreshAddForm();
  if (!$("addDlg").open) $("addDlg").showModal();
  if (add.mode === "manual") $("addUrls").focus();
  probeForDialog();
}

let probeTimer;
function probeForDialog() {
  clearTimeout(probeTimer);
  const urls = add.mode === "browser" ? add.browserItems.map((i) => i.url) : addUrls();
  const info = $("addInfo");
  if (urls.length !== 1) {
    info.textContent = urls.length > 1 ? `${urls.length} links` : "";
    return;
  }
  const seq = ++add.probeSeq;
  probeTimer = setTimeout(async () => {
    if (!/^https?:\/\/\S+$/i.test(urls[0])) {
      info.textContent = "";
      return;
    }
    info.textContent = "Checking link…";
    try {
      const r = await invoke("probe_link", { url: urls[0] });
      if (seq !== add.probeSeq) return;
      add.probedKind = r.kind;
      refreshAddForm();
      if (r.kind === "media") {
        info.textContent = "Video page: it will be downloaded as video or audio.";
        if (addKind() === "auto") refreshAddForm();
      } else {
        const bits = [r.fileName];
        bits.push(r.total != null ? fmtBytes(r.total) : "size unknown");
        bits.push(r.resumable ? "resume supported" : "no resume");
        info.textContent = bits.join(" · ");
        if (!$("addName").value) $("addName").placeholder = r.fileName;
      }
    } catch (e) {
      if (seq === add.probeSeq) info.textContent = `Couldn't check the link: ${e}`;
    }
  }, 400);
}

$("addUrls").addEventListener("input", () => {
  add.probedKind = "";
  setAddError("");
  refreshAddForm();
  probeForDialog();
});
document.querySelectorAll('input[name="addKind"]').forEach((r) => r.addEventListener("change", refreshAddForm));
$("addFormat").addEventListener("change", refreshAddForm);

$("addFolderBtn").addEventListener("click", async () => {
  const folder = await call("pick_folder", { startIn: add.saveDir || settings.outputDir, remember: false }).catch(() => null);
  if (folder) {
    add.saveDir = folder;
    refreshAddForm();
  }
});
$("addFolderReset").addEventListener("click", () => {
  add.saveDir = "";
  refreshAddForm();
});

async function submitAdd(start) {
  setAddError("");
  const kind = addKind();
  const format = $("addFormat").value;
  const quality = $("addQuality").value;
  const name = $("addName").value.trim();
  try {
    if (add.mode === "browser") {
      const tokens = [...$("addBrowserList").querySelectorAll("input:checked")].map((c) => c.dataset.token);
      if (!tokens.length) return setAddError("Tick at least one link.");
      const choices = tokens.map((token) => ({ token, fileName: tokens.length === 1 ? name : "", kind: kind === "auto" ? "" : kind }));
      const skipped = add.browserItems.filter((i) => !tokens.includes(i.token)).map((i) => i.token);
      if (skipped.length) invoke("discard_browser_tasks", { tokens: skipped });
      await invoke("add_browser_tasks", { choices, saveDir: add.saveDir, format, quality, start });
    } else {
      const urls = addUrls();
      if (!urls.length) return setAddError("Paste at least one link.");
      const bad = urls.find((u) => !/^https?:\/\/\S+$/i.test(u));
      if (bad) return setAddError(`Not a link: ${bad}`);
      const items = urls.map((url) => ({
        url, kind, format, quality, saveDir: add.saveDir, fileName: urls.length === 1 ? name : "",
      }));
      await invoke("add_tasks", { items, start });
    }
    add.browserItems = [];
    $("addDlg").close();
  } catch (e) {
    setAddError(String(e));
  }
}

$("addForm").addEventListener("submit", (e) => {
  e.preventDefault();
  submitAdd(true);
});
$("addLater").addEventListener("click", () => submitAdd(false));
$("addDlg").addEventListener("close", () => {
  // Browser links the user cancelled: drop their cookies.
  if (add.browserItems.length) invoke("discard_browser_tasks", { tokens: add.browserItems.map((i) => i.token) });
  add.browserItems = [];
});

// Options
function openOptions() {
  $("optConn").value = String(settings.connections);
  if ($("optConn").value !== String(settings.connections)) $("optConn").value = "8";
  $("optMax").value = String(settings.maxConcurrent);
  if ($("optMax").value !== String(settings.maxConcurrent)) $("optMax").value = "3";
  $("optLimit").value = settings.speedLimitKbps || 0;
  $("optFolder").textContent = settings.outputDir;
  $("optFolder").title = settings.outputDir;
  $("optFolder").dataset.value = settings.outputDir;
  $("optSort").checked = settings.sortByCategory;
  $("optClip").checked = settings.watchClipboard;
  $("optBrowser").checked = settings.browserIntegration;
  $("optConfirm").checked = settings.confirmNew;
  $("optDlg").showModal();
}

$("optFolderBtn").addEventListener("click", async () => {
  const folder = await call("pick_folder", { startIn: $("optFolder").dataset.value, remember: false }).catch(() => null);
  if (folder) {
    $("optFolder").textContent = folder;
    $("optFolder").title = folder;
    $("optFolder").dataset.value = folder;
  }
});

$("optExtFolder").addEventListener("click", () => call("open_extension_folder").catch(() => {}));

async function saveSettings(patch) {
  const next = { ...settings, ...patch };
  settings = await call("save_settings", { settings: next });
  renderAll();
}

$("optForm").addEventListener("submit", async (e) => {
  e.preventDefault();
  try {
    await saveSettings({
      connections: Number($("optConn").value),
      maxConcurrent: Number($("optMax").value),
      speedLimitKbps: Math.max(0, Math.round(Number($("optLimit").value) || 0)),
      outputDir: $("optFolder").dataset.value,
      sortByCategory: $("optSort").checked,
      watchClipboard: $("optClip").checked,
      browserIntegration: $("optBrowser").checked,
      confirmNew: $("optConfirm").checked,
    });
    $("optDlg").close();
    toast("Options saved");
  } catch { /* toast shown */ }
});

// Scheduler
function openScheduler() {
  const s = settings.schedule;
  $("schedOn").checked = s.enabled;
  $("schedStart").value = s.start;
  $("schedStop").value = s.stop;
  for (const cb of $("schedDays").querySelectorAll("input")) cb.checked = s.days.includes(Number(cb.value));
  $("schedDlg").showModal();
}

$("schedForm").addEventListener("submit", async (e) => {
  e.preventDefault();
  const days = [...$("schedDays").querySelectorAll("input:checked")].map((c) => Number(c.value));
  if ($("schedOn").checked && !days.length) return toast("Pick at least one day.");
  try {
    await saveSettings({
      schedule: { enabled: $("schedOn").checked, start: $("schedStart").value || "02:00", stop: $("schedStop").value || "", days },
    });
    $("schedDlg").close();
    toast($("schedOn").checked ? `Downloads will start at ${settings.schedule.start}` : "Scheduler off");
  } catch { /* toast shown */ }
});

// Delete
function openDeleteDialog() {
  const n = selected.size;
  if (!n) return;
  $("delTitle").textContent = n === 1 ? `Delete "${taskName(selectedTasks()[0])}"?` : `Delete ${n} downloads?`;
  $("delFiles").checked = false;
  $("delDlg").showModal();
}

$("delForm").addEventListener("submit", async (e) => {
  e.preventDefault();
  const ids = [...selected];
  $("delDlg").close();
  await call("remove_tasks", { ids, deleteFiles: $("delFiles").checked }).catch(() => {});
});

// Change address
let urlTask = null;
function openUrlDialog(t) {
  urlTask = t;
  $("urlInput").value = t.url;
  $("urlError").hidden = true;
  $("urlDlg").showModal();
  $("urlInput").select();
}

$("urlForm").addEventListener("submit", async (e) => {
  e.preventDefault();
  try {
    await invoke("set_task_url", { id: urlTask.id, url: $("urlInput").value });
    $("urlDlg").close();
  } catch (err) {
    $("urlError").textContent = String(err);
    $("urlError").hidden = false;
  }
});

// ---------- toolbar & sidebar ----------

$("tbAdd").addEventListener("click", () => openAddDialog());
$("tbResume").addEventListener("click", () => call("start_tasks", { ids: [...selected] }).catch(() => {}));
$("tbPause").addEventListener("click", () => call("pause_tasks", { ids: [...selected] }).catch(() => {}));
$("tbDelete").addEventListener("click", openDeleteDialog);
$("tbStartAll").addEventListener("click", () => call("start_tasks", { ids: null }).catch(() => {}));
$("tbPauseAll").addEventListener("click", () => call("pause_tasks", { ids: null }).catch(() => {}));
$("tbScheduler").addEventListener("click", openScheduler);
$("tbOptions").addEventListener("click", openOptions);

for (const b of document.querySelectorAll(".side-item")) {
  b.addEventListener("click", () => {
    document.querySelectorAll(".side-item").forEach((x) => x.classList.toggle("active", x === b));
    filter = b.dataset.filter;
    renderAll();
  });
}

$("search").addEventListener("input", () => {
  query = $("search").value.trim();
  renderAll();
});

// Click on empty space clears the selection.
$("rows").closest(".table-wrap").addEventListener("click", (e) => {
  if (!e.target.closest("tr") || e.target.closest("thead")) selectOnly(null);
});

// ---------- keyboard ----------

document.addEventListener("keydown", async (e) => {
  const typing = e.target.matches("input, textarea, select") || document.querySelector("dialog[open]");
  if (typing) return;
  if (e.key === "Delete") {
    e.preventDefault();
    openDeleteDialog();
  } else if (e.key === "Enter" && selected.size === 1) {
    onRowOpen([...selected][0]);
  } else if (e.ctrlKey && e.key.toLowerCase() === "a") {
    e.preventDefault();
    selected.clear();
    for (const id of visibleIds()) selected.add(id);
    renderAll();
  } else if (e.ctrlKey && e.key.toLowerCase() === "n") {
    e.preventDefault();
    openAddDialog();
  } else if (e.ctrlKey && e.key.toLowerCase() === "v") {
    e.preventDefault();
    let text = "";
    try { text = await navigator.clipboard.readText(); } catch { /* no access */ }
    const urls = text.split(/\s+/).filter((s) => /^https?:\/\/\S+$/i.test(s));
    openAddDialog(urls);
  } else if (e.key === "Escape") {
    selectOnly(null);
  }
});

// ---------- engine ----------

function setEngineStatus(s) {
  engineReady = s.ready;
  const pill = $("engineStatus");
  pill.className = "pill " + (s.ready ? "pill-ok" : s.busy ? "pill-busy" : "pill-err");
  let text = s.ready ? "Video engine ready" : s.message || "Setting up…";
  if (s.busy && s.percent != null) text += ` (${Math.round(s.percent)}%)`;
  pill.textContent = text;
  pill.title = s.ready ? "yt-dlp and ffmpeg are ready for video sites. Plain file downloads don't need them." : s.message || "";
  $("retryEngine").hidden = s.ready || s.busy;
  $("updateEngine").disabled = !s.ready;
}

$("retryEngine").addEventListener("click", () => invoke("retry_engine_setup"));
$("updateEngine").addEventListener("click", async () => {
  const b = $("updateEngine");
  b.disabled = true;
  b.textContent = "Updating…";
  try {
    toast(await invoke("update_engine"));
  } catch (e) {
    toast(String(e));
  } finally {
    b.textContent = "Update engine";
    b.disabled = !engineReady;
  }
});

// ---------- events from Rust ----------

let progressQueued = new Set();
function scheduleProgress(id) {
  progressQueued.add(id);
  if (progressQueued.size > 1) return;
  requestAnimationFrame(() => {
    const ids = progressQueued;
    progressQueued = new Set();
    for (const i of ids) {
      const t = tasks.get(i);
      if (t) renderRow(t);
    }
    updateStatusbar();
    if (ids.has([...selected][0])) renderDetails();
  });
}

async function wireEvents() {
  await listen("engine-status", (e) => setEngineStatus(e.payload));
  await listen("task-updated", (e) => upsert(e.payload));
  await listen("task-removed", (e) => removeLocal(e.payload.id));
  await listen("task-progress", (e) => {
    const p = e.payload;
    const t = tasks.get(p.id);
    if (!t) return;
    live.set(p.id, { ...live.get(p.id), ...p });
    scheduleProgress(p.id);
  });
  await listen("task-finished", (e) => {
    const t = tasks.get(e.payload.id);
    if (t) toast(`Finished: ${taskName(t)}`, t.filePath ? { label: "Open", run: () => openFile(t) } : null);
  });
  await listen("clipboard-link", (e) => {
    const url = e.payload.url;
    if (document.querySelector("dialog[open]")) return;
    if ([...tasks.values()].some((t) => t.url === url && UNFINISHED.has(t.status))) return;
    toast(`Copied link: ${url}`, { label: "Download", run: () => openAddDialog([url]) });
  });
  await listen("browser-links", (e) => {
    const items = e.payload.items;
    // Re-use the add window if it's open (no close(): its close handler would
    // discard the links' cookies). Another browser batch joins the current one.
    const merged = $("addDlg").open && add.mode === "browser" ? [...add.browserItems, ...items] : items;
    document.querySelectorAll("dialog[open]").forEach((d) => d !== $("addDlg") && d.close());
    openAddDialog([], { browserItems: merged });
  });
  await listen("scheduler", (e) => toast(e.payload));
  await listen("bridge-error", (e) => toast(e.payload));
}

// ---------- start ----------

(async function init() {
  await wireEvents();
  try {
    settings = await invoke("get_settings");
  } catch (e) {
    toast(String(e));
  }
  for (const t of await invoke("list_tasks")) tasks.set(t.id, t);
  renderAll();
  setEngineStatus(await invoke("get_engine_status"));
})();
