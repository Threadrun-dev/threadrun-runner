// Shared helpers for every studio group: paths, the sidecar convention, and the renderers that need Chromium.
import path from "node:path";
import { spawn } from "node:child_process";
import { mkdir, writeFile } from "node:fs/promises";

/** The workspace root: `/work` in a sandbox, `THREADRUN_STUDIO_WORK` when run by hand. */
export const WORK = process.env.THREADRUN_STUDIO_WORK || (process.env.THREADRUN_STUDIO_DIR ? path.dirname(process.env.THREADRUN_STUDIO_DIR) : process.cwd());
/** Artifacts go in the workspace so the file index, diff and handoff carry them. */
export const REPO = path.join(WORK, "repo");
/** Derived previews stay out of the repo: `.threadrun/` is excluded from the outputs list and from share links. */
export const STUDIO = path.join(WORK, ".threadrun/studio");

export const tool = (name, description, properties = {}, required = []) => ({
  name,
  description,
  inputSchema: { type: "object", properties, required },
});

/** A path inside the workspace, refusing anything that climbs out. */
export function at(rel, base = REPO) {
  const clean = String(rel ?? "").replace(/^\/+/, "");
  const full = path.resolve(base, clean);
  if (!full.startsWith(base + path.sep) && full !== base) throw new Error(`"${rel}" is outside the workspace`);
  return full;
}

/** A sidecar preview path: `.threadrun/studio/<artifact path>.<kind>`. */
export function side(rel, kind) {
  const clean = String(rel ?? "").replace(/^\/+/, "").replace(/\.\.(\/|$)/g, "");
  return path.join(STUDIO, `${clean}.${kind}`);
}

/** Make sure the directory an artifact is about to be written into exists. ffmpeg cannot create it. */
export async function ensureDir(file) {
  const { mkdir } = await import("node:fs/promises");
  await mkdir(path.dirname(file), { recursive: true });
  return file;
}

export async function save(file, data) {
  await mkdir(path.dirname(file), { recursive: true });
  await writeFile(file, data);
  return file;
}

/** What a tool returns: a sentence for the person, the artifact and its preview, as workspace-relative paths. */
export function made(note, files) {
  const list = files.filter(Boolean).map((f) => [f.kind, path.relative(WORK, f.path)]);
  const lines = [note, ...list.map(([kind, p]) => `${kind}: ${p}`)];
  return {
    content: [{ type: "text", text: lines.join("\n") }],
    files: list.map(([kind, p]) => ({ kind, path: p })),
    isError: false,
  };
}

export const slug = (s) =>
  String(s || "untitled")
    .toLowerCase()
    .replace(/\.[a-z0-9]+$/, "")
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 60) || "untitled";

export const escape = (s) =>
  String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);

/* ── Chromium ──────────────────────────────────────────────────────────────────────────────────────────────── */

let browser = null;
/** Playwright's Chromium, from the runner's browser toolchain. Lazily loaded: a group that never draws pays nothing. */
export async function chromium() {
  if (browser) return browser;
  let client;
  try {
    client = await import("playwright");
  } catch {
    throw new Error(
      "This runner has no Chromium for the studio. Turn on the Browser toolchain as well under Settings → Runners.",
    );
  }
  browser = await client.chromium.launch({ headless: true, args: ["--no-sandbox", "--disable-dev-shm-usage", "--font-render-hinting=none"] });
  closeOnExit(browser);
  return browser;
}

/**
 * Chromium outlives the server when nothing tells it to stop, and a sandbox has a process budget: a few hundred
 * unused renderers and `fork` starts failing for the agent's own commands. So the browser dies with this process.
 */
function closeOnExit(b) {
  const stop = () => {
    b.close().catch(() => {});
  };
  process.once("exit", stop);
  for (const signal of ["SIGTERM", "SIGINT", "SIGHUP"]) process.once(signal, () => process.exit(0));
}

async function withPage(fn, options = {}) {
  const b = await chromium();
  const page = await b.newPage({ viewport: { width: options.width || 1440, height: options.height || 900 }, deviceScaleFactor: options.scale || 1 });
  try {
    await page.setContent(options.html || "<body></body>", { waitUntil: "load" });
    return await fn(page);
  } finally {
    await page.close().catch(() => {});
  }
}

/** A PNG of an HTML page, exactly `width`x`height`, at `scale` device pixels per CSS pixel. */
export function shoot(html, { width = 1440, height = 900, scale = 1 } = {}) {
  return withPage((p) => p.screenshot({ type: "png" }), { html, width, height, scale });
}

/** A PDF through Chromium's print path: no LibreOffice, no LaTeX, the same fonts as the preview. */
export function pdf(html, { width = "210mm", height = "297mm" } = {}) {
  return withPage((p) => p.pdf({ width, height, printBackground: true, margin: { top: "16mm", bottom: "16mm", left: "15mm", right: "15mm" } }), { html });
}

/** Runs `fn` in a page and returns its JSON result. Used for canvas encoders that must run in a browser. */
export function evaluate(html, fn, arg) {
  return withPage((p) => p.evaluate(fn, arg), { html });
}

/* ── ffmpeg ────────────────────────────────────────────────────────────────────────────────────────────────── */

const FFMPEG = process.env.THREADRUN_FFMPEG || "ffmpeg";

/** Whether this runner can encode video. `ffmpeg` is LGPL and spawned, never linked into the studio. */
export async function hasFfmpeg() {
  return new Promise((ok) => {
    const p = spawn(FFMPEG, ["-version"], { stdio: "ignore" });
    p.on("error", () => ok(false));
    p.on("exit", (code) => ok(code === 0));
  });
}

/** Runs ffmpeg with argv only: never a shell, and file protocols only, so an input cannot dial out. */
export function ffmpeg(args) {
  return new Promise((ok, no) => {
    const p = spawn(FFMPEG, ["-hide_banner", "-loglevel", "error", "-y", ...args], { stdio: ["ignore", "pipe", "pipe"] });
    let err = "";
    p.stderr.on("data", (d) => (err += d));
    p.on("error", (e) => no(e));
    p.on("exit", (code) => (code === 0 ? ok() : no(new Error(`ffmpeg failed: ${err.trim().slice(0, 400)}`))));
  });
}

/* ── A page in the app's palette, so a preview reads as part of Threadrun ─────────────────────────────────── */

export function page(title, body, { css = "", width = "auto", script = "" } = {}) {
  return `<!doctype html><html><head><meta charset="utf-8"><title>${escape(title)}</title>
<style>
:root{--text:#303030;--text2:#616161;--line:#e3e3e3;--soft:#f7f7f7;--ok:#0c5132;--warn:#4f4700;--crit:#8e0b21;--link:#005bd3}
*{box-sizing:border-box}html,body{margin:0}
body{font:14px/1.55 -apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,"Helvetica Neue",sans-serif;color:var(--text);background:#fff;width:${width}}
header{display:flex;align-items:center;gap:10px;padding:13px 20px;border-bottom:1px solid var(--line);background:var(--soft)}
header .logo{width:20px;height:20px;border-radius:5px;background:#95bf47;color:#1a1a1a;display:grid;place-items:center;font:600 12px/1 inherit}
header b{font-size:13px}
header .tag{margin-left:auto;font:600 11px ui-monospace,SFMono-Regular,Menlo,monospace;color:var(--text2);background:#fff;border:1px solid var(--line);border-radius:6px;padding:2px 7px;white-space:nowrap}
main{padding:22px 24px}
h1{font-size:26px;line-height:1.2;margin:0 0 4px}h2{font-size:18px;margin:24px 0 8px}h3{font-size:15px;margin:18px 0 6px}
p{margin:0 0 12px}small,.muted{color:var(--text2)}
table{border-collapse:collapse;width:100%;font-size:13px}th,td{text-align:left;padding:7px 10px;border-bottom:1px solid var(--line)}
th{font-size:11px;text-transform:uppercase;letter-spacing:.03em;color:var(--text2);font-weight:650}
tbody tr:nth-child(even) td{background:var(--soft)}
.num{text-align:right;font-variant-numeric:tabular-nums}
code{background:var(--soft);border:1px solid var(--line);border-radius:4px;padding:1px 4px;font:12px ui-monospace,SFMono-Regular,Menlo,monospace}
pre{background:var(--soft);border:1px solid var(--line);border-radius:8px;padding:12px;overflow:auto;font:12px/1.5 ui-monospace,SFMono-Regular,Menlo,monospace}
blockquote{margin:0 0 12px;padding:2px 14px;border-left:3px solid var(--line);color:var(--text2)}
img{max-width:100%}
${css}
</style></head><body>${body}${script ? `<script>${script}</script>` : ""}</body></html>`;
}

/** The header every sidecar starts with, so a preview names what made it. */
export const head = (name, tag) =>
  `<header><span class="logo">t</span><b>${escape(name)}</b><span class="tag">${escape(tag)}</span></header>`;
