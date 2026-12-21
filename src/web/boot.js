import init, { layout, spring, index, filtered } from "/rune/bridge.js";
import { createFlows } from "/flows.js";

const $ = id => document.getElementById(id);
const work = $("workspace"), main = $("library-view"), nav = $("sidebar"), sheet = $("sheet");
const results = $("results"), search = $("search"), project = $("project"), sort = $("sort");
const pageSize = 50;
let data, selection, returnFocus, source = "", page = 0, showingHistory = false;
let drawer = false, modal, loading = false;

const paths = {
  library: "M3 6h7l2 2h9v12H3z M5 3h6l2 2h6",
  history: "M3 11a9 9 0 1 1 2.4 7.2 M3 5v6h6 M12 7v5l3 2",
  globe: "M21.5 12a9.5 9.5 0 1 1-19 0 9.5 9.5 0 1 1 19 0 M2.5 12h19 M12 2.5c-5 5-5 14 0 19 5-5 5-14 0-19",
  settings: "M3 7h3m5 0h10M6 7a2.5 2.5 0 1 0 5 0 2.5 2.5 0 1 0-5 0 M3 17h10m5 0h3 M13 17a2.5 2.5 0 1 0 5 0 2.5 2.5 0 1 0-5 0",
  import: "M3 14v5a1 1 0 0 0 1 1h16a1 1 0 0 0 1-1v-5 M12 3v12m-5-5 5 5 5-5",
  refresh: "M20 10a8 8 0 1 0-1 7 M20 4v6h-6",
  search: "M17 10a7 7 0 1 1-14 0 7 7 0 1 1 14 0 M15 15l6 6",
  close: "M6 6l12 12M18 6 6 18", menu: "M3 6h18M3 12h18M3 18h18",
  folder: "M3 5h7l2 2h9v12H3z", sort: "M3 6h13M3 11h9M3 16h6M18 10v10m-3-3 3 3 3-3",
  right: "M9 6l6 6-6 6", left: "M15 6l-6 6 6 6", down: "M6 9l6 6 6-6",
  arrow: "M4 12h16m-7-7 7 7-7 7", warning: "M12 3 1.5 21h21z M12 9v5m0 3v.2",
};
function icon(name) {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg"), path = document.createElementNS(ns, "path");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("class", "library-icon");
  svg.setAttribute("aria-hidden", "true");
  path.setAttribute("d", paths[name]);
  svg.append(path);
  return svg;
}
for (const el of document.querySelectorAll("[data-icon]")) el.prepend(icon(el.dataset.icon));
for (const el of document.querySelectorAll(".filter")) el.append(icon("down"));

function node(tag, className, text) {
  const el = document.createElement(tag);
  el.className = className;
  if (text !== undefined) el.textContent = text;
  return el;
}
function button(label, style, click) {
  const el = node("button", style, label);
  el.onclick = click;
  return el;
}
function logo(provider) {
  const el = node("img", "provider-logo");
  el.src = "/providers/" + encodeURIComponent(provider) + ".png";
  el.alt = "";
  return el;
}
function providerName(id) {
  if (id === "file") return "Portable file";
  return data.providers.find(p => p.name === id)?.label || id;
}
function folderName(path) {
  return path?.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || path || "No project folder";
}

function readStore(name) {
  try { return sessionStorage.getItem(name); } catch { return null; }
}
function saveStore(name, value) {
  try { sessionStorage.setItem(name, value); } catch { /* Continue in memory if storage is disabled. */ }
}
const hash = location.hash.match(/^#key=([0-9a-f]{64})$/i);
const key = hash?.[1] || readStore("bridge-key");
if (hash) {
  saveStore("bridge-key", key);
  history.replaceState(null, "", "/");
}

async function api(path, body) {
  if (!key) throw Error("Open the complete local link printed by harness-bridge.");
  const response = await fetch(path, {
    method: body === undefined ? "GET" : "POST",
    headers: { "X-Harness-Bridge-Key": key, "Content-Type": "application/json" },
    body: JSON.stringify(body),
    redirect: "error",
  });
  const result = await response.json();
  if (!response.ok) throw Error(result.error || "The local service could not complete this step.");
  return result;
}

const historyKey = "bridge-gpui-history";
let recent = [];
try {
  const entries = JSON.parse(readStore(historyKey));
  if (Array.isArray(entries)) recent = entries.filter(e => e && Number.isFinite(e.date)).slice(0, 50);
} catch { /* A malformed history should not prevent opening the session library. */ }
function record(entry) {
  recent = [entry, ...recent].slice(0, 50);
  saveStore(historyKey, JSON.stringify(recent));
  if (showingHistory) render();
}

function animate(el, offset) {
  if (matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  const frames = Array.from({ length: 25 }, (_, i) => ({
    transform: "translateX(" + offset * (1 - spring(i / 24)) + "px)",
    opacity: Math.min(1, i / 9),
  }));
  el.animate(frames, { duration: 360 });
}

function resize() {
  const [rail, library, side] = layout(work.clientWidth, !sheet.hidden);
  work.style.gridTemplateColumns = [rail, library, side].map(v => v + "px").join(" ");
  if (rail) drawer = false;
  nav.hidden = !rail && !drawer;
  modal = drawer ? nav : !side && !sheet.hidden ? sheet : null;
  for (const el of [main, nav, sheet]) {
    el.inert = !!modal && modal !== el;
    if (modal === el) {
      el.setAttribute("role", "dialog");
      el.setAttribute("aria-modal", "true");
    } else {
      el.removeAttribute("role");
      el.removeAttribute("aria-modal");
    }
  }
  $("menu").setAttribute("aria-expanded", String(drawer));
  $("scrim").hidden = !modal;
  if (modal && !modal.contains(document.activeElement)) {
    (drawer ? $("close-nav") : sheet).focus();
  }
}
function busy() {
  return sheet.getAttribute("aria-busy") === "true";
}
function close() {
  if (sheet.hidden) return;
  sheet.hidden = true;
  flows.reset();
  sheet.replaceChildren();
  selection = null;
  results.querySelector("[aria-current]")?.removeAttribute("aria-current");
  resize();
  (returnFocus?.isConnected && returnFocus.offsetWidth ? returnFocus : search).focus();
}
function closeNav() {
  if (!drawer) return;
  drawer = false;
  resize();
  $("menu").focus();
}
function open(panel, session, opener) {
  if (!data || busy() || loading) return;
  closeNav();
  returnFocus = opener || document.activeElement;
  results.querySelector("[aria-current]")?.removeAttribute("aria-current");
  selection = session;
  if (session) returnFocus.setAttribute("aria-current", "true");
  const wasHidden = sheet.hidden;
  if (!wasHidden) flows.reset();
  sheet.hidden = false;
  flows[panel](session);
  resize();
  if (wasHidden) animate(sheet, 36);
  if (!sheet.contains(document.activeElement)) sheet.focus();
}
const flows = createFlows({ root: sheet, api, catalog: () => data, close, refresh, record, choose });

function choose(id, historyView = false) {
  if (!data || busy()) return;
  closeNav();
  close();
  source = id;
  showingHistory = historyView;
  search.value = "";
  project.value = "";
  page = 0;
  renderNav();
  fillProjects();
  render();
  $("heading").focus();
  animate(results, 12);
}
function renderNav() {
  $("library").ariaCurrent = !showingHistory && !source ? "page" : null;
  $("history").ariaCurrent = showingHistory ? "page" : null;
  const sources = $("sources");
  sources.replaceChildren(node("h2", "", "Sources"));
  const unavailable = node("details", "inactive");
  const summary = node("summary", "", "Other tools");
  summary.append(icon("right"));
  unavailable.append(summary);
  for (const { info, sessions, problem } of data.catalog.providers) {
    const row = button("", "", () => choose(info.name));
    row.append(logo(info.name), node("span", "nav-title", info.label));
    if (problem) {
      row.append(icon("warning"));
      row.title = problem;
      row.setAttribute("aria-label", info.label + " needs attention");
    } else {
      row.append(node("span", "number", sessions.toLocaleString()));
    }
    if (source === info.name) row.setAttribute("aria-current", "page");
    if (sessions || source === info.name) sources.append(row);
    else unavailable.append(row);
  }
  if (unavailable.childElementCount > 1) sources.append(unavailable);
}

function fillProjects() {
  const previous = project.value;
  const folders = new Set(data.catalog.sessions.filter(s => !source || s.provider === source).map(s => s.cwd || ""));
  project.replaceChildren(new Option("All projects", ""));
  for (const path of [...folders].sort((a,b) => folderName(a).localeCompare(folderName(b)))) {
    project.add(new Option(path || "No project folder", "@" + path));
  }
  if (previous && folders.has(previous.slice(1))) project.value = previous;
}

const day = new Intl.DateTimeFormat(undefined, { month: "long", day: "numeric", year: "numeric" });
const clock = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });
function dateGroup(time) {
  if (time == null || !Number.isFinite(+new Date(time))) return "Unknown date";
  const yesterday = new Date();
  yesterday.setDate(yesterday.getDate() - 1);
  const label = day.format(time);
  return label === day.format(Date.now()) ? "Today" : label === day.format(yesterday) ? "Yesterday" : label;
}

function sessionRow(item, time) {
  const row = button("", "session-row", event => open("session", item, event.currentTarget));
  if (item.id === selection?.id && item.provider === selection.provider) row.setAttribute("aria-current", "true");
  const copy = node("span", "session-copy");
  const title = node("strong", "", item.title?.trim() || "Untitled session");
  const folder = node("span", "folder", folderName(item.cwd));
  folder.prepend(icon("folder"));
  const label = providerName(item.provider);
  folder.append(node("span", "mobile-provider", " · " + label));
  row.title = [title.textContent, item.cwd, item.id].filter(Boolean).join("\n");
  copy.append(title, folder);
  const when = node("span", "time", time != null && Number.isFinite(+new Date(time))
    ? (sort.value === "Title A–Z" ? new Date(time).toLocaleDateString() : clock.format(time)) : "");
  row.append(logo(item.provider), copy, node("span", "provider", label), when, icon("right"));
  return row;
}

function empty(symbol, title, help, ...actions) {
  const box = node("div", "empty");
  const buttons = node("div", "empty-actions");
  buttons.append(...actions);
  box.append(icon(symbol), node("h2", "", title), node("p", "", help), buttons);
  results.append(box);
}
function historyRows() {
  results.append(node("p", "hint", "The last 50 transfers in this browser tab."));
  for (const entry of recent) {
    const article = node("article", "activity");
    const route = node("div", "route", providerName(entry.from));
    route.append(icon("arrow"), providerName(entry.to));
    article.append(route, node("strong", "", entry.title || "Untitled session"),
      node("span", "", entry.location), node("time", "", new Date(entry.date).toLocaleString()));
    results.append(article);
  }
  if (!recent.length) empty("history", "No transfers yet", "Your completed transfers will appear here.",
    button("View sessions", "action", () => choose("")));
}

function render() {
  if (!data) return;
  const q = search.value.trim();
  const title = showingHistory ? "History" : source ? providerName(source) : "Sessions";
  $("heading").textContent = title;
  $("heading").tabIndex = -1;
  document.title = title + " · harness-bridge";
  $("filters").hidden = $("pager").hidden = showingHistory;
  results.setAttribute("aria-label", title);
  results.replaceChildren();
  results.scrollTop = 0;
  if (showingHistory) return historyRows();
  $("clear").hidden = !search.value;
  project.previousElementSibling.textContent = project.value ? folderName(project.value.slice(1)) : "All projects";
  project.title = project.selectedOptions[0]?.text || "";
  sort.previousElementSibling.textContent = sort.value;
  const ids = filtered(source, project.value ? project.value.slice(1) : undefined, q, sort.value);
  page = Math.min(page, Math.max(0, Math.ceil(ids.length / pageSize) - 1));
  const start = page * pageSize, end = Math.min(start + pageSize, ids.length);
  const count = ids.length.toLocaleString() + (ids.length === 1 ? " session" : " sessions");
  $("count").textContent = ids.length > pageSize ? (start + 1) + "–" + end + " of " + count : count;
  $("previous").hidden = $("next").hidden = ids.length <= pageSize;
  $("previous").disabled = !page;
  $("next").disabled = end === ids.length;
  const status = data.catalog.providers.find(p => p.info.name === source);
  if (status?.problem) results.append(node("p", "problem", status.problem));
  if (!ids.length) {
    if (q || project.value) {
      empty("search", "No matching sessions", "Try another search or choose a different project.",
        button("Clear filters", "action", () => choose(source)));
    } else if (status?.info.export_required) {
      empty("globe", "Open a web chat export", "Choose the data export saved on this computer.",
        button("Open export", "action", () => open("webExport")));
    } else {
      empty("library", "No sessions found", "Check where your tools save sessions, or open a downloaded chat export.",
        button("Source locations", "action", () => open("settings")),
        button("Web chat export", "secondary", () => open("webExport")));
    }
    return;
  }
  let group;
  for (const id of ids.slice(start, end)) {
    const session = data.catalog.sessions[id];
    const time = session.updated_ms ?? session.created_ms;
    const heading = dateGroup(time);
    if (group !== heading && sort.value !== "Title A–Z") {
      results.append(node("h2", "date-label", heading));
      group = heading;
    }
    results.append(sessionRow(session, time));
  }
}

async function refresh(reportToFlow = true) {
  if (loading) return;
  loading = true;
  $("notice").hidden = true;
  $("refresh").disabled = true;
  results.setAttribute("aria-busy", "true");
  try {
    const response = await api("/api/catalog");
    index(JSON.stringify(response));
    data = response;
    if (source && !data.catalog.providers.some(p => p.info.name === source)) source = "";
    renderNav();
    fillProjects();
    render();
  } catch (e) {
    if (!data) results.replaceChildren();
    $("notice").textContent = e.message || String(e);
    $("notice").hidden = false;
    if (reportToFlow) throw e;
  } finally {
    results.setAttribute("aria-busy", "false");
    $("refresh").disabled = loading = false;
    main.inert = !!modal;
    for (const el of [search, project, sort, $("settings"), $("import"), $("web")]) el.disabled = !data;
  }
}

$("library").onclick = () => choose("");
$("history").onclick = () => choose("", true);
$("settings").onclick = () => open("settings");
$("import").onclick = () => open("importFile");
$("web").onclick = () => open("webExport");
$("refresh").onclick = () => { if (!busy() && !loading) { close(); refresh(false); } };
$("menu").onclick = () => {
  drawer = true;
  resize();
  animate(nav, -40);
};
$("close-nav").onclick = closeNav;
function dismiss() {
  if (drawer) closeNav();
  else if (!busy()) close();
}
$("scrim").onclick = dismiss;
search.oninput = project.onchange = sort.onchange = () => { page = 0; render(); };
$("clear").onclick = () => { search.value = ""; search.oninput(); search.focus(); };
function turnPage(by) {
  page += by;
  render();
  results.focus();
}
$("previous").onclick = () => turnPage(-1);
$("next").onclick = () => turnPage(1);
document.addEventListener("keydown", event => {
  if (event.defaultPrevented || event.isComposing || event.ctrlKey || event.metaKey || event.altKey) return;
  if (event.key === "Escape" && !(event.target === search && search.value)) dismiss();
  if (event.key === "/" && !modal && !showingHistory && !event.target.closest("input,select,textarea,[contenteditable]")) {
    event.preventDefault();
    search.focus();
  }
  if (modal && event.key === "Tab") {
    const stops = [...modal.querySelectorAll("a[href],button,input,select,textarea,summary,[tabindex]")]
      .filter(el => el.tabIndex >= 0 && !el.matches(":disabled") && el.getClientRects().length);
    const n = stops.indexOf(document.activeElement);
    if (n < 0 || n === (event.shiftKey ? 0 : stops.length - 1)) {
      event.preventDefault();
      stops.at(event.shiftKey ? -1 : 0)?.focus();
    }
  }
});

try {
  await init();
  resize();
  new ResizeObserver(resize).observe(work);
  await refresh(false);
} catch (e) {
  results.textContent = "Could not load the session library. Reload this page with harness-bridge running.";
  console.error(e);
}
