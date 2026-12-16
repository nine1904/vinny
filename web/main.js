// Website frontend. Same look as the desktop app in ui/, but talks to the server over HTTP.

const $ = (id) => document.getElementById(id);
const els = {
  form: $("downloadForm"),
  url: $("url"),
  pasteBtn: $("pasteBtn"),
  formError: $("formError"),
  quality: $("quality"),
  list: $("list"),
  empty: $("empty"),
  clearFinished: $("clearFinished"),
  toast: $("toast"),
};

const STORE_KEY = "vd-web-items";
const PREFS_KEY = "vd-web-prefs";
const POLL_MS = 1000;
const ACTIVE = new Set(["sending", "queued", "starting", "downloading", "processing"]);
const items = new Map(); // local key -> item

// ---------- helpers ----------

function fmtBytes(n) {
  if (n == null) return "";
  const u = ["B", "KB", "MB", "GB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(i === 0 ? 0 : 1)} ${u[i]}`;
}

function fmtEta(s) {
  if (s == null) return "";
  s = Math.round(s);
  if (s < 60) return `${s}s left`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s left`;
  return `${Math.floor(m / 60)}h ${m % 60}m left`;
}

let toastTimer;
function toast(msg) {
  els.toast.textContent = msg;
  els.toast.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (els.toast.hidden = true), 3500);
}

function showFormError(msg) {
  els.formError.textContent = msg || "";
  els.formError.hidden = !msg;
}

function selectedFormat() {
  return document.querySelector('input[name="format"]:checked').value;
}

function store(key, value) {
  try { localStorage.setItem(key, JSON.stringify(value)); } catch { /* storage blocked: not remembered */ }
}

function stored(key) {
  try { return JSON.parse(localStorage.getItem(key)); } catch { return null; }
}

/** Call the API. Throws an Error with a readable message and the HTTP status. */
async function api(method, path, body) {
  let res;
  try {
    res = await fetch(`/api/downloads${path}`, {
      method,
      headers: body ? { "Content-Type": "application/json" } : undefined,
      body: body && JSON.stringify(body),
    });
  } catch {
    throw new Error("Can't reach the site. Check your internet connection.");
  }
  const data = await res.json().catch(() => null);
  if (!res.ok) {
    throw Object.assign(new Error(data?.error || "Something went wrong. Try again."), { status: res.status });
  }
  return data;
}

// ---------- rendering ----------

function buildItemEl() {
  const li = document.createElement("li");
  li.innerHTML = `
    <div class="item-title"></div>
    <div class="item-meta"></div>
    <div class="item-actions"></div>
    <div class="bar"><div></div></div>`;
  els.list.prepend(li);
  return li;
}

function button(label, onClick) {
  const b = document.createElement("button");
  b.className = "btn btn-ghost small";
  b.textContent = label;
  b.addEventListener("click", onClick);
  return b;
}

function saveLink(it) {
  const a = document.createElement("a");
  a.className = "btn btn-primary small";
  a.textContent = "Save file";
  a.href = `/api/downloads/${it.id}/file`;
  a.download = "";
  return a;
}

function metaText(it) {
  const kind = it.format === "audio" ? "MP3" : `MP4 · ${it.quality}p`;
  switch (it.status) {
    case "queued": return `${kind} · Waiting for a free slot…`;
    case "downloading": {
      const parts = [kind];
      if (it.part > 1) parts.push(`part ${it.part}`);
      if (it.percent != null) parts.push(`${it.percent.toFixed(1)}%`);
      if (it.total) parts.push(`of ${fmtBytes(it.total)}`);
      if (it.speed) parts.push(`${fmtBytes(it.speed)}/s`);
      if (it.eta != null) parts.push(fmtEta(it.eta));
      return parts.join(" · ");
    }
    case "processing": return `${kind} · ${it.stage || "Processing…"}`;
    case "done": return `${kind} · Ready · ${fmtBytes(it.size)}`;
    case "error": return it.message || "Download failed.";
    case "cancelled": return `${kind} · Cancelled`;
    default: return `${kind} · Fetching video info…`;
  }
}

function render(it) {
  if (!it.el) it.el = buildItemEl();
  const li = it.el;
  li.className = `item ${it.status}`;

  const title = li.querySelector(".item-title");
  title.textContent = it.title || it.url;
  title.title = it.url;
  li.querySelector(".item-meta").textContent = metaText(it);

  const active = ACTIVE.has(it.status);
  const measured = it.status === "downloading" && it.percent != null;
  const bar = li.querySelector(".bar");
  bar.classList.toggle("indeterminate", active && !measured);
  bar.firstElementChild.style.width = measured ? `${it.percent}%` : active ? "" : "100%";

  // Rebuild buttons only when the status changes, or they'd vanish under a click every second.
  if (it.shown !== it.status) {
    it.shown = it.status;
    const actions = li.querySelector(".item-actions");
    actions.replaceChildren();
    if (it.status === "done") actions.append(saveLink(it));
    if (it.status === "error" || it.status === "cancelled") actions.append(button("Retry", () => retry(it)));
    if (!active) actions.append(button("Remove", () => removeItem(it)));
    else if (it.status !== "sending") actions.append(button("Cancel", () => cancel(it)));
  }
  els.empty.hidden = items.size > 0;
}

function update(it, patch) {
  if (!items.has(it.key)) return;
  Object.assign(it, patch);
  render(it);
}

function persist() {
  store(STORE_KEY, [...items.values()]
    .filter((it) => it.id)
    .slice(-50)
    .map(({ key, id, url, format, quality, status, title, size, message }) =>
      ({ key, id, url, format, quality, status, title, size, message })));
}

// ---------- actions ----------

async function startDownload(url, format, quality) {
  const key = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
  const it = { key, url, format, quality, status: "sending", part: 1, title: "" };
  items.set(key, it);
  render(it);
  try {
    const { id } = await api("POST", "", { url, format, quality });
    update(it, { id, status: "queued" });
    persist();
    poll(it, true);
  } catch (e) {
    removeItem(it);
    if (!els.url.value) els.url.value = url; // give the link back so nothing is lost
    showFormError(e.message);
  }
}

/** Follow a job until it ends. `autoSave` starts the browser download when it's ready. */
async function poll(it, autoSave) {
  while (items.has(it.key) && ACTIVE.has(it.status)) {
    try {
      const s = await api("GET", `/${it.id}`);
      // Video and audio are often downloaded as two separate streams.
      const newPart = it.status === "downloading" && it.percent > 90 && s.percent != null && s.percent < 10;
      update(it, { ...s, title: s.title || it.title, part: it.part + (newPart ? 1 : 0) });
    } catch (e) {
      // A lost connection is temporary, so keep trying. A 404 is final.
      if (e.status === 404) update(it, { status: "error", message: e.message });
    }
    if (ACTIVE.has(it.status)) await new Promise((r) => setTimeout(r, POLL_MS));
  }
  if (!items.has(it.key)) return;
  persist();
  if (autoSave && it.status === "done") {
    it.el.querySelector("a").click();
    toast("Your file is ready");
  }
}

async function cancel(it) {
  try {
    await api("DELETE", `/${it.id}`);
  } catch (e) {
    toast(e.message);
  }
}

function retry(it) {
  removeItem(it);
  showFormError("");
  startDownload(it.url, it.format, it.quality);
}

function removeItem(it) {
  it.el?.remove();
  items.delete(it.key);
  els.empty.hidden = items.size > 0;
  persist();
  // Free the server's copy too. If that fails, it expires by itself.
  if (it.id && it.status === "done") api("DELETE", `/${it.id}`).catch(() => {});
}

// ---------- UI handlers ----------

els.form.addEventListener("submit", (e) => {
  e.preventDefault();
  const url = els.url.value.trim();
  if (!url) return showFormError("Paste a video link first.");
  if (!/^https?:\/\/\S+$/i.test(url)) return showFormError("That doesn't look like a link. It should start with https://");
  if ([...items.values()].some((it) => it.url === url && ACTIVE.has(it.status))) {
    return showFormError("That link is already downloading.");
  }
  showFormError("");
  els.url.value = "";
  startDownload(url, selectedFormat(), els.quality.value);
});

els.url.addEventListener("input", () => showFormError(""));

els.pasteBtn.addEventListener("click", async () => {
  try {
    const text = (await navigator.clipboard.readText()).trim();
    if (!text) return toast("Clipboard is empty.");
    els.url.value = text;
    showFormError("");
  } catch {
    toast("Paste the link into the box yourself.");
  }
  els.url.focus();
});

function formatChanged() {
  els.quality.disabled = selectedFormat() === "audio";
}

function savePrefs() {
  formatChanged();
  store(PREFS_KEY, { format: selectedFormat(), quality: els.quality.value });
}

document.querySelectorAll('input[name="format"]').forEach((r) => r.addEventListener("change", savePrefs));
els.quality.addEventListener("change", savePrefs);

els.clearFinished.addEventListener("click", () => {
  for (const it of [...items.values()]) if (!ACTIVE.has(it.status)) removeItem(it);
});

// ---------- start ----------

const prefs = stored(PREFS_KEY);
if (prefs) {
  const format = prefs.format === "audio" ? "audio" : "video";
  document.querySelector(`input[name="format"][value="${format}"]`).checked = true;
  if ([...els.quality.options].some((o) => o.value === prefs.quality)) els.quality.value = prefs.quality;
}
formatChanged();

for (const it of stored(STORE_KEY) || []) {
  it.part = 1;
  // Ask again about finished files: they may have expired since.
  if (it.status === "done") it.status = "starting";
  items.set(it.key, it);
  render(it);
  poll(it, false);
}
