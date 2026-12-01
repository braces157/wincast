// Interactive 6-scene WinCast feature showcase for #features
(function featureShowcase() {
  const section = document.getElementById("features");
  const stepsWrap = document.getElementById("features-steps");
  const railFill = document.getElementById("steps-rail-fill");
  const shell = document.getElementById("feature-showcase");
  const viewport = document.getElementById("showcase-viewport");
  const hud = document.getElementById("showcase-hud");
  if (!section || !stepsWrap || !shell || !viewport || !hud) return;

  const reduceMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const svg = (key, cls = "") => (window.WCIcons ? window.WCIcons.svg(key, cls) : "");
  const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);

  const SCENE_META = {
    launch: { idx: "01", keys: ["Alt", "Space", "Ctrl+K"], hint: "Click Actions or any command", aura: "rgba(96, 205, 255, 0.18)" },
    files: { idx: "02", keys: ["f", "app.slint"], hint: "Click any file or cycle filter", aura: "rgba(56, 189, 248, 0.18)" },
    clip: { idx: "03", keys: ["Ctrl", "Shift", "V"], hint: "Filter by type or inspect any clip", aura: "rgba(167, 139, 250, 0.16)" },
    snap: { idx: "04", keys: ["Ctrl", "Alt", "←"], hint: "Hover or click a snap layout", aura: "rgba(52, 211, 153, 0.16)" },
    calc: { idx: "05", keys: ["100 usd in vnd", "↵"], hint: "Click an expression to inspect", aura: "rgba(251, 191, 36, 0.16)" },
    ai: { idx: "06", keys: ["Tab", "Ask AI"], hint: "Click Copy or Paste to Active App", aura: "rgba(96, 205, 255, 0.18)" },
  };

  // --- Scene Data ---
  const LAUNCH_ROWS = [
    {
      name: "Visual Studio Code",
      sub: "Code Editor",
      icon: "app-vscode",
      type: "Application",
      app: true,
      stats: [{ v: "38×", l: "Launched" }, { v: "12m ago", l: "Last opened" }, { v: "—", l: "Hotkey" }],
      meta: [{ k: "Location", v: "Programs\\VS Code" }, { k: "Kind", v: "Executable" }],
    },
    {
      name: "Windows Terminal",
      sub: "PowerShell 7",
      icon: "app-terminal",
      type: "Application",
      app: true,
      stats: [{ v: "29×", l: "Launched" }, { v: "4m ago", l: "Last opened" }, { v: "Ctrl+`", l: "Hotkey" }],
      meta: [{ k: "Location", v: "WindowsApps\\Terminal" }, { k: "Kind", v: "Executable" }],
    },
    {
      name: "Figma",
      sub: "Design Tool",
      icon: "app-figma",
      type: "Application",
      app: true,
      stats: [{ v: "16×", l: "Launched" }, { v: "1h ago", l: "Last opened" }, { v: "—", l: "Hotkey" }],
      meta: [{ k: "Location", v: "Local\\Figma" }, { k: "Kind", v: "Executable" }],
    },
    {
      name: "Search Files",
      sub: "",
      icon: "craft-files",
      type: "Command",
      alias: "f",
      fav: true,
      crafted: true,
      stats: [{ v: "142k", l: "Indexed" }, { v: "NTFS", l: "Engine" }, { v: "Ready", l: "Status" }],
      meta: [{ k: "Prefix", v: "f <query>" }, { k: "Scope", v: "Local drives" }],
    },
    {
      name: "Clipboard History",
      sub: "",
      icon: "craft-clipboard",
      type: "Command",
      fav: true,
      crafted: true,
      stats: [{ v: "48", l: "Saved" }, { v: "3", l: "Pinned" }, { v: "500", l: "Limit" }],
      meta: [{ k: "Shortcut", v: "Ctrl+Shift+V" }, { k: "Storage", v: "Local SQLite" }],
    },
  ];

  const ACTION_ITEMS = [
    { label: "Open Application", key: "Enter" },
    { label: "Run as Administrator", key: "Ctrl+Shift+↵" },
    { label: "Reveal in File Explorer", key: "Ctrl+E" },
    { label: "Copy Path", key: "Ctrl+Shift+C" },
    { label: "Remove from Favorites", key: "Del", destructive: true },
  ];

  const FILE_ITEMS = [
    {
      name: "app.slint",
      path: "D:\\wincast\\ui",
      ext: "SLINT",
      icon: "file-rs",
      size: "14.2 KB",
      mod: "2 mins ago",
      kind: "Code",
      preview: `<span class="ck">import</span> { Theme, UiResultItem } <span class="ck">from</span> <span class="cs">"theme.slint"</span>;
<span class="ck">import</span> { FavoritesDock } <span class="ck">from</span> <span class="cs">"components/favorites_dock.slint"</span>;
<span class="ck">import</span> { ResultList } <span class="ck">from</span> <span class="cs">"components/result_list.slint"</span>;
<span class="ck">import</span> { PreviewPane } <span class="ck">from</span> <span class="cs">"components/preview_pane.slint"</span>;

<span class="ck">export component</span> <span class="ct">AppWindow</span> <span class="ck">inherits</span> Window {
    in property &lt;length&gt; window_width: <span class="cn">920px</span>;
    in property &lt;length&gt; window_height: <span class="cn">580px</span>;
}`,
    },
    {
      name: "icons.rs",
      path: "D:\\wincast\\src\\platform",
      ext: "RS",
      icon: "file-rs",
      size: "16.4 KB",
      mod: "8 mins ago",
      kind: "Code",
      preview: `<span class="ck">const</span> ICON_SIZE_PX: <span class="ct">i32</span> = <span class="cn">128</span>;

<span class="ck">pub fn</span> <span class="ct">downsample_rgba_box</span>(icon: &amp;RgbaIcon, max_dim: <span class="ct">u32</span>) -&gt; RgbaIcon {
    <span class="cm">// Premultiplied-alpha area average for crisp HiDPI rows</span>
    ...
}`,
    },
    {
      name: "Project Notes.md",
      path: "D:\\Documents\\Work",
      ext: "MD",
      icon: "file-md",
      size: "4.1 KB",
      mod: "Today, 11:40 AM",
      kind: "Docs",
      preview: `<span class="ct"># Wincast Release Notes</span>

- 920x580 default split canvas with live Inspector
- 128px native Win32 shell icons + box downsampler
- 85ms gliding selection pill with zero idle CPU
- Sub-millisecond NTFS USN journal file search`,
    },
    {
      name: "Budget 2026.xlsx",
      path: "D:\\Documents\\Finance",
      ext: "XLSX",
      icon: "file-xlsx",
      size: "92.4 KB",
      mod: "Yesterday",
      kind: "Docs",
      preview: `<span class="cm">Sheet: Q4 Forecast (4 tabs)</span>

Category          Planned      Actual
─────────────────────────────────────
Infrastructure    $1,240       $1,180
Design Tools        $420         $420
Code Signing        $299         $299
<span class="ct">Total             $1,959       $1,899</span>`,
    },
    {
      name: "Q4 Architecture.pdf",
      path: "D:\\Documents\\Specs",
      ext: "PDF",
      icon: "file-pdf",
      size: "1.8 MB",
      mod: "Nov 28, 2026",
      kind: "Docs",
      preview: `<span class="ct">WinCast Native Architecture</span>
<span class="cm">Pages: 12 · PDF 1.7 · 1.8 MB</span>

1. Direct Win32 Global Hotkey Hook
2. Memory-Mapped NTFS USN Journal
3. Out-of-Process Extension Host IPC
4. Native DWM Mica &amp; Acrylic Compositor`,
    },
  ];

  const CLIP_ITEMS = [
    {
      title: "#60CDFF",
      meta: "Color · 1m ago",
      cat: "Colors",
      eyebrow: "Color Swatch",
      type: "color",
      swatch: "#60CDFF",
      chars: "7",
      body: { hex: "#60CDFF", rgb: "96, 205, 255", hsl: "199°, 100%, 69%" },
    },
    {
      title: "cargo build --release --locked",
      meta: "Code · 14m ago",
      cat: "Text",
      eyebrow: "Code Snippet",
      type: "code",
      icon: "craft-clipboard",
      chars: "30",
      code: `<span class="cm"># Reproducible native release build</span>
<span class="ct">cargo</span> build --release --locked
<span class="cm"># Output: target/release/wincast.exe (12.8 MB)</span>`,
    },
    {
      title: "https://github.com/wincast/wincast",
      meta: "Link · 22m ago",
      cat: "Links",
      eyebrow: "Copied Link",
      type: "link",
      icon: "craft-quicklinks",
      chars: "34",
      url: "https://github.com/wincast/wincast",
      domain: "github.com",
      desc: "Native keyboard-first launcher for Windows 10 and 11 built with Rust and Slint.",
    },
    {
      title: "desktop-capture-1440.png",
      meta: "Image · 38m ago",
      cat: "Images",
      eyebrow: "Clipboard Image",
      type: "image",
      chars: "1440 × 900 · PNG",
    },
    {
      title: "Shipped v0.2.0 — 920x580 split canvas",
      meta: "Text · 1h ago",
      cat: "Text",
      eyebrow: "Clipboard Text",
      type: "text",
      icon: "craft-clipboard",
      chars: "118",
      text: "Shipped native Rust build with 128px shell icons, gliding selection pills, and live NTFS drive indexing across all local folders.",
    },
  ];

  const SNAP_LAYOUTS = [
    { id: "left", name: "Snap Left Half", key: "Ctrl+Alt+←", icon: "cmd-snap-left" },
    { id: "right", name: "Snap Right Half", key: "Ctrl+Alt+→", icon: "cmd-snap-right" },
    { id: "center", name: "Center Window", key: "Ctrl+Alt+C", icon: "cmd-snap-center" },
    { id: "max", name: "Maximize Window", key: "Ctrl+Alt+↑", icon: "cmd-snap-max" },
  ];

  const CALC_PRESETS = [
    {
      expr: "100 usd in vnd",
      ans: "2,541,000 VND",
      kind: "Currency",
      eyebrow: "Currency",
      meta: [
        { k: "USD", v: "100.00" },
        { k: "EUR", v: "92.00" },
        { k: "GBP", v: "79.00" },
        { k: "JPY", v: "15,420" },
        { k: "Source", v: "Cached FX rates" },
      ],
    },
    {
      expr: "1920/16*9",
      ans: "1,080",
      kind: "Expression",
      eyebrow: "Calculator",
      meta: [
        { k: "Hex", v: "0x438" },
        { k: "Binary", v: "10000111000" },
        { k: "Scientific", v: "1.080e+3" },
        { k: "Rounded", v: "1,080" },
      ],
    },
    {
      expr: "48px in rem",
      ans: "3 rem",
      kind: "Unit",
      eyebrow: "Unit Conversion",
      meta: [
        { k: "Base", v: "16px root" },
        { k: "Pixels", v: "48 px" },
        { k: "Points", v: "36 pt" },
      ],
    },
    {
      expr: "2^16 - 1",
      ans: "65,535",
      kind: "Expression",
      eyebrow: "Calculator",
      meta: [
        { k: "Hex", v: "0xFFFF" },
        { k: "Binary", v: "1111111111111111" },
        { k: "Scientific", v: "6.554e+4" },
      ],
    },
  ];

  const AI_TOKENS = [
    "In Rust, passing a ", "`String`", " by value moves ownership into the function, so the original binding cannot be used afterward. ",
    "Borrow it as ", "`&str`", " instead so the caller keeps ownership:"
  ];

  let currentScene = "launch";
  let sectionInView = false;
  let timers = [];

  function clearTimers() {
    for (const id of timers) clearTimeout(id);
    timers = [];
  }
  function later(fn, ms) {
    const id = setTimeout(fn, ms);
    timers.push(id);
    return id;
  }

  function typeInto(el, text, speed = 38, onStep, onDone) {
    if (!el) return;
    if (reduceMotion) {
      el.textContent = text;
      if (onStep) onStep(text);
      if (onDone) onDone();
      return;
    }
    el.textContent = "";
    let i = 0;
    const step = () => {
      i++;
      const slice = text.slice(0, i);
      el.textContent = slice;
      if (onStep) onStep(slice);
      if (i < text.length) later(step, speed);
      else if (onDone) onDone();
    };
    later(step, 110);
  }

  function showToast(root, text) {
    const brand = root.querySelector(".sc-brand-grp");
    const toast = root.querySelector(".sc-toast");
    const txt = root.querySelector(".sc-toast-txt");
    if (!brand || !toast || !txt) return;
    txt.textContent = text;
    brand.hidden = true;
    toast.hidden = false;
    later(() => {
      toast.hidden = true;
      brand.hidden = false;
    }, 1800);
  }

  function renderHud(sceneKey, litIndex = -1) {
    const meta = SCENE_META[sceneKey];
    shell.style.setProperty("--aura", meta.aura);
    shell.dataset.activeScene = sceneKey;
    const keysHtml = meta.keys
      .map((k, idx) => `<kbd class="hud-key${idx === litIndex ? " lit" : ""}">${esc(k)}</kbd>`)
      .join('<span class="hud-plus">+</span>');
    hud.innerHTML = `
      <div class="hud-keys">${keysHtml}</div>
      <div class="hud-right"><span class="hud-hint">${esc(meta.hint)}</span><span class="hud-count">${meta.idx} / 06</span></div>`;
  }

  function flashHudKey(idx) {
    const keys = hud.querySelectorAll(".hud-key");
    keys.forEach((el, i) => el.classList.toggle("lit", i === idx));
  }

  // --- Scene 1: Split-Pane Launch + Upgraded Ctrl+K Action Panel ---
  function mountLaunch() {
    let selected = 0;

    viewport.innerHTML = `
      <div class="launcher sc-launcher sc-enter">
        <div class="l-search">
          <span class="l-search-ic">${svg("ui-search")}</span>
          <span class="sc-query"><span class="sc-typed"></span><span class="sc-caret"></span></span>
          <span class="l-quick-ai"><span class="l-quick-ai-ic">${svg("craft-ai")}</span><span>Ask AI</span><kbd class="l-kcap l-kcap-ic">${svg("cmd-tab")}</kbd></span>
        </div>
        <div class="sc-split sc-body-rel">
          <div class="sc-split-list">
            <div class="l-section">Applications &amp; Favorites</div>
            <ul class="l-list" id="sc-launch-list"></ul>
          </div>
          <div class="sc-split-preview" id="sc-launch-inspector"></div>

          <div class="sc-scrim" id="sc-ap-scrim" aria-hidden="true"></div>
          <div class="sc-action-panel" id="sc-action-panel" aria-label="Actions menu">
            <div class="sc-ap-head" id="sc-ap-head"></div>
            <ul class="sc-ap-list">
              ${ACTION_ITEMS.map(
                (a, i) => `${a.destructive ? '<li class="sc-ap-div" aria-hidden="true"></li>' : ""}<li class="sc-ap-item${i === 0 ? " active" : ""}${a.destructive ? " destructive" : ""}" data-act="${i}">
                  <span>${esc(a.label)}</span>
                  ${a.key === "Enter" ? `<kbd class="l-kcap l-kcap-ic">${svg("cmd-enter")}</kbd>` : `<kbd class="l-kcap">${esc(a.key)}</kbd>`}
                </li>`
              ).join("")}
            </ul>
            <div class="sc-ap-filter">${svg("ui-search")}<span>Search actions…</span></div>
          </div>
        </div>
        <div class="l-foot">
          <div class="l-foot-left">
            <div class="l-brand-group sc-brand-grp">
              <img src="assets/favicon.svg" alt="" width="16" height="16">
              <span class="l-status">Wincast</span>
              <span class="sep"></span>
              <span class="l-gear">${svg("cmd-settings")}</span>
            </div>
            <div class="l-toast sc-toast" hidden><span class="l-toast-chk">✓</span><span class="l-toast-txt sc-toast-txt"></span></div>
          </div>
          <div class="l-foot-right">
            <span class="sp"><span id="sc-launch-primary">Open Application</span><kbd class="l-kcap l-kcap-ic">${svg("cmd-enter")}</kbd></span>
            <span class="sep"></span>
            <button type="button" class="sc-foot-btn" id="sc-ap-toggle">Actions <kbd class="l-kcap">Ctrl+K</kbd></button>
          </div>
        </div>
      </div>`;

    const listEl = viewport.querySelector("#sc-launch-list");
    const inspEl = viewport.querySelector("#sc-launch-inspector");
    const apHead = viewport.querySelector("#sc-ap-head");
    const panel = viewport.querySelector("#sc-action-panel");
    const scrim = viewport.querySelector("#sc-ap-scrim");
    const toggleBtn = viewport.querySelector("#sc-ap-toggle");
    const primaryLbl = viewport.querySelector("#sc-launch-primary");
    const typed = viewport.querySelector(".sc-typed");

    function renderLaunch() {
      listEl.innerHTML = LAUNCH_ROWS.map((r, i) => {
        const cls = r.crafted ? "l-icon l-icon-craft" : "l-icon l-icon-app";
        return `<li class="l-item${i === selected ? " active" : ""}" data-row="${i}">
          <span class="${cls}">${svg(r.icon)}</span>
          <span class="l-name">${esc(r.name)}</span>
          ${r.alias ? `<kbd class="l-alias">${esc(r.alias)}</kbd>` : ""}
          ${r.fav ? `<span class="l-fav">★</span>` : ""}
          <span class="l-type">${r.type}</span>
        </li>`;
      }).join("");

      const cur = LAUNCH_ROWS[selected];
      primaryLbl.textContent = cur.app ? "Open Application" : cur.name;
      apHead.innerHTML = `
        <span class="${cur.crafted ? "l-icon l-icon-craft" : "l-icon l-icon-app"}">${svg(cur.icon)}</span>
        <div class="sc-ap-head-txt">
          <strong>${esc(cur.name)}</strong>
          <span>${esc(cur.sub || cur.type)}</span>
        </div>`;

      inspEl.innerHTML = `
        <div class="li-head"><span class="li-eyebrow">${esc(cur.type)}</span></div>
        <div class="li-body">
          <div class="li-hero">
            <span class="li-hero-ic">${svg(cur.icon)}</span>
            <div class="li-hero-txt">
              <strong>${esc(cur.name)}</strong>
              <span>${esc(cur.app ? "Windows Application" : "Built-in Wincast tool")}</span>
            </div>
          </div>
          <div class="li-stats">
            ${cur.stats.map((s) => `<div class="li-stat"><strong>${esc(s.v)}</strong><span>${esc(s.l)}</span></div>`).join("")}
          </div>
          <div class="li-details">
            <div class="li-sec-lbl">Details</div>
            ${cur.meta.map((m) => `<div class="li-meta-row"><span>${esc(m.k)}</span><code>${esc(m.v)}</code></div>`).join("")}
          </div>
          <div class="li-actions">
            <div class="li-sec-lbl">Quick actions</div>
            <button type="button" class="li-act-row" data-quick-open="true"><span>${cur.app ? "Open Application" : "Run Command"}</span><i>→</i></button>
          </div>
        </div>`;

      inspEl.querySelector("[data-quick-open]")?.addEventListener("click", () => {
        showToast(viewport, `Opened ${cur.name}`);
      });
    }

    const setPanel = (open) => {
      panel.classList.toggle("open", open);
      scrim.classList.toggle("open", open);
      toggleBtn.classList.toggle("active", open);
      flashHudKey(open ? 2 : 0);
    };

    toggleBtn.addEventListener("click", () => setPanel(!panel.classList.contains("open")));
    scrim.addEventListener("click", () => setPanel(false));

    viewport.querySelectorAll(".sc-ap-item").forEach((el) => {
      el.addEventListener("click", () => {
        const label = ACTION_ITEMS[Number(el.dataset.act)].label;
        setPanel(false);
        showToast(viewport, `${label}: ${LAUNCH_ROWS[selected].name}`);
      });
    });

    listEl.addEventListener("click", (e) => {
      const row = e.target.closest("[data-row]");
      if (!row) return;
      selected = Number(row.dataset.row);
      renderLaunch();
    });

    renderLaunch();
    typeInto(typed, "Visual Studio", 34, null, () => {
      flashHudKey(2);
      later(() => {
        if (currentScene === "launch") setPanel(true);
      }, 650);
    });
  }

  // --- Scene 2: Split-Pane File Search with Neutral Mode Chip & File Inspector ---
  function mountFiles() {
    let selected = 0;
    let filterMode = "All";
    const filters = ["All", "Code", "Docs"];

    viewport.innerHTML = `
      <div class="launcher sc-launcher sc-enter">
        <div class="l-search">
          <span class="sc-back-btn">${svg("ui-chevron-left")}</span>
          <span class="sc-mode-chip"><span class="sc-mode-ic">${svg("craft-files")}</span>Files</span>
          <span class="sc-query"><span class="sc-typed"></span><span class="sc-caret"></span></span>
          <span class="sc-latency">0.6 ms · NTFS</span>
          <button type="button" class="sc-filter-pill" id="sc-file-filter"><span id="sc-filter-lbl">All</span>${svg("ui-chevron-down")}</button>
        </div>
        <div class="sc-split">
          <div class="sc-split-list">
            <div class="l-section">Files</div>
            <ul class="l-list" id="sc-file-list"></ul>
          </div>
          <div class="sc-split-preview" id="sc-file-preview"></div>
        </div>
        <div class="l-foot">
          <div class="l-foot-left">
            <div class="l-brand-group sc-brand-grp">
              <img src="assets/favicon.svg" alt="" width="16" height="16">
              <span class="l-status">Files</span>
              <span class="sep"></span>
              <span class="l-gear">${svg("cmd-settings")}</span>
            </div>
            <div class="l-toast sc-toast" hidden><span class="l-toast-chk">✓</span><span class="l-toast-txt sc-toast-txt"></span></div>
          </div>
          <div class="l-foot-right">
            <span class="sp"><span>Open</span><kbd class="l-kcap l-kcap-ic">${svg("cmd-enter")}</kbd></span>
            <span class="sep"></span>
            <span class="sp-actions muted">Actions <kbd class="l-kcap">Ctrl+K</kbd></span>
          </div>
        </div>
      </div>`;

    const listEl = viewport.querySelector("#sc-file-list");
    const prevEl = viewport.querySelector("#sc-file-preview");
    const filterBtn = viewport.querySelector("#sc-file-filter");
    const filterLbl = viewport.querySelector("#sc-filter-lbl");

    function visibleFiles() {
      return filterMode === "All" ? FILE_ITEMS : FILE_ITEMS.filter((f) => f.kind === filterMode);
    }

    function renderFiles() {
      const items = visibleFiles();
      selected = Math.min(selected, Math.max(items.length - 1, 0));
      listEl.innerHTML = items
        .map(
          (f, i) => `<li class="l-item sc-file-row${i === selected ? " active" : ""}" data-fi="${i}">
            <span class="l-icon l-icon-app">${svg(f.icon)}</span>
            <span class="sc-file-col">
              <span class="l-name">${esc(f.name)}</span>
              <span class="sc-file-path">${esc(f.path)}</span>
            </span>
            <span class="sc-ext-tag">${f.ext}</span>
          </li>`
        )
        .join("");

      const cur = items[selected];
      if (!cur) return;
      prevEl.innerHTML = `
        <div class="li-head">
          <span class="li-eyebrow">File Inspector</span>
          <button type="button" class="li-copy" id="sc-copy-file">Copy</button>
        </div>
        <div class="li-body sc-file-insp-body">
          <pre class="sc-code-box"><code>${cur.preview}</code></pre>
          <div class="li-details">
            <div class="li-sec-lbl">Details</div>
            <div class="li-meta-row"><span>Name</span><code>${esc(cur.name)}</code></div>
            <div class="li-meta-row"><span>Size</span><code>${esc(cur.size)}</code></div>
            <div class="li-meta-row"><span>Modified</span><code>${esc(cur.mod)}</code></div>
          </div>
        </div>`;

      prevEl.querySelector("#sc-copy-file").addEventListener("click", () => {
        showToast(viewport, `Copied ${cur.name}`);
      });
    }

    listEl.addEventListener("click", (e) => {
      const li = e.target.closest("[data-fi]");
      if (!li) return;
      selected = Number(li.dataset.fi);
      renderFiles();
    });

    filterBtn.addEventListener("click", () => {
      filterMode = filters[(filters.indexOf(filterMode) + 1) % filters.length];
      filterLbl.textContent = filterMode;
      selected = 0;
      renderFiles();
    });

    renderFiles();
    typeInto(viewport.querySelector(".sc-typed"), "app.slint", 42, null, () => flashHudKey(1));
  }

  // --- Scene 3: Split-Pane Clipboard History with Category Filter Pills ---
  function mountClip() {
    let selected = 0;
    let activeCat = "All";
    const cats = ["All", "Text", "Images", "Colors", "Links"];

    viewport.innerHTML = `
      <div class="launcher sc-launcher sc-enter">
        <div class="l-search">
          <span class="sc-back-btn">${svg("ui-chevron-left")}</span>
          <span class="sc-mode-chip"><span class="sc-mode-ic">${svg("craft-clipboard")}</span>Clipboard</span>
          <span class="sc-query"><span class="sc-typed"></span><span class="sc-caret"></span></span>
        </div>
        <div class="sc-split">
          <div class="sc-split-list sc-clip-col">
            <div class="sc-cat-strip" id="sc-clip-cats">
              ${cats.map((c) => `<button type="button" class="sc-cat-pill${c === "All" ? " active" : ""}" data-cat="${c}">${c}</button>`).join("")}
            </div>
            <ul class="l-list" id="sc-clip-list"></ul>
          </div>
          <div class="sc-split-preview" id="sc-clip-preview"></div>
        </div>
        <div class="l-foot">
          <div class="l-foot-left">
            <div class="l-brand-group sc-brand-grp">
              <img src="assets/favicon.svg" alt="" width="16" height="16">
              <span class="l-status">Clipboard</span>
              <span class="sep"></span>
              <span class="l-gear">${svg("cmd-settings")}</span>
            </div>
            <div class="l-toast sc-toast" hidden><span class="l-toast-chk">✓</span><span class="l-toast-txt sc-toast-txt"></span></div>
          </div>
          <div class="l-foot-right">
            <span class="sp"><span>Paste to Active App</span><kbd class="l-kcap l-kcap-ic">${svg("cmd-enter")}</kbd></span>
            <span class="sep"></span>
            <span class="sp-actions muted">Actions <kbd class="l-kcap">Ctrl+K</kbd></span>
          </div>
        </div>
      </div>`;

    const catWrap = viewport.querySelector("#sc-clip-cats");
    const listEl = viewport.querySelector("#sc-clip-list");
    const prevEl = viewport.querySelector("#sc-clip-preview");

    function visibleClips() {
      return activeCat === "All" ? CLIP_ITEMS : CLIP_ITEMS.filter((c) => c.cat === activeCat);
    }

    function renderClips() {
      const items = visibleClips();
      selected = Math.min(selected, Math.max(items.length - 1, 0));
      listEl.innerHTML = items.map((c, i) => {
        let thumb = `<span class="l-icon l-icon-craft">${svg(c.icon || "craft-clipboard")}</span>`;
        if (c.type === "color") thumb = `<span class="sc-swatch" style="background:${c.swatch}"></span>`;
        else if (c.type === "image") thumb = `<span class="sc-img-thumb"></span>`;
        return `<li class="l-item sc-file-row${i === selected ? " active" : ""}" data-ci="${i}">
          ${thumb}
          <span class="sc-file-col">
            <span class="l-name">${esc(c.title)}</span>
            <span class="sc-file-path">${esc(c.meta)}</span>
          </span>
        </li>`;
      }).join("");

      const cur = items[selected];
      if (!cur) return;

      let bodyHtml = "";
      if (cur.type === "color") {
        bodyHtml = `
          <div class="li-swatch-hero" style="background:${cur.swatch}"></div>
          <div class="li-details">
            <div class="li-sec-lbl">Details</div>
            <div class="li-meta-row"><span>HEX</span><code>${cur.body.hex}</code></div>
            <div class="li-meta-row"><span>RGB</span><code>${cur.body.rgb}</code></div>
            <div class="li-meta-row"><span>HSL</span><code>${cur.body.hsl}</code></div>
          </div>`;
      } else if (cur.type === "code") {
        bodyHtml = `
          <pre class="sc-code-box"><code>${cur.code}</code></pre>
          <div class="li-details">
            <div class="li-sec-lbl">Details</div>
            <div class="li-meta-row"><span>Characters</span><code>${cur.chars}</code></div>
            <div class="li-meta-row"><span>Info</span><code>${esc(cur.meta)}</code></div>
          </div>`;
      } else if (cur.type === "link") {
        bodyHtml = `
          <div class="sc-link-card">
            <div class="sc-link-head"><span class="sc-link-ic">${svg("app-github")}</span><strong>${esc(cur.domain)}</strong></div>
            <div class="sc-link-url">${esc(cur.url)}</div>
            <p class="sc-link-desc">${esc(cur.desc)}</p>
          </div>`;
      } else if (cur.type === "image") {
        bodyHtml = `
          <div class="sc-shot-card">
            <div class="sc-shot-mock"><div class="sc-shot-bar"></div><div class="sc-shot-glow"></div></div>
            <span class="sc-shot-cap">Screenshot · ${esc(cur.chars)}</span>
          </div>`;
      } else {
        bodyHtml = `<div class="sc-text-box">${esc(cur.text)}</div>`;
      }

      prevEl.innerHTML = `
        <div class="li-head">
          <span class="li-eyebrow">${esc(cur.eyebrow)}</span>
          <button type="button" class="li-copy" id="sc-paste-clip">Copy</button>
        </div>
        <div class="li-body">
          ${bodyHtml}
          <div class="li-actions">
            <div class="li-sec-lbl">Quick actions</div>
            <button type="button" class="li-act-row" id="sc-clip-act-paste"><span>Paste to Active App</span><i>→</i></button>
          </div>
        </div>`;

      prevEl.querySelector("#sc-paste-clip")?.addEventListener("click", () => showToast(viewport, `Copied ${cur.title}`));
      prevEl.querySelector("#sc-clip-act-paste")?.addEventListener("click", () => showToast(viewport, `Pasted ${cur.title}`));
    }

    catWrap.addEventListener("click", (e) => {
      const btn = e.target.closest("[data-cat]");
      if (!btn) return;
      activeCat = btn.dataset.cat;
      catWrap.querySelectorAll("[data-cat]").forEach((b) => b.classList.toggle("active", b === btn));
      selected = 0;
      renderClips();
    });

    listEl.addEventListener("click", (e) => {
      const li = e.target.closest("[data-ci]");
      if (!li) return;
      selected = Number(li.dataset.ci);
      renderClips();
    });

    renderClips();
    typeInto(viewport.querySelector(".sc-typed"), "Filter history…", 30, null, () => {
      flashHudKey(2);
    });
  }

  // --- Scene 4: Live Animated Window Snapping Desktop ---
  function mountSnap() {
    let activeIdx = 0;
    let manual = false;

    viewport.innerHTML = `
      <div class="sc-snap-desktop sc-enter" data-snap="left">
        <div class="sc-snap-bg" aria-hidden="true"></div>
        <div class="sc-snap-workspace">
          <div class="sc-snap-ghost" id="sc-snap-ghost" aria-hidden="true"></div>

          <div class="sc-mini-win sc-mini-vsc" id="sc-win-primary" aria-hidden="true">
            <div class="sc-mw-bar">
              <span class="sc-mw-ic">${svg("app-vscode")}</span>
              <span>result_list.slint — Visual Studio Code</span>
              <span class="sc-mw-dots"><i>–</i><i>□</i><i>×</i></span>
            </div>
            <div class="sc-mw-code">
              <div><em class="ck">pub fn</em> <em class="ct">snap_window</em>(hwnd, zone) {</div>
              <div>&nbsp;&nbsp;SetWindowPos(hwnd, zone.rect);</div>
              <div>}</div>
            </div>
          </div>

          <div class="sc-mini-win sc-mini-term" id="sc-win-secondary" aria-hidden="true">
            <div class="sc-mw-bar">
              <span class="sc-mw-ic">${svg("app-terminal")}</span>
              <span>PowerShell</span>
              <span class="sc-mw-dots"><i>–</i><i>□</i><i>×</i></span>
            </div>
            <div class="sc-mw-term">
              <div><span class="t-path">PS&gt;</span> cargo build --release</div>
              <div class="t-ok">Listening on Alt+Space</div>
            </div>
          </div>
        </div>

        <div class="sc-snap-dock">
          <div class="sc-snap-bar">
            <span class="sc-snap-search"><span class="sc-mode-ic">${svg("craft-window")}</span><span>Layouts</span></span>
            <div class="sc-snap-pills" id="sc-snap-pills">
              ${SNAP_LAYOUTS.map(
                (l, i) => `<button type="button" class="sc-snap-pill${i === 0 ? " active" : ""}" data-si="${i}">
                  <span class="sc-sp-ic">${svg(l.icon)}</span>
                  <span>${esc(l.name.replace("Snap ", "").replace(" Window", ""))}</span>
                </button>`
              ).join("")}
            </div>
          </div>
        </div>

        <div class="sc-snap-tb" aria-hidden="true">
          <span class="sc-stb">${svg("app-win11")}</span>
          <span class="sc-stb">${svg("app-explorer")}</span>
          <span class="sc-stb on">${svg("app-vscode")}</span>
          <span class="sc-stb on">${svg("app-terminal")}</span>
          <span class="sc-stb act"><img src="assets/favicon.svg" alt="" width="14" height="14"></span>
        </div>
      </div>`;

    const desktop = viewport.querySelector(".sc-snap-desktop");
    const pills = viewport.querySelectorAll("[data-si]");

    function applySnap(idx) {
      activeIdx = idx;
      const layout = SNAP_LAYOUTS[idx];
      desktop.dataset.snap = layout.id;
      pills.forEach((p, i) => p.classList.toggle("active", i === idx));
      const hudKeys = hud.querySelectorAll(".hud-key");
      if (hudKeys[2]) {
        const arrow = layout.id === "left" ? "←" : layout.id === "right" ? "→" : layout.id === "max" ? "↑" : "C";
        hudKeys[2].textContent = arrow;
      }
      flashHudKey(2);
    }

    pills.forEach((btn) => {
      const idx = Number(btn.dataset.si);
      btn.addEventListener("pointerenter", () => {
        manual = true;
        applySnap(idx);
      });
      btn.addEventListener("click", () => {
        manual = true;
        applySnap(idx);
      });
    });

    applySnap(0);
    if (!reduceMotion) {
      const stepCycle = () => {
        if (currentScene !== "snap" || manual) return;
        applySnap((activeIdx + 1) % SNAP_LAYOUTS.length);
        later(stepCycle, 2100);
      };
      later(stepCycle, 1900);
    }
  }

  // --- Scene 5: Split-Pane Math & Multi-FX Currency Inspector ---
  function mountCalc() {
    let activeIdx = 0;

    viewport.innerHTML = `
      <div class="launcher sc-launcher sc-enter">
        <div class="l-search">
          <span class="l-search-ic">${svg("ui-search")}</span>
          <span class="sc-query"><span class="sc-typed"></span><span class="sc-caret"></span></span>
        </div>
        <div class="sc-split">
          <div class="sc-split-list">
            <div class="l-section">Calculator</div>
            <div class="l-calc sc-calc-hero" id="sc-calc-card">
              <span class="l-icon l-icon-craft l-calc-ic">${svg("craft-calc")}</span>
              <div class="l-calc-left">
                <span class="l-calc-expr" id="sc-calc-expr">100 usd in vnd</span>
                <span class="l-calc-hint">Enter to copy</span>
              </div>
              <span class="l-calc-eq">→</span>
              <strong class="l-calc-val" id="sc-calc-val">2,541,000 VND</strong>
            </div>
            <div class="l-section">Try another expression</div>
            <ul class="l-list" id="sc-calc-list">
              ${CALC_PRESETS.map(
                (c, i) => `<li class="l-item${i === 0 ? " active" : ""}" data-calc="${i}">
                  <span class="l-icon l-icon-craft">${svg("craft-calc")}</span>
                  <span class="l-name">${esc(c.expr)}</span>
                  <span class="l-type">${c.kind}</span>
                </li>`
              ).join("")}
            </ul>
          </div>
          <div class="sc-split-preview" id="sc-calc-insp"></div>
        </div>
        <div class="l-foot">
          <div class="l-foot-left">
            <div class="l-brand-group sc-brand-grp">
              <img src="assets/favicon.svg" alt="" width="16" height="16">
              <span class="l-status">Wincast</span>
              <span class="sep"></span>
              <span class="l-gear">${svg("cmd-settings")}</span>
            </div>
            <div class="l-toast sc-toast" hidden><span class="l-toast-chk">✓</span><span class="l-toast-txt sc-toast-txt"></span></div>
          </div>
          <div class="l-foot-right">
            <button type="button" class="sc-foot-btn sc-foot-primary" id="sc-calc-copy">Copy Result <kbd class="l-kcap l-kcap-ic">${svg("cmd-enter")}</kbd></button>
            <span class="sep"></span>
            <span class="sp-actions muted">Actions <kbd class="l-kcap">Ctrl+K</kbd></span>
          </div>
        </div>
      </div>`;

    const typed = viewport.querySelector(".sc-typed");
    const exprEl = viewport.querySelector("#sc-calc-expr");
    const valEl = viewport.querySelector("#sc-calc-val");
    const inspEl = viewport.querySelector("#sc-calc-insp");
    const copyBtn = viewport.querySelector("#sc-calc-copy");

    function renderCalcInspector(p) {
      inspEl.innerHTML = `
        <div class="li-head">
          <span class="li-eyebrow">${esc(p.eyebrow)}</span>
          <button type="button" class="li-copy" id="sc-calc-insp-copy">Copy</button>
        </div>
        <div class="li-body">
          <div class="li-metric">${esc(p.ans)}</div>
          <div class="li-metric-sub">${esc(p.expr)}</div>
          <div class="li-details">
            <div class="li-sec-lbl">Details</div>
            ${p.meta.map((m) => `<div class="li-meta-row"><span>${esc(m.k)}</span><code>${esc(m.v)}</code></div>`).join("")}
          </div>
          <div class="li-actions">
            <div class="li-sec-lbl">Quick actions</div>
            <button type="button" class="li-act-row" id="sc-calc-act-copy"><span>Copy Result</span><i>→</i></button>
            <button type="button" class="li-act-row" id="sc-calc-act-paste"><span>Paste Result</span><i>→</i></button>
          </div>
        </div>`;

      inspEl.querySelector("#sc-calc-insp-copy")?.addEventListener("click", () => showToast(viewport, `Copied ${p.ans}`));
      inspEl.querySelector("#sc-calc-act-copy")?.addEventListener("click", () => showToast(viewport, `Copied ${p.ans}`));
      inspEl.querySelector("#sc-calc-act-paste")?.addEventListener("click", () => showToast(viewport, `Pasted ${p.ans}`));
    }

    function runPreset(idx, withToast = false) {
      activeIdx = idx;
      const p = CALC_PRESETS[idx];
      viewport.querySelectorAll("[data-calc]").forEach((el, i) => el.classList.toggle("active", i === idx));
      exprEl.textContent = p.expr;
      valEl.textContent = p.ans;
      renderCalcInspector(p);
      typeInto(typed, p.expr, 34, null, () => {
        if (withToast) {
          later(() => {
            if (currentScene !== "calc") return;
            flashHudKey(1);
            showToast(viewport, `Copied ${p.ans}`);
          }, 420);
        }
      });
    }

    viewport.querySelectorAll("[data-calc]").forEach((el) => {
      el.addEventListener("click", () => {
        clearTimers();
        runPreset(Number(el.dataset.calc), true);
      });
    });
    copyBtn.addEventListener("click", () => {
      showToast(viewport, `Copied ${CALC_PRESETS[activeIdx].ans}`);
    });

    runPreset(0, false);
  }

  // --- Scene 6: Full-Canvas Wincast AI Panel ---
  function mountAi() {
    viewport.innerHTML = `
      <div class="launcher sc-launcher sc-enter">
        <div class="l-search">
          <span class="sc-back-btn">${svg("ui-chevron-left")}</span>
          <span class="sc-mode-chip"><span class="sc-mode-ic">${svg("craft-ai")}</span>AI Chat</span>
          <span class="sc-query">Why does Rust say value borrowed here after move?</span>
        </div>
        <div class="sc-ai-panel-head">
          <span class="sc-ai-badge-ic">${svg("craft-ai")}</span>
          <strong>Wincast AI</strong>
          <span class="sc-ai-status" id="sc-ai-status">· streaming response…</span>
          <span class="sc-model-pill">claude-sonnet · local</span>
        </div>
        <div class="sc-ai-body">
          <div class="sc-ai-a">
            <p class="sc-ai-stream" id="sc-ai-stream"></p>
            <div class="sc-ai-code" id="sc-ai-code" hidden>
              <div class="sc-ai-code-bar">
                <span>rust</span>
                <button type="button" class="li-copy" id="sc-ai-copy">Copy</button>
              </div>
              <pre><code><span class="ck">fn</span> <span class="ct">greet</span>(name: &amp;<span class="ct">str</span>) { println!(<span class="cs">"Hi {name}"</span>); }

<span class="ck">let</span> user = String::from(<span class="cs">"Alex"</span>);
greet(&amp;user); <span class="cm">// borrow — user stays valid</span>
greet(&amp;user);</code></pre>
            </div>
            <div class="sc-ai-chips" id="sc-ai-chips" hidden>
              <button type="button" class="sc-ai-chip" id="sc-chip-copy">Copy Answer</button>
              <button type="button" class="sc-ai-chip" id="sc-chip-paste">Paste to Active App</button>
              <button type="button" class="sc-ai-chip" id="sc-chip-regen">Regenerate</button>
            </div>
          </div>
        </div>
        <div class="l-foot">
          <div class="l-foot-left">
            <div class="l-brand-group sc-brand-grp">
              <img src="assets/favicon.svg" alt="" width="16" height="16">
              <span class="l-status">AI Chat</span>
              <span class="sep"></span>
              <span class="l-gear">${svg("cmd-settings")}</span>
            </div>
            <div class="l-toast sc-toast" hidden><span class="l-toast-chk">✓</span><span class="l-toast-txt sc-toast-txt"></span></div>
          </div>
          <div class="l-foot-right">
            <button type="button" class="sc-foot-btn sc-foot-primary" id="sc-ai-paste">Copy Answer <kbd class="l-kcap l-kcap-ic">${svg("cmd-enter")}</kbd></button>
            <span class="sep"></span>
            <span class="sp-actions muted">Actions <kbd class="l-kcap">Ctrl+K</kbd></span>
          </div>
        </div>
      </div>`;

    const streamEl = viewport.querySelector("#sc-ai-stream");
    const statusEl = viewport.querySelector("#sc-ai-status");
    const codeBox = viewport.querySelector("#sc-ai-code");
    const chipsBox = viewport.querySelector("#sc-ai-chips");

    viewport.querySelector("#sc-ai-copy")?.addEventListener("click", () => showToast(viewport, "Copied Rust snippet"));
    viewport.querySelector("#sc-chip-copy")?.addEventListener("click", () => showToast(viewport, "Copied full answer"));
    viewport.querySelector("#sc-chip-paste")?.addEventListener("click", () => showToast(viewport, "Pasted answer into VS Code"));
    viewport.querySelector("#sc-chip-regen")?.addEventListener("click", () => activateScene("ai", true));
    viewport.querySelector("#sc-ai-paste")?.addEventListener("click", () => showToast(viewport, "Copied full answer"));

    const formatToken = (tok) =>
      tok.startsWith("`") && tok.endsWith("`") ? `<code>${esc(tok.slice(1, -1))}</code>` : esc(tok);

    if (reduceMotion) {
      streamEl.innerHTML = AI_TOKENS.map(formatToken).join("");
      statusEl.textContent = "· answered";
      codeBox.hidden = false;
      chipsBox.hidden = false;
      return;
    }

    const words = [];
    for (const tok of AI_TOKENS) {
      if (tok.startsWith("`")) words.push(formatToken(tok));
      else tok.split(/(\s+)/).forEach((w) => { if (w) words.push(esc(w)); });
    }

    let i = 0;
    let acc = "";
    const stream = () => {
      if (currentScene !== "ai") return;
      acc += words[i++];
      streamEl.innerHTML = acc + (i < words.length ? '<span class="sc-caret"></span>' : "");
      if (i < words.length) {
        later(stream, 24);
      } else {
        statusEl.textContent = "· answered";
        codeBox.hidden = false;
        codeBox.classList.add("sc-code-in");
        chipsBox.hidden = false;
        flashHudKey(1);
      }
    };
    later(stream, 160);
  }

  const MOUNTERS = {
    launch: mountLaunch,
    files: mountFiles,
    clip: mountClip,
    snap: mountSnap,
    calc: mountCalc,
    ai: mountAi,
  };

  const steps = Array.from(stepsWrap.querySelectorAll(".step[data-scene]"));

  function activateScene(sceneKey, force = false) {
    if (!MOUNTERS[sceneKey]) return;
    if (!force && sceneKey === currentScene && viewport.childElementCount > 0) return;
    clearTimers();
    currentScene = sceneKey;
    steps.forEach((s) => s.classList.toggle("current", s.dataset.scene === sceneKey));
    renderHud(sceneKey, 0);
    MOUNTERS[sceneKey]();
  }

  steps.forEach((step) => {
    const go = () => {
      activateScene(step.dataset.scene, true);
      step.scrollIntoView({ behavior: reduceMotion ? "auto" : "smooth", block: "center" });
    };
    step.addEventListener("click", go);
    step.addEventListener("keydown", (e) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        go();
      }
    });
  });

  let ticking = false;
  let lastProgress = -1;

  function updateScroll() {
    ticking = false;
    if (!sectionInView) return;
    const rect = stepsWrap.getBoundingClientRect();
    const vh = window.innerHeight;
    const anchor = vh * 0.44;
    const total = Math.max(rect.height - vh * 0.25, 1);
    const p = Math.min(Math.max((anchor - rect.top) / total, 0), 1);

    if (railFill && Math.abs(p - lastProgress) > 0.002) {
      railFill.style.transform = `scaleY(${Math.max(p, 0.06).toFixed(4)})`;
      lastProgress = p;
    }

    let best = steps[0];
    let bestDist = Infinity;
    for (const step of steps) {
      const sr = step.getBoundingClientRect();
      const mid = sr.top + sr.height * 0.42;
      const dist = Math.abs(mid - anchor);
      if (dist < bestDist) {
        bestDist = dist;
        best = step;
      }
    }
    if (best && best.dataset.scene !== currentScene) {
      activateScene(best.dataset.scene);
    }
  }

  new IntersectionObserver(
    ([entry]) => {
      sectionInView = entry.isIntersecting;
      if (sectionInView) {
        if (viewport.childElementCount === 0) activateScene("launch", true);
        updateScroll();
      } else {
        clearTimers();
      }
    },
    { rootMargin: "200px 0px" }
  ).observe(section);

  window.addEventListener(
    "scroll",
    () => {
      if (sectionInView && !ticking) {
        ticking = true;
        requestAnimationFrame(updateScroll);
      }
    },
    { passive: true }
  );
  window.addEventListener("resize", () => { if (sectionInView) updateScroll(); }, { passive: true });

  function boot() {
    if (window.WCIcons) window.WCIcons.mountSprite();
    activateScene("launch", true);
  }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", boot, { once: true });
  else boot();
})();
