// Design: a scene of frames, text and shapes, laid out at a fixed size, exported as SVG and PNG,
// with the colour and type tokens the scene used so the next artifact matches this one.
import path from "node:path";
import { tool, at, side, save, made, page, head, escape, shoot } from "./util.mjs";

const DEFAULT_TOKENS = {
  ink: "#1B1B1B",
  body: "#5A5A5A",
  brand: "#4C6FFF",
  accent: "#95BF47",
  surface: "#FFFFFF",
  soft: "#F4F5F7",
  radius: 14,
  font: "-apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif",
};

/** The scene as SVG. Text wraps inside its box at the given width, so a heading never runs off the canvas. */
export function draw(elements, tokens, width, height) {
  const t = { ...DEFAULT_TOKENS, ...(tokens || {}) };
  const out = [`<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}">`];
  out.push(`<rect width="100%" height="100%" fill="${t.surface}"/>`);
  for (const e of elements || []) {
    const kind = String(e.type || "box");
    const fill = e.fill || "none";
    if (kind === "box" || kind === "card") {
      out.push(
        `<rect x="${e.x}" y="${e.y}" width="${e.w}" height="${e.h}" rx="${e.radius ?? t.radius}" fill="${fill}"` +
          `${e.stroke ? ` stroke="${e.stroke}"` : ""} stroke-width="${e.strokeWidth ?? 1}"/>`,
      );
    } else if (kind === "circle") {
      out.push(`<circle cx="${e.x + e.w / 2}" cy="${e.y + e.h / 2}" r="${Math.min(e.w, e.h) / 2}" fill="${fill}"${e.stroke ? ` stroke="${e.stroke}"` : ""}/>`);
    } else if (kind === "line") {
      out.push(`<line x1="${e.x}" y1="${e.y}" x2="${e.x + e.w}" y2="${e.y + e.h}" stroke="${e.stroke || t.body}" stroke-width="${e.strokeWidth ?? 1.5}"${e.dash ? ` stroke-dasharray="${e.dash}"` : ""}/>`);
    } else if (kind === "image") {
      if (e.href) out.push(`<image x="${e.x}" y="${e.y}" width="${e.w}" height="${e.h}" href="${escape(e.href)}" preserveAspectRatio="xMidYMid slice"/>`);
      else out.push(`<rect x="${e.x}" y="${e.y}" width="${e.w}" height="${e.h}" rx="${e.radius ?? t.radius}" fill="${t.soft}"/>`);
    }
    if (e.text) {
      const size = Number(e.size) || (kind === "title" ? 44 : kind === "kicker" ? 13 : 18);
      const weight = e.weight || (kind === "title" ? 680 : kind === "kicker" ? 650 : 400);
      const colour = e.color || (kind === "kicker" ? t.brand : kind === "body" ? t.body : t.ink);
      const spacing = e.letterSpacing ?? (kind === "kicker" ? 1.6 : 0);
      const x = kind === "kicker" ? e.x + (e.dx || 0) : e.x + (e.w || 0) / 2;
      const anchor = kind === "kicker" ? "start" : e.align === "left" ? "start" : e.align === "right" ? "end" : "middle";
      const lines = wrap(String(e.text), e.w || width - e.x * 2, size, weight);
      const lh = size * 1.22;
      const top = e.y + (e.h ? e.h / 2 : 0) - ((lines.length - 1) * lh) / 2;
      lines.forEach((line, i) => {
        out.push(
          `<text x="${x}" y="${top + i * lh + size * 0.35}" font-size="${size}" font-weight="${weight}" fill="${colour}"` +
            ` text-anchor="${anchor}" font-family="${escape(e.font || t.font)}"${spacing ? ` letter-spacing="${spacing}"` : ""}${kind === "kicker" ? " text-transform=\"uppercase\"" : ""}>${escape(line)}</text>`,
        );
      });
    }
    if (e.under) {
      out.push(`<text x="${e.x + e.w / 2}" y="${e.y + e.h + 24}" font-size="14" fill="${t.body}" text-anchor="middle">${escape(e.under)}</text>`);
    }
  }
  out.push("</svg>");
  return out.join("\n");
}

/** Rough word wrap by average glyph width: 0.52em for sans, 0.5 for serif. Good enough for a poster. */
function wrap(text, maxWidth, size, weight) {
  const perChar = size * (weight > 600 ? 0.54 : 0.5);
  const max = Math.max(6, Math.floor(maxWidth / perChar));
  const lines = [];
  let line = "";
  for (const word of text.split(/\s+/)) {
    if (!line) line = word;
    else if ((line + " " + word).length <= max) line += " " + word;
    else {
      lines.push(line);
      line = word;
    }
  }
  if (line) lines.push(line);
  return lines.slice(0, 8);
}

export const design = {
  name: "design",
  summary: "design: a laid-out scene as SVG and @2x PNG, with the tokens it used",
  tools: [
    tool("design_board", "Lay out a design scene (title, body, cards, shapes) and export SVG, PNG and its tokens.", {
      path: { type: "string", description: "Where to write it, e.g. 'design/launch-hero.svg'" },
      elements: { type: "string", description: 'JSON: [{"type":"title","x":80,"y":120,"w":620,"h":80,"text":"…"}]' },
      width: { type: "number", description: "Canvas width (default 1440)" },
      height: { type: "number", description: "Canvas height (default 900)" },
      tokens: { type: "string", description: 'JSON colour tokens, e.g. {"brand":"#4C6FFF"}' },
    }, ["path", "elements"]),
    tool("design_export", "Re-export a design scene at another scale or size.", {
      path: { type: "string", description: "The .svg to export" },
      scale: { type: "number", description: "Device pixels per CSS pixel (default 2)" },
      out: { type: "string", description: "Where to write the PNG (default: beside the .svg)" },
    }, ["path"]),
  ],
  async run(name, args) {
    if (name === "design_board") {
      const elements = JSON.parse(typeof args.elements === "string" ? args.elements : JSON.stringify(args.elements || []));
      if (!Array.isArray(elements) || !elements.length) throw new Error("elements must be a non-empty JSON array");
      const width = Number(args.width) || 1440;
      const height = Number(args.height) || 900;
      const tokens = args.tokens ? JSON.parse(typeof args.tokens === "string" ? args.tokens : JSON.stringify(args.tokens)) : {};
      const used = { ...DEFAULT_TOKENS, ...tokens };
      const svgText = draw(elements, used, width, height);
      const target = at(args.path);
      await save(target, svgText);
      const png = await shoot(page(path.basename(args.path), `<main style="padding:0;margin:0">${svgText}</main>`, {
        css: "body{margin:0}main{margin:0;padding:0}svg{display:block}",
        width,
      }), { width, height, scale: 2 });
      const pngPath = side(args.path, "png");
      await save(pngPath, png);
      const tokensPath = side(args.path, "tokens.json");
      await save(tokensPath, JSON.stringify(used, null, 2));
      return made(`Laid out ${path.basename(target)}: ${elements.length} elements on ${width}x${height}.`, [
        { kind: "design", path: target },
        { kind: "preview", path: pngPath },
        { kind: "tokens", path: tokensPath },
      ]);
    }
    if (name === "design_export") {
      const { readFile } = await import("node:fs/promises");
      const svgText = String(await readFile(at(args.path), "utf8"));
      const box = svgText.match(/width="(\d+)" height="(\d+)"/) || [];
      const width = Number(box[1]) || 1440;
      const height = Number(box[2]) || 900;
      const scale = Math.min(4, Math.max(1, Number(args.scale) || 2));
      const png = await shoot(page("export", `<main style="padding:0;margin:0">${svgText}</main>`, { css: "body{margin:0}main{margin:0;padding:0}svg{display:block}" }), { width, height, scale });
      const out = args.out ? at(args.out) : side(args.path, "png");
      await save(out, png);
      return made(`Exported ${path.relative(at("."), out)} at ${width * scale}x${height * scale}.`, [{ kind: "preview", path: out }]);
    }
    throw new Error(`design has no tool "${name}"`);
  },
};
