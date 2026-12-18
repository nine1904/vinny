// Sends links to the Vinny'cius desktop app, which listens on 127.0.0.1:47321.
const APP = "http://127.0.0.1:47321";

const FILE_EXT = /\.(zip|rar|7z|tar|gz|tgz|bz2|xz|iso|exe|msi|msix|apk|dmg|pkg|deb|rpm|pdf|docx?|xlsx?|pptx?|epub|mp3|m4a|flac|wav|ogg|opus|aac|mp4|mkv|avi|mov|wmv|webm|flv|m4v|mpe?g|3gp|jpe?g|png|gif|webp|torrent)$/i;

async function ping() {
  try {
    const r = await fetch(`${APP}/ping`, { signal: AbortSignal.timeout(1500) });
    const j = await r.json();
    return j.app === "vinnycius" ? j : null;
  } catch {
    return null;
  }
}

async function cookiesFor(url) {
  try {
    const list = await chrome.cookies.getAll({ url });
    return list.map((c) => `${c.name}=${c.value}`).join("; ");
  } catch {
    return "";
  }
}

/** items: [{ url, referrer?, fileName?, kind? }]. Returns true if the app took them. */
async function send(items) {
  const full = await Promise.all(
    items.map(async (it) => ({
      url: it.url,
      referrer: it.referrer || "",
      fileName: it.fileName || "",
      kind: it.kind || "auto",
      cookies: it.kind === "media" ? "" : await cookiesFor(it.url),
      userAgent: navigator.userAgent,
    }))
  );
  try {
    const r = await fetch(`${APP}/add`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ items: full }),
      signal: AbortSignal.timeout(4000),
    });
    return r.ok;
  } catch {
    return false;
  }
}

function notifyFailure() {
  chrome.action.setBadgeBackgroundColor({ color: "#d33a2c" });
  chrome.action.setBadgeText({ text: "off" });
  setTimeout(() => chrome.action.setBadgeText({ text: "" }), 5000);
}

// ---------- right-click menu ----------

chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({ id: "link", title: "Download with Vinny'cius", contexts: ["link"] });
    chrome.contextMenus.create({ id: "media", title: "Download this video with Vinny'cius", contexts: ["video", "audio"] });
    chrome.contextMenus.create({ id: "page", title: "Download video from this page with Vinny'cius", contexts: ["page"] });
    chrome.contextMenus.create({ id: "all", title: "Download all files linked on this page…", contexts: ["page"] });
  });
  chrome.storage.local.get({ catchDownloads: false }, (v) => chrome.storage.local.set(v));
});

/** Collects links to files on the page. Runs inside the page. */
function collectLinks(pattern) {
  const re = new RegExp(pattern, "i");
  const seen = new Set();
  const out = [];
  for (const a of document.querySelectorAll("a[href]")) {
    try {
      const u = new URL(a.href, location.href);
      if (!/^https?:$/.test(u.protocol) || !re.test(u.pathname) || seen.has(u.href)) continue;
      seen.add(u.href);
      out.push(u.href);
    } catch { /* bad href */ }
  }
  return out;
}

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  const referrer = info.pageUrl || tab?.url || "";
  let items = [];
  if (info.menuItemId === "link") {
    items = [{ url: info.linkUrl, referrer }];
  } else if (info.menuItemId === "media") {
    // Streams (blob:) can't be fetched directly: let yt-dlp read the page instead.
    const direct = info.srcUrl && /^https?:/.test(info.srcUrl) && FILE_EXT.test(new URL(info.srcUrl).pathname);
    items = direct ? [{ url: info.srcUrl, referrer, kind: "file" }] : [{ url: referrer, kind: "media" }];
  } else if (info.menuItemId === "page") {
    items = [{ url: referrer, kind: "media" }];
  } else if (info.menuItemId === "all" && tab?.id != null) {
    try {
      const [res] = await chrome.scripting.executeScript({
        target: { tabId: tab.id },
        func: collectLinks,
        args: [FILE_EXT.source],
      });
      items = (res?.result || []).map((url) => ({ url, referrer, kind: "file" }));
    } catch { /* page can't be scripted (store pages, chrome://) */ }
    if (!items.length) return;
  }
  if (!items.length || !(await send(items))) notifyFailure();
});

// ---------- catch browser downloads ----------

const handled = new Set();

chrome.downloads.onCreated.addListener(async (item) => {
  const { catchDownloads } = await chrome.storage.local.get({ catchDownloads: false });
  const url = item.finalUrl || item.url;
  if (!catchDownloads || !/^https?:/i.test(url) || handled.has(item.id)) return;
  handled.add(item.id);
  // Pause the browser's copy while the app is asked; resume it if the app isn't running.
  try { await chrome.downloads.pause(item.id); } catch { /* already done */ }
  const name = (item.filename || "").split(/[\\/]/).pop();
  const ok = await send([{ url, referrer: item.referrer, fileName: name, kind: "file" }]);
  if (ok) {
    try { await chrome.downloads.cancel(item.id); } catch { /* finished meanwhile */ }
    try { await chrome.downloads.erase({ id: item.id }); } catch { /* ignore */ }
  } else {
    try { await chrome.downloads.resume(item.id); } catch { /* ignore */ }
  }
});

chrome.runtime.onMessage.addListener((msg, _sender, reply) => {
  if (msg.type === "ping") {
    ping().then(reply);
    return true;
  }
  if (msg.type === "send-page") {
    send([{ url: msg.url, kind: "media" }]).then(reply);
    return true;
  }
  return false;
});
