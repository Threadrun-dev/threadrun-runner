// Data: CSV, JSON and Parquet queries with duckdb; charts drawn by Chromium; column profiles.
// duckdb is native and not on every runner, so a query falls back to a small SQL subset over CSV when it is absent.
import path from "node:path";
import { readFile, readdir } from "node:fs/promises";
import { tool, at, side, save, made, page, head, escape, shoot, chromium } from "./util.mjs";

/** A CSV line into fields, honouring quotes. */
export function csv(text) {
  const lines = String(text).replace(/^\uFEFF/, "").split(/\r?\n/).filter((l) => l.length);
  if (!lines.length) return { header: [], rows: [] };
  const split = (line) => {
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
  return { header: split(lines[0]).map((h) => h.trim()), rows: lines.slice(1).map(split) };
}

const numeric = (v) => {
  if (v === "" || v === null || v === undefined) return null;
  const n = Number(String(v).replace(/[$,%]/g, ""));
  return Number.isFinite(n) ? n : null;
};

/** duckdb, if this runner has it; otherwise alasql, which is pure JS and runs the same SELECTs. */
let engine;
async function sqlEngine() {
  if (engine !== undefined) return engine;
  try {
    const { DuckDBInstance } = await import("@duckdb/node-api");
    engine = { kind: "duckdb", db: await DuckDBInstance.create(":memory:") };
  } catch {
    try {
      const init = (await import("duckdb")).default;
      engine = { kind: "duckdb-legacy", db: await new Promise((ok, no) => { const db = new init.Database(":memory:"); ok(db); db.on?.("error", no); }) };
    } catch {
      try {
        engine = { kind: "alasql", db: (await import("alasql")).default };
      } catch {
        engine = null;
      }
    }
  }
  return engine;
}

/** Names a table the way SQL can address it without quotes. */
export const tableName = (file) => path.basename(file).replace(/\.[a-z]+$/i, "").toLowerCase().replace(/[^a-z0-9_]/g, "_");

/** Runs `sql` with every file registered as a table named after it. Returns `{columns, rows}`. */
async function query(sql, files) {
  const e = await sqlEngine();
  if (!e) throw new Error("this runner has no SQL engine; the Data toolchain installs one");
  if (e.kind === "alasql") return queryAlasql(e.db, sql, files);
  if (e.kind === "duckdb-legacy") {
    return new Promise((ok, no) => {
      const conn = e.db.connect();
      const done = (err, res) => {
        conn.close();
        if (err) return no(new Error(String(err.message || err)));
        const columns = res.length ? Object.keys(res[0]) : [];
        ok({ columns, rows: res.map((r) => columns.map((c) => r[c])) });
      };
      const each = files.slice();
      const next = () => (each.length ? registerLegacy(conn, each.shift(), next, no) : conn.all(sql, done));
      next();
    });
  }
  const conn = await e.db.connect();
  try {
    for (const f of files) {
      await conn.run(`CREATE OR REPLACE TABLE "${f.table}" AS SELECT * FROM read_csv_auto(${JSON.stringify(f.path)}, header=true)`);
    }
    const result = await conn.runAndReadAll(sql);
    const columns = result.columnNames();
    const rows = (result.getRowObjects() || []).map((r) => columns.map((c) => {
      const v = r[c];
      return typeof v === "bigint" ? Number(v) : v && typeof v === "object" && v.micros ? new Date(Number(v.micros) / 1000).toISOString().slice(0, 10) : v;
    }));
    return { columns, rows };
  } finally {
    conn.close?.();
  }
}

function registerLegacy(conn, f, next, no) {
  conn.run(`CREATE OR REPLACE TABLE "${f.table}" AS SELECT * FROM read_csv_auto('${f.path.replace(/'/g, "''")}', header=true)`, (err) => (err ? no(err) : next()));
}

/** alasql: read the files here, hand it plain rows, and cache the database for the next query. */
async function queryAlasql(db, sql, files) {
  const loaded = await tables();
  const chosen = files.length ? files : loaded.map((t) => ({ table: t.table, path: t.path }));
  for (const f of chosen) {
    const t = loaded.find((l) => l.table === f.table) || (await tables().find((l) => l.table === f.table));
    if (!t) continue;
    db.exec(`DROP TABLE IF EXISTS \`${t.table}\``);
    db.exec(`CREATE TABLE \`${t.table}\``);
    for (const row of t.rows) db.tables[t.table].data.push(row);
  }
  let rows;
  try {
    rows = db.exec(sql);
    if (Array.isArray(rows) && Array.isArray(rows[0])) rows = rows[0];
  } catch (err) {
    throw new Error(String(err?.message || err));
  }
  if (!Array.isArray(rows)) throw new Error("the query returned no rows");
  const columns = rows.length ? Object.keys(rows[0]) : [];
  return { columns, rows: rows.map((r) => columns.map((c) => r[c])) };
}

/** Every CSV or JSON in the workspace, read into rows. */
async function tables() {
  const out = [];
  const walk = async (dir, depth) => {
    if (depth > 3 || out.length > 24) return;
    for (const e of await readdir(dir, { withFileTypes: true }).catch(() => [])) {
      if (e.name.startsWith(".") || e.name === "node_modules") continue;
      const full = path.join(dir, e.name);
      if (e.isDirectory()) await walk(full, depth + 1);
      else if (/\.(csv|json)$/i.test(e.name)) out.push({ table: tableName(e.name), path: full, ...(await readFile(full, "utf8").then((text) => read(full, text))) });
    }
  };
  await walk(dbRoot(), 0);
  return out;
}

function read(file, text) {
  if (file.endsWith(".json")) {
    const parsed = JSON.parse(text);
    return { rows: Array.isArray(parsed) ? parsed : [parsed] };
  }
  const { header, rows } = csv(text);
  return { rows: rows.map((r) => Object.fromEntries(header.map((h, i) => [h, numeric(r[i]) ?? r[i] ?? null]))) };
}

/** The tables a SQL statement names, resolved against files in the workspace. */
async function sources(sql) {
  const wanted = new Set([...String(sql).matchAll(/(?:from|join)\s+["']?([a-z0-9_./-]+)["']?/gi)].map((m) => m[1].toLowerCase()));
  const found = [];
  const walk = async (dir, depth = 0) => {
    if (depth > 3) return;
    for (const e of await readdir(dir, { withFileTypes: true }).catch(() => [])) {
      if (e.name.startsWith(".") || e.name === "node_modules") continue;
      const full = path.join(dir, e.name);
      if (e.isDirectory()) await walk(full, depth + 1);
      else if (/\.(csv|json)$/i.test(e.name)) {
        const table = e.name.replace(/\.[a-z]+$/i, "").toLowerCase().replace(/[^a-z0-9_]/g, "_");
        const rel = path.relative(path.join(path.dirname(new URL(import.meta.url).pathname), ".."), full);
        if (wanted.has(table) || wanted.has(e.name.toLowerCase()) || wanted.size === 0) found.push({ table, path: full });
      }
    }
  };
  await walk(dbRoot());
  return found;
}

const dbRoot = () => (process.env.THREADRUN_STUDIO_WORK ? path.join(process.env.THREADRUN_STUDIO_WORK, "repo") : process.cwd());

/** A chart page: the sidecar the Files tab frames, with Chart.js loaded from the studio's own copy. */
function chartPage(title, kind, labels, series) {
  const type = kind === "area" ? "line" : kind;
  const palette = ["#4C6FFF", "#95BF47", "#F5A524", "#E2554D", "#8B5CF6", "#22B8CF"];
  const datasets = series.map((s, i) => ({
    label: s.label,
    data: s.data,
    borderColor: palette[i % palette.length],
    backgroundColor: kind === "pie" ? palette : kind === "area" ? "rgba(76,111,255,.16)" : kind === "line" ? "transparent" : palette[i % palette.length] + "D9",
    borderWidth: kind === "line" || kind === "area" ? 2.5 : 0,
    fill: kind === "area",
    tension: 0.3,
  }));
  const config = {
    type,
    data: { labels, datasets },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      plugins: { legend: { display: series.length > 1 || kind === "pie", position: "bottom", labels: { boxWidth: 10, font: { size: 11 } } } },
      scales:
        kind === "pie"
          ? {}
          : {
              x: { grid: { display: false }, ticks: { font: { size: 11 }, color: "#616161" } },
              y: { beginAtZero: true, grid: { color: "#eeeeee" }, ticks: { font: { size: 11 }, color: "#616161" } },
            },
    },
  };
  return page(title, `${head(title, `chart · ${kind}`)}<main><div class="wrap"><canvas id="c"></canvas></div></main>`, {
    css: ".wrap{padding:16px 20px 24px;height:480px}",
    script: `window.CHART_CONFIG = ${JSON.stringify(config)};`,
  });
}

/** Draws the chart in Chromium: Chart.js is the app's own copy, so a chart never needs the network. */
async function drawChart(html) {
  const lib = await chartJs();
  const b = await chromium();
  const p = await b.newPage({ viewport: { width: 1120, height: 640 }, deviceScaleFactor: 2 });
  try {
    await p.setContent(html, { waitUntil: "load" });
    await p.addScriptTag({ content: lib });
    await p.evaluate(() => new window.Chart(document.getElementById("c"), window.CHART_CONFIG));
    await p.waitForTimeout(300);
    return await p.screenshot({ type: "png", clip: { x: 0, y: 0, width: 1120, height: 600 } });
  } finally {
    await p.close().catch(() => {});
  }
}

let chartLib = null;
async function chartJs() {
  if (chartLib) return chartLib;
  const { readFile } = await import("node:fs/promises");
  chartLib = String(await readFile(new URL("../node_modules/chart.js/dist/chart.umd.js", import.meta.url), "utf8"));
  return chartLib;
}

/** A query's rows as the HTML sidecar the Files tab frames. */
function table(columns, rows) {
  const cell = (v) => `<td class="${typeof v === "number" ? "num" : ""}">${escape(v)}</td>`;
  return page("Query result", `${head("Query result", `${rows.length} rows`)}<main>
    <table><thead><tr>${columns.map((c) => `<th>${escape(c)}</th>`).join("")}</tr></thead>
    <tbody>${rows.slice(0, 500).map((r) => `<tr>${r.map(cell).join("")}</tr>`).join("")}</tbody></table>
    ${rows.length > 500 ? `<p class="muted" style="padding:10px 14px">Showing 500 of ${rows.length} rows; the CSV has all of them.</p>` : ""}</main>`,
  { css: "main{padding:0}table{font-size:12.5px}th,td{border-right:1px solid var(--line)}th{position:sticky;top:0}tbody tr:nth-child(even) td{background:var(--soft)}" });
}

export const data = {
  name: "data",
  summary: "data: SQL over CSV and JSON, charts, and column profiles",
  tools: [
    tool("data_query", "Run SQL over CSV or JSON files in the workspace and get rows back, plus a CSV.", {
      sql: { type: "string", description: "The query; each file is a table named after it, e.g. sales.csv -> sales" },
      out: { type: "string", description: "Where to write the CSV (optional)" },
    }, ["sql"]),
    tool("data_chart", "Draw a bar, line, area, pie or scatter chart from a query, as PNG and the HTML that drew it.", {
      sql: { type: "string", description: "The query, returning one label column and one or more value columns" },
      path: { type: "string", description: "Where to write the PNG, e.g. 'charts/revenue.png'" },
      kind: { type: "string", enum: ["bar", "line", "area", "pie", "scatter"], description: "Default 'bar'" },
      label: { type: "string", description: "The column holding the categories" },
      value: { type: "string", description: "The column (or comma list) holding the numbers" },
    }, ["sql", "path", "label", "value"]),
    tool("data_profile", "Profile a CSV: type, nulls, distinct values, min/max and the top few values per column.", {
      path: { type: "string", description: "The CSV to profile" },
    }, ["path"]),
  ],
  async run(name, args) {
    if (name === "data_query") return runQuery(args);
    if (name === "data_chart") return chart(args);
    if (name === "data_profile") return profile(args);
    throw new Error(`data has no tool "${name}"`);
  },
};

async function runQuery(args) {
  const files = await sources(args.sql);
  let result;
  try {
    result = await query(args.sql, files);
  } catch (e) {
    throw new Error(`${e.message}${files.length ? ` (tables: ${files.map((f) => f.table).join(", ")})` : " (no CSV or JSON found in the workspace)"}`);
  }
  const files_ = [];
  if (args.out) {
    const target = at(args.out);
    await save(target, [result.columns.map((c) => `"${c}"`).join(","), ...result.rows.map((r) => r.map((v) => (v === null ? "" : /[",\n]/.test(String(v)) ? `"${String(v).replace(/"/g, '""')}"` : String(v))).join(","))].join("\n"));
    files_.push({ kind: "csv", path: target });
  }
  const previewPath = side(args.out || "query", "html");
  await save(previewPath, table(result.columns, result.rows));
  files_.push({ kind: "preview", path: previewPath });
  const shown = result.rows.slice(0, 40).map((r) => Object.fromEntries(result.columns.map((c, i) => [c, r[i]])));
  return {
    content: [{
      type: "text",
      text: `${result.rows.length} rows, ${result.columns.length} columns.\n${JSON.stringify(shown, null, 1).slice(0, 6000)}${result.rows.length > 40 ? "\n…(truncated; the CSV has every row)" : ""}`,
    }],
    files: files_,
    isError: false,
  };
}

async function chart(args) {
  const files = await sources(args.sql);
  const result = await query(args.sql, files);
  const labelIdx = result.columns.indexOf(args.label);
  if (labelIdx < 0) throw new Error(`no column "${args.label}"; the query returned ${result.columns.join(", ")}`);
  const values = String(args.value || "").split(",").map((s) => s.trim()).filter(Boolean);
  const series = values.map((v) => {
    const i = result.columns.indexOf(v);
    if (i < 0) throw new Error(`no column "${v}"; the query returned ${result.columns.join(", ")}`);
    return { label: v, data: result.rows.map((r) => Number(r[i]) || 0) };
  });
  const labels = result.rows.map((r) => String(r[labelIdx]));
  const html = chartPage(args.title || path.basename(args.path).replace(/\.[a-z]+$/, ""), args.kind || "bar", labels, series);
  const png = await drawChart(html);
  const target = at(args.path.replace(/\.[a-z]+$/, "") + ".png");
  await save(target, png);
  const sidecar = await save(side(args.path, "html"), html.replace(/<script>[\s\S]*?<\/script>/, ""));
  return made(`Drew ${path.basename(target)}: ${labels.length} points, ${series.length} series.`, [
    { kind: "chart", path: target },
    { kind: "preview", path: sidecar },
  ]);
}

async function profile(args) {
  const text = String(await readFile(at(args.path), "utf8").catch(() => {
    throw new Error(`no ${args.path} in the workspace`);
  }));
  const { header, rows } = csv(text);
  const report = header.map((h, i) => {
    const values = rows.map((r) => r[i]).filter((v) => v !== undefined && v !== "");
    const nums = values.map(numeric).filter((n) => n !== null);
    const isNumber = nums.length > values.length * 0.8;
    const counts = new Map();
    for (const v of values) counts.set(String(v), (counts.get(String(v)) || 0) + 1);
    const top = [...counts.entries()].sort((a, b) => b[1] - a[1]).slice(0, 3);
    return {
      column: h,
      type: isNumber ? "number" : "text",
      nulls: rows.length - values.length,
      distinct: counts.size,
      min: isNumber ? Math.min(...nums).toLocaleString("en-US") : values.sort()[0] ?? "",
      max: isNumber ? Math.max(...nums).toLocaleString("en-US") : values.sort().at(-1) ?? "",
      top: top.map(([v, n]) => `${v} (${n})`).join(", "),
    };
  });
  const lines = [
    `# Profile of ${args.path}`,
    "",
    `${rows.length} rows, ${header.length} columns.`,
    "",
    "| Column | Type | Nulls | Distinct | Min | Max | Top values |",
    "|---|---|---|---|---|---|---|",
    ...report.map((r) => `| ${r.column} | ${r.type} | ${r.nulls} | ${r.distinct} | ${r.min} | ${r.max} | ${r.top} |`),
  ];
  const md = lines.join("\n");
  const target = at(args.path.replace(/\.[a-z]+$/, "") + ".profile.md");
  await save(target, md);
  const sidecar = await save(side(args.path.replace(/\.[a-z]+$/, "") + ".profile", "html"),
    page(`Profile of ${args.path}`, `${head(args.path, "profile · CSV")}<main>${md.split("\n").slice(0, 1).join("")}${tableMarkdown(md)}</main>`));
  return made(`Profiled ${args.path}: ${rows.length} rows, ${header.length} columns.`, [
    { kind: "profile", path: target },
    { kind: "preview", path: sidecar },
  ]);
}

/** The markdown table above, as HTML, so the sidecar is readable at a glance. */
function tableMarkdown(md) {
  const [header, , ...rows] = md.split("\n").filter((l) => l.startsWith("|"));
  const cells = (l) => l.split("|").slice(1, -1).map((c) => c.trim());
  return `<table><thead><tr>${cells(header).map((c) => `<th>${escape(c)}</th>`).join("")}</tr></thead>
    <tbody>${rows.map((r) => `<tr>${cells(r).map((c) => `<td>${escape(c)}</td>`).join("")}</tr>`).join("")}</tbody></table>`;
}

/** Exposed for tests: the CSV reader and the tiny numeric probe. */
export const internals = { csv, numeric };
