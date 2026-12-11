// Video: slides composed into a captioned MP4 with ffmpeg, and a WebVTT caption file.
//
// Long renders are out of scope on purpose: a sandbox has two cores, so the tool takes seconds per slide and refuses
// anything over the cap with the reason, instead of starting an encode that will be killed halfway.
import path from "node:path";
import { tool, at, side, save, made, page, head, escape, chromium, hasFfmpeg, ffmpeg, ensureDir } from "./util.mjs";

const MAX_SLIDES = 12;
const MAX_SECONDS = 4.5;
const MAX_TOTAL = 20;

/** The same slide markdown the Slides group takes, so a deck and a video describe one thing once. */
function parse(md) {
  const out = [];
  let cur = null;
  for (const line of String(md || "").split("\n")) {
    const h = line.match(/^#{1,2}\s+(.+)$/);
    if (h) {
      if (cur) out.push(cur);
      cur = { title: h[1].trim(), body: [] };
    } else if (cur && line.trim()) cur.body.push(line.replace(/^\s*[-*]\s+/, "").trim());
  }
  if (cur) out.push(cur);
  if (!out.length) throw new Error("no slides: start each one with '## Title'");
  return out;
}

function slideHtml(slide, i, total, { width, height, bg, ink, accent }) {
  return page(slide.title, `<div class="s">
      <div class="k">${String(i + 1).padStart(2, "0")} / ${String(total).padStart(2, "0")}</div>
      <h2>${escape(slide.title)}</h2>
      <ul>${slide.body.map((b) => `<li>${escape(b)}</li>`).join("")}</ul>
      <div class="bar"></div>
    </div>`, {
    width,
    css: `
      html,body{width:${width}px;height:${height}px;overflow:hidden;background:${bg}}
      .s{width:${width}px;height:${height}px;padding:${Math.round(height * 0.11)}px ${Math.round(width * 0.09)}px;display:flex;flex-direction:column;justify-content:center;position:relative}
      .k{font:600 ${Math.round(height * 0.021)}px ui-monospace,Menlo,monospace;letter-spacing:.16em;color:${accent}}
      h2{font-size:${Math.round(height * 0.072)}px;line-height:1.12;letter-spacing:-.02em;color:${ink};margin:.45em 0 .55em;font-weight:680}
      ul{margin:0;padding-left:.9em;font-size:${Math.round(height * 0.036)}px;line-height:1.55;color:${ink}dd}
      li{margin:0 0 .35em}
      li::marker{color:${accent}}
      .bar{position:absolute;left:${Math.round(width * 0.09)}px;bottom:${Math.round(height * 0.09)}px;width:${Math.round(width * 0.09)}px;height:4px;background:${accent};border-radius:2px}
    `,
  });
}

const vttTime = (s) => {
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = (s % 60).toFixed(3).padStart(6, "0");
  return `${String(h).padStart(2, "0")}:${String(m).padStart(2, "0")}:${sec}`;
};

export const video = {
  name: "video",
  summary: "video: slides composed into a captioned MP4, with a poster frame and a .vtt",
  tools: [
    tool("video_slides", "Compose slides into a captioned MP4 with a poster frame and a WebVTT caption file.", {
      path: { type: "string", description: "Where to write it, e.g. 'video/launch.mp4'" },
      markdown: { type: "string", description: "Slides: '## Title' starts one" },
      seconds: { type: "number", description: "Seconds per slide, up to 4.5 (default 4)" },
      width: { type: "number", description: "Width in px (default 1280)" },
      height: { type: "number", description: "Height in px (default 720)" },
      caption: { type: "boolean", description: "Burn the captions in (default true)" },
      bg: { type: "string", description: "Background colour (default '#101820')" },
      ink: { type: "string", description: "Text colour (default '#FFFFFF')" },
      accent: { type: "string", description: "Accent colour (default '#95BF47')" },
    }, ["path", "markdown"]),
    tool("video_caption", "Write a WebVTT caption file for slides at a fixed seconds-per-slide.", {
      path: { type: "string", description: "Where to write the .vtt" },
      markdown: { type: "string", description: "Slides as in video_slides" },
      seconds: { type: "number", description: "Seconds per slide (default 4)" },
    }, ["path", "markdown"]),
  ],
  async run(name, args) {
    const slides = parse(args.markdown).slice(0, MAX_SLIDES);
    const per = Math.min(MAX_SECONDS, Math.max(1, Number(args.seconds) || 4));
    if (slides.length * per > MAX_TOTAL) {
      throw new Error(`${slides.length} slides at ${per}s is ${(slides.length * per).toFixed(0)}s, over the ${MAX_TOTAL}s a sandbox renders; shorten the slides or the seconds`);
    }
    if (name === "video_caption") {
      const target = at(args.path);
      const lines = ["WEBVTT", ""];
      slides.forEach((s, i) => {
        lines.push(`${vttTime(i * per)} --> ${vttTime((i + 1) * per - 0.2)}`, s.title, "");
      });
      await save(target, lines.join("\n"));
      return made(`Wrote ${path.basename(target)}: ${slides.length} captions.`, [{ kind: "captions", path: target }]);
    }
    if (name !== "video_slides") throw new Error(`video has no tool "${name}"`);
    if (!(await hasFfmpeg())) {
      throw new Error("this runner has no ffmpeg, so it cannot write MP4; add the Media toolchain under Settings → Runners");
    }
    const width = Math.min(1920, Math.max(480, Number(args.width) || 1280));
    const height = Math.min(1080, Math.max(270, Number(args.height) || 720));
    const look = {
      width,
      height,
      bg: args.bg || "#101820",
      ink: args.ink || "#FFFFFF",
      accent: args.accent || "#95BF47",
    };
    const { mkdtemp, rm } = await import("node:fs/promises");
    const { tmpdir } = await import("node:os");
    const dir = await mkdtemp(path.join(tmpdir(), "threadrun-video-"));
    try {
      const b = await chromium();
      const p = await b.newPage({ viewport: { width, height }, deviceScaleFactor: 1 });
      for (let i = 0; i < slides.length; i++) {
        await p.setContent(slideHtml(slides[i], i, slides.length, look), { waitUntil: "load" });
        await save(path.join(dir, `slide-${String(i).padStart(3, "0")}.png`), await p.screenshot({ type: "png" }));
      }
      // The poster is the first slide, full size: what the Files tab shows before anyone presses play.
      const posterPath = side(args.path, "poster.png");
      await save(posterPath, await (await import("node:fs/promises")).readFile(path.join(dir, "slide-000.png")));

      // Captions burned in: one drawtext per slide, so the words are in the picture and not only in the .vtt.
      const target = at(args.path);
      await ensureDir(target);
      const filters = [`scale=${width}:${height}`, `pad=ceil(iw/2)*2:ceil(ih/2)*2`];
      const args_ = [];
      slides.forEach((s, i) => {
        args_.push("-framerate", "1", "-loop", "1", "-t", String(per), "-i", path.join(dir, `slide-${String(i).padStart(3, "0")}.png`));
      });
      const chains = slides.map((s, i) => {
        const caption = args.caption === false ? "" : `,drawtext=text='${s.title.replace(/[':]/g, " ")}':fontcolor=${look.accent}:fontsize=${Math.round(height * 0.03)}:x=w*0.09:y=h*0.86`;
        return `[${i}:v]${filters.join(",")}${caption},setsar=1[v${i}]`;
      });
      const joined = slides.map((_, i) => `[v${i}]`).join("") + `concat=n=${slides.length}:v=1:a=0[out]`;
      await ffmpeg([
        ...args_,
        "-filter_complex", [...chains, joined].join(";"),
        "-map", "[out]",
        "-c:v", "libx264", "-pix_fmt", "yuv420p", "-preset", "veryfast", "-crf", "23",
        "-movflags", "+faststart",
        target,
      ]);
      const files = [{ kind: "video", path: target }, { kind: "poster", path: posterPath }];
      const vttPath = side(args.path, "vtt");
      await save(vttPath, ["WEBVTT", "", ...slides.flatMap((s, i) => [`${vttTime(i * per)} --> ${vttTime((i + 1) * per - 0.2)}`, s.title, ""])].join("\n"));
      files.push({ kind: "captions", path: vttPath });
      return made(`Rendered ${path.basename(target)}: ${slides.length} slides, ${(slides.length * per).toFixed(0)}s at ${width}x${height}.`, files);
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  },
};
