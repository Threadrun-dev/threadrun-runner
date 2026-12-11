// Docs: a real .docx, an optional PDF, and the HTML sidecar the Files tab frames.
import { Document, Packer, Paragraph, TextRun, HeadingLevel, Table, TableRow, TableCell, WidthType, BorderStyle } from "docx";
import { marked } from "marked";
import { tool, at, side, save, made, page, head, escape, pdf } from "./util.mjs";

const HEADING = { 1: HeadingLevel.HEADING_1, 2: HeadingLevel.HEADING_2, 3: HeadingLevel.HEADING_3 };

/** Markdown inline to docx runs: **bold**, *italic*, `code`, [links](url). */
function runs(md) {
  const out = [];
  let last = 0;
  for (const m of md.matchAll(/(\*\*[^*]+\*\*|\*[^*]+\*|`[^`]+`|\[[^\]]+\]\([^)]+\))/g)) {
    if (m.index > last) out.push(new TextRun(md.slice(last, m.index)));
    const t = m[0];
    if (t.startsWith("**")) out.push(new TextRun({ text: t.slice(2, -2), bold: true }));
    else if (t.startsWith("`")) out.push(new TextRun({ text: t.slice(1, -1), font: "Consolas", size: 19 }));
    else if (t.startsWith("*")) out.push(new TextRun({ text: t.slice(1, -1), italics: true }));
    else {
      const [, label, href] = t.match(/\[([^\]]+)\]\(([^)]+)\)/);
      out.push(new TextRun({ text: label, underline: {} }), new TextRun({ text: ` ${href}`, color: "616161", size: 19 }));
    }
    last = m.index + t.length;
  }
  if (last < md.length) out.push(new TextRun(md.slice(last)));
  return out.length ? out : [new TextRun("")];
}

/** Markdown to Word paragraphs, lists and tables. */
function blocks(md) {
  const out = [];
  for (const tok of marked.lexer(String(md || ""))) {
    if (tok.type === "heading") {
      out.push(new Paragraph({ heading: HEADING[tok.depth] || HEADING[3], children: runs(tok.text), spacing: { before: 240, after: 80 } }));
    } else if (tok.type === "paragraph") {
      out.push(new Paragraph({ children: runs(tok.text), spacing: { after: 140 }, alignment: "both" }));
    } else if (tok.type === "list") {
      for (const item of tok.items) {
        out.push(
          new Paragraph({
            children: runs(item.text),
            bullet: tok.ordered ? undefined : { level: 0 },
            numbering: tok.ordered ? { reference: "numbers", level: 0 } : undefined,
            spacing: { after: 60 },
          }),
        );
      }
    } else if (tok.type === "code") {
      out.push(
        new Paragraph({
          children: tok.text.split("\n").flatMap((line, i) => (i ? [new TextRun({ break: 1 }), new TextRun({ text: line, font: "Consolas", size: 18 })] : [new TextRun({ text: line, font: "Consolas", size: 18 })])),
          shading: { fill: "F7F7F7" },
          spacing: { before: 60, after: 160 },
        }),
      );
    } else if (tok.type === "table") {
      out.push(
        new Table({
          width: { size: 100, type: WidthType.PERCENTAGE },
          rows: [
            new TableRow({
              tableHeader: true,
              children: tok.header.map((h) => new TableCell({ children: [new Paragraph({ children: runs(h.text) })], shading: { fill: "F2F2F2" } })),
            }),
            ...tok.rows.map(
              (row) => new TableRow({ children: row.map((c) => new TableCell({ children: [new Paragraph({ children: runs(c.text) })] })) }),
            ),
          ],
        }),
        new Paragraph({ text: "", spacing: { after: 140 } }),
      );
    } else if (tok.type === "blockquote") {
      out.push(new Paragraph({ children: runs(tok.text), indent: { left: 320 }, border: { left: { style: BorderStyle.SINGLE, size: 12, color: "D0D0D0", space: 8 } }, spacing: { after: 140 } }));
    } else if (tok.type === "hr") {
      out.push(new Paragraph({ text: "", border: { bottom: { style: BorderStyle.SINGLE, size: 6, color: "E3E3E3" } }, spacing: { after: 180 } }));
    }
  }
  return out;
}

/** The sidecar: the same markdown, in the app's type scale, so the Files tab shows what the .docx holds. */
function html(name, title, md) {
  const body = marked.parse(String(md || ""));
  return page(name, `${head(name, "Word · .docx")}
    <main class="doc">${title ? `<h1>${escape(title)}</h1>` : ""}${body}</main>`, {
    css: `
      main.doc{max-width:74ch;padding:28px 32px}
      .doc h1{font-size:27px;letter-spacing:-.01em;margin:0 0 14px}
      .doc h2{font-size:19px;margin:26px 0 8px}
      .doc h3{font-size:15px;margin:20px 0 6px}
      .doc p{margin:0 0 13px;text-align:justify}
      .doc ul,.doc ol{margin:0 0 13px;padding-left:22px}
      .doc li{margin:0 0 5px}
      .doc table{margin:14px 0 18px}
      .doc table td{text-align:left;white-space:normal}
      .doc blockquote{margin:0 0 14px;padding:2px 14px;border-left:3px solid var(--line);color:var(--text2)}
      .doc hr{border:0;border-top:1px solid var(--line);margin:22px 0}
    `,
  });
}

export const docs = {
  name: "docs",
  summary: "documents: .docx, .pdf, markdown, and the HTML the Files tab frames",
  tools: [
    tool("docs_create", "Write a Word document from markdown, with a PDF and an HTML preview beside it.", {
      path: { type: "string", description: "Where to write it, e.g. 'reports/q4-retainer.docx'" },
      title: { type: "string", description: "The document's title, above the body" },
      markdown: { type: "string", description: "The body: headings, paragraphs, lists, tables, code" },
      pdf: { type: "boolean", description: "Also export a PDF (default true)" },
    }, ["path", "markdown"]),
    tool("docs_from_markdown", "Turn a markdown file already in the workspace into a Word document.", {
      path: { type: "string", description: "The .md file to convert" },
      out: { type: "string", description: "Where to write the .docx (default: same name)" },
    }, ["path"]),
  ],
  async run(name, args) {
    if (name === "docs_create") {
      const target = at(args.path);
      const md = String(args.markdown || "");
      if (md.length > 400_000) throw new Error("that document is over 400k characters; split it into sections");
      const title = String(args.title || "").trim();
      const doc = new Document({
        creator: "Threadrun",
        title: title || undefined,
        numbering: { config: [{ reference: "numbers", levels: [{ level: 0, format: "decimal", text: "%1.", alignment: "left" }] }] },
        styles: { default: { document: { run: { font: "Georgia", size: 22 } } } },
        sections: [{ properties: {}, children: blocks(md) }],
      });
      await save(target, await Packer.toBuffer(doc));
      const previewPath = side(args.path, "html");
      await save(previewPath, html(args.path, title, md));
      const files = [{ kind: "document", path: target }, { kind: "preview", path: previewPath }];
      if (args.pdf !== false) {
        const pdfPath = at(args.path.replace(/\.[a-z]+$/, "") + ".pdf");
        await save(pdfPath, await pdf(html(args.path, title, md)));
        files.push({ kind: "pdf", path: pdfPath });
      }
      return made(`Wrote ${args.path}: ${md.trim().split(/\s+/).length} words.`, files);
    }
    if (name === "docs_from_markdown") {
      const { readFile } = await import("node:fs/promises");
      const source = at(args.path);
      let md;
      try {
        md = String(await readFile(source, "utf8"));
      } catch {
        throw new Error(`no ${args.path} in the workspace`);
      }
      return docs.run("docs_create", { path: args.out || args.path.replace(/\.md$/, "") + ".docx", markdown: md });
    }
    throw new Error(`docs has no tool "${name}"`);
  },
};
