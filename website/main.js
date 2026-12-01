document.documentElement.classList.add("js");

const DOCK_ITEMS = [
  { id: "files", title: "Files", icon: "craft-files", hint: "Alt 1", query: "doc" },
  { id: "clip", title: "Clipboard", icon: "craft-clipboard", hint: "Alt 2", query: "clip" },
  { id: "ai", title: "Ask AI", icon: "craft-ai", hint: "Alt 3", query: "ask" },
  { id: "window", title: "Layouts", icon: "craft-window", hint: "Alt 4", query: "left" },
  { id: "settings", title: "Settings", icon: "craft-settings", hint: "Alt 5", query: "settings" },
];

const ITEMS = [
  // Favorites (top of root search, matching real Wincast)
  {
    name: "Search Files",
    sub: "",
    icon: "craft-files",
    kw: "find documents files doc folder",
    type: "Command",
    section: "Favorites",
    fav: true,
    alias: "f",
    crafted: true,
    inspect: {
      eyebrow: "Command",
      subtitle: "Local file search · Prefix f",
      stats: [
        { val: "142k", lbl: "Indexed" },
        { val: "NTFS", lbl: "Engine" },
        { val: "Ready", lbl: "Status" },
      ],
      desc: "Find local files across your folders",
      actions: [
        { label: "Open Search Files", query: "doc" },
        { label: "Prefix shortcut: f <query>", query: "doc" },
      ],
    },
  },
  {
    name: "Clipboard History",
    sub: "",
    icon: "craft-clipboard",
    kw: "paste copy clip history",
    type: "Command",
    section: "Favorites",
    fav: true,
    crafted: true,
    inspect: {
      eyebrow: "Command",
      subtitle: "Clipboard history & swatches",
      stats: [
        { val: "48", lbl: "Saved" },
        { val: "3", lbl: "Pinned" },
        { val: "500", lbl: "Limit" },
      ],
      meta: [
        { k: "Recent 1", v: "#60CDFF" },
        { k: "Recent 2", v: "cargo build --release" },
      ],
      actions: [{ label: "Open Clipboard History", query: "clip" }],
    },
  },

  // Commands
  {
    name: "Ask AI",
    sub: "",
    icon: "craft-ai",
    kw: "ai chat gpt claude ask question prompt",
    type: "Command",
    section: "Commands",
    alias: "ai",
    crafted: true,
    inspect: {
      eyebrow: "Command",
      subtitle: "OpenAI · Anthropic · Ollama",
      desc: "Stream answers, debug errors, or rewrite text without leaving the bar.",
      actions: [
        { label: "Summarize my clipboard", toast: "Asking Wincast AI…" },
        { label: "Find what uses port 3000", toast: "Asking Wincast AI…" },
      ],
    },
  },
  {
    name: "Quicklinks",
    sub: "",
    icon: "craft-quicklinks",
    kw: "quicklink url bookmark web",
    type: "Command",
    section: "Commands",
    crafted: true,
    inspect: {
      eyebrow: "Command",
      subtitle: "4 quicklinks saved",
      meta: [
        { k: "gh", v: "GitHub Repository" },
        { k: "mdn", v: "MDN Web Docs" },
      ],
      actions: [{ label: "Browse Quicklinks", toast: "Opened Quicklinks" }],
    },
  },
  {
    name: "Snippets",
    sub: "",
    icon: "craft-snippets",
    kw: "snippet expand text template",
    type: "Command",
    section: "Commands",
    crafted: true,
    inspect: {
      eyebrow: "Command",
      subtitle: "6 snippets saved",
      meta: [
        { k: ";sig", v: "Email signature" },
        { k: ";pr", v: "PR checklist" },
      ],
      actions: [{ label: "Browse Snippets", toast: "Opened Snippets" }],
    },
  },
  {
    name: "Wincast Settings",
    sub: "",
    icon: "craft-settings",
    kw: "preferences settings config hotkeys theme",
    type: "Settings",
    section: "Commands",
    crafted: true,
    inspect: {
      eyebrow: "Settings",
      subtitle: "Preferences, hotkeys & themes",
      meta: [
        { k: "Shortcut", v: "Ctrl+," },
        { k: "Hotkey", v: "Alt+Space" },
      ],
      actions: [{ label: "Open Settings", toast: "Opened Wincast Settings" }],
    },
  },
  {
    name: "Window Management",
    sub: "",
    icon: "craft-window",
    kw: "window snap tile layout resize",
    type: "Command",
    section: "Commands",
    crafted: true,
    inspect: {
      eyebrow: "Command",
      subtitle: "Snap & arrange active windows",
      actions: [
        { label: "Left Half", toast: "Snapped active window left" },
        { label: "Right Half", toast: "Snapped active window right" },
        { label: "Center (70%)", toast: "Centered active window" },
      ],
    },
  },

  // Real Windows Applications (authentic full-color app icons, zero gray box)
  {
    name: "Visual Studio Code",
    sub: "Code Editor",
    icon: "app-vscode",
    kw: "vs vscode code editor ide",
    type: "Application",
    section: "Applications",
    app: true,
    inspect: {
      eyebrow: "Application",
      subtitle: "Windows Application",
      stats: [
        { val: "38×", lbl: "Launched" },
        { val: "12m ago", lbl: "Last opened" },
        { val: "—", lbl: "Hotkey" },
      ],
      meta: [
        { k: "Location", v: "Programs\\Microsoft VS Code" },
        { k: "Kind", v: "Executable (.exe)" },
      ],
      actions: [
        { label: "Open Application", toast: "Opened Visual Studio Code" },
        { label: "Run as Administrator", toast: "Launching elevated…" },
        { label: "Reveal in Explorer", toast: "Revealed in File Explorer" },
      ],
    },
  },
  {
    name: "Windows Terminal",
    sub: "PowerShell 7",
    icon: "app-terminal",
    kw: "cmd powershell shell console wt",
    type: "Application",
    section: "Applications",
    app: true,
    inspect: {
      eyebrow: "Application",
      subtitle: "Windows Application",
      stats: [
        { val: "29×", lbl: "Launched" },
        { val: "4m ago", lbl: "Last opened" },
        { val: "Ctrl+`", lbl: "Hotkey" },
      ],
      meta: [{ k: "Location", v: "WindowsApps\\WindowsTerminal" }],
      actions: [
        { label: "Open Application", toast: "Opened Windows Terminal" },
        { label: "Run as Administrator", toast: "Launching elevated…" },
      ],
    },
  },
  {
    name: "File Explorer",
    sub: "Windows Explorer",
    icon: "app-explorer",
    kw: "files explorer browse folder",
    type: "Application",
    section: "Applications",
    app: true,
    inspect: {
      eyebrow: "Application",
      subtitle: "Windows Application",
      stats: [
        { val: "19×", lbl: "Launched" },
        { val: "35m ago", lbl: "Last opened" },
        { val: "—", lbl: "Hotkey" },
      ],
      actions: [{ label: "Open Application", toast: "Opened File Explorer" }],
    },
  },
  {
    name: "Google Chrome",
    sub: "Web Browser",
    icon: "app-chrome",
    kw: "chrome browser web internet",
    type: "Application",
    section: "Applications",
    app: true,
    inspect: {
      eyebrow: "Application",
      subtitle: "Windows Application",
      stats: [
        { val: "44×", lbl: "Launched" },
        { val: "2m ago", lbl: "Last opened" },
        { val: "—", lbl: "Hotkey" },
      ],
      actions: [{ label: "Open Application", toast: "Opened Google Chrome" }],
    },
  },
  {
    name: "Figma",
    sub: "Design Tool",
    icon: "app-figma",
    kw: "figma design ui prototype",
    type: "Application",
    section: "Applications",
    app: true,
    inspect: {
      eyebrow: "Application",
      subtitle: "Windows Application",
      stats: [
        { val: "16×", lbl: "Launched" },
        { val: "1h ago", lbl: "Last opened" },
        { val: "—", lbl: "Hotkey" },
      ],
      actions: [{ label: "Open Application", toast: "Opened Figma" }],
    },
  },
  { name: "Spotify", sub: "Music", icon: "app-spotify", kw: "spotify music audio play", type: "Application", section: "Applications", app: true },
  { name: "Discord", sub: "Communication", icon: "app-discord", kw: "discord chat voice", type: "Application", section: "Applications", app: true },
  { name: "Notion", sub: "Workspace", icon: "app-notion", kw: "notion notes wiki docs", type: "Application", section: "Applications", app: true },
  { name: "Docker Desktop", sub: "Containers", icon: "app-docker", kw: "docker container compose", type: "Application", section: "Applications", app: true },
  { name: "Slack", sub: "Team Chat", icon: "app-slack", kw: "slack chat work messages", type: "Application", section: "Applications", app: true },

  // Window Management commands
  { name: "Snap Window Left Half", sub: "Window Management", icon: "cmd-snap-left", kw: "left half snap layout window", type: "Command", section: "Window Management" },
  { name: "Snap Window Right Half", sub: "Window Management", icon: "cmd-snap-right", kw: "right half snap layout window", type: "Command", section: "Window Management" },
  { name: "Maximize Window", sub: "Window Management", icon: "cmd-snap-max", kw: "maximize fullscreen snap window", type: "Command", section: "Window Management" },
  { name: "Center Window", sub: "Window Management", icon: "cmd-snap-center", kw: "center snap layout window", type: "Command", section: "Window Management" },

  // Files
  {
    name: "Project Notes.md",
    sub: "D:\\Documents\\Work",
    icon: "file-md",
    kw: "notes markdown document doc",
    type: "File",
    section: "Files",
    app: true,
    inspect: {
      eyebrow: "File Inspector",
      subtitle: "D:\\Documents\\Work",
      code: "# Wincast Release Notes\n\n- 920x580 default split canvas\n- 128px native Win32 icons\n- 85ms gliding selection pill",
      meta: [
        { k: "Size", v: "4.1 KB" },
        { k: "Modified", v: "Today, 11:40 AM" },
      ],
      copyable: true,
    },
  },
  {
    name: "Budget 2026.xlsx",
    sub: "D:\\Documents\\Finance",
    icon: "file-xlsx",
    kw: "excel spreadsheet document doc finance",
    type: "File",
    section: "Files",
    app: true,
    inspect: {
      eyebrow: "File Inspector",
      subtitle: "D:\\Documents\\Finance",
      meta: [
        { k: "Size", v: "92.4 KB" },
        { k: "Modified", v: "Yesterday" },
      ],
      actions: [{ label: "Open File", toast: "Opened Budget 2026.xlsx" }],
    },
  },
  { name: "Resume Final v3.docx", sub: "C:\\Users\\You\\Documents", icon: "file-docx", kw: "word document doc resume", type: "File", section: "Files", app: true },
  { name: "Q4 Architecture.pdf", sub: "D:\\Documents\\Specs", icon: "file-pdf", kw: "pdf spec architecture document doc", type: "File", section: "Files", app: true },
  { name: "app_state.rs", sub: "D:\\wincast\\src", icon: "file-rs", kw: "rust code source file", type: "File", section: "Files", app: true },

  // Clipboard items
  {
    name: "#60CDFF",
    sub: "Copied 1 min ago · Color",
    icon: "craft-clipboard",
    swatch: "#60CDFF",
    kw: "clip clipboard color hex cyan",
    type: "Clipboard",
    section: "Clipboard",
    inspect: {
      eyebrow: "Color Swatch",
      swatch: "#60CDFF",
      meta: [
        { k: "HEX", v: "#60CDFF" },
        { k: "RGB", v: "96, 205, 255" },
        { k: "HSL", v: "199°, 100%, 69%" },
      ],
      actions: [
        { label: "Paste to Active App", toast: "Pasted #60CDFF" },
        { label: "Copy to Clipboard", toast: "Copied #60CDFF" },
      ],
      copyable: true,
    },
  },
  {
    name: "https://github.com/wincast/wincast",
    sub: "Copied 2 min ago · Link",
    icon: "craft-quicklinks",
    crafted: true,
    kw: "clip clipboard link url github",
    type: "Clipboard",
    section: "Clipboard",
    inspect: {
      eyebrow: "Copied Link",
      desc: "https://github.com/wincast/wincast",
      meta: [
        { k: "Domain", v: "github.com" },
        { k: "Captured", v: "2 min ago" },
      ],
      actions: [
        { label: "Paste to Active App", toast: "Pasted link" },
        { label: "Copy to Clipboard", toast: "Copied link" },
      ],
      copyable: true,
    },
  },
  {
    name: "cargo build --release --locked",
    sub: "Copied 14 min ago · Code",
    icon: "craft-clipboard",
    crafted: true,
    kw: "clip clipboard command text",
    type: "Clipboard",
    section: "Clipboard",
    inspect: {
      eyebrow: "Code Snippet",
      code: "cargo build --release --locked",
      meta: [
        { k: "Characters", v: "30" },
        { k: "Captured", v: "14 min ago" },
      ],
      actions: [{ label: "Paste to Active App", toast: "Pasted command" }],
      copyable: true,
    },
  },

  // Quick AI prompts
  {
    name: "Ask AI: Explain this borrow checker error",
    sub: "Wincast AI",
    icon: "craft-ai",
    crafted: true,
    kw: "ask ai explain error rust",
    type: "Prompt",
    section: "Wincast AI",
    inspect: {
      eyebrow: "Wincast AI",
      subtitle: "Instant inline answer",
      desc: "Pass &str instead of owned String so the caller keeps ownership across calls.",
      actions: [{ label: "Run Prompt", toast: "Streaming AI response…" }],
    },
  },
  {
    name: "Ask AI: Rewrite release notes concisely",
    sub: "Wincast AI",
    icon: "craft-ai",
    crafted: true,
    kw: "ask ai rewrite polite summary",
    type: "Prompt",
    section: "Wincast AI",
    inspect: {
      eyebrow: "Wincast AI",
      subtitle: "Instant inline answer",
      desc: "Tightens bullet points and removes filler before pasting into your active app.",
      actions: [{ label: "Run Prompt", toast: "Streaming AI response…" }],
    },
  },

  // Quicklinks & System
  { name: "GitHub — wincast", sub: "github.com", icon: "app-github", kw: "quicklink github repo web", type: "Quicklink", section: "Quicklinks", app: true },
  { name: "Lock Screen", sub: "System", icon: "cmd-lock", kw: "system lock screen", type: "System", section: "System" },
];

const DEFAULT_ROOT_NAMES = [
  "Search Files",
  "Clipboard History",
  "Ask AI",
  "Quicklinks",
  "Snippets",
  "Visual Studio Code",
  "Windows Terminal",
];

const ACTION_LABEL = {
  Application: "Open Application",
  Command: "Run Command",
  Settings: "Open Settings",
  File: "Open File",
  Clipboard: "Paste",
  Prompt: "Ask AI",
  Quicklink: "Open Link",
  System: "Run Command",
};

const EXTENSIONS = [
  { name: "Color Picker", desc: "Grab any pixel on screen as HEX, RGB or HSL", icon: "ext-pipette", tint: "#F472B6" },
  { name: "Timers", desc: "Start a countdown without leaving the bar", icon: "ext-timer", tint: "#FBBF24" },
  { name: "Translate", desc: "Translate selected text in place", icon: "ext-languages", tint: "#38BDF8" },
  { name: "System Monitor", desc: "CPU, memory and disk at a glance", icon: "ext-activity", tint: "#34D399" },
  { name: "Kill Process", desc: "Find and end stuck apps", icon: "ext-kill", tint: "#F87171" },
  { name: "Emoji Search", desc: "Search emoji by name and paste", icon: "ext-emoji", tint: "#F59E0B" },
  { name: "Unit Converter", desc: "Lengths, weights, currencies and more", icon: "ext-convert", tint: "#60A5FA" },
  { name: "Git Repos", desc: "Jump into any local repository", icon: "app-git", brand: true },
  { name: "Docker", desc: "Start, stop and inspect containers", icon: "app-docker", brand: true },
  { name: "Snippets", desc: "Expand saved text with a keyword", icon: "craft-snippets", brand: true },
  { name: "Password Generator", desc: "Strong passwords, copied on Enter", icon: "ext-key", tint: "#CBD5E1" },
  { name: "Music Controls", desc: "Play, pause and skip from anywhere", icon: "ext-music", tint: "#22C55E" },
];

const FX_PER_USD = { USD: 1, EUR: 0.92, GBP: 0.79, JPY: 154.2, VND: 25410 };

const iconSvg = (key, cls = "") => (window.WCIcons ? window.WCIcons.svg(key, cls) : "");

const escapeHtml = (s) =>
  String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);

function highlight(text, q) {
  if (!q) return escapeHtml(text);
  const i = text.toLowerCase().indexOf(q.toLowerCase());
  if (i < 0) return escapeHtml(text);
  return (
    escapeHtml(text.slice(0, i)) +
    "<mark>" +
    escapeHtml(text.slice(i, i + q.length)) +
    "</mark>" +
    escapeHtml(text.slice(i + q.length))
  );
}

function evaluate(q) {
  const trimmed = q.trim();
  const fx = trimmed.match(/^(\d+(?:\.\d+)?)\s*(usd|eur|gbp|jpy|vnd)\s+(?:to|in)\s+(usd|eur|gbp|jpy|vnd)$/i);
  if (fx) {
    const amount = Number(fx[1]);
    const from = fx[2].toUpperCase();
    const to = fx[3].toUpperCase();
    if (isFinite(amount) && FX_PER_USD[from] && FX_PER_USD[to]) {
      const usd = amount / FX_PER_USD[from];
      const conv = usd * FX_PER_USD[to];
      const fmt = (val, code) =>
        code === "VND" || code === "JPY"
          ? Math.round(val).toLocaleString("en-US")
          : val.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 });
      const rows = ["USD", "EUR", "GBP", "JPY", "VND"]
        .filter((c) => c !== to)
        .map((c) => ({ k: c, v: fmt(usd * FX_PER_USD[c], c) }));
      return {
        kind: "currency",
        expr: trimmed,
        display: `${fmt(conv, to)} ${to}`,
        meta: [...rows, { k: "Source", v: "Cached FX rates" }],
      };
    }
  }

  const expr = trimmed.replace(/×/g, "*").replace(/÷/g, "/");
  if (!/^[\d\s+\-*/().%^]+$/.test(expr) || !/\d\s*[+\-*/%^]\s*[\d(]/.test(expr)) return null;
  try {
    const value = Function(`"use strict";return (${expr.replace(/\^/g, "**")})`)();
    if (typeof value !== "number" || !isFinite(value)) return null;
    const rounded = Math.round(value * 1e8) / 1e8;
    const meta = [];
    if (rounded >= 0 && Number.isInteger(rounded) && rounded <= 0xffffffff) {
      meta.push({ k: "Hex", v: `0x${rounded.toString(16).toUpperCase()}` });
      meta.push({ k: "Binary", v: rounded.toString(2) });
    }
    meta.push({ k: "Scientific", v: rounded.toExponential(3) });
    meta.push({ k: "Rounded", v: Math.round(rounded).toLocaleString("en-US") });
    return {
      kind: "math",
      expr: trimmed,
      display: rounded.toLocaleString("en-US"),
      meta,
    };
  } catch {
    return null;
  }
}

function search(q, limit = 7) {
  const query = q.trim().toLowerCase();
  if (!query) {
    const rootList = DEFAULT_ROOT_NAMES.map((n) => ITEMS.find((it) => it.name === n)).filter(Boolean);
    return rootList.slice(0, limit);
  }
  const scored = [];
  for (const item of ITEMS) {
    const name = item.name.toLowerCase();
    let score = -1;
    if (item.alias && item.alias === query) score = 4;
    else if (name.startsWith(query)) score = 3;
    else if (name.split(/[\s:.\-]+/).some((w) => w.startsWith(query))) score = 2;
    else if (name.includes(query)) score = 1.5;
    else if (item.kw.split(" ").some((w) => w.startsWith(query))) score = 1;
    if (score > 0) scored.push({ item, score });
  }
  return scored
    .sort((a, b) => b.score - a.score)
    .map((s) => s.item)
    .slice(0, limit);
}

function hydrateStaticIcons() {
  document.querySelectorAll("[data-icon]").forEach((el) => {
    el.innerHTML = iconSvg(el.dataset.icon);
  });
}

function createLauncher(root, { interactive = false, limit = 6 } = {}) {
  root.innerHTML = `
    <div class="l-search">
      <span class="l-search-ic">${iconSvg("ui-search")}</span>
      <input class="l-input" type="text" placeholder="Search apps, files, commands, or math…" aria-label="Try the Wincast search" autocomplete="off" spellcheck="false" ${interactive ? "" : 'tabindex="-1" readonly'}>
      <button class="l-clear" type="button" aria-label="Clear search" hidden>${iconSvg("ui-x")}</button>
      <button class="l-quick-ai" type="button" aria-label="Ask AI">
        <span class="l-quick-ai-ic">${iconSvg("craft-ai")}</span>
        <span>Ask AI</span>
        <kbd class="l-kcap l-kcap-ic">${iconSvg("cmd-tab")}</kbd>
      </button>
    </div>
    <div class="l-dock" aria-label="Favorites quick-launch dock">
      ${DOCK_ITEMS.map(
        (d, i) => `<button type="button" class="l-dock-btn" data-dock="${i}">
          <span class="l-dock-hint">${d.hint}</span>
          <span class="l-dock-ic">${iconSvg(d.icon)}</span>
          <span class="l-dock-lbl">${escapeHtml(d.title)}</span>
        </button>`
      ).join("")}
      <button type="button" class="l-dock-btn l-dock-pin" data-dock-pin="true">
        <span class="l-dock-pin-box" aria-hidden="true"><span></span><span></span></span>
        <span class="l-dock-lbl">Pin</span>
      </button>
    </div>
    <div class="l-split-body">
      <div class="l-list-pane">
        <div class="l-glide-pill" aria-hidden="true"></div>
        <div class="l-results"></div>
      </div>
      <aside class="l-inspector" aria-label="Live item inspector"></aside>
    </div>
    <div class="l-foot">
      <div class="l-foot-left">
        <div class="l-brand-group">
          <img src="assets/favicon.svg" alt="" width="16" height="16">
          <span class="l-status">Wincast</span>
          <span class="sep"></span>
          <span class="l-gear" aria-hidden="true">${iconSvg("cmd-settings")}</span>
        </div>
        <div class="l-toast" hidden><span class="l-toast-chk">✓</span><span class="l-toast-txt"></span></div>
      </div>
      <div class="l-foot-right">
        <button type="button" class="l-foot-act"><span class="l-action">Search Files</span><kbd class="l-kcap l-kcap-ic">${iconSvg("cmd-enter")}</kbd></button>
        <span class="sep"></span>
        <span class="sp-actions muted">Actions <kbd class="l-kcap">Ctrl+K</kbd></span>
      </div>
    </div>`;

  const input = root.querySelector(".l-input");
  const clearBtn = root.querySelector(".l-clear");
  const quickAiBtn = root.querySelector(".l-quick-ai");
  const dockEl = root.querySelector(".l-dock");
  const listPane = root.querySelector(".l-list-pane");
  const glidePill = root.querySelector(".l-glide-pill");
  const results = root.querySelector(".l-results");
  const inspector = root.querySelector(".l-inspector");
  const actionLabel = root.querySelector(".l-action");
  const footActBtn = root.querySelector(".l-foot-act");
  const brandGroup = root.querySelector(".l-brand-group");
  const toastEl = root.querySelector(".l-toast");
  const toastTxt = root.querySelector(".l-toast-txt");

  let current = [];
  let active = 0;
  let calcResult = null;
  let toastTimer;

  function positionGlidePill(instant = false) {
    const target = calcResult
      ? results.querySelector(".l-calc")
      : results.querySelector(`.l-item[data-i="${active}"]`);
    if (!target) {
      glidePill.style.opacity = "0";
      return;
    }
    const y = target.offsetTop;
    const h = target.offsetHeight;
    if (instant) {
      glidePill.style.transition = "none";
      glidePill.style.transform = `translateY(${y}px)`;
      glidePill.style.height = `${h}px`;
      glidePill.style.opacity = "1";
      glidePill.offsetHeight;
      glidePill.style.transition = "";
    } else {
      glidePill.style.transform = `translateY(${y}px)`;
      glidePill.style.height = `${h}px`;
      glidePill.style.opacity = "1";
    }
  }

  function updateFooterAction() {
    if (calcResult) {
      actionLabel.textContent = "Copy Answer";
    } else if (current[active]) {
      const item = current[active];
      actionLabel.textContent = item.name === "Search Files" ? "Search Files" : ACTION_LABEL[item.type] || "Open";
    } else {
      actionLabel.textContent = "Ask AI";
    }
  }

  function renderInspector() {
    if (calcResult) {
      inspector.innerHTML = `
        <div class="li-head">
          <span class="li-eyebrow">${calcResult.kind === "currency" ? "Currency" : "Calculator"}</span>
          <button type="button" class="li-copy" data-copy-val="${escapeHtml(calcResult.display)}">Copy</button>
        </div>
        <div class="li-body">
          <div class="li-metric">${escapeHtml(calcResult.display)}</div>
          <div class="li-metric-sub">${escapeHtml(calcResult.expr)}</div>
          <div class="li-details">
            <div class="li-sec-lbl">Details</div>
            ${calcResult.meta
              .map((m) => `<div class="li-meta-row"><span>${escapeHtml(m.k)}</span><code>${escapeHtml(m.v)}</code></div>`)
              .join("")}
          </div>
          <div class="li-actions">
            <div class="li-sec-lbl">Quick actions</div>
            <button type="button" class="li-act-row" data-insp-toast="Copied ${escapeHtml(calcResult.display)}"><span>Copy Result</span><i>→</i></button>
            <button type="button" class="li-act-row" data-insp-toast="Pasted ${escapeHtml(calcResult.display)}"><span>Paste Result</span><i>→</i></button>
          </div>
        </div>`;
      return;
    }

    const item = current[active];
    if (!item) {
      inspector.innerHTML = `
        <div class="li-head"><span class="li-eyebrow">Inspector</span></div>
        <div class="li-body li-empty">Type to search apps, run commands, or press Tab for Wincast AI.</div>`;
      return;
    }

    const info = item.inspect || {
      eyebrow: item.type,
      subtitle: item.sub || "Built-in Wincast tool",
      actions: [{ label: ACTION_LABEL[item.type] || "Open", toast: `Opened ${item.name}` }],
    };

    const showSub = info.subtitle && info.subtitle !== info.eyebrow;
    const heroHtml = info.swatch
      ? `<div class="li-swatch-hero" style="background:${info.swatch}"></div>`
      : `<div class="li-hero">
          <span class="li-hero-ic">${iconSvg(item.icon)}</span>
          <div class="li-hero-txt">
            <strong>${escapeHtml(item.name)}</strong>
            ${showSub ? `<span>${escapeHtml(info.subtitle)}</span>` : ""}
          </div>
        </div>`;

    const statsHtml = info.stats
      ? `<div class="li-stats">
          ${info.stats
            .map((s) => `<div class="li-stat"><strong>${escapeHtml(s.val)}</strong><span>${escapeHtml(s.lbl)}</span></div>`)
            .join("")}
        </div>`
      : "";

    const codeHtml = info.code ? `<pre class="li-code"><code>${escapeHtml(info.code)}</code></pre>` : "";
    const descHtml = info.desc ? `<p class="li-desc">${escapeHtml(info.desc)}</p>` : "";

    const metaHtml = info.meta
      ? `<div class="li-details">
          <div class="li-sec-lbl">Details</div>
          ${info.meta
            .map((m) => `<div class="li-meta-row"><span>${escapeHtml(m.k)}</span><code>${escapeHtml(m.v)}</code></div>`)
            .join("")}
        </div>`
      : "";

    const actionsHtml = info.actions
      ? `<div class="li-actions">
          <div class="li-sec-lbl">Quick actions</div>
          ${info.actions
            .map((a) => {
              const attr = a.query
                ? `data-insp-query="${escapeHtml(a.query)}"`
                : `data-insp-toast="${escapeHtml(a.toast || a.label)}"`;
              return `<button type="button" class="li-act-row" ${attr}><span>${escapeHtml(a.label)}</span><i>→</i></button>`;
            })
            .join("")}
        </div>`
      : "";

    inspector.innerHTML = `
      <div class="li-head">
        <span class="li-eyebrow">${escapeHtml(info.eyebrow || item.type)}</span>
        ${info.copyable ? `<button type="button" class="li-copy" data-copy-val="${escapeHtml(item.name)}">Copy</button>` : ""}
      </div>
      <div class="li-body">
        ${heroHtml}
        ${statsHtml}
        ${codeHtml}
        ${descHtml}
        ${metaHtml}
        ${actionsHtml}
      </div>`;
  }

  function setActive(nextIdx) {
    if (!current.length || calcResult) return;
    const clamped = Math.max(0, Math.min(nextIdx, current.length - 1));
    if (clamped === active) return;
    const prevEl = results.querySelector(`.l-item[data-i="${active}"]`);
    const nextEl = results.querySelector(`.l-item[data-i="${clamped}"]`);
    if (prevEl) prevEl.classList.remove("active");
    if (nextEl) nextEl.classList.add("active");
    active = clamped;
    positionGlidePill(false);
    updateFooterAction();
    renderInspector();
  }

  function render() {
    const q = input.value;
    const trimmed = q.trim();
    calcResult = evaluate(trimmed);
    const showDock = trimmed.length === 0;
    dockEl.hidden = !showDock;
    current = search(q, showDock ? 6 : limit);
    active = 0;

    clearBtn.hidden = !interactive || trimmed.length === 0;
    quickAiBtn.hidden = trimmed.length > 0;

    let html = "";
    if (calcResult) {
      html += `<div class="l-section">${calcResult.kind === "currency" ? "Currency" : "Calculator"}</div>
        <div class="l-calc">
          <span class="l-icon l-icon-craft l-calc-ic">${iconSvg("craft-calc")}</span>
          <div class="l-calc-left">
            <span class="l-calc-expr">${escapeHtml(calcResult.expr)}</span>
            <span class="l-calc-hint">Enter to copy</span>
          </div>
          <span class="l-calc-eq">→</span>
          <strong class="l-calc-val">${escapeHtml(calcResult.display)}</strong>
        </div>`;
    }

    if (current.length) {
      let lastSection = null;
      let ulOpen = false;
      current.forEach((item, i) => {
        const sec = trimmed ? (i === 0 ? "Results" : lastSection) : item.section;
        if (sec !== lastSection) {
          if (ulOpen) html += "</ul>";
          html += `<div class="l-section">${escapeHtml(sec)}</div><ul class="l-list">`;
          ulOpen = true;
          lastSection = sec;
        }
        let iconHtml;
        if (item.swatch) {
          iconHtml = `<span class="l-swatch" style="background:${item.swatch}"></span>`;
        } else {
          const iconCls = item.crafted
            ? "l-icon l-icon-craft"
            : item.app
            ? "l-icon l-icon-app"
            : "l-icon l-icon-cmd";
          iconHtml = `<span class="${iconCls}">${iconSvg(item.icon)}</span>`;
        }
        const aliasHtml = item.alias ? `<kbd class="l-alias">${escapeHtml(item.alias)}</kbd>` : "";
        const subHtml = item.sub ? `<span class="l-sub">${escapeHtml(item.sub)}</span>` : "";
        const favHtml = item.fav ? `<span class="l-fav" aria-hidden="true">★</span>` : "";
        html += `<li class="l-item${i === active && !calcResult ? " active" : ""}" data-i="${i}">
          ${iconHtml}
          <span class="l-name">${highlight(item.name, trimmed)}</span>
          ${aliasHtml}${favHtml}${subHtml}
          <span class="l-type">${item.type}</span></li>`;
      });
      if (ulOpen) html += "</ul>";
    } else if (!calcResult) {
      html = `<div class="l-empty">No matches for “${escapeHtml(q)}”. Press <kbd class="l-kcap">Tab</kbd> to ask AI.</div>`;
    }

    results.innerHTML = html;
    updateFooterAction();
    renderInspector();
    requestAnimationFrame(() => positionGlidePill(true));
  }

  function flash(text) {
    toastTxt.textContent = text;
    brandGroup.hidden = true;
    toastEl.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      toastEl.hidden = true;
      brandGroup.hidden = false;
    }, 1800);
  }

  function run() {
    if (calcResult) return flash(`Copied ${calcResult.display}`);
    const item = current[active];
    if (item) flash(`${ACTION_LABEL[item.type] || "Opened"}: ${item.name.split(":")[0]}`);
  }

  if (interactive) {
    input.addEventListener("input", () => {
      if (input.value.startsWith("/")) input.value = input.value.slice(1);
      render();
    });
    input.addEventListener("keydown", (e) => {
      if (e.altKey && e.key >= "1" && e.key <= "5" && !input.value.trim()) {
        e.preventDefault();
        const d = DOCK_ITEMS[Number(e.key) - 1];
        if (d) {
          input.value = d.query;
          render();
        }
        return;
      }
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setActive((active + 1) % Math.max(current.length, 1));
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        setActive((active - 1 + current.length) % Math.max(current.length, 1));
      } else if (e.key === "Enter") {
        e.preventDefault();
        run();
      } else if (e.key === "Escape") {
        input.value = "";
        render();
      } else if (e.key === "Tab" && !input.value.trim()) {
        e.preventDefault();
        input.value = "ask";
        render();
      }
    });
    clearBtn.addEventListener("click", () => {
      input.value = "";
      render();
      input.focus();
    });
    quickAiBtn.addEventListener("click", () => {
      input.value = "ask";
      render();
      input.focus();
    });
    footActBtn.addEventListener("click", () => run());
    dockEl.addEventListener("click", (e) => {
      const pinBtn = e.target.closest("[data-dock-pin]");
      if (pinBtn) return flash("Open Settings -> Hotkeys & Favs to pin");
      const btn = e.target.closest("[data-dock]");
      if (!btn) return;
      const d = DOCK_ITEMS[Number(btn.dataset.dock)];
      if (d) {
        input.value = d.query;
        render();
        input.focus();
      }
    });
    results.addEventListener("pointermove", (e) => {
      const li = e.target.closest(".l-item");
      if (li) setActive(Number(li.dataset.i));
    });
    results.addEventListener("click", (e) => {
      const li = e.target.closest(".l-item");
      if (li) {
        setActive(Number(li.dataset.i));
        run();
        input.focus();
      }
    });
    inspector.addEventListener("click", (e) => {
      const copyBtn = e.target.closest("[data-copy-val]");
      if (copyBtn) return flash(`Copied ${copyBtn.dataset.copyVal}`);
      const qBtn = e.target.closest("[data-insp-query]");
      if (qBtn) {
        input.value = qBtn.dataset.inspQuery;
        render();
        input.focus();
        return;
      }
      const tBtn = e.target.closest("[data-insp-toast]");
      if (tBtn) flash(tBtn.dataset.inspToast);
    });
    window.addEventListener("resize", () => positionGlidePill(true), { passive: true });
  }

  render();

  return {
    root,
    input,
    set(value) {
      input.value = value;
      render();
    },
    render,
  };
}

function initSettingsPreview() {
  const settingsRoot = document.querySelector(".settings");
  if (!settingsRoot) return;
  const navTabs = settingsRoot.querySelectorAll("[data-set-tab]");
  const panels = settingsRoot.querySelectorAll("[data-set-panel]");
  const swatches = settingsRoot.querySelectorAll("[data-accent-hex]");
  const mats = settingsRoot.querySelectorAll("[data-material]");

  navTabs.forEach((tab) => {
    tab.addEventListener("click", () => {
      const target = tab.dataset.setTab;
      navTabs.forEach((t) => t.classList.toggle("on", t === tab));
      panels.forEach((p) => {
        p.hidden = p.dataset.setPanel !== target;
      });
    });
  });

  swatches.forEach((sw) => {
    sw.addEventListener("click", () => {
      swatches.forEach((s) => s.classList.toggle("active", s === sw));
      settingsRoot.style.setProperty("--set-accent", sw.dataset.accentHex);
    });
  });

  mats.forEach((card) => {
    card.addEventListener("click", () => {
      mats.forEach((m) => m.classList.toggle("active", m === card));
    });
  });
}

function init() {
  if (window.WCIcons) window.WCIcons.mountSprite();
  hydrateStaticIcons();
  initSettingsPreview();

  const reduceMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const heroSection = document.querySelector(".hero");
  const hero = createLauncher(document.querySelector('[data-launcher="hero"]'), { interactive: true, limit: 6 });

  let heroInView = true;
  if (heroSection && "IntersectionObserver" in window) {
    new IntersectionObserver(
      ([entry]) => {
        heroInView = entry.isIntersecting;
      },
      { rootMargin: "120px 0px" }
    ).observe(heroSection);
  }

  // Auto-typing hero demo — pauses off-screen, on user interaction, and when tab is hidden
  (function autoType() {
    const demos = ["", "vs", "100 usd in eur", "clip", "doc", "ask"];
    const caps = document.querySelectorAll("[data-cap]");
    let stopped = false;
    let timer;

    const later = (fn, ms) => {
      clearTimeout(timer);
      timer = setTimeout(() => {
        if (stopped) return;
        if (!heroInView || document.hidden) {
          later(fn, 600);
          return;
        }
        fn();
      }, ms);
    };

    const stop = () => {
      if (stopped) return;
      stopped = true;
      clearTimeout(timer);
      caps.forEach((c) => c.classList.remove("down"));
      hero.root.classList.remove("closed");
    };

    hero.root.addEventListener("pointerdown", stop);
    hero.input.addEventListener("focus", stop);
    if (reduceMotion) return;

    let d = 1;
    const typeWord = (word, i = 0) => {
      hero.set(word.slice(0, i));
      if (i < word.length) later(() => typeWord(word, i + 1), 80 + Math.random() * 55);
      else later(cycle, 2500);
    };
    const cycle = () => {
      hero.root.classList.add("closed");
      later(() => {
        caps.forEach((c) => c.classList.add("down"));
        window.heroField?.rippleFrom(document.querySelector(".hk"), 1.05);
        later(() => {
          caps.forEach((c) => c.classList.remove("down"));
          hero.set("");
          hero.root.classList.remove("closed");
          const word = demos[d];
          d = (d + 1) % demos.length;
          if (!word) later(cycle, 2600);
          else later(() => typeWord(word), 650);
        }, 200);
      }, 300);
    };
    later(cycle, 2400);

    window.addEventListener("keydown", (e) => {
      const summon =
        (e.key === "/" && !e.ctrlKey) ||
        (e.ctrlKey && e.key.toLowerCase() === "k") ||
        (e.altKey && e.code === "Space");
      if (!summon || e.target === hero.input || window.scrollY > window.innerHeight) return;
      e.preventDefault();
      stop();
      caps.forEach((c) => c.classList.add("down"));
      setTimeout(() => caps.forEach((c) => c.classList.remove("down")), 200);
      window.heroField?.rippleFrom(hero.root, 1.2);
      hero.input.focus({ preventScroll: true });
    });
  })();

  // Live Windows taskbar clock
  (function clock() {
    const t = document.querySelector("[data-clock]");
    const dt = document.querySelector("[data-date]");
    const tick = () => {
      const now = new Date();
      if (t) t.textContent = now.toLocaleTimeString("en-US", { hour: "numeric", minute: "2-digit" });
      if (dt) dt.textContent = now.toLocaleDateString("en-US");
    };
    tick();
    setInterval(tick, 30000);
  })();

  // Scroll-linked subtle desktop perspective tilt — skipped off-screen & dirty-checked
  (function tilt() {
    const desk = document.getElementById("desktop");
    if (!desk || reduceMotion) return;
    let ticking = false;
    let lastTilt = "";
    let lastSc = "";
    const update = () => {
      ticking = false;
      if (!heroInView) return;
      const rect = desk.getBoundingClientRect();
      const vh = window.innerHeight;
      const p = Math.min(Math.max(1 - (rect.top - vh * 0.25) / (vh * 0.6), 0), 1);
      const tVal = `${((1 - p) * 10).toFixed(2)}deg`;
      const sVal = (0.955 + p * 0.045).toFixed(3);
      if (tVal !== lastTilt) {
        desk.style.setProperty("--tilt", tVal);
        lastTilt = tVal;
      }
      if (sVal !== lastSc) {
        desk.style.setProperty("--sc", sVal);
        lastSc = sVal;
      }
    };
    window.addEventListener(
      "scroll",
      () => {
        if (heroInView && !ticking) {
          ticking = true;
          requestAnimationFrame(update);
        }
      },
      { passive: true }
    );
    window.addEventListener("resize", update, { passive: true });
    update();
  })();

  // Nav glass state — only touches DOM when crossing threshold
  const nav = document.getElementById("nav");
  let navScrolled = false;
  const onScroll = () => {
    const next = window.scrollY > 12;
    if (next !== navScrolled) {
      navScrolled = next;
      nav.classList.toggle("scrolled", next);
    }
  };
  window.addEventListener("scroll", onScroll, { passive: true });
  onScroll();

  // Extensions catalog with authentic library & sculpted icons
  const extList = document.getElementById("ext-index");
  if (extList) {
    extList.innerHTML = EXTENSIONS.map((ext) => {
      const style = ext.tint ? ` style="--ic-tint:${ext.tint}"` : "";
      const cls = ext.brand ? "ext-tile ext-tile-brand" : "ext-tile";
      return `<li><span class="${cls}"${style}>${iconSvg(ext.icon)}</span><strong>${escapeHtml(ext.name)}</strong><span class="d">${escapeHtml(ext.desc)}</span></li>`;
    }).join("");
  }

  // Copy terminal command button
  document.querySelectorAll("[data-copy]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(btn.dataset.copy);
        btn.textContent = "Copied";
        btn.classList.add("done");
      } catch {
        btn.textContent = "Press Ctrl+C";
      }
      setTimeout(() => {
        btn.textContent = "Copy";
        btn.classList.remove("done");
      }, 1600);
    });
  });

  // Live hotkey highlighter in Settings preview
  const keyEls = document.querySelectorAll(".keys kbd[data-key]");
  const setKey = (key, down) => {
    const k = key.length === 1 ? key.toLowerCase() : key;
    keyEls.forEach((el) => {
      if (el.dataset.key === k) el.classList.toggle("down", down);
    });
  };
  window.addEventListener("keydown", (e) => {
    if (e.target === hero.input) return;
    setKey(e.key, true);
  });
  window.addEventListener("keyup", (e) => setKey(e.key, false));
  window.addEventListener("blur", () => keyEls.forEach((el) => el.classList.remove("down")));
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", init, { once: true });
} else {
  init();
}
