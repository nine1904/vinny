const $ = (id) => document.getElementById(id);

chrome.runtime.sendMessage({ type: "ping" }, (info) => {
  const s = $("status");
  if (!info) {
    s.textContent = "The app isn't running. Start Vinny'cius.";
    s.className = "status bad";
  } else if (!info.enabled) {
    s.textContent = "Browser integration is turned off in the app's Options.";
    s.className = "status bad";
  } else {
    s.textContent = `Connected to Vinny'cius ${info.version}`;
    s.className = "status ok";
  }
});

chrome.storage.local.get({ catchDownloads: false }, (v) => ($("catch").checked = v.catchDownloads));
$("catch").addEventListener("change", (e) => chrome.storage.local.set({ catchDownloads: e.target.checked }));

$("sendPage").addEventListener("click", async () => {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  if (!tab?.url || !/^https?:/.test(tab.url)) return;
  $("sendPage").disabled = true;
  chrome.runtime.sendMessage({ type: "send-page", url: tab.url }, (ok) => {
    $("sendPage").textContent = ok ? "Sent ✓" : "The app didn't answer";
    setTimeout(() => window.close(), 900);
  });
});
