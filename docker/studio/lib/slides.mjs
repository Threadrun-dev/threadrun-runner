// Slides: a .pptx through pptxgenjs, a reveal-style HTML deck, and one PNG per slide for the Files tab.
import path from "node:path";
import { tool, at, side, save, made, page, head, escape, shoot } from "./util.mjs";

const THEMES = {
  midnight: { bg: "14161A", fg: "F4F5F7", muted: "A9B0BA", accent: "95BF47", paper: false },
  paper: { bg: "FBFAF7", fg: "1F1F1F", muted: "6B6B6B", accent: "1F6FEB", paper: true },
  accent: { bg: "101B2D", fg: "FFFFFF", muted: "9FB3C8", accent: "F5A524", paper: false },
};

/** `## Title` starts a slide; the lines until the next `##` are its body. */
export function parse(md) {
  const slides = [];
  let cur = null;
  for (const line of String(md || "").split("\n")) {
    const h = line.match(/^#{1,2}\s+(.+)$/);
    if (h) {
      if (cur) slides.push(cur);
      cur = { title: h[1].trim(), body: [] };
    } else if (cur) {
      cur.body.push(line);
    } else if (line.trim()) {
      cur = { title: "", body: [line] };
    }
  }
  if (cur) slides.push(cur);
  return slides.slice(0, 60).map((s) => {
    const lines = s.body.join("\n").trim();
    const bullets = s.body.filter((l) => /^\s*[-*]\s+/.test(l)).map((l) => l.replace(/^\s*[-*]\s+/, "").trim());
    const paras = s.body.filter((l) => l.trim() && !/^\s*[-*]\s+/.test(l) && !/^\s*\d+\.\s+/.test(l)).map((l) => l.trim());
    const steps = s.body.filter((l) => /^\s*\d+\.\s+/.test(l)).map((l) => l.replace(/^\s*\d+\.\s+/, "").trim());
    return { title: s.title, bullets, paras, steps, lines };
  });
}

const inline = (t) =>
  escape(t)
    .replace(/`([^`]+)`/g, "<code>$1</code>")
    .replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>")
    .replace(/\*([^*]+)\*/g, "<em>$1</em>")
    .replace(/\[([^\]]+)\]\(([^)]+)\)/g, '<a href="$2">$1</a>');

function slideBody(s) {
  const parts = [];
  if (s.bullets.length) parts.push(`<ul>${s.bullets.map((b) => `<li>${inline(b)}</li>`).join("")}</ul>`);
  if (s.steps.length) parts.push(`<ol>${s.steps.map((b) => `<li>${inline(b)}</li>`).join("")}</ol>`);
  if (s.paras.length) parts.push(s.paras.map((p) => `<p>${inline(p)}</p>`).join(""));
  if (!parts.length && s.lines) parts.push(`<p>${inline(s.lines)}</p>`);
  return parts.join("");
}

/** The deck as an HTML page; also used for one-slide PNGs, so the two never drift. */
export function deckHtml(name, slides, theme, { single = false } = {}) {
  const t = THEMES[theme] || THEMES.midnight;
  const body = slides
    .map(
      (s, i) => `<section class="slide${i === 0 && !single ? " title" : ""}">
      ${s.title ? `<h2>${escape(s.title)}</h2>` : ""}
      ${slideBody(s)}
      <span class="n">${String(i + 1).padStart(2, "0")}</span>
    </section>`,
    )
    .join("");
  return page(name, `${single ? "" : head(name, `deck · ${slides.length} slides`)}<main class="deck">${body}</main>`, {
    css: `
      body{background:#${t.bg}}
      ${single ? "header{display:none}main.deck{padding:0}" : ""}
      main.deck{padding:0;display:flex;flex-direction:column;gap:1px}
      .slide{background:#${t.bg};color:#${t.fg};min-height:${single ? "560px" : "520px"};padding:54px 62px;position:relative;display:flex;flex-direction:column;justify-content:center}
      .slide h2{font-size:38px;line-height:1.14;margin:0 0 20px;font-weight:650;letter-spacing:-.02em;color:#${t.fg}}
      .slide.title h2{font-size:52px}
      .slide ul,.slide ol{margin:0 0 0 0;padding-left:24px;font-size:20px;line-height:1.62;color:#${t.fg}}
      .slide li{margin:0 0 9px}
      .slide li::marker{color:#${t.accent}}
      .slide ol li::marker{color:#${t.accent};font-weight:650}
      .slide p{font-size:19px;line-height:1.6;color:#${t.muted};margin:0 0 10px;max-width:64ch}
      .slide strong{color:#${t.accent}}
      .slide code{background:rgba(127,127,127,.18);border:0;color:#${t.fg}}
      .slide .n{position:absolute;right:42px;bottom:30px;font:600 11px ui-monospace,Menlo,monospace;color:#${t.muted};letter-spacing:.16em}
    `,
  });
}

/** The deck as the .pptx: same content, Word-level fonts, one column. */
async function powerPoint(name, slides, theme) {
  const { default: PptxGenJS } = await import("pptxgenjs");
  const t = THEMES[theme] || THEMES.midnight;
  const deck = new PptxGenJS();
  deck.layout = "LAYOUT_16x9";
  deck.author = "Threadrun";
  deck.title = name;
  slides.forEach((s, i) => {
    const slide = deck.addSlide();
    slide.background = { color: t.bg };
    const top = i === 0 && s.title ? 2.5 : 0.6;
    if (s.title) {
      slide.addText(s.title, { x: 0.7, y: top, w: 11.9, h: 1.1, fontSize: i === 0 ? 40 : 30, bold: true, color: t.fg, fontFace: "Helvetica Neue" });
    }
    const rows = [];
    for (const b of s.bullets) rows.push({ text: b, options: { bullet: { code: "2022" } } });
    for (const b of s.steps) rows.push({ text: b, options: { bullet: { type: "number" } } });
    for (const p of s.paras) rows.push({ text: p, options: { bullet: false } });
    if (!rows.length && s.lines) rows.push({ text: s.lines, options: { bullet: false } });
    if (rows.length) {
      slide.addText(rows, { x: 0.85, y: top + 1.2, w: 11.4, h: 4.6, fontSize: 17, color: t.fg, fontFace: "Helvetica Neue", lineSpacing: 27, valign: "top" });
    }
    slide.addText(String(i + 1).padStart(2, "0"), { x: 12.2, y: 6.9, w: 0.5, h: 0.25, fontSize: 10, color: t.muted, align: "right" });
  });
  return deck.write({ outputType: "nodebuffer" });
}

export const slides = {
  name: "slides",
  summary: "decks: .pptx, a reveal-style HTML deck, and a PNG per slide",
  tools: [
    tool("slides_create", "Build a deck from markdown: the .pptx, an HTML deck and a PNG per slide.", {
      path: { type: "string", description: "Where to write it, e.g. 'decks/q4-review.pptx'" },
      title: { type: "string", description: "The deck's title, on the first slide" },
      markdown: { type: "string", description: "Slides: '## Title' starts one; lines under it are its body" },
      theme: { type: "string", enum: ["midnight", "paper", "accent"], description: "Default 'midnight'" },
    }, ["path", "markdown"]),
    tool("slides_add", "Add slides to a deck this thread already built.", {
      path: { type: "string", description: "The .pptx to extend" },
      markdown: { type: "string", description: "The extra slides, as in slides_create" },
    }, ["path", "markdown"]),
  ],
  async run(name, args) {
    const theme = args.theme || "midnight";
    const parsed = parse(args.markdown);
    if (!parsed.length) throw new Error("no slides: start each one with '## Title'");
    const title = String(args.title || path.basename(args.path).replace(/\.pptx$/, ""));
    const target = at(args.path);
    const pptx = await powerPoint(title, parsed, theme);
    await save(target, pptx);
    const previewPath = side(args.path, "html");
    await save(previewPath, deckHtml(title, parsed, theme));
    const files = [{ kind: "deck", path: target }, { kind: "preview", path: previewPath }];
    // The first six slides as images: what the Files tab and a handoff show without opening anything.
    for (let i = 0; i < Math.min(parsed.length, 6); i++) {
      const png = side(args.path, `slide-${String(i + 1).padStart(2, "0")}.png`);
      await save(png, await shoot(deckHtml(title, [parsed[i]], theme, { single: true }), { width: 1120, height: 630, scale: 1.4 }));
      files.push({ kind: "slide", path: png });
    }
    return made(`Built ${path.basename(target)}: ${parsed.length} slides, ${theme} theme.`, files);
  },
};
