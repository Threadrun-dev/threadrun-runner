// Sheets: a real .xlsx through exceljs, a preview table, and CSV.
// exceljs writes formulas but never computes them, so a formula's value is computed here with a small evaluator
// over the cells we wrote. The preview shows the computed value; the .xlsx keeps the formula for Excel to recalc.
import path from "node:path";
import { tool, at, side, save, made, page, head, escape } from "./util.mjs";

const col = (i) => {
  let s = "";
  for (let n = i + 1; n > 0; n = Math.floor((n - 1) / 26)) s = String.fromCharCode(65 + ((n - 1) % 26)) + s;
  return s;
};
const cellRef = (r, c) => `${col(c)}${r + 1}`;

/** Rows from a JSON array of arrays, an array of objects, or CSV text. */
export function rows(input) {
  if (Array.isArray(input)) {
    if (input.length && typeof input[0] === "object" && !Array.isArray(input[0])) {
      const keys = Object.keys(input[0]);
      return { header: keys, body: input.map((o) => keys.map((k) => o[k] ?? "")) };
    }
    if (!input.length) return { header: [], body: [] };
    return { header: input[0].map(String), body: input.slice(1) };
  }
  const text = String(input || "").trim();
  if (!text) return { header: [], body: [] };
  const lines = text.split(/\r?\n/).filter((l) => l.trim());
  const parse = (line) => {
    const out = [];
    let cur = "";
    let quoted = false;
    for (let i = 0; i < line.length; i++) {
      const ch = line[i];
      if (ch === '"' && quoted && line[i + 1] === '"') {
        cur += '"';
        i++;
      } else if (ch === '"') quoted = !quoted;
      else if (ch === "," && !quoted) {
        out.push(cur);
        cur = "";
      } else cur += ch;
    }
    out.push(cur);
    return out;
  };
  return { header: parse(lines[0]), body: lines.slice(1).map(parse) };
}

/** A cell as exceljs should hold it: numbers, formulas, percent and currency as they read. */
export function typed(v) {
  if (v === null || v === undefined || v === "") return null;
  if (typeof v === "number") return v;
  const t = String(v).trim();
  if (/^=/.test(t)) return { formula: t.slice(1) };
  const money = t.match(/^\$?\s*(-?\d[\d,]*\.?\d*)$/);
  if (money) {
    const n = Number(money[1].replace(/,/g, ""));
    if (Number.isFinite(n)) return n;
  }
  if (/^-?\d+(\.\d+)?%$/.test(t)) return { formula: `(${t.slice(0, -1)})/100` };
  return t;
}

/** The tiny formula evaluator the preview needs: SUM, AVERAGE, MIN, MAX, COUNT and + - * / over ranges. */
export function evaluate(grid) {
  const values = new Map();
  const ref = (c, r) => `${col(c)}${r + 1}`;
  const num = (v) => (typeof v === "number" ? v : Number(String(v ?? "").replace(/[$,]/g, "")) || 0);
  const range = (a, b) => {
    const m = (s) => s.match(/^([A-Z]+)(\d+)$/);
    const [, ca, ra] = m(a);
    const [, cb, rb] = m(b);
    const from = (s) => s.split("").reduce((n, ch) => n * 26 + (ch.charCodeAt(0) - 64), 0) - 1;
    const out = [];
    for (let r = Number(ra) - 1; r <= Number(rb) - 1; r++) {
      for (let c = from(ca); c <= from(cb); c++) out.push(values.get(ref(c, r)) ?? 0);
    }
    return out;
  };
  const calc = (f, seen) => {
    if (seen.size > 40) throw new Error("formula loop");
    const expr = f.replace(/^=/, "").trim();
    const fn = expr.match(/^(SUM|AVERAGE|AVG|MIN|MAX|COUNT)\(([^)]*)\)$/i);
    if (fn) {
      const args = fn[2].split(",").flatMap((a) => {
        const t = a.trim();
        const r = t.match(/^([A-Z]+\d+):([A-Z]+\d+)$/);
        if (r) return range(r[1], r[2]);
        return [num(resolve(t, seen))];
      });
      const nums = args.map(num);
      switch (fn[1].toUpperCase()) {
        case "SUM": return nums.reduce((a, b) => a + b, 0);
        case "AVERAGE": case "AVG": return nums.length ? nums.reduce((a, b) => a + b, 0) / nums.length : 0;
        case "MIN": return Math.min(...nums);
        case "MAX": return Math.max(...nums);
        default: return nums.length;
      }
    }
    // + - * / and parentheses over refs and literals.
    let js = expr.replace(/[A-Z]+\d+/g, (r) => String(num(resolve(r, seen))));
    if (!/^[\d\s+\-*/().]+$/.test(js)) return expr;
    try {
      return Function(`"use strict";return (${js})`)();
    } catch {
      return expr;
    }
  };
  const resolve = (r, seen) => {
    if (values.has(r)) return values.get(r);
    if (seen.has(r)) throw new Error(`loop at ${r}`);
    const v = cells.get(r);
    if (v && typeof v === "object" && v.formula) {
      seen.add(r);
      const got = calc(v.formula, seen);
      values.set(r, got);
      return got;
    }
    return v ?? 0;
  };
  // cells: ref -> raw. Formulas first pass fills non-formula values.
  return { values, calc, resolve };
}

/** Read a sheet into a grid of strings, computing formulas rather than trusting the cached value. */
export async function grid(input) {
  const { default: ExcelJS } = await import("exceljs");
  const book = new ExcelJS.Workbook();
  await book.xlsx.readFile(input);
  return book.worksheets.map((ws) => {
    const sheet = names(ws);
    return { sheet, rows: matrix(ws, sheet) };
  });
}

const names = (ws) => ws.name;
function matrix(ws) {
  const rowsOut = [];
  ws.eachRow({ includeEmpty: false }, (row, r) => {
    const cells = [];
    row.eachCell({ includeEmpty: true }, (c, i) => cells[i - 1] = c.value);
    rowsOut[r - 1] = cells;
  });
  return rowsOut.filter(Boolean);
}

function tableHtml(name, sheet, header, body, computed) {
  const head_ = header.map((h) => `<th>${escape(h)}</th>`).join("");
  const trs = body
    .map((r, i) => {
      const tds = r
        .map((v, c) => {
          const key = cellRef(i + 1, c);
          const shown = computed && computed.has(key) ? computed.get(key) : v;
          const isNum = typeof shown === "number";
          return `<td class="${isNum ? "num" : ""}">${escape(isNum ? (Math.round(shown * 100) / 100).toLocaleString("en-US") : shown ?? "")}</td>`;
        })
        .join("");
      return `<tr>${tds}</tr>`;
    })
    .join("");
  return page(name, `${head(name, `sheet · ${sheet}`)}<main>${`<table><thead><tr>${head_}</tr></thead><tbody>${trs}</tbody></table>`}
    <p class="muted" style="margin:14px 0 0">Values are computed by the studio; Excel recalculates on open.</p></main>`, {
    css: `main{padding:0}table{font-size:12.5px}th:first-child,td:first-child{position:sticky;left:0;background:#fff;font-weight:600}
          tbody tr:nth-child(even) td:first-child{background:var(--soft)}
          th,td{border-right:1px solid var(--line);max-width:280px;overflow:hidden;text-overflow:ellipsis}`,
  });
}

export const sheets = {
  name: "sheets",
  summary: "spreadsheets: .xlsx with live formulas, CSV, and a computed preview table",
  tools: [
    tool("sheets_create", "Create an Excel workbook from rows, with formulas, CSV and a preview table.", {
      path: { type: "string", description: "Where to write it, e.g. 'models/budget.xlsx'" },
      columns: { type: "string", description: "Column headers, comma separated" },
      rows: { type: "string", description: "Rows as JSON, an array of arrays or objects, or CSV text" },
      formulas: { type: "string", description: 'Formulas as JSON: [{"cell":"C10","formula":"=SUM(C2:C9)"}]' },
      sheet: { type: "string", description: "Sheet name (default 'Sheet1')" },
    }, ["path", "rows"]),
    tool("sheets_read", "Read a sheet as computed rows: formulas are evaluated, not taken from the cache.", {
      path: { type: "string", description: "The .xlsx to read" },
      sheet: { type: "string", description: "Sheet name (default: the first)" },
      limit: { type: "integer", description: "Rows to return (default 100, at most 500)" },
    }, ["path"]),
    tool("sheets_export", "Export a sheet as CSV for a data query or a report.", {
      path: { type: "string", description: "The .xlsx to export" },
      sheet: { type: "string", description: "Sheet name (default: the first)" },
      out: { type: "string", description: "Where to write the CSV (default: beside the .xlsx)" },
    }, ["path"]),
  ],
  async run(name, args) {
    if (name === "sheets_create") return create(args);
    if (name === "sheets_read") return read(args);
    if (name === "sheets_export") return exportCsv(args);
    throw new Error(`sheets has no tool "${name}"`);
  },
};

async function create(args) {
  const { default: ExcelJS } = await import("exceljs");
  const parsed = rows(args.rows);
  const header = (args.columns ? String(args.columns).split(",").map((s) => s.trim()) : parsed.header) || [];
  const body = args.rows !== undefined && Array.isArray(args.rows) && parsed.header.length ? parsed.body : parsed.body;
  const book = new ExcelJS.Workbook();
  book.creator = "Threadrun";
  const ws = book.addWorksheet(args.sheet || "Sheet1", { views: [{ state: "frozen", ySplit: 1 }] });
  ws.addRow(header);
  ws.getRow(1).font = { bold: true };
  ws.getRow(1).fill = { type: "pattern", pattern: "solid", fgColor: { argb: "FFF2F2F2" } };
  for (const r of body) ws.addRow(r.map(typed));
  const formulas = args.formulas ? JSON.parse(typeof args.formulas === "string" ? args.formulas : JSON.stringify(args.formulas)) : [];
  for (const f of formulas) {
    const m = String(f.cell).match(/^([A-Z]+)(\d+)$/);
    if (!m) throw new Error(`bad cell ${f.cell}`);
    ws.getCell(f.cell).value = { formula: String(f.formula).replace(/^=/, "") };
    ws.getCell(f.cell).numFmt = "#,##0.00";
  }
  ws.columns.forEach((c, i) => {
    const width = Math.max(...[header[i] || "", ...body.map((r) => r[i])].map((v) => String(v ?? "").length));
    c.width = Math.min(42, Math.max(11, width + 3));
  });
  const target = at(args.path);
  await save(target, await book.xlsx.writeBuffer());

  // The computed grid: the evaluator, fed from what we just wrote.
  const raw = new Map();
  ws.eachRow({ includeEmpty: false }, (row, r) => row.eachCell({ includeEmpty: true }, (c, i) => raw.set(cellRef(r - 1, i - 1), c.value)));
  const computed = new Map();
  for (const f of formulas) {
    const v = raw.get(f.cell);
    if (v && typeof v === "object" && v.formula) {
      // Only arithmetic over other cells: asked of the same evaluator sheets_read uses.
      computed.set(f.cell, evalSimple(v.formula, raw));
    }
  }
  const previewPath = side(args.path, "html");
  await save(previewPath, tableHtml(args.path, ws.name, header, body, computed));
  const csvPath = at(args.path.replace(/\.[a-z]+$/, "") + ".csv");
  await save(csvPath, [header, ...body].map((r) => r.map((v) => (/[",\n]/.test(String(v ?? "")) ? `"${String(v).replace(/"/g, '""')}"` : String(v ?? ""))).join(",")).join("\n"));
  return made(`Wrote ${path.basename(target)}: ${body.length} rows, ${formulas.length} formulas.`, [
    { kind: "workbook", path: target },
    { kind: "csv", path: csvPath },
    { kind: "preview", path: previewPath },
  ]);
}

/** Sum/min/max/average over a range, and + - * / over cells: enough for a model of a retainer, not a spreadsheet. */
export function evalSimple(formula, raw) {
  const val = (ref) => {
    const v = raw.get(ref);
    if (v && typeof v === "object" && v.formula) return evalSimple(v.formula, raw);
    const n = typeof v === "number" ? v : Number(String(v ?? "").replace(/[$,]/g, ""));
    return Number.isFinite(n) ? n : 0;
  };
  const expr = String(formula).replace(/^=/, "").trim();
  const fn = expr.match(/^(SUM|AVERAGE|AVG|MIN|MAX|COUNT)\(([^)]*)\)$/i);
  if (fn) {
    const nums = fn[2].split(",").flatMap((part) => {
      const t = part.trim();
      const r = t.match(/^([A-Z]+)(\d+):([A-Z]+)(\d+)$/);
      if (!r) return [val(t)];
      const toIdx = (letters) => letters.split("").reduce((n, ch) => n * 26 + (ch.charCodeAt(0) - 64), 0) - 1;
      const out = [];
      for (let row = Number(r[2]); row <= Number(r[4]); row++) {
        for (let c = toIdx(r[1]); c <= toIdx(r[3]); c++) out.push(val(`${col(c)}${row}`));
      }
      return out;
    });
    const sum = nums.reduce((a, b) => a + b, 0);
    switch (fn[1].toUpperCase()) {
      case "SUM": return sum;
      case "AVERAGE": case "AVG": return nums.length ? sum / nums.length : 0;
      case "MIN": return Math.min(...nums);
      case "MAX": return Math.max(...nums);
      default: return nums.length;
    }
  }
  const js = expr.replace(/[A-Z]+\d+/g, (ref) => String(val(ref)));
  if (!/^[\d\s+\-*/().]+$/.test(js)) return expr;
  try {
    return Function(`"use strict";return (${js})`)();
  } catch {
    return expr;
  }
}

async function read(args) {
  const { default: ExcelJS } = await import("exceljs");
  const book = new ExcelJS.Workbook();
  await book.xlsx.readFile(at(args.path));
  const ws = args.sheet ? book.getWorksheet(args.sheet) : book.worksheets[0];
  if (!ws) throw new Error(`no sheet named "${args.sheet}" in ${args.path}`);
  const limit = Math.min(500, Math.max(1, Number(args.limit) || 100));
  const raw = new Map();
  ws.eachRow({ includeEmpty: false }, (row, r) => row.eachCell({ includeEmpty: true }, (c, i) => raw.set(cellRef(r - 1, i - 1), c.value)));
  const out = [];
  ws.eachRow({ includeEmpty: false }, (row, r) => {
    if (r > limit) return;
    const cells = [];
    row.eachCell({ includeEmpty: true }, (c, i) => {
      const ref = cellRef(r - 1, i - 1);
      cells.push(c.value && typeof c.value === "object" && c.value.formula ? { formula: c.value.formula, value: evalSimple(c.value.formula, raw) } : c.value);
    });
    out.push(cells);
  });
  return {
    content: [{ type: "text", text: `Sheet ${ws.name}, ${out.length} rows:\n${JSON.stringify(out, null, 1)}` }],
    isError: false,
  };
}

async function exportCsv(args) {
  const { default: ExcelJS } = await import("exceljs");
  const book = new ExcelJS.Workbook();
  await book.xlsx.readFile(at(args.path));
  const ws = args.sheet ? book.getWorksheet(args.sheet) : book.worksheets[0];
  if (!ws) throw new Error(`no sheet named "${args.sheet}"`);
  const raw = new Map();
  ws.eachRow({ includeEmpty: false }, (row, r) => row.eachCell({ includeEmpty: true }, (c, i) => raw.set(cellRef(r - 1, i - 1), c.value)));
  const lines = [];
  ws.eachRow({ includeEmpty: false }, (row, r) => {
    const cells = [];
    row.eachCell({ includeEmpty: true }, (c, i) => {
      const v = c.value;
      const shown = v && typeof v === "object" && v.formula ? evalSimple(v.formula, raw) : v;
      const text = String(shown ?? "");
      cells.push(/[",\n]/.test(text) ? `"${text.replace(/"/g, '""')}"` : text);
    });
    lines.push(cells.join(","));
  });
  const target = args.out ? at(args.out) : at(args.path.replace(/\.[a-z]+$/, "") + ".csv");
  await save(target, lines.join("\n"));
  return made(`Exported ${path.basename(target)}: ${lines.length} rows.`, [{ kind: "csv", path: target }]);
}
