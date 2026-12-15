// Frontend for Vinny'cius. Talks to the Rust backend through Tauri.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const els = {
  engineStatus: $("engineStatus"),
  retryEngine: $("retryEngine"),
  updateEngine: $("updateEngine"),
  form: $("downloadForm"),
  url: $("url"),
  pasteBtn: $("pasteBtn"),
  downloadBtn: $("downloadBtn"),
  formError: $("formError"),
  quality: $("quality"),
  outputDir: $("outputDir"),
  changeFolder: $("changeFolder"),
  openFolder: $("openFolder"),
  list: $("list"),
  empty: $("empty"),
  clearFinished: $("clearFinished"),
  toast: $("toast"),
};

const HISTORY_KEY = "vd-history";
const ACTIVE = new Set(["starting", "downloading", "processing"]);
const items = new Map(); // id -> item state
let settings = { outputDir: "", format: "video", quality: "best" };
let engineReady = false;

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

function newId() {
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}

// ---------- history (finished items survive restarts) ----------

function saveHistory() {
  try {
    const finished = [...items.values()]
      .filter((it) => !ACTIVE.has(it.status))
      .slice(-50)
      .map(({ el, ...rest }) => rest);
    localStorage.setItem(HISTORY_KEY, JSON.stringify(finished));
  } catch { /* storage unavailable: history is just not kept */ }
}

function loadHistory() {
  try {
    const saved = JSON.parse(localStorage.getItem(HISTORY_KEY) || "[]");
    for (const it of saved) {
      items.set(it.id, it);
      render(it);
    }
  } catch { /* ignore broken history */ }
}

// ---------- rendering ----------

function buildItemEl(it) {
  const li = document.createElement("li");
  li.className = "item";
  li.innerHTML = `
    <div class="item-title"></div>
    <div class="item-meta"></div>
    <div class="item-actions"></div>
    <div class="bar"><div></div></div>`;
  els.list.prepend(li);
  return li;
}

function button(label, onClick, cls = "btn btn-ghost small") {
  const b = document.createElement("button");
  b.className = cls;
  b.textContent = label;
  b.addEventListener("click", onClick);
  return b;
}

function render(it) {
  if (!it.el) it.el = buildItemEl(it);
  const li = it.el;
  li.className = `item ${it.status}`;

  const title = li.querySelector(".item-title");
  title.textContent = it.title || it.url;
  title.title = it.url;

  const meta = li.querySelector(".item-meta");
  const bar = li.querySelector(".bar");
  const fill = bar.firstElementChild;
  const kind = it.format === "audio" ? "MP3" : `MP4 · ${it.quality === "best" ? "best" : it.quality + "p"}`;

  bar.classList.remove("indeterminate");
  switch (it.status) {
    case "starting":
      meta.textContent = `${kind} · Fetching video info…`;
      bar.classList.add("indeterminate");
      break;
    case "downloading": {
      const parts = [kind];
      if (it.part > 1) parts.push(`part ${it.part}`);
      if (it.percent != null) parts.push(`${it.percent.toFixed(1)}%`);
      if (it.total) parts.push(`of ${fmtBytes(it.total)}`);
      if (it.speed) parts.push(`${fmtBytes(it.speed)}/s`);
      if (it.eta != null) parts.push(fmtEta(it.eta));
      meta.textContent = parts.join(" · ");
      if (it.percent == null) bar.classList.add("indeterminate");
      else fill.style.width = `${it.percent}%`;
      break;
    }
    case "processing":
      meta.textContent = `${kind} · ${it.stage || "Processing…"}`;
      bar.classList.add("indeterminate");
      break;
    case "done":
      meta.textContent = `${kind} · Saved${it.filePath ? " — " + it.filePath : ""}`;
      fill.style.width = "100%";
      break;
    case "error":
      meta.textContent = it.message || "Download failed.";
      fill.style.width = "100%";
      break;
    case "cancelled":
      meta.textContent = `${kind} · Cancelled`;
      fill.style.width = "100%";
      break;
  }

  const actions = li.querySelector(".item-actions");
  actions.replaceChildren();
  if (ACTIVE.has(it.status)) {
    actions.append(button("Cancel", () => cancel(it)));
  } else {
    if (it.status === "done" && it.filePath) {
      actions.append(button("Show in folder", () => reveal(it.filePath)));
    }
    if (it.status === "error" || it.status === "cancelled") {
      actions.append(button("Retry", () => retry(it)));
    }
    actions.append(button("Remove", () => removeItem(it)));
  }

  els.empty.hidden = items.size > 0;
}

function update(id, patch) {
  const it = items.get(id);
  if (!it) return;
  Object.assign(it, patch);
  render(it);
  if (!ACTIVE.has(it.status)) saveHistory();
}

// ---------- actions ----------

async function startDownload(url, format, quality) {
  const id = newId();
  const it = { id, url, format, quality, status: "starting", part: 1, title: "" };
  items.set(id, it);
  render(it);
  try {
    await invoke("start_download", { id, url, format, quality });
  } catch (e) {
    update(id, { status: "error", message: String(e) });
  }
}

async function cancel(it) {
  try {
    const ok = await invoke("cancel_download", { id: it.id });
    if (!ok) toast("That download already finished.");
  } catch (e) {
    toast(String(e));
  }
}

function retry(it) {
  removeItem(it);
  startDownload(it.url, it.format, it.quality);
}

function removeItem(it) {
  it.el?.remove();
  items.delete(it.id);
  els.empty.hidden = items.size > 0;
  saveHistory();
}

async function reveal(path) {
  try {
    await invoke("reveal_path", { path });
  } catch (e) {
    toast(String(e));
  }
}

async function persistSettings() {
  settings.format = selectedFormat();
  settings.quality = els.quality.value;
  try {
    await invoke("save_settings", { settings });
  } catch (e) {
    toast(String(e));
  }
}

function applySettings() {
  els.outputDir.textContent = settings.outputDir;
  els.outputDir.title = settings.outputDir;
  const radio = document.querySelector(`input[name="format"][value="${settings.format}"]`);
  if (radio) radio.checked = true;
  els.quality.value = settings.quality || "best";
  els.quality.disabled = selectedFormat() === "audio";
}

function setEngineStatus(s) {
  engineReady = s.ready;
  const pill = els.engineStatus;
  pill.className = "pill " + (s.ready ? "pill-ok" : s.busy ? "pill-busy" : "pill-err");
  let text = s.ready ? "Engine ready" : s.message || "Setting up…";
  if (s.busy && s.percent != null) text += ` — ${Math.round(s.percent)}%`;
  pill.textContent = text;
  pill.title = s.message || "";
  els.retryEngine.hidden = s.ready || s.busy;
  els.updateEngine.disabled = !s.ready;
  els.downloadBtn.disabled = !s.ready;
}

// ---------- events from Rust ----------

async function wireEvents() {
  await listen("engine-status", (e) => setEngineStatus(e.payload));

  await listen("download-info", (e) => {
    update(e.payload.id, { title: e.payload.title });
  });

  await listen("download-progress", (e) => {
    const p = e.payload;
    const it = items.get(p.id);
    if (!it) return;
    // Video and audio are often downloaded as two separate streams.
    let part = it.part || 1;
    if (it.status === "downloading" && it.percent > 90 && p.percent != null && p.percent < 10) part++;
    update(p.id, { status: "downloading", part, percent: p.percent, total: p.total, speed: p.speed, eta: p.eta });
  });

  await listen("download-stage", (e) => {
    update(e.payload.id, { status: "processing", stage: e.payload.stage });
  });

  await listen("download-done", (e) => {
    update(e.payload.id, { status: "done", filePath: e.payload.filePath || "" });
    toast("Download finished");
  });

  await listen("download-error", (e) => {
    update(e.payload.id, { status: "error", message: e.payload.message });
  });

  await listen("download-cancelled", (e) => {
    update(e.payload.id, { status: "cancelled" });
  });
}

// ---------- UI handlers ----------

els.form.addEventListener("submit", (e) => {
  e.preventDefault();
  const url = els.url.value.trim();
  if (!url) return showFormError("Paste a video link first.");
  if (!/^https?:\/\/\S+$/i.test(url)) return showFormError("That doesn't look like a link. It should start with https://");
  if (!engineReady) return showFormError("The download engine is still being set up. Try again in a moment.");
  const running = [...items.values()].some((it) => it.url === url && ACTIVE.has(it.status));
  if (running) return showFormError("That link is already downloading.");

  showFormError("");
  startDownload(url, selectedFormat(), els.quality.value);
  els.url.value = "";
  els.url.focus();
});

els.url.addEventListener("input", () => showFormError(""));

els.pasteBtn.addEventListener("click", async () => {
  try {
    const text = (await navigator.clipboard.readText()).trim();
    if (!text) return toast("Clipboard is empty.");
    els.url.value = text;
    els.url.focus();
  } catch {
    els.url.focus();
    toast("Press Ctrl+V to paste.");
  }
});

document.querySelectorAll('input[name="format"]').forEach((r) =>
  r.addEventListener("change", () => {
    els.quality.disabled = selectedFormat() === "audio";
    persistSettings();
  })
);
els.quality.addEventListener("change", persistSettings);

els.changeFolder.addEventListener("click", async () => {
  try {
    const folder = await invoke("pick_folder");
    if (folder) {
      settings.outputDir = folder;
      applySettings();
    }
  } catch (e) {
    toast(String(e));
  }
});

els.openFolder.addEventListener("click", () => reveal(settings.outputDir));

els.clearFinished.addEventListener("click", () => {
  for (const it of [...items.values()]) if (!ACTIVE.has(it.status)) removeItem(it);
});

els.retryEngine.addEventListener("click", () => invoke("retry_engine_setup"));

els.updateEngine.addEventListener("click", async () => {
  els.updateEngine.disabled = true;
  els.updateEngine.textContent = "Updating…";
  try {
    toast(await invoke("update_engine"));
  } catch (e) {
    toast(String(e));
  } finally {
    els.updateEngine.textContent = "Update engine";
    els.updateEngine.disabled = !engineReady;
  }
});

// ---------- start ----------

(async function init() {
  await wireEvents();
  try {
    settings = await invoke("get_settings");
  } catch (e) {
    toast(String(e));
  }
  applySettings();
  loadHistory();
  els.empty.hidden = items.size > 0;
  setEngineStatus(await invoke("get_engine_status"));
  els.url.focus();
})();
