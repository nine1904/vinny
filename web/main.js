// Vinny'cius — cinematic streaming frontend. Talks to the Rust server over HTTP.
// Home carousels + hero come from /api/catalog/home; search/details/releases from
// the provider library; downloads from /api/downloads; Live TV stays in the browser.

const $ = (id) => document.getElementById(id);

const STORE_KEY = "vd-web-items";
const PREFS_KEY = "vd-web-prefs";
const IPTV_KEY = "vd-web-iptv-v1";
const LIBRARY_KEY = "vd-web-library-v1";
const POLL_MS = 1000;
const ACTIVE = new Set(["sending", "queued", "starting", "downloading", "processing"]);
const items = new Map(); // local key -> download item

// ---------------- helpers ----------------

function fmtBytes(n) {
  if (n == null) return "";
  const u = ["B", "KB", "MB", "GB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(i === 0 ? 0 : 1)} ${u[i]}`;
}
function formatSize(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "";
  return fmtBytes(bytes);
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
  const t = $("toast");
  t.textContent = msg;
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.hidden = true), 3500);
}

function store(key, value) {
  try { localStorage.setItem(key, JSON.stringify(value)); } catch { /* blocked */ }
}
function stored(key) {
  try { return JSON.parse(localStorage.getItem(key)); } catch { return null; }
}

function safeMediaUrl(value, allowHttp = true) {
  try {
    const url = new URL(value);
    if (!(url.protocol === "https:" || (allowHttp && url.protocol === "http:")) || url.username || url.password) return null;
    return url.href;
  } catch { return null; }
}

/** Call the downloads API. Throws an Error with a readable message and HTTP status. */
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
  if (!res.ok) throw Object.assign(new Error(data?.error || "Something went wrong. Try again."), { status: res.status });
  return data;
}

/** Call a catalog endpoint (GET, JSON). */
async function catalogApi(path) {
  let response;
  try { response = await fetch(path, { headers: { Accept: "application/json" } }); }
  catch { throw new Error("Could not reach the catalog service."); }
  const body = await response.json().catch(() => null);
  if (!response.ok) throw new Error(body?.error || `Catalog request failed (${response.status}).`);
  return body;
}

// ============================================================
//  NAV + MODALS
// ============================================================

const nav = $("nav");
addEventListener("scroll", () => nav.classList.toggle("scrolled", scrollY > 24), { passive: true });

const modals = {
  detail: $("detailModal"),
  link: $("linkModal"),
  player: $("playerModal"),
};
let openModals = 0;
function openModal(name) {
  modals[name].hidden = false;
  openModals++;
  document.body.style.overflow = "hidden";
}
function closeModal(name) {
  modals[name].hidden = true;
  openModals = Math.max(0, openModals - 1);
  if (!openModals) document.body.style.overflow = "";
  if (name === "player") stopPlayer();
}
document.querySelectorAll("[data-close]").forEach((el) =>
  el.addEventListener("click", () => closeModal(el.dataset.close)));
addEventListener("keydown", (e) => {
  if (e.key !== "Escape") return;
  if (!modals.player.hidden) return closeModal("player");
  if (!modals.link.hidden) return closeModal("link");
  if (!modals.detail.hidden) return closeModal("detail");
  if (!downloadsTray.hidden) closeTray();
});

// view switching (Home / Movies / Series / Live TV)
const rowsEl = $("rows");
const heroEl = $("hero");
const searchResults = $("searchResults");
const resultsGrid = $("resultsGrid");
const resultsTitle = $("resultsTitle");
const resultsEmpty = $("resultsEmpty");
let currentView = "home";

document.querySelectorAll(".nav-link").forEach((btn) =>
  btn.addEventListener("click", () => setView(btn.dataset.view, btn)));

function setActiveNav(view) {
  document.querySelectorAll(".nav-link").forEach((b) => b.classList.toggle("is-active", b.dataset.view === view));
}

function setView(view, btn) {
  currentView = view;
  setActiveNav(view);
  if (view === "live") {
    showHomeRows();
    $("liveSection").scrollIntoView({ behavior: "smooth", block: "start" });
    return;
  }
  if (view === "movies" || view === "series") {
    showTypeGrid(view === "movies" ? "movie" : "series", view === "movies" ? "Movies" : "Series");
    scrollTo({ top: 0, behavior: "smooth" });
    return;
  }
  // home
  showHomeRows();
  scrollTo({ top: 0, behavior: "smooth" });
}

function showHomeRows() {
  searchResults.hidden = true;
  rowsEl.hidden = false;
  heroEl.hidden = false;
}

// ============================================================
//  CATALOG HOME — hero + carousels
// ============================================================

const HOME_PROVIDER = "moviebox";
let homeItems = [];      // [{ item, metric, provider }]
const feedStatus = $("feedStatus");

function metricOf(map, item) { return (map && map[item?.id?.value]) || {}; }
function num(v) { return typeof v === "number" ? v : -Infinity; }

function skeletonRow(title, count = 7) {
  const section = document.createElement("section");
  section.className = "row";
  section.innerHTML = `<div class="row-head"><h2>${title}</h2></div><div class="row-rail"></div>`;
  const rail = section.querySelector(".row-rail");
  for (let i = 0; i < count; i++) {
    const c = document.createElement("div");
    c.className = "card skeleton";
    c.innerHTML = `<div class="card-poster"></div>`;
    rail.append(c);
  }
  return section;
}

function showSkeletons() {
  rowsEl.replaceChildren(skeletonRow("Trending now"), skeletonRow("Top rated"), skeletonRow("Popular"));
}

async function loadHome() {
  showSkeletons();
  feedStatus.hidden = true;
  try {
    const data = await catalogApi(`/api/catalog/home?page=1`);
    const list = Array.isArray(data?.items) ? data.items : [];
    const metrics = data?.metrics || {};
    homeItems = list
      .filter((it) => it?.id?.value)
      .map((item) => ({ item, provider: HOME_PROVIDER, metric: metricOf(metrics, item) }));
    if (!homeItems.length) throw new Error("The homepage returned no titles.");
    buildHero();
    buildRows();
  } catch (err) {
    rowsEl.replaceChildren();
    feedStatus.hidden = false;
    feedStatus.textContent = `${err.message || "Could not load the catalog."} You can still search any title above, paste a link to download, or use Live TV below.`;
    buildHeroFallback();
  }
}

function withPoster(entry) { return safeMediaUrl(entry.item.poster_url || "", false); }

function buildHero() {
  const featured = homeItems.find((e) => withPoster(e)) || homeItems[0];
  if (!featured) return buildHeroFallback();
  const { item, metric, provider } = featured;
  const poster = withPoster(featured);
  heroEl.classList.remove("is-loading");
  $("heroBackdrop").style.backgroundImage = poster ? `url("${poster}")` : "";
  $("heroTitle").textContent = item.title || "Featured";
  $("heroDesc").textContent = "Open to see the overview, pick a quality and download — or browse more below.";
  const meta = $("heroMeta");
  meta.replaceChildren();
  const bits = [];
  if (item.year) bits.push(span("", item.year));
  bits.push(tag(item.media_type === "series" ? "Series" : "Movie"));
  if (item.media_type === "series" && item.season_count) bits.push(span("", `${item.season_count} season${item.season_count === 1 ? "" : "s"}`));
  if (num(metric.rating) > 0) bits.push(ratingEl(metric.rating));
  joinMeta(meta, bits);
  const open = () => openDetails(provider, item.id.value);
  $("heroPlay").onclick = open;
  $("heroInfo").onclick = open;
}

function buildHeroFallback() {
  heroEl.classList.add("is-loading");
  $("heroTitle").textContent = "Stream, browse and download";
  $("heroDesc").textContent = "Browse movies and series from the providers you're authorized to access, search any title, or paste a video link to save it as MP4 or MP3.";
  const meta = $("heroMeta"); meta.replaceChildren();
  $("heroPlay").onclick = () => $("searchInput").focus();
  $("heroInfo").onclick = () => openLinkModal();
}

function span(cls, text) { const s = document.createElement("span"); if (cls) s.className = cls; s.textContent = text; return s; }
function tag(text) { return span("tag", text); }
function ratingEl(value) {
  const s = document.createElement("span"); s.className = "rating";
  s.innerHTML = `<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 2l2.9 6.3 6.8.7-5.1 4.6 1.4 6.7L12 17.8 6 20.9l1.4-6.7-5.1-4.6 6.8-.7z"/></svg>`;
  s.append(document.createTextNode(Number(value).toFixed(1)));
  return s;
}
function joinMeta(container, bits) {
  bits.forEach((b, i) => {
    if (i) { const d = document.createElement("span"); d.className = "dot"; container.append(d); }
    container.append(b);
  });
}

function buildRows() {
  const withRating = homeItems.filter((e) => num(e.metric.rating) > 0);
  const byTrending = [...homeItems].sort((a, b) => num(b.metric.trending) - num(a.metric.trending));
  const byRating = [...withRating].sort((a, b) => num(b.metric.rating) - num(a.metric.rating));
  const byPopular = [...homeItems].sort((a, b) => num(b.metric.popularity) - num(a.metric.popularity));
  const movies = homeItems.filter((e) => e.item.media_type === "movie");
  const series = homeItems.filter((e) => e.item.media_type === "series");

  const sections = [];
  sections.push(buildRow("Trending now", byTrending.slice(0, 20), { ranked: true }));
  if (byRating.length >= 4) sections.push(buildRow("Top rated", byRating.slice(0, 20)));
  sections.push(buildRow("Popular on Vinny'cius", byPopular.slice(0, 20)));
  if (movies.length >= 4) sections.push(buildRow("Movies", movies.slice(0, 20)));
  if (series.length >= 4) sections.push(buildRow("Series", series.slice(0, 20)));
  rowsEl.replaceChildren(...sections.filter(Boolean));
}

function buildRow(title, entries, opts = {}) {
  if (!entries.length) return null;
  const section = document.createElement("section");
  section.className = "row";
  const head = document.createElement("div");
  head.className = "row-head";
  head.innerHTML = `<h2></h2><span class="row-count"></span>`;
  head.querySelector("h2").textContent = title;
  head.querySelector(".row-count").textContent = `${entries.length}`;
  const rail = document.createElement("div");
  rail.className = "row-rail";
  entries.forEach((entry, i) => rail.append(posterCard(entry, opts.ranked ? i + 1 : null)));
  section.append(head, rail);
  return section;
}

function posterCard(entry, rank) {
  const { item, provider } = entry;
  const card = document.createElement("button");
  card.type = "button";
  card.className = "card";
  const poster = document.createElement("div");
  poster.className = "card-poster";
  const url = withPoster(entry);
  if (url) {
    const img = document.createElement("img");
    img.src = url; img.alt = ""; img.loading = "lazy"; img.referrerPolicy = "no-referrer";
    img.onerror = () => { img.remove(); poster.prepend(placeholder(item.title)); };
    poster.append(img);
  } else {
    poster.append(placeholder(item.title));
  }
  if (rank) { const r = document.createElement("span"); r.className = "card-rank"; r.textContent = `#${rank}`; poster.append(r); }
  const badge = document.createElement("span");
  badge.className = "card-badge";
  badge.textContent = item.media_type === "series" ? "Series" : "Movie";
  poster.append(badge);
  const hover = document.createElement("div");
  hover.className = "card-hoverbar";
  hover.innerHTML = `<span class="t"></span><span class="m"></span>`;
  hover.querySelector(".t").textContent = item.title || "Untitled";
  hover.querySelector(".m").textContent = [item.year, item.media_type === "series" ? "Series" : "Movie", providerName(provider)].filter(Boolean).join(" · ");
  poster.append(hover);
  card.append(poster);
  card.addEventListener("click", () => openDetails(provider, item.id.value));
  return card;
}

function placeholder(title) {
  const d = document.createElement("div");
  d.className = "ph";
  d.textContent = title || "No artwork";
  return d;
}

function showTypeGrid(type, label) {
  rowsEl.hidden = true;
  heroEl.hidden = true;
  searchResults.hidden = false;
  providerChips.hidden = true;
  resultsTitle.textContent = label;
  $("clearSearch").textContent = "Back to home";
  const entries = homeItems.filter((e) => e.item.media_type === type);
  renderGrid(entries);
  if (!entries.length) { resultsEmpty.hidden = false; resultsEmpty.textContent = `No ${label.toLowerCase()} in the current feed. Try searching.`; }
}

function renderGrid(entries) {
  resultsGrid.replaceChildren(...entries.map((e) => posterCard(e, null)));
  resultsEmpty.hidden = entries.length > 0;
}

// ============================================================
//  SEARCH
// ============================================================

const navSearch = $("navSearch");
const searchInput = $("searchInput");
const providerChips = $("providerChips");
// Discovered from /api/providers; falls back to this list if the call fails.
let providers = [
  { id: "moviebox", name: "MovieBox" },
  { id: "fourkhdhub", name: "4KHDHub" },
  { id: "dramachi", name: "Dramachi" },
  { id: "bdix_circleftp", name: "CircleFTP (BDIX)" },
  { id: "bdix_dhakaflix", name: "DhakaFlix (BDIX)" },
];
const providerName = (id) => providers.find((p) => p.id === id)?.name || id;
// BDIX providers are only reachable from a Bangladesh network, so "All" skips them.
const isRegional = (id) => id.startsWith("bdix");
let searchProvider = "all";
let lastQuery = "";

async function loadProviders() {
  try {
    const list = await catalogApi("/api/providers");
    if (Array.isArray(list) && list.length) providers = list;
  } catch {}
  renderProviderChips();
}

function renderProviderChips() {
  const chips = [{ id: "all", name: "All providers" }, ...providers];
  providerChips.replaceChildren(
    ...chips.map(({ id, name }) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "chip" + (id === searchProvider ? " is-active" : "");
      b.textContent = name;
      b.setAttribute("role", "tab");
      b.setAttribute("aria-selected", id === searchProvider ? "true" : "false");
      b.addEventListener("click", () => {
        if (searchProvider === id) return;
        searchProvider = id;
        renderProviderChips();
        if (lastQuery) runSearch(lastQuery);
      });
      return b;
    })
  );
}

// Search one provider; never throws — a failing provider just yields no entries.
async function searchProviderId(id, query) {
  try {
    const params = new URLSearchParams({ provider: id, q: query, page: "1" });
    const results = await catalogApi(`/api/catalog/search?${params}`);
    return (Array.isArray(results) ? results : [])
      .filter((item) => item?.id?.value)
      .map((item) => ({ item, provider: id, metric: {} }));
  } catch {
    return [];
  }
}

async function runSearch(query) {
  lastQuery = query;
  rowsEl.hidden = true;
  heroEl.hidden = true;
  searchResults.hidden = false;
  providerChips.hidden = false;
  setActiveNav("");
  resultsTitle.textContent = `Results for “${query}”`;
  $("clearSearch").textContent = "Clear";
  resultsGrid.replaceChildren();
  resultsEmpty.hidden = true;
  for (let i = 0; i < 10; i++) { const c = document.createElement("div"); c.className = "card skeleton"; c.innerHTML = `<div class="card-poster"></div>`; resultsGrid.append(c); }
  const token = ++searchToken;
  try {
    let entries;
    if (searchProvider === "all") {
      const ids = providers.map((p) => p.id).filter((id) => !isRegional(id));
      const settled = await Promise.all(ids.map((id) => searchProviderId(id, query)));
      // Interleave providers so no single source dominates the top of the grid.
      entries = [];
      for (let i = 0; settled.some((r) => i < r.length); i++) {
        for (const r of settled) if (i < r.length) entries.push(r[i]);
      }
    } else {
      // A single explicit provider surfaces its real error (e.g. BDIX unreachable).
      const params = new URLSearchParams({ provider: searchProvider, q: query, page: "1" });
      const results = await catalogApi(`/api/catalog/search?${params}`);
      entries = (Array.isArray(results) ? results : [])
        .filter((item) => item?.id?.value)
        .map((item) => ({ item, provider: searchProvider, metric: {} }));
    }
    if (token !== searchToken) return; // a newer search superseded this one
    renderGrid(entries);
    if (!entries.length) { resultsEmpty.hidden = false; resultsEmpty.textContent = "Nothing matched that search."; }
  } catch (err) {
    if (token !== searchToken) return;
    resultsGrid.replaceChildren();
    resultsEmpty.hidden = false;
    resultsEmpty.textContent = err.message || "Search failed.";
  }
}

let searchToken = 0;

navSearch.addEventListener("submit", (e) => {
  e.preventDefault();
  const query = searchInput.value.trim();
  if (query) runSearch(query);
});

$("clearSearch").addEventListener("click", () => {
  searchInput.value = "";
  setView("home");
});

// ============================================================
//  DETAIL MODAL (catalog details + download options)
// ============================================================

const catalogDownloadOptions = $("catalogDownloadOptions");
const episodeChoices = $("episodeChoices");
const episodeSeason = $("episodeSeason");
const episodeNumber = $("episodeNumber");
const languageField = $("languageField");
const downloadLanguage = $("downloadLanguage");
const downloadQuality = $("downloadQuality");
const downloadSource = $("downloadSource");
const sourceStatus = $("sourceStatus");
let activeCatalogItem = null;
let catalogReleaseChoices = [];

async function openDetails(provider, id) {
  if (!id) return;
  activeCatalogItem = { provider, id };
  openModal("detail");
  catalogDownloadOptions.hidden = true;
  downloadQuality.replaceChildren(); downloadSource.disabled = true; sourceStatus.textContent = "";
  $("detailBackdrop").style.backgroundImage = "";
  $("detailsTitle").textContent = "Loading…";
  $("detailsMeta").replaceChildren();
  $("detailsDescription").textContent = "";
  $("detailsCredits").textContent = "";
  $("detailsGenres").textContent = "";
  $("detailsSeasons").replaceChildren();
  modals.detail.querySelector(".modal-card").scrollTop = 0;
  try {
    const params = new URLSearchParams({ provider, id });
    const details = await catalogApi(`/api/catalog/details?${params}`);
    const poster = safeMediaUrl(details.poster_url || "", false);
    if (poster) $("detailBackdrop").style.backgroundImage = `url("${poster}")`;
    $("detailsTitle").textContent = details.title || "Untitled";
    activeCatalogItem.title = details.title || "Untitled";
    activeCatalogItem.mediaType = details.media_type;
    const meta = $("detailsMeta");
    const bits = [];
    if (details.year) bits.push(span("", details.year));
    bits.push(tag(details.media_type === "series" ? "Series" : "Movie"));
    if (details.duration) bits.push(span("", details.duration));
    if (details.imdb_rating) bits.push(ratingEl(details.imdb_rating));
    joinMeta(meta, bits);
    $("detailsDescription").textContent = details.description || details.tagline || "No description available.";
    const credits = [];
    if (details.director) credits.push(`<b>Director:</b> ${escapeHtml(details.director)}`);
    if (details.stars) credits.push(`<b>Cast:</b> ${escapeHtml(details.stars)}`);
    $("detailsCredits").innerHTML = credits.join(" &nbsp;·&nbsp; ");
    $("detailsGenres").textContent = details.genres?.length ? `Genres: ${details.genres.join(", ")}` : "";

    renderSeasons(details.seasons || []);
    catalogDownloadOptions.hidden = false;
    episodeChoices.hidden = details.media_type !== "series";
    episodeSeason.replaceChildren(); episodeNumber.replaceChildren();
    if (details.media_type === "series") {
      for (const season of details.seasons || []) {
        const option = new Option(`Season ${season.number}`, String(season.number));
        option.dataset.episodes = JSON.stringify(season.episodes || []);
        episodeSeason.add(option);
      }
      fillEpisodeChoices();
      await loadCatalogReleases(Number(episodeSeason.value), Number(episodeNumber.value));
    } else {
      await loadCatalogReleases(0, 0);
    }
  } catch (error) {
    $("detailsTitle").textContent = error.message || "Could not load details.";
  }
}

function renderSeasons(seasons) {
  const host = $("detailsSeasons");
  host.replaceChildren();
  for (const season of seasons) {
    const section = document.createElement("section");
    section.className = "catalog-season";
    const heading = document.createElement("h4");
    heading.textContent = `Season ${season.number}`;
    const list = document.createElement("ul");
    for (const episode of season.episodes || []) {
      const row = document.createElement("li");
      row.textContent = `Ep ${episode.number}${episode.title ? ` · ${episode.title}` : ""}`;
      list.append(row);
    }
    section.append(heading, list);
    host.append(section);
  }
}

function fillEpisodeChoices() {
  const season = episodeSeason.selectedOptions[0];
  let episodes = [];
  try { episodes = JSON.parse(season?.dataset.episodes || "[]"); } catch {}
  episodeNumber.replaceChildren();
  for (const episode of episodes) episodeNumber.add(new Option(`Episode ${episode.number}${episode.title ? ` · ${episode.title}` : ""}`, String(episode.number)));
}

function releaseLanguage(release) { return release.language || "Unspecified"; }

async function loadCatalogReleases(season, episode) {
  if (!activeCatalogItem) return;
  catalogReleaseChoices = []; downloadQuality.replaceChildren(); downloadSource.disabled = true;
  downloadLanguage.replaceChildren(new Option("All languages", "")); languageField.hidden = true;
  sourceStatus.textContent = "Loading available qualities…";
  const params = new URLSearchParams({ provider: activeCatalogItem.provider, id: activeCatalogItem.id });
  if (season !== undefined) params.set("season", String(season));
  if (episode !== undefined) params.set("episode", String(episode));
  try {
    catalogReleaseChoices = await catalogApi(`/api/catalog/releases?${params}`);
    const languages = [...new Set(catalogReleaseChoices.map(releaseLanguage))].filter((l) => l && l !== "Unspecified");
    languageField.hidden = languages.length < 2;
    for (const language of languages) downloadLanguage.add(new Option(language, language));
    renderCatalogReleaseChoices();
    sourceStatus.textContent = catalogReleaseChoices.length
      ? `${catalogReleaseChoices.length} direct source${catalogReleaseChoices.length === 1 ? "" : "s"} available. Some sources may open in your browser instead of saving automatically.`
      : "No direct browser-download sources are available for this selection.";
  } catch (error) { sourceStatus.textContent = error.message || "Could not load download qualities."; }
}

function renderCatalogReleaseChoices() {
  const selected = downloadLanguage.value;
  const releases = catalogReleaseChoices.filter((release) => !selected || releaseLanguage(release) === selected);
  downloadQuality.replaceChildren();
  for (const release of releases) {
    const language = !selected && !languageField.hidden ? releaseLanguage(release) : "";
    const parts = [release.quality || "Source", language, release.codec, formatSize(release.sizeBytes)].filter(Boolean);
    downloadQuality.add(new Option(parts.join(" · "), release.sourceId));
  }
  if (!releases.length) downloadQuality.add(new Option("No sources for this selection", ""));
  downloadQuality.disabled = releases.length === 0;
  downloadSource.disabled = releases.length === 0;
}

episodeSeason.addEventListener("change", () => { fillEpisodeChoices(); loadCatalogReleases(Number(episodeSeason.value), Number(episodeNumber.value)); });
episodeNumber.addEventListener("change", () => loadCatalogReleases(Number(episodeSeason.value), Number(episodeNumber.value)));
downloadLanguage.addEventListener("change", renderCatalogReleaseChoices);
downloadSource.addEventListener("click", () => {
  const id = downloadQuality.value;
  if (!id) return;
  startCatalogDownload(id);
});

function catalogDownloadName() {
  const title = (activeCatalogItem?.title || $("detailsTitle").textContent || "").trim();
  if (activeCatalogItem?.mediaType === "series" && !episodeChoices.hidden) {
    const season = Number(episodeSeason.value);
    const episode = Number(episodeNumber.value);
    if (Number.isFinite(season) && Number.isFinite(episode) && episode) {
      const pad = (n) => String(n).padStart(2, "0");
      return `${title} S${pad(season)}E${pad(episode)}`.trim();
    }
  }
  return title;
}

async function startCatalogDownload(sourceId) {
  const key = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
  const name = catalogDownloadName();
  const it = { key, url: name || $("detailsTitle").textContent, format: "video", quality: downloadQuality.selectedOptions[0]?.textContent || "Best", status: "sending", part: 1, title: name || $("detailsTitle").textContent };
  items.set(key, it); render(it); downloadSource.disabled = true; sourceStatus.textContent = "Starting provider download…";
  updateTrayBadge();
  try {
    const response = await fetch("/api/catalog/source", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ source_id: sourceId, name: name || undefined }) });
    const body = await response.json().catch(() => null);
    if (!response.ok) throw new Error(body?.error || `Could not start download (${response.status}).`);
    update(it, { id: body.id, status: "queued" }); persist();
    sourceStatus.textContent = "Added to your downloads.";
    openTray();
    poll(it, true);
  } catch (error) {
    removeItem(it);
    sourceStatus.textContent = error.message || "Could not start provider download.";
  } finally { downloadSource.disabled = false; }
}

function escapeHtml(s) { return String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c])); }

// ============================================================
//  DOWNLOADS TRAY
// ============================================================

const downloadsTray = $("downloadsTray");
const list = $("list");
const emptyEl = $("empty");
const trayBadge = $("trayBadge");

$("openTray").addEventListener("click", () => (downloadsTray.hidden ? openTray() : closeTray()));
$("closeTray").addEventListener("click", closeTray);
function openTray() { downloadsTray.hidden = false; }
function closeTray() { downloadsTray.hidden = true; }

function activeCount() { return [...items.values()].filter((it) => ACTIVE.has(it.status)).length; }
function updateTrayBadge() {
  const n = activeCount();
  trayBadge.textContent = String(n);
  trayBadge.hidden = n === 0;
}

function buildItemEl() {
  const li = document.createElement("li");
  li.innerHTML = `<div class="item-title"></div><div class="item-meta"></div><div class="item-actions"></div><div class="bar"><div></div></div>`;
  list.prepend(li);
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
  const kind = it.format === "audio" ? "MP3" : `MP4 · ${it.quality}`;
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
  if (it.shown !== it.status) {
    it.shown = it.status;
    const actions = li.querySelector(".item-actions");
    actions.replaceChildren();
    if (it.status === "done") actions.append(saveLink(it));
    if (it.status === "error" || it.status === "cancelled") actions.append(button("Retry", () => retry(it)));
    if (!active) actions.append(button("Remove", () => removeItem(it)));
    else if (it.status !== "sending") actions.append(button("Cancel", () => cancel(it)));
  }
  emptyEl.hidden = items.size > 0;
  updateTrayBadge();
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

async function startDownload(url, format, quality) {
  const key = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
  const it = { key, url, format, quality, status: "sending", part: 1, title: "" };
  items.set(key, it);
  render(it);
  openTray();
  try {
    const { id } = await api("POST", "", { url, format, quality });
    update(it, { id, status: "queued" });
    persist();
    poll(it, true);
  } catch (e) {
    removeItem(it);
    if (!$("url").value) $("url").value = url;
    showFormError(e.message);
  }
}

async function poll(it, autoSave) {
  while (items.has(it.key) && ACTIVE.has(it.status)) {
    try {
      const s = await api("GET", `/${it.id}`);
      const newPart = it.status === "downloading" && it.percent > 90 && s.percent != null && s.percent < 10;
      update(it, { ...s, title: s.title || it.title, part: it.part + (newPart ? 1 : 0) });
    } catch (e) {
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

async function cancel(it) { try { await api("DELETE", `/${it.id}`); } catch (e) { toast(e.message); } }
function retry(it) { removeItem(it); showFormError(""); startDownload(it.url, it.format, it.quality); }
function removeItem(it) {
  it.el?.remove();
  items.delete(it.key);
  emptyEl.hidden = items.size > 0;
  updateTrayBadge();
  persist();
  if (it.id && it.status === "done") api("DELETE", `/${it.id}`).catch(() => {});
}
$("clearFinished").addEventListener("click", () => {
  for (const it of [...items.values()]) if (!ACTIVE.has(it.status)) removeItem(it);
});

// ============================================================
//  PASTE / QUICK DOWNLOAD MODAL
// ============================================================

const downloadForm = $("downloadForm");
const urlInput = $("url");
const qualitySel = $("quality");

$("openLink").addEventListener("click", openLinkModal);
function openLinkModal() { openModal("link"); setTimeout(() => urlInput.focus(), 60); }

function showFormError(msg) { $("formError").textContent = msg || ""; $("formError").hidden = !msg; }
function selectedFormat() { return document.querySelector('input[name="format"]:checked').value; }

downloadForm.addEventListener("submit", (e) => {
  e.preventDefault();
  const url = urlInput.value.trim();
  if (!url) return showFormError("Paste a video link first.");
  if (!/^https?:\/\/\S+$/i.test(url)) return showFormError("That doesn't look like a link. It should start with https://");
  if ([...items.values()].some((it) => it.url === url && ACTIVE.has(it.status))) return showFormError("That link is already downloading.");
  showFormError("");
  urlInput.value = "";
  closeModal("link");
  startDownload(url, selectedFormat(), qualitySel.value);
});
urlInput.addEventListener("input", () => showFormError(""));
$("pasteBtn").addEventListener("click", async () => {
  try {
    const text = (await navigator.clipboard.readText()).trim();
    if (!text) return toast("Clipboard is empty.");
    urlInput.value = text; showFormError("");
  } catch { toast("Paste the link into the box yourself."); }
  urlInput.focus();
});
function formatChanged() { qualitySel.disabled = selectedFormat() === "audio"; }
function savePrefs() { formatChanged(); store(PREFS_KEY, { format: selectedFormat(), quality: qualitySel.value }); }
document.querySelectorAll('input[name="format"]').forEach((r) => r.addEventListener("change", savePrefs));
qualitySel.addEventListener("change", savePrefs);

// ============================================================
//  LIVE TV & LIBRARY (IPTV, in-browser only)
// ============================================================

const playlistInput = $("playlistFile");
const channelList = $("channelList");
const channelSearch = $("channelSearch");
const channelGroup = $("channelGroup");
const channelEmpty = $("channelEmpty");
const epgInput = $("epgFile");
const playlistStatus = $("playlistStatus");
const mediaPlayer = $("mediaPlayer");
const playerTitle = $("playerTitle");
const playerError = $("playerError");
const MAX_PLAYLIST_BYTES = 10 * 1024 * 1024;
let channels = [];
let favorites = new Set(stored(LIBRARY_KEY)?.favorites || []);
let history = stored(LIBRARY_KEY)?.history || [];
let favoriteOnly = false;
let historyOnly = false;
let activeChannel = null;
let epg = new Map();

function parseAttributes(line) {
  const attrs = {};
  const re = /([\w-]+)=(?:"([^"]*)"|'([^']*)'|([^,\s]*))/g;
  for (const match of line.matchAll(re)) attrs[match[1].toLowerCase()] = match[2] ?? match[3] ?? match[4] ?? "";
  return attrs;
}
function parsePlaylist(text) {
  const rows = text.replace(/^\uFEFF/, "").split(/\r?\n/);
  if (!rows.some((line) => line.trim().startsWith("#EXTM3U"))) throw new Error("This file is not an extended M3U playlist.");
  const parsed = [];
  let pending = null;
  for (const raw of rows) {
    const line = raw.trim();
    if (line.startsWith("#EXTINF:")) {
      const comma = line.indexOf(",");
      const attrs = parseAttributes(line.slice(8, comma < 0 ? undefined : comma));
      pending = { name: (comma < 0 ? "" : line.slice(comma + 1).trim()) || attrs["tvg-name"] || "Untitled channel", group: attrs["group-title"] || "Other", logo: safeMediaUrl(attrs["tvg-logo"], false), id: attrs["tvg-id"] || "" };
    } else if (line && !line.startsWith("#") && pending) {
      const url = safeMediaUrl(line);
      if (url) parsed.push({ ...pending, url });
      pending = null;
      if (parsed.length > 5000) throw new Error("This playlist has more than 5,000 valid channels.");
    }
  }
  if (!parsed.length) throw new Error("No valid HTTP or HTTPS channel links were found.");
  return parsed;
}
function saveLibrary() { store(LIBRARY_KEY, { favorites: [...favorites].slice(-2000), history: history.slice(0, 100) }); }

function renderChannels() {
  const query = channelSearch.value.trim().toLocaleLowerCase();
  const group = channelGroup.value;
  const base = historyOnly ? history.map((item) => channels.find((ch) => ch.url === item.url) || { ...item, group: "Recently watched", logo: null }) : channels;
  const shown = base.filter((ch) => (!favoriteOnly || favorites.has(ch.url)) && (!group || ch.group === group) && (!query || `${ch.name} ${ch.group}`.toLocaleLowerCase().includes(query)));
  channelList.replaceChildren();
  for (const ch of shown.slice(0, 500)) {
    const li = document.createElement("li"); li.className = "channel";
    if (ch.logo) { const img = document.createElement("img"); img.className = "channel-logo"; img.alt = ""; img.loading = "lazy"; img.referrerPolicy = "no-referrer"; img.src = ch.logo; li.append(img); }
    const copy = document.createElement("div"); copy.className = "channel-copy";
    const play = document.createElement("button"); play.type = "button"; play.className = "channel-name"; play.textContent = ch.name; play.title = `Play ${ch.name}`; play.addEventListener("click", () => playChannel(ch));
    const cat = document.createElement("span"); cat.className = "channel-group"; cat.textContent = ch.group;
    const programme = epg.get(ch.id);
    const now = programme?.find((p) => p.start <= Date.now() && p.stop > Date.now());
    if (now) { const show = document.createElement("span"); show.className = "channel-programme"; show.textContent = `Now: ${now.title}`; copy.append(play, cat, show); }
    else copy.append(play, cat);
    const star = document.createElement("button"); star.type = "button"; star.className = "favorite-button"; star.textContent = favorites.has(ch.url) ? "★" : "☆"; star.setAttribute("aria-label", favorites.has(ch.url) ? `Remove ${ch.name} from favorites` : `Add ${ch.name} to favorites`); star.setAttribute("aria-pressed", String(favorites.has(ch.url)));
    star.addEventListener("click", () => { favorites.has(ch.url) ? favorites.delete(ch.url) : favorites.add(ch.url); saveLibrary(); renderChannels(); });
    li.append(copy, star); channelList.append(li);
  }
  channelEmpty.hidden = shown.length > 0;
}
function parseXmltv(text) {
  const doc = new DOMParser().parseFromString(text, "application/xml");
  if (doc.querySelector("parsererror") || doc.documentElement?.tagName !== "tv") throw new Error("This is not a valid XMLTV guide file.");
  const result = new Map();
  const parseDate = (value) => {
    const m = value?.match(/^(\d{4})(\d{2})(\d{2})(\d{2})(\d{2})(\d{2})?(?:\s*([+-])(\d{2})(\d{2}))?/);
    if (!m) return NaN;
    const base = Date.UTC(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +(m[6] || 0));
    const offset = m[7] ? ((+m[8] * 60 + +m[9]) * 60000) * (m[7] === "+" ? 1 : -1) : 0;
    return base - offset;
  };
  const rows = [...doc.querySelectorAll("programme")];
  if (rows.length > 50000) throw new Error("This EPG has more than 50,000 programmes.");
  for (const node of rows) {
    const id = node.getAttribute("channel");
    const start = parseDate(node.getAttribute("start"));
    const stop = parseDate(node.getAttribute("stop"));
    const title = node.querySelector("title")?.textContent?.trim();
    if (!id || !title || !Number.isFinite(start) || !Number.isFinite(stop)) continue;
    const list = result.get(id) || [];
    list.push({ start, stop, title: title.slice(0, 180) });
    result.set(id, list);
  }
  return result;
}
function loadPlaylist(listData, name) {
  channels = listData;
  const groups = [...new Set(listData.map((ch) => ch.group))].sort((a, b) => a.localeCompare(b));
  channelGroup.replaceChildren(new Option("All categories", ""), ...groups.map((g) => new Option(g, g)));
  playlistStatus.textContent = `${name}: ${listData.length} channels${listData.length > 500 ? " (showing first 500 matches)" : ""}.`;
  renderChannels();
}
playlistInput.addEventListener("change", async () => {
  const file = playlistInput.files?.[0];
  playlistInput.value = "";
  if (!file) return;
  if (file.size > MAX_PLAYLIST_BYTES) { playlistStatus.textContent = "Playlist is too large. Choose a file under 10 MB."; return; }
  try {
    const parsed = parsePlaylist(await file.text());
    loadPlaylist(parsed, file.name);
    if (JSON.stringify(parsed).length < 2_000_000) store(IPTV_KEY, { name: file.name, channels: parsed });
    else playlistStatus.textContent += " It will be available until you close this tab.";
  } catch (err) { playlistStatus.textContent = err.message || "Could not read this playlist."; }
});
channelSearch.addEventListener("input", renderChannels);
channelGroup.addEventListener("change", renderChannels);
$("showFavorites").addEventListener("click", (event) => { favoriteOnly = !favoriteOnly; event.currentTarget.setAttribute("aria-pressed", String(favoriteOnly)); event.currentTarget.textContent = favoriteOnly ? "All channels" : "★ Favorites"; renderChannels(); });
$("showHistory").addEventListener("click", (event) => { historyOnly = !historyOnly; event.currentTarget.setAttribute("aria-pressed", String(historyOnly)); event.currentTarget.textContent = historyOnly ? "All channels" : "Recently watched"; renderChannels(); });
epgInput.addEventListener("change", async () => {
  const file = epgInput.files?.[0]; epgInput.value = ""; if (!file) return;
  if (file.size > 20 * 1024 * 1024) { playlistStatus.textContent = "EPG file is too large. Choose a file under 20 MB."; return; }
  try { epg = parseXmltv(await file.text()); playlistStatus.textContent = `${playlistStatus.textContent} Guide loaded (${epg.size} channels).`; renderChannels(); }
  catch (err) { playlistStatus.textContent = err.message || "Could not read this EPG."; }
});

function playChannel(ch) {
  activeChannel = ch;
  playerTitle.textContent = ch.name;
  playerError.hidden = true;
  openModal("player");
  mediaPlayer.pause();
  mediaPlayer.src = ch.url;
  const previous = history.find((item) => item.url === ch.url);
  if (previous?.position > 5) mediaPlayer.addEventListener("loadedmetadata", () => { if (activeChannel === ch && Number.isFinite(mediaPlayer.duration) && previous.position < mediaPlayer.duration - 3) mediaPlayer.currentTime = previous.position; }, { once: true });
  mediaPlayer.play().catch(() => { playerError.textContent = "Playback could not start. Check stream availability and browser format support."; playerError.hidden = false; });
}
function stopPlayer() { mediaPlayer.pause(); mediaPlayer.removeAttribute("src"); mediaPlayer.load(); activeChannel = null; }
mediaPlayer.addEventListener("timeupdate", () => {
  if (!activeChannel || !Number.isFinite(mediaPlayer.currentTime)) return;
  if (mediaPlayer.currentTime % 10 < 1) {
    history = [{ url: activeChannel.url, name: activeChannel.name, position: mediaPlayer.currentTime, at: Date.now() }, ...history.filter((item) => item.url !== activeChannel.url)].slice(0, 100);
    saveLibrary();
  }
});
mediaPlayer.addEventListener("ended", () => { if (activeChannel) { history = history.filter((item) => item.url !== activeChannel.url); saveLibrary(); } });
mediaPlayer.addEventListener("error", () => { if (activeChannel && !modals.player.hidden) { playerError.textContent = "This stream is unavailable or its format is not supported by this browser."; playerError.hidden = false; } });

// ============================================================
//  BOOT
// ============================================================

const prefs = stored(PREFS_KEY);
if (prefs) {
  const format = prefs.format === "audio" ? "audio" : "video";
  document.querySelector(`input[name="format"][value="${format}"]`).checked = true;
  if ([...qualitySel.options].some((o) => o.value === prefs.quality)) qualitySel.value = prefs.quality;
}
formatChanged();

for (const it of stored(STORE_KEY) || []) {
  it.part = 1;
  if (it.status === "done") it.status = "starting";
  items.set(it.key, it);
  render(it);
  poll(it, false);
}
updateTrayBadge();

const previousPlaylist = stored(IPTV_KEY);
if (previousPlaylist?.channels?.length) loadPlaylist(previousPlaylist.channels, previousPlaylist.name || "Saved playlist");

renderProviderChips();
loadProviders();
loadHome();
