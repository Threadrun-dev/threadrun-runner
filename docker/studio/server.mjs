// Threadrun's studio MCP server: documents, slides, spreadsheets, data, diagrams, design, motion, games, audio, video.
//
// The tool surface is deliberately tiny and stable. Every schema a client is handed is paid for on every request, so
// listing the thirty-odd group tools in full would put 8-12k tokens of JSON in front of every prompt, whether or not
// the thread touches the studio. Instead `tools/list` returns three tools (~400 tokens): `studio_catalog` lists the
// groups and their tools, `studio_guide` returns the recipe for one group, and `studio_call` runs any of them. A model
// that never draws anything pays for the three descriptions; one that builds a deck reads the slides catalogue once.
//
// The list never changes mid-session: ACP and MCP both allow `notifications/tools/list_changed`, but the harness reads
// `tools/list` once at startup, and a changing list invalidates the provider's cached prompt prefix. A stable surface
// is portable across every harness.
//
// Artifacts go to the workspace, so the file index, diff, handoff, preview and share paths carry them. Each artifact
// also gets a viewable sidecar under `.threadrun/studio/`, which the preview route serves and the Files tab frames.
import readline from "node:readline";
import path from "node:path";
import { mkdir } from "node:fs/promises";

const WORK = process.env.THREADRUN_STUDIO_WORK || "/work";
process.env.THREADRUN_STUDIO_WORK ||= WORK;
const DIR = process.env.THREADRUN_STUDIO_DIR || path.join(WORK, ".threadrun/studio");
process.env.THREADRUN_STUDIO_DIR ||= DIR;

/** The groups this runner carries (`THREADRUN_STUDIO`); empty means all of them. */
const CARRIED = (process.env.THREADRUN_STUDIO || "")
  .split(",")
  .map((g) => g.trim().toLowerCase())
  .filter(Boolean);

const GROUPS = {
  docs: () => import("./lib/docs.mjs").then((m) => m.docs),
  slides: () => import("./lib/slides.mjs").then((m) => m.slides),
  sheets: () => import("./lib/sheets.mjs").then((m) => m.sheets),
  data: () => import("./lib/data.mjs").then((m) => m.data),
  board: () => import("./lib/board.mjs").then((m) => m.board),
  design: () => import("./lib/design.mjs").then((m) => m.design),
  motion: () => import("./lib/motion.mjs").then((m) => m.motion),
  game: () => import("./lib/game.mjs").then((m) => m.game),
  audio: () => import("./lib/audio.mjs").then((m) => m.audio),
  video: () => import("./lib/video.mjs").then((m) => m.video),
};

const carried = (g) => CARRIED.length === 0 || CARRIED.includes(g);
const loaded = new Map();

/** A group's module, imported once and cached. */
async function group(name) {
  if (!GROUPS[name]) return null;
  if (!loaded.has(name)) loaded.set(name, await GROUPS[name]());
  return loaded.get(name);
}

const tool = (name, description, properties = {}, required = []) => ({
  name,
  description,
  inputSchema: { type: "object", properties, required },
});

const LIMITS =
  "Limits: audio 3 minutes; video 20 seconds at 720p; one game build per thread; sidecars 25 MB. " +
  "Artifacts are written into the workspace and each gets a preview beside it.";

const TOOLS = [
  tool(
    "studio_catalog",
    "List the studio groups, or one group's tools and arguments. Call this before making anything.",
    { group: { type: "string", description: "A group name, e.g. 'slides'. Omit for the list of groups." } },
  ),
  tool(
    "studio_guide",
    "The recipe for one studio group: libraries it uses, the limits, and the pitfalls.",
    { group: { type: "string", description: "A group name, e.g. 'sheets'." } },
    ["group"],
  ),
  tool(
    "studio_call",
    "Run one studio tool by name with its arguments, getting back the artifact and its preview.",
    {
      tool: { type: "string", description: "A tool name from studio_catalog, e.g. 'slides_create'." },
      args: { type: "object", description: "The tool's arguments as shown by studio_catalog." },
    },
    ["tool"],
  ),
];

function instructions() {
  return [
    "This thread has a studio that writes real files: documents, slide decks, spreadsheets, SQL reports and charts,",
    "diagrams, design, short animations, playable games, audio and video.",
    "",
    "First call studio_catalog (with no argument) to see the groups. Call studio_catalog with a group name to get its",
    "tools and their arguments, studio_guide for the recipe and limits, and studio_call to run a tool. The catalogue is",
    "cheap; the files are real.",
    "",
    "Write into the workspace (the current directory) with clear names. Every artifact gets a preview beside it",
    "automatically. After making something, say in one sentence what it is and where; do not paste its contents.",
    LIMITS,
  ].join("\n");
}

/** One line per carried group: names only, no schemas. */
async function catalogue() {
  const lines = [];
  for (const name of Object.keys(GROUPS)) {
    if (!carried(name)) continue;
    const g = await group(name);
    lines.push(`- ${name}: ${g.summary}`);
  }
  return lines;
}

async function catalog(name) {
  const key = String(name || "").trim().toLowerCase();
  if (!key) {
    const lines = await catalogue();
    return {
      content: [{
        type: "text",
        text: `The studio groups on this runner:\n${lines.join("\n")}\n\nCall studio_catalog with a group name for its tools.`,
      }],
    };
  }
  if (!GROUPS[key]) {
    return { content: [{ type: "text", text: `There is no studio called "${key}".\n${(await catalogue()).join("\n")}` }], isError: true };
  }
  if (!carried(key)) {
    return {
      content: [{ type: "text", text: `This runner does not carry the ${key} studio. An admin can add it under Settings → Runners.` }],
      isError: true,
    };
  }
  const g = await group(key);
  const tools = g.tools.map((t) => ({ name: t.name, description: t.description, arguments: t.inputSchema }));
  return { content: [{ type: "text", text: `${g.summary}\n\n${JSON.stringify(tools, null, 2)}` }] };
}

async function guide(name) {
  const key = String(name || "").trim().toLowerCase();
  if (!GROUPS[key]) return { content: [{ type: "text", text: `There is no studio called "${key}".` }], isError: true };
  if (!carried(key)) {
    return { content: [{ type: "text", text: `This runner does not carry the ${key} studio.` }], isError: true };
  }
  const g = await group(key);
  const named = g.tools.map((t) => `- ${t.name}: ${t.description}`).join("\n");
  return { content: [{ type: "text", text: `${g.summary}\n${g.guide ? `\n${g.guide}\n` : ""}\n${named}\n\n${LIMITS}` }] };
}

/** Find the carried group that owns a tool and run it. */
async function call(name, args) {
  const wanted = String(name || "").trim();
  if (!wanted) return { content: [{ type: "text", text: "studio_call needs a tool name; call studio_catalog first." }], isError: true };
  for (const gname of Object.keys(GROUPS)) {
    if (!carried(gname)) continue;
    const g = await group(gname);
    if (!g.tools.some((t) => t.name === wanted)) continue;
    try {
      const result = await g.run(wanted, args && typeof args === "object" ? args : {});
      // Only the MCP result shape crosses the wire; `files` is for the Node tests.
      return { content: result.content, isError: Boolean(result.isError) };
    } catch (e) {
      return { content: [{ type: "text", text: `${wanted} failed: ${e?.message || e}` }], isError: true };
    }
  }
  for (const gname of Object.keys(GROUPS)) {
    if (!carried(gname)) continue;
    const g = await group(gname);
    if (g.tools.some((t) => t.name === wanted)) {
      return { content: [{ type: "text", text: `${wanted} belongs to the ${gname} studio, which this runner does not carry.` }], isError: true };
    }
  }
  return { content: [{ type: "text", text: `There is no studio tool called "${wanted}".` }], isError: true };
}

const write = (o) => process.stdout.write(JSON.stringify(o) + "\n");

export async function handle(msg, emit = write) {
  if (!("id" in msg) || msg.id === null) {
    // A notification: `notifications/initialized`, a cancellation. Nothing to answer.
    return;
  }
  let result;
  try {
    switch (msg.method) {
      case "initialize":
        result = {
          protocolVersion: msg.params?.protocolVersion || "2024-11-05",
          capabilities: { tools: {} },
          serverInfo: { name: "threadrun-studio", version: process.env.THREADRUN_VERSION || "1" },
          instructions: instructions(),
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
        if (name === "studio_catalog") result = await catalog(args.group);
        else if (name === "studio_guide") result = await guide(args.group);
        else if (name === "studio_call") result = await call(args.tool, args.args);
        else result = { content: [{ type: "text", text: `There is no tool called "${name}".` }], isError: true };
        break;
      }
      default:
        emit({ jsonrpc: "2.0", id: msg.id, error: { code: -32601, message: `no method ${msg.method}` } });
        return;
    }
  } catch (e) {
    result = { content: [{ type: "text", text: String(e?.stack || e?.message || e) }], isError: true };
  }
  emit({ jsonrpc: "2.0", id: msg.id, result });
}

/** Only run the loop when this file is the program: the tests import `handle` instead. */
const asProgram = process.argv[1] && path.resolve(process.argv[1]) === path.resolve(new URL(import.meta.url).pathname);
if (asProgram) {
  await mkdir(DIR, { recursive: true }).catch(() => {});
  const rl = readline.createInterface({ input: process.stdin });
  for await (const line of rl) {
    const text = line.trim();
    if (!text) continue;
    let msg;
    try {
      msg = JSON.parse(text);
    } catch {
      continue;
    }
    await handle(msg);
  }
}

export const internals = { GROUPS, TOOLS, catalogue, catalog, guide, call, CARRIED, carried };
