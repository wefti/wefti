const SITE = new URL(".", import.meta.url);
const NAV_LINKS = 'nav:is([aria-label="Primary"], [aria-label="Footer"], [aria-label="Guides and feeds"]) a[href]';
const HEADINGS = "h1, h2, h3, h4, h5, h6";
const REGIONS = 'section[id], article[id], [role="tabpanel"][id]';
const SEARCH_ICON = '<span class="finder-icon" aria-hidden="true"></span>';

function words(text) {
  return text.toLowerCase().replace(/[^\p{L}\p{N}+]+/gu, " ").trim();
}

function labelOf(element) {
  return (element.getAttribute("aria-label") || element.textContent).replace(/\s+/g, " ").trim();
}

function headingId(heading, label) {
  if (heading.id) return heading.id;
  const region = heading.closest(REGIONS);
  if (region?.querySelector(HEADINGS) === heading) return region.id;

  const base = `section-${words(label).replace(/ /g, "-") || "heading"}`;
  let id = base;
  for (let suffix = 2; heading.ownerDocument.getElementById(id); suffix += 1) {
    id = `${base}-${suffix}`;
  }
  heading.id = id;
  return id;
}

function readEntries(doc) {
  const entries = new Map();
  const add = (url, label, section = false) => {
    if (!label || entries.has(url.href)) return;
    const title = words(label);
    const path = section ? url.hash : url.pathname.slice(SITE.pathname.length);
    entries.set(url.href, { href: url.href, label, section, title, text: `${title} ${words(path)}` });
  };

  for (const link of doc.querySelectorAll(NAV_LINKS)) {
    const siteHref = link.dataset.siteHref;
    const url = new URL(siteHref ?? link.href, SITE);
    if (url.protocol === SITE.protocol && url.origin === SITE.origin && url.pathname.startsWith(SITE.pathname)) {
      add(url, labelOf(link));
    }
  }

  const main = doc.querySelector("main");
  if (!main) return [...entries.values()];

  const addSection = (id, label) => {
    const url = new URL(doc.URL);
    url.hash = encodeURIComponent(id);
    add(url, label, true);
  };

  const panels = new Set();
  for (const tab of main.querySelectorAll("[data-tabset] [data-tab]")) {
    const panel = doc.getElementById(tab.getAttribute("aria-controls"));
    if (!panel) continue;
    panels.add(panel);
    addSection(panel.id, labelOf(tab));
  }
  for (const heading of main.querySelectorAll(HEADINGS)) {
    const label = labelOf(heading);
    if (!label || heading.closest('[aria-hidden="true"]')) continue;
    const hidden = heading.closest("[hidden]");
    if (!hidden || panels.has(hidden)) addSection(headingId(heading, label), label);
  }

  const anchors = new Map();
  for (const anchor of main.querySelectorAll(`a[id], a[name], ${REGIONS}`)) {
    if (anchor.querySelector(HEADINGS) || anchor.closest('[hidden], [aria-hidden="true"]')) continue;
    const id = anchor.id || anchor.name;
    const label = anchor.matches("a[href]") ? labelOf(anchor) : "";
    if (id) anchors.set(id, label || words(id));
  }
  for (const link of main.querySelectorAll('a[href^="#"]')) {
    const hash = link.hash.slice(1);
    if (!hash) continue;
    let id;
    try {
      id = decodeURIComponent(hash);
    } catch {
      continue;
    }
    const target = doc.getElementById(id);
    if (main.contains(target) && !target.closest('[hidden], [aria-hidden="true"]')) {
      anchors.set(id, labelOf(link));
    }
  }
  for (const [id, label] of anchors) addSection(id, label);
  return [...entries.values()];
}

function matches(entries, value) {
  const query = words(value);
  if (!query) return entries;

  const terms = query.split(" ");
  const ranked = [[], [], [], []];
  for (const entry of entries) {
    if (!terms.every((term) => entry.text.includes(term))) continue;
    if (entry.title === query) ranked[0].push(entry);
    else if (entry.title.startsWith(query)) ranked[1].push(entry);
    else if (terms.every((term) => entry.title.includes(term))) ranked[2].push(entry);
    else ranked[3].push(entry);
  }
  return ranked.flat();
}

export function initFinder(doc) {
  const trigger = doc.getElementById("open-finder");
  if (!trigger || doc.getElementById("site-finder") || !doc.body) return;

  const dialog = doc.createElement("dialog");
  if (typeof dialog.showModal !== "function") return;

  let entries;
  dialog.id = "site-finder";
  dialog.className = "finder";
  dialog.setAttribute("aria-label", "Search pages");
  dialog.innerHTML = `
    <div class="finder-field">
      ${SEARCH_ICON}
      <input type="search" aria-label="Search pages and sections" placeholder="Search pages and sections" autocomplete="off" enterkeyhint="go" autofocus>
      <button type="button" class="finder-close">Close</button>
    </div>
    <ul class="finder-results" role="list" aria-label="Search results"></ul>
    <p class="finder-status" role="status"></p>
    <div class="finder-keys" aria-hidden="true">
      <span><kbd>↑</kbd> <kbd>↓</kbd> Select</span>
      <span><kbd>↵</kbd> Open</span>
      <span><kbd>Esc</kbd> Close</span>
    </div>`;
  doc.body.append(dialog);

  const input = dialog.querySelector("input");
  const close = dialog.querySelector("button");
  const results = dialog.querySelector("ul");
  const status = dialog.querySelector("[role=status]");
  let links = [];

  function render() {
    const found = matches(entries, input.value);
    links = found.map((entry) => {
      const link = doc.createElement("a");
      link.href = entry.href;
      link.textContent = entry.label;
      if (entry.section) {
        const context = doc.createElement("span");
        context.textContent = "On this page";
        link.append(context);
      }
      return link;
    });
    const rows = links.map((link) => {
      const row = doc.createElement("li");
      row.append(link);
      return row;
    });
    results.replaceChildren(...rows);
    results.scrollTop = 0;
    results.hidden = !found.length;
    status.classList.toggle("visually-hidden", found.length > 0);
    status.textContent = found.length ? `${found.length} ${found.length === 1 ? "result" : "results"}` : "No results";
  }

  const viewport = doc.defaultView?.visualViewport;
  function fitViewport() {
    dialog.style.setProperty("--finder-height", `${viewport.height}px`);
  }
  viewport?.addEventListener("resize", () => { if (dialog.open) fitViewport(); });

  function open() {
    if (dialog.open) return;
    if (doc.activeElement === doc.body || doc.getElementById("menu-toggle")?.getAttribute("aria-expanded") === "true") {
      trigger.focus({ preventScroll: true });
    }
    entries = readEntries(doc);
    input.value = "";
    render();
    if (viewport) fitViewport();
    dialog.showModal();
  }

  const navigator = doc.defaultView?.navigator;
  const apple = /mac|iphone|ipad/i.test(navigator?.userAgentData?.platform || navigator?.platform || "");
  trigger.innerHTML = `${SEARCH_ICON}<kbd class="finder-shortcut" aria-hidden="true">${apple ? "⌘K" : "Ctrl K"}</kbd>`;
  trigger.setAttribute("aria-haspopup", "dialog");
  trigger.setAttribute("aria-keyshortcuts", "Control+K Meta+K");
  trigger.addEventListener("click", () => {
    trigger.focus({ preventScroll: true });
    open();
  });
  trigger.hidden = false;

  doc.addEventListener("keydown", (event) => {
    if (event.defaultPrevented || event.isComposing || event.altKey || event.shiftKey) return;
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
      event.preventDefault();
      open();
    }
  });

  input.addEventListener("input", render);
  close.addEventListener("click", () => dialog.close());
  results.addEventListener("click", (event) => {
    if (event.target.closest("a") && !event.metaKey && !event.ctrlKey && !event.shiftKey && !event.altKey) dialog.close();
  });

  let pressedBackdrop = false;
  dialog.addEventListener("pointerdown", (event) => { pressedBackdrop = event.target === dialog; });
  dialog.addEventListener("click", (event) => {
    if (event.target === dialog && pressedBackdrop) dialog.close();
  });

  dialog.addEventListener("keydown", (event) => {
    if (event.isComposing || event.altKey || event.ctrlKey || event.metaKey) return;
    if (event.key === "Escape") {
      event.preventDefault();
      dialog.close();
      return;
    }
    const active = doc.activeElement;
    if (event.key === "Tab") {
      const last = links.at(-1) || close;
      if (event.shiftKey && active === input) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && active === last) {
        event.preventDefault();
        input.focus();
      }
      return;
    }

    const index = links.indexOf(active);
    if (active !== input && index < 0) return;
    if (event.key === "Enter" && active === input) {
      event.preventDefault();
      links[0]?.click();
    } else if (links.length && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
      event.preventDefault();
      const step = event.key === "ArrowDown" ? 1 : -1;
      const next = active === input && step === -1 ? links.length - 1 : index + step;
      (links[next] || input).focus();
    }
  });
}
