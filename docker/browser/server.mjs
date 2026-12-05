// Threadrun's browser MCP server.
//
// Runs inside a sandbox (never on the host): Playwright drives a Chromium from the runner's browser toolchain, and a
// tiny HTTP server on port 6080 gives the person a live view they can click and type in. The control plane proxies
// that view at a signed per-thread path, so login and 2FA happen between the person and the site, never through the
// model. Screenshots are written to the workspace and returned as MCP image content.
import http from "node:http";
import net from "node:net";
import path from "node:path";
import readline from "node:readline";
import { randomBytes } from "node:crypto";
import { mkdir, writeFile, readFile, readdir, unlink } from "node:fs/promises";
// Playwright lives in the optional Browser toolchain. Load it lazily so a runner without that toolchain still gets a
// live MCP server that explains what to turn on, instead of a closed connection and an "agent exited" thread.
let chromium = null;
async function playwright() {
  if (chromium) return chromium;
  try {
    ({ chromium } = await import("playwright"));
  } catch {
    throw new Error(
      "The Browser toolchain isn't installed on this runner. Turn on Browser under Settings → Runners and apply, " +
        "or ask an admin to install it, then try again.",
    );
  }
  return chromium;
}

const CHROME = process.env.THREADRUN_BROWSER_CHROME || "";
const DIR = process.env.THREADRUN_BROWSER_DIR || "/work/.threadrun/browser";
const BASE = (process.env.THREADRUN_BROWSER_URL || "").replace(/\/+$/, "");
const VIEW = process.env.THREADRUN_BROWSER_BIND || "0.0.0.0:6080";
const VIEWPORT = { width: 1280, height: 800 };
const SHOT_DIR = path.join(DIR, "shots");
const PROFILE = path.join(DIR, "profile");
const VIEW_PID = path.join(DIR, "view.pid");
// The view's own requests carry this, so a page in the browser can't drive the view from another origin.
const VIEW_TOKEN = randomBytes(16).toString("hex");

let context = null;
let page = null;
let opening = null;
let lastShot = null;
/** The last action the person or the agent took, for the live view caret. */
let lastAction = null;
/** What the model saw last, so a repeat snapshot can return only what changed. */
let lastSnap = { url: null, text: "", elements: new Map() };

// A failed page, a closed socket or a missing browser must never take the MCP server (and the agent's turn) down.
process.on("unhandledRejection", (e) => console.error(`threadrun browser: ${e?.message || e}`));
process.on("uncaughtException", (e) => console.error(`threadrun browser: ${e?.message || e}`));

for (const signal of ["SIGTERM", "SIGINT"]) {
  process.on(signal, async () => {
    try {
      await context?.close();
    } catch {}
    try {
      unlink(VIEW_PID).catch(() => {});
    } catch {}
    process.exit(0);
  });
}

const say = (...parts) => parts.filter(Boolean).join("\n");

function tool(name, description, properties = {}, required = []) {
  return { name, description, inputSchema: { type: "object", properties, required } };
}

const TOOLS = [
  tool(
    "browser_navigate",
    "Open an http(s) URL in this thread's browser. Returns the page title, URL, readable text and its interactive elements, each with a ref for browser_click, browser_type and browser_fill_form. Use it before asking the user about a page.",
    { url: { type: "string", description: "The page to open, e.g. https://www.emag.ro" } },
    ["url"],
  ),
  tool(
    "browser_snapshot",
    "Read the page that is open: title, URL, visible text and a fresh list of interactive elements with refs. After the first snapshot it returns only what changed; pass full=true for everything.",
    { full: { type: "boolean", description: "Return the whole page, not only the changes" } },
  ),
  tool(
    "browser_text",
    "Read more of the open page's visible text. Use offset and limit (characters) when browser_snapshot cut it off.",
    {
      offset: { type: "integer", description: "First character (default 0)" },
      limit: { type: "integer", description: "How many characters (default 6000, at most 20000)" },
    },
  ),
  tool(
    "browser_click",
    "Click an element by its ref from browser_snapshot. Waits for the page to settle, then returns the new snapshot and a screenshot.",
    { ref: { type: "string", description: "The element ref, e.g. e12" } },
    ["ref"],
  ),
  tool(
    "browser_type",
    "Type into a field by ref, replacing what is there. Set submit to press Enter afterward.",
    {
      ref: { type: "string", description: "The field's ref, e.g. e4" },
      text: { type: "string", description: "What to type" },
      submit: { type: "boolean", description: "Press Enter after typing" },
    },
    ["ref", "text"],
  ),
  tool(
    "browser_fill_form",
    "Fill several fields at once, then optionally submit. Use it for registration and checkout forms.",
    {
      fields: {
        type: "array",
        description: "Fields to fill, in order",
        items: {
          type: "object",
          properties: {
            ref: { type: "string", description: "The field's ref" },
            value: { type: "string", description: "The value" },
          },
          required: ["ref", "value"],
        },
      },
      submit: { type: "string", description: "Optional ref of a button to click after filling" },
    },
    ["fields"],
  ),
  tool(
    "browser_select",
    "Choose an option in a select by ref.",
    { ref: { type: "string" }, value: { type: "string", description: "The option's value or label" } },
    ["ref", "value"],
  ),
  tool(
    "browser_press_key",
    "Press a key on the page, such as Enter, Tab, Escape, ArrowDown or Backspace.",
    { key: { type: "string", description: "A Playwright key name, e.g. Enter" } },
    ["key"],
  ),
  tool(
    "browser_scroll",
    "Scroll the page up or down.",
    {
      direction: { type: "string", enum: ["up", "down"] },
      amount: { type: "integer", description: "Pixels (default 600)" },
    },
    ["direction"],
  ),
  tool("browser_back", "Go back to the previous page and return its snapshot."),
  tool(
    "browser_tabs",
    "List, open, select or close tabs.",
    {
      action: { type: "string", enum: ["list", "new", "select", "close"] },
      index: { type: "integer", description: "Tab index for select or close (0 is the first)" },
      url: { type: "string", description: "For new: the page to open" },
    },
    ["action"],
  ),
  tool(
    "browser_login",
    "Open a sign-in page and give the person a live view to sign in themselves. Use it for a username/password \
     prompt, SSO (Okta, Microsoft, Google, Auth0 and the like), a one-time code, a CAPTCHA or a bank \
     confirmation: they type into the live view, so nothing secret goes through you. Ask them to use the live view, \
     wait, and after they say they are done call browser_login_done.",
    { url: { type: "string", description: "The sign-in page (default: the page that is open)" } },
  ),
  tool("browser_login_done", "The person finished in the live view: read the page and continue."),
  tool(
    "browser_shot",
    "Take a screenshot of the page and return it, with the page snapshot.",
  ),
];

function fail(message) {
  return { content: [{ type: "text", text: message }], isError: true };
}

function privateHost(host) {
  const h = host.toLowerCase().replace(/\.$/, "");
  if (h === "localhost" || h.endsWith(".localhost") || h.endsWith(".local") || h === "threadrun" || h.endsWith(".internal")) return true;
  // Numeric hosts Chromium would resolve (2130706433, 127.1, 0x7f000001) are loopback/private too.
  if (/^(0x[0-9a-f]+|\d+)(\.(0x[0-9a-f]+|\d+)){0,3}$/i.test(h)) {
    const ip = net.isIP(h);
    if (!ip) return true;
  }
  const ip = net.isIP(h);
  if (!ip) return false;
  if (ip === 4) {
    const [a, b] = h.split(".").map(Number);
    return (
      a === 0 ||
      a === 10 ||
      a === 127 ||
      (a === 100 && b >= 64 && b <= 127) ||
      (a === 169 && b === 254) ||
      (a === 172 && b >= 16 && b <= 31) ||
      (a === 192 && b === 168) ||
      a >= 224
    );
  }
  const v = h.replace(/^\[|\]$/g, "").toLowerCase();
  return v.startsWith("::") || v.startsWith("fc") || v.startsWith("fd") || v.startsWith("fe80");
}

function guarded(raw) {
  const url = new URL(String(raw || "").trim());
  if (url.protocol !== "http:" && url.protocol !== "https:") throw new Error("only http and https pages can be opened");
  if (url.username || url.password) throw new Error("put credentials in the page itself, not in the URL");
  if (privateHost(url.hostname)) throw new Error(`${url.hostname} is a local or private address; only public sites`);
  return url;
}

/// Chromium doesn't read HTTPS_PROXY on its own: without this it can't leave an internal sandbox network, and it
/// would ignore the runner's egress allowlist.
function proxyOptions() {
  const raw = process.env.HTTPS_PROXY || process.env.HTTP_PROXY || "";
  if (!raw) return null;
  try {
    const u = new URL(raw);
    const server = `${u.protocol}//${u.host}`;
    const username = decodeURIComponent(u.username);
    const password = decodeURIComponent(u.password);
    return username ? { server, username, password } : { server };
  } catch {
    return null;
  }
}

/// Blocks a page's requests to the runner, the sandbox network or the metadata service, including redirects and
/// subresources the first URL check can't see.
async function guardRequests(browserContext) {
  await browserContext.route("**/*", (route) => {
    try {
      const u = new URL(route.request().url());
      if (u.protocol !== "http:" && u.protocol !== "https:") {
        return u.protocol === "file:" ? route.abort("blockedbyclient") : route.continue();
      }
      if (!privateHost(u.hostname)) return route.continue();
    } catch {}
    return route.abort("blockedbyclient");
  });
}

async function launch() {
  const chromium = await playwright();
  await mkdir(PROFILE, { recursive: true });
  await mkdir(SHOT_DIR, { recursive: true });
  // The sandbox runs us under Xvfb, so Chromium has a display and looks like a browser a person started: headless
  // Chrome is refused outright by some sites (Cloudflare, DataDome), whatever its exit address. Without a display
  // (running this file by hand) it stays headless.
  const headful = !!process.env.DISPLAY;
  const options = {
    headless: !headful,
    viewport: VIEWPORT,
    args: [
      "--no-sandbox",
      "--disable-dev-shm-usage",
      "--no-first-run",
      "--no-default-browser-check",
      // Playwright enables automation mode by default; its `navigator.webdriver` and switches are what sites test.
      "--disable-blink-features=AutomationControlled",
      ...(headful ? [] : ["--disable-gpu"]),
    ],
    ignoreDefaultArgs: ["--enable-automation"],
    env: { ...process.env },
  };
  if (CHROME) options.executablePath = CHROME;
  const proxy = proxyOptions();
  if (proxy) options.proxy = proxy;
  try {
    context = await chromium.launchPersistentContext(PROFILE, options);
  } catch (e) {
    // A stopped Chromium can leave its profile locked; neither lock holds data.
    await Promise.all(["SingletonLock", "SingletonCookie", "SingletonSocket"].map((f) => unlink(path.join(PROFILE, f)).catch(() => {})));
    context = await chromium.launchPersistentContext(PROFILE, options);
  }
  // Pages can check this before any of our scripts run; a browser a person started reports false.
  await context.addInitScript(() => {
    Object.defineProperty(navigator, "webdriver", { get: () => undefined });
  });
  await guardRequests(context);
  page = context.pages()[0] || (await context.newPage());
  page.on("crash", () => {
    // The next tool call (or live frame) starts a fresh browser instead of failing forever.
    context = null;
    page = null;
  });
  context.on("page", (p) => {
    page = p;
  });
  context.setDefaultTimeout(15000);
  page.setDefaultTimeout(15000);
}

async function open() {
  if (context) {
    try {
      const pages = context.pages().filter((p) => !p.isClosed());
      if (pages.length) {
        if (!page || page.isClosed()) page = pages[0];
        return;
      }
    } catch {}
    await context.close().catch(() => {});
    context = null;
    page = null;
  }
  // The live view asks for a frame and the status at once on load; one launch, not two on the same profile.
  opening ||= launch().finally(() => {
    opening = null;
  });
  await opening;
}

/** A crashed Chromium is replaced on the next call instead of killing this MCP server. */
async function restart() {
  await context?.close().catch(() => {});
  (context = null), (page = null), (opening = null);
  lastSnap = { url: null, text: "", elements: new Map() };
}

async function settle() {
  await page.waitForLoadState("domcontentloaded", { timeout: 10000 }).catch(() => {});
  await page.waitForLoadState("networkidle", { timeout: 4000 }).catch(() => {});
}

/** A compact accessibility-ish view: visible text plus the elements an agent can act on, with stable refs. */
async function inspect(limit = 2500) {
  return await page.evaluate((limit) => {
    const visible = (el) => {
      const r = el.getBoundingClientRect();
      const s = getComputedStyle(el);
      return r.width > 0 && r.height > 0 && s.visibility !== "hidden" && s.display !== "none";
    };
    const selector =
      "a,button,input,textarea,select,[role=button],[role=link],[role=checkbox],[role=radio]," +
      "[role=tab],[role=combobox],[role=menuitem],[contenteditable=true]";
    let n = 0;
    const elements = [...document.querySelectorAll(selector)]
      .filter(visible)
      .slice(0, 80)
      .map((el) => {
        const ref = el.dataset.threadrunRef || `e${++n}`;
        el.dataset.threadrunRef = ref;
        const tag = el.tagName.toLowerCase();
        // Password values are masked on screen; a field the person typed into is theirs, and its screenshot waits.
        const masked = el.type === "password";
        const typed = el.getAttribute("data-threadrun-private") === "1";
        const role =
          el.getAttribute("role") ||
          (tag === "a" ? "link" : tag === "button" ? "button" : tag === "select" ? "combobox" :
            tag === "textarea" ? "textbox" : tag === "input"
              ? (el.type === "checkbox" ? "checkbox" : el.type === "radio" ? "radio" : el.type === "submit" || el.type === "button" ? "button" : "textbox")
              : el.isContentEditable ? "textbox" : "");
        const name = (el.getAttribute("aria-label") || el.getAttribute("placeholder") ||
          (masked || typed ? "" : el.innerText || el.value) || el.getAttribute("name") || "")
          .trim().replace(/\s+/g, " ").slice(0, 120);
        // Anything the person typed in the live view, and every password field, stays out of the model's context.
        const secret = masked || typed;
        return {
          ref, role, name, tag,
          type: el.getAttribute("type") || "",
          value: secret ? "" : String(el.value || "").slice(0, 80),
          private: secret,
          typed,
          href: el.href || "",
          checked: !!el.checked,
          disabled: !!el.disabled,
        };
      });
    return {
      title: document.title,
      url: location.href,
      text: (document.body?.innerText || "").replace(/\n{3,}/g, "\n\n").slice(0, limit),
      elements,
      hasSecret: elements.some((e) => e.typed),
    };
  }, limit);
}

async function trimShots() {
  const files = (await readdir(SHOT_DIR).catch(() => [])).filter((f) => f.endsWith(".jpg")).sort();
  for (const f of files.slice(0, Math.max(0, files.length - 50))) await unlink(path.join(SHOT_DIR, f)).catch(() => {});
}

async function observe(limit = 2500, withImage = false, full = false) {
  await open();
  const info = await inspect(limit);
  const current = new Map();
  for (const e of info.elements) {
    current.set(e.ref,
      `[${e.ref}] ${e.role}${e.name ? ` "${e.name}"` : ""}${e.value ? ` value="${e.value}"` : ""}` +
        `${e.private ? " (private)" : ""}${e.href ? ` href="${e.href}"` : ""}${e.checked ? " checked" : ""}` +
        `${e.disabled ? " disabled" : ""}`);
  }
  const same = !full && lastSnap.url === info.url;
  const lines = [`Title: ${info.title}`, `URL: ${info.url}`, ""];
  if (!same) {
    lines.push(info.text || "(no visible text)", "", "Elements:");
    if (!current.size) lines.push("(none)");
    lines.push(...current.values());
  } else {
    // Repeated snapshots are mostly the same page: send only what changed, and say how to ask for everything.
    const oldText = new Set(lastSnap.text.split("\n"));
    const changed = (info.text || "").split("\n").filter((l) => l.trim() && !oldText.has(l));
    if (changed.length) lines.push("New text:", ...changed);
    const newEls = [...current].filter(([ref, line]) => lastSnap.elements.get(ref) !== line).map(([, line]) => line);
    const gone = [...lastSnap.elements.keys()].filter((ref) => !current.has(ref));
    if (newEls.length) lines.push("New or changed elements:", ...newEls);
    if (gone.length) lines.push(`Gone: ${gone.join(", ")}`);
    if (!changed.length && !newEls.length && !gone.length) lines.push("The page is unchanged.");
    lines.push("(Only changes are shown. Use browser_snapshot with full=true for the whole page.)");
  }
  lastSnap = { url: info.url, text: info.text || "", elements: current };
  const content = [{ type: "text", text: lines.join("\n") }];
  // One screenshot per navigation is enough for the model; the person sees every frame in the live view.
  if (withImage && !info.hasSecret) {
    const shot = await page.screenshot({ type: "jpeg", quality: 55 });
    lastShot = shot;
    const name = `step-${Date.now()}.jpg`;
    await writeFile(path.join(SHOT_DIR, name), shot).catch(() => {});
    await trimShots();
    content.push({ type: "image", data: shot.toString("base64"), mimeType: "image/jpeg" });
  }
  return { content, isError: false };
}

function element(ref) {
  const value = String(ref || "").trim();
  if (!/^e\d+$/.test(value)) throw new Error(`bad element ref ${JSON.stringify(value)}; use a ref from browser_snapshot`);
  return page.locator(`[data-threadrun-ref="${value}"]`).first();
}

const SECRET = "That field asks for a secret (a password, one-time code, card detail or CAPTCHA). Call browser_login " +
  "and let the person type it in the live view; never type it yourself.";
/** A field only the person may fill: the agent's typing is refused before anything is entered. */
async function secretField(el) {
  return el.evaluate((node) => {
    if (!["INPUT", "TEXTAREA"].includes(node.tagName)) return false;
    if (node.getAttribute("type") === "password") return true;
    if (/current-password|new-password|one-time-code/i.test(node.getAttribute("autocomplete") || "")) return true;
    const attrs = ["name", "id", "placeholder", "aria-label"].map((a) => node.getAttribute(a) || "").join(" ");
    return /password|passcode|one[- ]?time|verification code|security code|card number|cvc|cvv|captcha/i.test(attrs);
  }).catch(() => false);
}
/** The same rule for whatever the page has focused, so a click then keypress cannot enter a secret either. */
async function focusedSecret() {
  return page.evaluate(() => {
    const node = document.activeElement;
    if (!node || !["INPUT", "TEXTAREA"].includes(node.tagName)) return false;
    if (node.getAttribute("type") === "password") return true;
    if (/current-password|new-password|one-time-code/i.test(node.getAttribute("autocomplete") || "")) return true;
    const attrs = ["name", "id", "placeholder", "aria-label"].map((a) => node.getAttribute(a) || "").join(" ");
    return /password|passcode|one[- ]?time|verification code|security code|card number|cvc|cvv|captcha/i.test(attrs);
  }).catch(() => false);
}

/** Records where an agent action landed, so the live view can draw a caret there. */
async function noteAction(action, x, y, text) {
  lastAction = { action, x: Math.round(x), y: Math.round(y), text: text ? String(text).slice(0, 80) : "", at: Date.now() };
}
async function noteElement(action, ref, text) {
  try {
    const box = await element(ref).boundingBox();
    if (box) await noteAction(action, box.x + box.width / 2, box.y + box.height / 2, text);
  } catch {}
}

async function go(url, timeout = 30000) {
  try {
    await page.goto(url.href, { waitUntil: "domcontentloaded", timeout });
  } catch (e) {
    const message = String(e?.message || e);
    if (/ERR_(TUNNEL|PROXY)_CONNECTION_FAILED|ERR_BLOCKED_BY_CLIENT/.test(message)) {
      throw new Error(
        `The runner's network policy blocked ${url.hostname}. Stop and ask the person to allow it in Settings → ` +
          `Governance → Network egress (or the thread's blocked-sites notice). Wait for them to confirm before trying ` +
          `again; do not navigate elsewhere or continue until they confirm.`,
      );
    }
    throw e;
  }
}

async function call(name, args) {
  for (let attempt = 0; ; attempt++) {
    try {
      await open();
      return await runTool(name, args);
    } catch (e) {
      if (attempt > 0 || !/closed|crash|Target page|browser has been closed/i.test(String(e?.message || e))) throw e;
      await restart();
    }
  }
}

async function runTool(name, args) {
  switch (name) {
    case "browser_navigate": {
      const url = guarded(args.url);
      await go(url);
      await noteAction("navigate", VIEWPORT.width / 2, 36, url.href);
      await settle();
      return observe(2500, true);
    }
    case "browser_snapshot": {
      return observe(2500, false, !!args.full);
    }
    case "browser_text": {
      const offset = Math.max(0, Number(args.offset) || 0);
      const limit = Math.min(20000, Math.max(1, Number(args.limit) || 6000));
      const text = await page.evaluate(() => document.body?.innerText || "");
      const body = text.slice(offset, offset + limit);
      const more = offset + limit < text.length ? `\n\n[${text.length - offset - limit} characters left; use browser_text with offset=${offset + limit}]` : "";
      return { content: [{ type: "text", text: `URL: ${page.url()}\n\n${body}${more}` }], isError: false };
    }
    case "browser_click": {
      await noteElement("click", args.ref);
      await element(args.ref).click({ timeout: 10000 });
      await settle();
      return observe();
    }
    case "browser_type": {
      const el = element(args.ref);
      if (await secretField(el)) return fail(SECRET);
      await noteElement("type", args.ref, String(args.text ?? ""));
      await el.fill(String(args.text ?? ""));
      if (args.submit) await el.press("Enter");
      await settle();
      return observe();
    }
    case "browser_fill_form": {
      const fields = args.fields || [];
      for (const field of fields) if (await secretField(element(field.ref))) return fail(SECRET);
      const first = fields[0];
      if (first) await noteElement("fill", first.ref, String(first.value ?? ""));
      for (const field of fields) await element(field.ref).fill(String(field.value ?? ""));
      if (args.submit) await element(args.submit).click({ timeout: 10000 });
      await settle();
      return observe();
    }
    case "browser_select": {
      await noteElement("select", args.ref, String(args.value));
      await element(args.ref).selectOption({ label: String(args.value) }).catch(async () => {
        await element(args.ref).selectOption(String(args.value));
      });
      await settle();
      return observe();
    }
    case "browser_press_key": {
      if (await focusedSecret()) return fail(SECRET);
      await noteAction("key", VIEWPORT.width / 2, VIEWPORT.height / 2, String(args.key || "Enter"));
      await page.keyboard.press(String(args.key || "Enter"));
      await settle();
      return observe();
    }
    case "browser_scroll": {
      const amount = Math.abs(Number(args.amount) || 600);
      await noteAction("scroll", VIEWPORT.width / 2, VIEWPORT.height / 2, args.direction === "up" ? "up" : "down");
      await page.mouse.wheel(0, args.direction === "up" ? -amount : amount);
      await page.waitForTimeout(400);
      return observe();
    }
    case "browser_back": {
      await noteAction("back", VIEWPORT.width / 2, 36);
      await page.goBack({ waitUntil: "domcontentloaded", timeout: 20000 });
      await settle();
      return observe();
    }
    case "browser_tabs": {
      if (args.action === "new") {
        page = await context.newPage();
        if (args.url) await go(guarded(args.url));
        return observe();
      }
      if (args.action === "select") {
        const pages = context.pages();
        const i = Math.max(0, Math.min(pages.length - 1, Number(args.index) || 0));
        page = pages[i];
        await page.bringToFront();
        return observe();
      }
      if (args.action === "close") {
        const pages = context.pages();
        const i = Math.max(0, Math.min(pages.length - 1, Number(args.index) || 0));
        if (pages.length > 1) await pages[i].close();
        page = context.pages()[0] || (await context.newPage());
        return observe();
      }
      return {
        content: [{
          type: "text",
          text: context.pages().map((p, i) => `${i}: ${p.url()}`).join("\n"),
        }],
        isError: false,
      };
    }
    case "browser_shot": {
      return observe(2500, true);
    }
    case "browser_login": {
      if (args.url) await go(guarded(args.url));
      await settle();
      if (!BASE) return fail("The runner has no public address for the live view. Set phone access or use the desktop app.");
      const url = `${BASE}/login`;
      return {
        content: [{
          type: "text",
          text: `The person can sign in at ${url}\n\nAsk them to open it, sign in (including any identity provider such as Okta, Microsoft, Google or Auth0, a one-time code or a CAPTCHA) and say when they are done. Do not ask for their password or code: they type into the live view, not into the chat. If the provider needs a passkey, a native device prompt or an email magic link, the live view may not complete it; ask them to use a method that gives a code. While a field you typed in is on the page, snapshots leave its value out and return no screenshot. Password fields are masked. Wait for them, then call browser_login_done and read the page before continuing.`,
        }],
        isError: false,
      };
    }
    case "browser_login_done": {
      await settle();
      return observe();
    }
    default:
      return fail(`unknown tool ${name}`);
  }
}

const PAGE = `<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Threadrun browser</title>
<style>
 body{margin:0;background:#111;color:#eee;font:14px system-ui,sans-serif}
 header{display:flex;gap:8px;align-items:center;padding:8px 12px;background:#1b1b1b;position:sticky;top:0;z-index:3}
 #u{flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:#9ad}
 #stage{position:relative;width:100%;max-width:1280px;margin:0 auto;background:#fff;touch-action:none}
 #shot{display:block;width:100%;cursor:crosshair;user-select:none;-webkit-user-drag:none}
 #caret{position:absolute;width:18px;height:18px;margin:-9px 0 0 -9px;border:2px solid #fff;border-radius:50%;
   box-shadow:0 0 0 2px #005bd3,0 2px 8px rgba(0,0,0,.45);pointer-events:none;opacity:0;transition:opacity .2s,left .18s,top .18s}
 #caret.on{opacity:1}
 #caret:after{content:"";position:absolute;left:50%;top:50%;width:4px;height:4px;margin:-2px 0 0 -2px;border-radius:50%;background:#005bd3}
 #act{position:absolute;right:10px;bottom:10px;max-width:70%;padding:6px 10px;border-radius:8px;background:rgba(0,0,0,.72);
   color:#fff;font:12px/16px ui-monospace,monospace;pointer-events:none;opacity:0;transition:opacity .2s}
 #act.on{opacity:1}
 .hint{color:#8a8a8a;font-size:12px;white-space:nowrap}
 @media (max-width:600px){.hint{display:none}}
 #drop{position:fixed;inset:0;display:none;place-items:center;background:rgba(0,0,0,.55);z-index:9;font-size:16px;pointer-events:none}
 #drop.on{display:grid}
</style>
<header><b>Threadrun browser</b><span id="u"></span><span id="s">connecting…</span><span class="hint">Click and type; drag files to upload; sign in here when asked</span></header>
<div id="stage"><img id="shot" alt="The page in the thread's browser"><div id="caret"></div><div id="act"></div></div>
<div id="drop">Drop files into the page</div>
<script>
 const TOKEN="__TOKEN__", VW=1280, VH=800;
 const img=document.getElementById('shot'), caret=document.getElementById('caret'), act=document.getElementById('act');
 const stage=document.getElementById('stage'), drop=document.getElementById('drop');
 let down=null, moved=false, lastAct=0, frameUrl=null;
 async function frame(){try{const r=await fetch('frame.jpg?token='+TOKEN+'&t='+Date.now(),{cache:'no-store'});if(r.ok){const next=URL.createObjectURL(await r.blob());img.src=next;if(frameUrl)URL.revokeObjectURL(frameUrl);frameUrl=next;}}catch(e){} }
 async function status(){
  try{const r=await fetch('status?token='+TOKEN,{cache:'no-store'});if(r.ok){
   const j=await r.json();document.getElementById('u').textContent=j.url;document.getElementById('s').textContent='live';
   if(j.action && j.action.at && j.action.at>lastAct){lastAct=j.action.at;show(j.action);}
  }}catch(e){document.getElementById('s').textContent='offline';}
 }
 function show(a){
  if(a.x==null||a.y==null)return;
  caret.style.left=(a.x*100/VW)+'%';caret.style.top=(a.y*100/VH)+'%';caret.classList.add('on');
  act.textContent=a.action+(a.text?': '+a.text:'');act.classList.add('on');
  clearTimeout(show.t);show.t=setTimeout(()=>{caret.classList.remove('on');act.classList.remove('on');},1800);
 }
 async function input(body){await fetch('input?token='+TOKEN,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(body)});setTimeout(frame,250);}
 function at(e){const r=img.getBoundingClientRect();return {x:Math.max(0,Math.min(VW-1,(e.clientX-r.left)*VW/r.width)),y:Math.max(0,Math.min(VH-1,(e.clientY-r.top)*VH/r.height))};}
 img.addEventListener('pointerdown',e=>{const p=at(e);down=p;moved=false;img.setPointerCapture(e.pointerId);input({type:'pointerdown',...p,button:e.button});});
 img.addEventListener('pointermove',e=>{if(!down)return;const p=at(e);if(Math.abs(p.x-down.x)+Math.abs(p.y-down.y)>4)moved=true;if(moved)input({type:'pointermove',...p});});
 img.addEventListener('pointerup',e=>{const p=at(e);if(down&&moved)input({type:'drag',from:down,to:p,steps:12});else input({type:'click',...p});down=null;});
 img.addEventListener('contextmenu',e=>{e.preventDefault();const p=at(e);input({type:'click',...p,button:'right'});});
 img.addEventListener('wheel',e=>{e.preventDefault();const p=at(e);input({type:'wheel',...p,dx:e.deltaX,dy:e.deltaY});},{passive:false});
 function readFile(f){return new Promise((ok,no)=>{const r=new FileReader();r.onload=()=>ok({name:f.name,mime:f.type||'application/octet-stream',data:String(r.result).split(',')[1]||''});r.onerror=no;r.readAsDataURL(f);});}
 stage.addEventListener('dragover',e=>{e.preventDefault();drop.classList.add('on');});
 stage.addEventListener('dragleave',()=>drop.classList.remove('on'));
 stage.addEventListener('drop',async e=>{e.preventDefault();drop.classList.remove('on');const p=at(e);const files=await Promise.all([...e.dataTransfer.files].slice(0,8).map(readFile));if(files.length)input({type:'drop',...p,files});});
 function key(k,m){input({type:'key',key:k,modifiers:m||[]});}
 const ALLOWED=new Set(['Enter','Tab','Backspace','Escape','ArrowUp','ArrowDown','ArrowLeft','ArrowRight','Delete','Home','End','PageUp','PageDown','Space']);
 window.addEventListener('keydown',e=>{
  if(['Control','Shift','Alt','Meta'].includes(e.key))return;
  const mods=[];if(e.ctrlKey)mods.push('Control');if(e.shiftKey)mods.push('Shift');if(e.altKey)mods.push('Alt');if(e.metaKey)mods.push('Meta');
  const printable=e.key.length===1&&!e.ctrlKey&&!e.metaKey;
  if(!printable&&!ALLOWED.has(e.key)&&!mods.length)return;
  e.preventDefault();key(e.key===' '?'Space':e.key,mods);
 });
 setInterval(frame,500); setInterval(status,500); frame(); status();
</script>`;

function readBody(req) {
  return new Promise((resolve, reject) => {
    let body = "";
    req.on("data", (c) => {
      body += c;
      if (body.length > 8 << 20) reject(new Error("too large"));
    });
    req.on("end", () => resolve(body));
    req.on("error", reject);
  });
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/// A sandbox can be reused before an older MCP child has exited; it would keep port 6080 and make this one
/// crash (the agent then sees "Connection closed"). Stop the browser MCP recorded for this workspace first.
/// This process and the shells that launched it. `xvfb-run` is its parent and its command line names the script,
/// so without this it would kill its own display helper.
async function ancestors() {
  const seen = new Set([process.pid]);
  let pid = process.pid;
  for (let i = 0; i < 8; i++) {
    try {
      const stat = await readFile(`/proc/${pid}/stat`, "utf8");
      const end = stat.lastIndexOf(")");
      const ppid = Number(stat.slice(end + 2).split(" ")[1]);
      if (!Number.isInteger(ppid) || ppid <= 1 || seen.has(ppid)) break;
      seen.add(ppid);
      pid = ppid;
    } catch {
      break;
    }
  }
  return seen;
}

/// A process's start time in clock ticks, for telling a stale sibling from this one.
async function startTime(pid) {
  try {
    const stat = await readFile(`/proc/${pid}/stat`, "utf8");
    const end = stat.lastIndexOf(")");
    return Number(stat.slice(end + 2).split(" ")[19]);
  } catch {
    return Infinity;
  }
}

async function stopPreviousView() {
  // Old versions did not write a pid file: look for their processes in /proc too. A sandbox has one live view,
  // and leaving a browser MCP or its Chromium behind is what made the next thread see "Connection closed".
  const pids = new Set();
  const skip = await ancestors();
  const mine = await startTime(process.pid);
  try {
    const pid = Number((await readFile(VIEW_PID, "utf8")).trim());
    if (Number.isInteger(pid) && pid > 1 && !skip.has(pid) && (await startTime(pid)) < mine) pids.add(pid);
  } catch {}
  try {
    for (const name of await readdir("/proc")) {
      if (!/^\d+$/.test(name)) continue;
      const pid = Number(name);
      if (pid <= 1 || skip.has(pid)) continue;
      let cmd = "";
      try {
        cmd = await readFile(`/proc/${pid}/cmdline`, "utf8");
      } catch {
        continue;
      }
      const isMcp =
        cmd.includes("node") &&
        (cmd.includes("browser-app/server.mjs") || cmd.includes("/opt/toolchains/browser/app/server.mjs"));
      if ((isMcp || cmd.includes(`user-data-dir=${PROFILE}`)) && (await startTime(pid)) < mine) {
        pids.add(pid);
      }
    }
  } catch {}
  for (const pid of pids) {
    try {
      process.kill(pid, "SIGTERM");
    } catch {}
  }
  for (let i = 0; i < 20 && pids.size; i++) {
    for (const pid of [...pids]) {
      try {
        process.kill(pid, 0);
      } catch {
        pids.delete(pid);
      }
    }
    if (pids.size) await sleep(50);
  }
  for (const pid of pids) {
    try {
      process.kill(pid, "SIGKILL");
    } catch {}
  }
  await sleep(100);
}

async function startView() {
  await stopPreviousView();
  const [host, port] = VIEW.split(":");
  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url || "/", "http://view.local");
      if (req.method === "GET" && (url.pathname === "/" || url.pathname === "/login")) {
        res.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" });
        return res.end(PAGE.replace("__TOKEN__", VIEW_TOKEN));
      }
      // Everything else is the view's own polling and input: reject it without the token, so a page in the
      // browser can't click or type into the live view from another origin.
      if (url.searchParams.get("token") !== VIEW_TOKEN) return res.writeHead(401).end("bad view token");
      if (req.method === "GET" && url.pathname === "/frame.jpg") {
        await open();
        const shot = await page.screenshot({ type: "jpeg", quality: 70 });
        lastShot = shot;
        res.writeHead(200, { "content-type": "image/jpeg", "cache-control": "no-store" });
        return res.end(shot);
      }
      if (req.method === "GET" && url.pathname === "/status") {
        await open();
        res.writeHead(200, { "content-type": "application/json", "cache-control": "no-store" });
        return res.end(JSON.stringify({ url: page.url(), title: await page.title(), scrollY: await page.evaluate(() => window.scrollY), action: lastAction }));
      }
      if (req.method === "POST" && url.pathname === "/input") {
        await open();
        const body = JSON.parse((await readBody(req)) || "{}");
        const x = Math.max(0, Math.min(VIEWPORT.width - 1, Number(body.x) || 0));
        const y = Math.max(0, Math.min(VIEWPORT.height - 1, Number(body.y) || 0));
        const mark = () => page.evaluate(({ x, y }) => {
          const el = document.elementFromPoint(x, y);
          if (el && (el.matches("input,textarea,[contenteditable=true]") || el.isContentEditable)) {
            el.setAttribute("data-threadrun-private", "1");
          }
        }, { x, y }).catch(() => {});
        if (body.type === "pointerdown") {
          await noteAction("press", x, y);
          await page.mouse.move(x, y);
          await page.mouse.down({ button: body.button === "right" ? "right" : "left" });
        } else if (body.type === "pointermove") {
          await page.mouse.move(x, y);
        } else if (body.type === "click") {
          await noteAction("click", x, y);
          await mark();
          await page.mouse.click(x, y, { button: body.button === "right" ? "right" : "left" });
        } else if (body.type === "drag") {
          const from = body.from || { x, y }, to = body.to || { x, y };
          const fx = Number(from.x) || x, fy = Number(from.y) || y, tx = Number(to.x) || x, ty = Number(to.y) || y;
          await noteAction("drag", tx, ty);
          await page.mouse.move(fx, fy);
          await page.mouse.down();
          const steps = Math.max(4, Math.min(40, Number(body.steps) || 12));
          for (let i = 1; i <= steps; i++) await page.mouse.move(fx + ((tx - fx) * i) / steps, fy + ((ty - fy) * i) / steps);
          await page.mouse.up();
        } else if (body.type === "text") {
          await page.evaluate(() => {
            const el = document.activeElement;
            if (el && el !== document.body) el.setAttribute("data-threadrun-private", "1");
          }).catch(() => {});
          await noteAction("type", x, y, String(body.text || ""));
          await page.keyboard.insertText(String(body.text || "").slice(0, 2000));
        } else if (body.type === "key") {
          const allowed = new Set(["Enter", "Tab", "Backspace", "Escape", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Delete", "Home", "End", "PageUp", "PageDown", "Space"]);
          const key = String(body.key || "").replace("Space", " ");
          if (!allowed.has(String(body.key)) && !/^[a-z0-9]$/i.test(key)) return res.writeHead(400).end("key not allowed");
          const mods = (body.modifiers || []).filter((m) => ["Control", "Shift", "Alt", "Meta"].includes(m));
          for (const m of mods) await page.keyboard.down(m);
          await page.keyboard.press(key);
          for (const m of mods.reverse()) await page.keyboard.up(m);
        } else if (body.type === "wheel") {
          await noteAction("scroll", x || VIEWPORT.width / 2, y || VIEWPORT.height / 2, Number(body.dy) < 0 ? "up" : "down");
          await page.mouse.move(x || VIEWPORT.width / 2, y || VIEWPORT.height / 2);
          await page.mouse.wheel(Math.max(-4000, Math.min(4000, Number(body.dx) || 0)), Math.max(-4000, Math.min(4000, Number(body.dy) || 0)));
          await page.waitForTimeout(250);
        } else if (body.type === "drop") {
          const files = (body.files || []).slice(0, 8).map((f) => ({ name: String(f.name || "file"), mime: String(f.mime || "application/octet-stream"), data: String(f.data || "") }));
          await noteAction("drop", x, y, files.map((f) => f.name).join(", "));
          await page.evaluate(({ x, y, files }) => {
            const dt = new DataTransfer();
            for (const f of files) {
              const bytes = Uint8Array.from(atob(f.data), (c) => c.charCodeAt(0));
              dt.items.add(new File([bytes], f.name, { type: f.mime }));
            }
            const el = document.elementFromPoint(x, y) || document.body;
            for (const type of ["dragenter", "dragover", "drop"]) {
              el.dispatchEvent(new DragEvent(type, { bubbles: true, cancelable: true, dataTransfer: dt, clientX: x, clientY: y }));
            }
          }, { x, y, files });
        } else {
          return res.writeHead(400).end("unknown input");
        }
        res.writeHead(204, { "cache-control": "no-store" });
        return res.end();
      }
      res.writeHead(404).end("not found");
    } catch (e) {
      res.writeHead(500, { "content-type": "text/plain" });
      res.end(String(e?.message || e));
    }
  });
  server.on("error", (e) => {
    // Keep the MCP connection alive: the tools still work; only the live view is unavailable.
    console.error(`threadrun browser view: ${e.code || "error"} ${e.message || e}`);
  });
  server.listen(Number(port) || 6080, host || "0.0.0.0", () => {
    writeFile(VIEW_PID, String(process.pid)).catch(() => {});
  });
}

startView().catch((e) => console.error(`threadrun browser: view: ${e?.message || e}`));

const rl = readline.createInterface({ input: process.stdin });
for await (const line of rl) {
  let msg;
  try {
    msg = JSON.parse(line);
  } catch {
    continue;
  }
  if (!("id" in msg)) continue;
  let result;
  try {
    switch (msg.method) {
      case "initialize":
        result = {
          protocolVersion: msg.params?.protocolVersion || "2024-11-05",
          capabilities: { tools: {} },
          serverInfo: { name: "threadrun-browser", version: process.env.THREADRUN_VERSION || "1" },
          instructions:
            "This is the thread's browser. Use browser_navigate to open a page, then act on the refs from " +
            "browser_snapshot/browser_navigate. When a site asks for a password, one-time code, CAPTCHA or " +
            "payment confirmation or an identity-provider sign-in, call browser_login: it gives the person a live " +
            "view, and they type the secret or finish the sign-in themselves. Do not click Google, Microsoft, " +
            "GitHub or SSO buttons yourself: call browser_login and let the person choose. When the network policy " +
            "blocks a host, stop, name the host, ask the person to allow it, and wait for them to confirm before " +
            "trying again. Never ask for or repeat a password. If a page crashes or closes, call browser_snapshot " +
            "or browser_navigate again; the MCP server restarts Chromium. Never use bash, curl or the live view URL " +
            "to check or restart the browser, and never restart the sandbox for a browser failure. The live view " +
            "is for the person. Screenshots are returned for the person to see.",
        };
        break;
      case "ping":
        result = {};
        break;
      case "tools/list":
        result = { tools: TOOLS };
        break;
      case "tools/call": {
        const name = msg.params?.name;
        const args = msg.params?.arguments || {};
        result = await call(name, args);
        break;
      }
      default:
        process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32601, message: "method not found" } }) + "\n");
        continue;
    }
  } catch (e) {
    result = fail(String(e?.message || e));
  }
  process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result }) + "\n");
}
