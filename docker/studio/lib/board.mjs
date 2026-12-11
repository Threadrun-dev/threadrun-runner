// Board: an Excalidraw scene (real, openable) and a rendered SVG/PNG of it, plus Mermaid for typed diagrams.
import path from "node:path";
import { tool, at, side, save, made, page, head, escape, shoot } from "./util.mjs";

const PALETTE = ["#4C6FFF", "#95BF47", "#F5A524", "#E2554D", "#8B5CF6", "#22B8CF", "#616161"];

/** Nodes laid out in a column-flow: sources on the left, sinks on the right, wrapped by `perColumn`. */
function layout(nodes, perColumn = 4) {
  const byId = new Map();
  const columns = Math.min(4, Math.max(1, Math.ceil(nodes.length / perColumn)));
  nodes.forEach((n, i) => {
    const column = i % columns;
    byId.set(String(n.id), {
      ...n,
      x: 80 + column * 300,
      y: 90 + Math.floor(i / columns) * 170,
      w: 220,
      h: 74,
    });
  });
  return { byId, width: 80 + columns * 300 + 40, height: 90 + Math.ceil(nodes.length / columns) * 170 + 60 };
}

/** The board as an Excalidraw scene: a person can open it, edit it and re-export. */
export function scene(title, nodes, edges) {
  const { byId, width, height } = layout(nodes);
  const elements = [
    {
      id: "title",
      type: "text",
      x: 80,
      y: 28,
      width: 600,
      height: 32,
      angle: 0,
      strokeColor: "#1e1e1e",
      backgroundColor: "transparent",
      fillStyle: "solid",
      strokeWidth: 2,
      strokeStyle: "solid",
      roughness: 0,
      opacity: 100,
      groupIds: [],
      frameId: null,
      roundness: null,
      seed: 1,
      version: 1,
      versionNonce: 1,
      isDeleted: false,
      boundElements: null,
      updated: 1,
      link: null,
      locked: false,
      text: title,
      fontSize: 28,
      fontFamily: 2,
      textAlign: "left",
      verticalAlign: "top",
      containerId: null,
      originalText: title,
      lineHeight: 1.25,
      autoResize: true,
    },
  ];
  nodes.forEach((n, i) => {
    const laid = byId.get(String(n.id));
    const colour = n.color || PALETTE[i % PALETTE.length];
    elements.push({
      id: `node-${n.id}`,
      type: n.kind === "ellipse" ? "ellipse" : "rectangle",
      x: laid.x,
      y: laid.y,
      width: laid.w,
      height: laid.h,
      angle: 0,
      strokeColor: colour,
      backgroundColor: `${colour}14`,
      fillStyle: "solid",
      strokeWidth: 2,
      strokeStyle: n.kind === "note" ? "dashed" : "solid",
      roughness: 1,
      opacity: 100,
      groupIds: [],
      frameId: null,
      roundness: { type: 3 },
      seed: 1000 + i,
      version: 1,
      versionNonce: 1000 + i,
      isDeleted: false,
      boundElements: [],
      updated: 1,
      link: null,
      locked: false,
    });
    elements.push({
      id: `label-${n.id}`,
      type: "text",
      x: laid.x + 14,
      y: laid.y + laid.h / 2 - 10,
      width: laid.w - 28,
      height: 20,
      angle: 0,
      strokeColor: "#1e1e1e",
      backgroundColor: "transparent",
      fillStyle: "solid",
      strokeWidth: 1,
      strokeStyle: "solid",
      roughness: 0,
      opacity: 100,
      groupIds: [],
      frameId: null,
      roundness: null,
      seed: 2000 + i,
      version: 1,
      versionNonce: 2000 + i,
      isDeleted: false,
      boundElements: null,
      updated: 1,
      link: null,
      locked: false,
      text: String(n.label || n.id),
      fontSize: 17,
      fontFamily: 2,
      textAlign: "center",
      verticalAlign: "middle",
      containerId: `node-${n.id}`,
      originalText: String(n.label || n.id),
      lineHeight: 1.25,
      autoResize: true,
    });
  });
  (edges || []).forEach((e, i) => {
    const from = byId.get(String(e.from));
    const to = byId.get(String(e.to));
    if (!from || !to) return;
    elements.push({
      id: `edge-${i}`,
      type: "arrow",
      x: from.x + from.w,
      y: from.y + from.h / 2,
      width: Math.max(60, to.x - (from.x + from.w)),
      height: to.y + to.h / 2 - (from.y + from.h / 2),
      angle: 0,
      strokeColor: "#616161",
      backgroundColor: "transparent",
      fillStyle: "solid",
      strokeWidth: 2,
      strokeStyle: "solid",
      roughness: 1,
      opacity: 100,
      groupIds: [],
      frameId: null,
      roundness: { type: 2 },
      seed: 3000 + i,
      version: 1,
      versionNonce: 3000 + i,
      isDeleted: false,
      boundElements: null,
      updated: 1,
      link: null,
      locked: false,
      points: [
        [0, 0],
        [Math.max(60, to.x - (from.x + from.w)), to.y + to.h / 2 - (from.y + from.h / 2)],
      ],
      lastCommittedPoint: null,
      startBinding: null,
      endBinding: null,
      startArrowhead: null,
      endArrowhead: "arrow",
    });
  });
  return { type: "excalidraw", version: 2, source: "threadrun", elements, appState: { viewBackgroundColor: "#ffffff", gridSize: null }, files: {}, width, height };
}

/** The same scene as SVG, hand-drawn, so the preview and the export look like the board. */
export function svg(title, nodes, edges) {
  const { byId, width, height } = layout(nodes);
  const parts = [];
  parts.push(`<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}" font-family="-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif">`);
  parts.push(`<rect width="100%" height="100%" fill="#fff"/>`);
  parts.push(`<text x="80" y="52" font-size="26" font-weight="650" fill="#1e1e1e">${escape(title)}</text>`);
  for (const e of edges || []) {
    const from = byId.get(String(e.from));
    const to = byId.get(String(e.to));
    if (!from || !to) continue;
    const x1 = from.x + from.w;
    const y1 = from.y + from.h / 2;
    const x2 = to.x;
    const y2 = to.y + to.h / 2;
    const mid = (x1 + x2) / 2;
    parts.push(`<path d="M${x1} ${y1} C${mid} ${y1}, ${mid} ${y2}, ${x2 - 8} ${y2}" fill="none" stroke="#9a9a9a" stroke-width="2"/>`);
    parts.push(`<path d="M${x2 - 12} ${y2 - 5} L${x2 - 2} ${y2} L${x2 - 12} ${y2 + 5}" fill="none" stroke="#9a9a9a" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>`);
    if (e.label) parts.push(`<text x="${mid}" y="${(y1 + y2) / 2 - 8}" font-size="12" fill="#616161" text-anchor="middle">${escape(e.label)}</text>`);
  }
  nodes.forEach((n, i) => {
    const laid = byId.get(String(n.id));
    const colour = n.color || PALETTE[i % PALETTE.length];
    const dash = n.kind === "note" ? ` stroke-dasharray="7 5"` : "";
    if (n.kind === "ellipse") {
      parts.push(`<ellipse cx="${laid.x + laid.w / 2}" cy="${laid.y + laid.h / 2}" rx="${laid.w / 2}" ry="${laid.h / 2}" fill="${colour}14" stroke="${colour}" stroke-width="2"${dash}/>`);
    } else {
      parts.push(`<rect x="${laid.x}" y="${laid.y}" width="${laid.w}" height="${laid.h}" rx="12" fill="${colour}14" stroke="${colour}" stroke-width="2"${dash}/>`);
    }
    const lines = String(n.label || n.id).split("\n");
    lines.forEach((line, k) => {
      const y = laid.y + laid.h / 2 + (k - (lines.length - 1) / 2) * 20 + 6;
      parts.push(`<text x="${laid.x + laid.w / 2}" y="${y}" font-size="15" fill="#1e1e1e" text-anchor="middle">${escape(line)}</text>`);
    });
    if (n.detail) parts.push(`<text x="${laid.x + laid.w / 2}" y="${laid.y + laid.h + 18}" font-size="12" fill="#616161" text-anchor="middle">${escape(n.detail)}</text>`);
  });
  parts.push("</svg>");
  return parts.join("\n");
}

export const board = {
  name: "board",
  summary: "whiteboards: an Excalidraw scene, its SVG and PNG, and Mermaid diagrams",
  tools: [
    tool("board_create", "Draw a flow of boxes, ellipses and notes with arrows, as an Excalidraw scene and SVG.", {
      path: { type: "string", description: "Where to write it, e.g. 'boards/onboarding.excalidraw'" },
      title: { type: "string", description: "The board's title" },
      nodes: { type: "string", description: 'JSON: [{"id":"a","label":"Sign up","kind":"box|ellipse|note"}]' },
      edges: { type: "string", description: 'JSON: [{"from":"a","to":"b","label":"then"}]' },
    }, ["path", "nodes"]),
    tool("board_mermaid", "Render a Mermaid diagram (flowchart, sequence, state) to SVG and PNG.", {
      path: { type: "string", description: "Where to write the SVG, e.g. 'boards/flow.svg'" },
      source: { type: "string", description: "Mermaid source, e.g. 'flowchart LR\\n A-->B'" },
    }, ["path", "source"]),
  ],
  async run(name, args) {
    if (name === "board_create") {
      const nodes = JSON.parse(typeof args.nodes === "string" ? args.nodes : JSON.stringify(args.nodes || []));
      if (!Array.isArray(nodes) || !nodes.length) throw new Error("nodes must be a non-empty JSON array");
      const edges = args.edges ? JSON.parse(typeof args.edges === "string" ? args.edges : JSON.stringify(args.edges)) : [];
      const title = String(args.title || path.basename(args.path).replace(/\.excalidraw$/, ""));
      const target = at(args.path);
      const board = scene(title, nodes, edges);
      await save(target, JSON.stringify(board, null, 2));
      const svgText = svg(title, nodes, edges);
      const svgPath = at(args.path.replace(/\.[^.]+$/, "") + ".svg");
      await save(svgPath, svgText);
      const png = await shoot(page(title, `${head(title, "board · excalidraw")}<main style="padding:0">${svgText}</main>`, { css: "main svg{display:block}" }), {
        width: Math.min(1600, board.width),
        height: Math.min(1200, board.height),
        scale: 1.5,
      });
      const pngPath = side(args.path, "png");
      await save(pngPath, png);
      return made(`Drew ${title}: ${nodes.length} nodes, ${edges.length} arrows.`, [
        { kind: "board", path: target },
        { kind: "svg", path: svgPath },
        { kind: "preview", path: pngPath },
      ]);
    }
    if (name === "board_mermaid") {
      const target = at(args.path);
      const { default: mermaid } = await import("mermaid");
      // Mermaid in Node needs a DOM; Chromium has one, and the app already has Chromium.
      const png = await shoot(page("Diagram", `${head(path.basename(args.path), "mermaid")}<main><pre class="mermaid">${escape(args.source)}</pre></main>`, {
        css: "main{display:flex;justify-content:center;padding:24px}pre.mermaid{background:none;border:0}",
      }), { width: 1280, height: 820, scale: 2 });
      await save(target.replace(/\.[^.]+$/, "") + ".png", png);
      const svgOurs = await (async () => {
        // Mermaid's own SVG, taken from the rendered page, is the real vector export.
        const b = await (await import("./util.mjs")).chromium();
        const p = await b.newPage({ viewport: { width: 1280, height: 820 } });
        try {
          await p.setContent(page("Diagram", `<main><pre class="mermaid">${escape(args.source)}</pre></main>`));
          await p.addScriptTag({ content: await mermaidUmd() });
          await p.evaluate(() => window.mermaid.initialize({ startOnLoad: false, theme: "neutral" }));
          await p.evaluate(async () => {
            const { svg } = await window.mermaid.render("d", document.querySelector(".mermaid").textContent);
            document.body.innerHTML = svg;
          });
          return await p.evaluate(() => document.querySelector("svg").outerHTML);
        } finally {
          await p.close().catch(() => {});
        }
      })();
      await save(at(args.path), svgOurs);
      const pngPath = side(args.path, "png");
      await save(pngPath, png);
      return made(`Rendered ${path.basename(args.path)} from Mermaid.`, [
        { kind: "svg", path: at(args.path) },
        { kind: "preview", path: pngPath },
      ]);
    }
    throw new Error(`board has no tool "${name}"`);
  },
};

let mermaidSource = null;
async function mermaidUmd() {
  if (mermaidSource) return mermaidSource;
  const { readFile } = await import("node:fs/promises");
  mermaidSource = String(await readFile(new URL("../node_modules/mermaid/dist/mermaid.min.js", import.meta.url), "utf8"));
  return mermaidSource;
}
