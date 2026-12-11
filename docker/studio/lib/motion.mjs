// Motion: an animation drawn frame by frame in Chromium, encoded to MP4 with ffmpeg (or GIF, which needs no ffmpeg).
//
// The sandbox has two cores, so this is short by design: 20 seconds at 24 fps at 720p is 480 frames, which is about
// a minute of work. Frames are captured as PNG through the browser's screencast-free path and piped to ffmpeg.
import path from "node:path";
import { tool, at, side, save, made, page, head, escape, chromium, hasFfmpeg, ffmpeg, shoot, ensureDir } from "./util.mjs";

const MAX_SECONDS = 20;

/** A title card that fades and slides: the default scene, and the shape a model can extend. */
function sceneHtml({ title, subtitle, width, height, duration, accent, bg, ink }) {
  return page(title, `<div class="stage">
      <div class="glow"></div>
      <div class="card">
        <div class="kicker">Threadrun</div>
        <h1>${escape(title)}</h1>
        ${subtitle ? `<p>${escape(subtitle)}</p>` : ""}
        <div class="rule"></div>
      </div>
    </div>`, {
    width,
    css: `
      html,body{width:${width}px;height:${height}px;overflow:hidden}
      .stage{position:relative;width:${width}px;height:${height}px;background:${bg};display:grid;place-items:center;overflow:hidden}
      .glow{position:absolute;width:${width * 0.9}px;height:${width * 0.9}px;border-radius:50%;
            background:radial-gradient(circle, ${accent}33 0%, transparent 62%);top:-30%;right:-20%;animation:drift ${duration}s linear forwards}
      .card{position:relative;padding:0 9%;animation:rise 1.1s cubic-bezier(.2,.8,.2,1) both}
      .kicker{font:650 14px/1 ui-monospace,Menlo,monospace;letter-spacing:.18em;text-transform:uppercase;color:${accent};
              animation:fade .9s .15s both}
      h1{font-size:${Math.round(height * 0.11)}px;line-height:1.04;letter-spacing:-.03em;color:${ink};margin:.34em 0 0;font-weight:680;
         animation:rise 1.2s .1s cubic-bezier(.2,.8,.2,1) both}
      p{font-size:${Math.round(height * 0.033)}px;color:${ink}aa;margin:.7em 0 0;max-width:22ch;animation:fade 1s .5s both}
      .rule{width:${Math.round(width * 0.1)}px;height:4px;background:${accent};border-radius:2px;margin-top:1.6em;
            animation:grow 1.4s .35s cubic-bezier(.2,.8,.2,1) both}
      @keyframes rise{from{opacity:0;transform:translateY(42px)}to{opacity:1;transform:none}}
      @keyframes fade{from{opacity:0}to{opacity:1}}
      @keyframes grow{from{width:0}to{width:${Math.round(width * 0.1)}px}}
      @keyframes drift{to{transform:translate(-14%, 18%)}}
    `,
  });
}

/** Capture `frames` PNGs, each after seeking the page's animations to `t` seconds. */
async function capture(html, { frames, fps, width, height }) {
  const b = await chromium();
  const p = await b.newPage({ viewport: { width, height }, deviceScaleFactor: 1 });
  try {
    await p.setContent(html, { waitUntil: "load" });
    // Deterministic frames: pause every animation and set its time ourselves.
    await p.evaluate(() => {
      for (const a of document.getAnimations()) a.pause();
    });
    const shots = [];
    for (let i = 0; i < frames; i++) {
      const t = (i / fps) * 1000;
      await p.evaluate((ms) => {
        for (const a of document.getAnimations()) a.currentTime = ms;
      }, t);
      shots.push(await p.screenshot({ type: "png" }));
    }
    return shots;
  } finally {
    await p.close().catch(() => {});
  }
}

export const motion = {
  name: "motion",
  summary: "animation: a short MP4 with a poster frame, or a GIF without ffmpeg",
  tools: [
    tool("motion_scene", "Render a short title animation to MP4 (or GIF) with a poster frame.", {
      path: { type: "string", description: "Where to write it, e.g. 'motion/intro.mp4'" },
      title: { type: "string", description: "The words on screen" },
      subtitle: { type: "string", description: "A second line (optional)" },
      seconds: { type: "number", description: "Length in seconds, up to 20 (default 4)" },
      fps: { type: "number", description: "Frames per second (default 24)" },
      width: { type: "number", description: "Width in px (default 1280)" },
      height: { type: "number", description: "Height in px (default 720)" },
      format: { type: "string", enum: ["mp4", "gif"], description: "Default 'mp4'; gif needs no ffmpeg" },
      bg: { type: "string", description: "Background colour (default '#14161A')" },
      ink: { type: "string", description: "Text colour (default '#FFFFFF')" },
      accent: { type: "string", description: "Accent colour (default '#95BF47')" },
    }, ["path", "title"]),
  ],
  async run(name, args) {
    if (name !== "motion_scene") throw new Error(`motion has no tool "${name}"`);
    const seconds = Math.min(MAX_SECONDS, Math.max(1, Number(args.seconds) || 4));
    const fps = Math.min(30, Math.max(10, Number(args.fps) || 24));
    const width = Math.min(1920, Math.max(320, Number(args.width) || 1280));
    const height = Math.min(1080, Math.max(240, Number(args.height) || 720));
    const format = args.format === "gif" ? "gif" : "mp4";
    if (format === "mp4" && !(await hasFfmpeg())) {
      throw new Error("this runner has no ffmpeg, so it cannot write MP4; ask for format 'gif', or add the Media toolchain");
    }
    const html = sceneHtml({
      title: args.title,
      subtitle: args.subtitle,
      width,
      height,
      duration: seconds,
      bg: args.bg || "#14161A",
      ink: args.ink || "#FFFFFF",
      accent: args.accent || "#95BF47",
    });
    const frames = Math.round(seconds * fps);
    const posters = await capture(html, { frames: Math.min(frames, 2), fps, width, height });
    const posterPath = side(args.path, "poster.png");
    await save(posterPath, posters[1] || posters[0]);

    if (format === "gif") {
      const shots = await capture(html, { frames: Math.min(frames, 60), fps: Math.min(15, fps), width: Math.round(width / 2), height: Math.round(height / 2) });
      const gifPath = at(args.path.replace(/\.[^.]+$/, "") + ".gif");
      await save(gifPath, await encodeGif(shots, Math.round(1000 / Math.min(15, fps))));
      return made(`Animated ${path.basename(gifPath)}: ${seconds}s, ${shots.length} frames.`, [
        { kind: "animation", path: gifPath },
        { kind: "poster", path: posterPath },
      ]);
    }

    const { mkdtemp, rm } = await import("node:fs/promises");
    const { tmpdir } = await import("node:os");
    const dir = await mkdtemp(path.join(tmpdir(), "threadrun-motion-"));
    try {
      const all = await capture(html, { frames, fps, width, height });
      for (let i = 0; i < all.length; i++) await save(path.join(dir, `f${String(i).padStart(5, "0")}.png`), all[i]);
      const target = at(args.path);
      await ensureDir(target);
      await ffmpeg([
        "-framerate", String(fps),
        "-i", path.join(dir, "f%05d.png"),
        "-c:v", "libx264", "-pix_fmt", "yuv420p", "-preset", "veryfast", "-crf", "21",
        "-movflags", "+faststart",
        target,
      ]);
      return made(`Rendered ${path.basename(target)}: ${seconds}s at ${width}x${height}, ${frames} frames.`, [
        { kind: "animation", path: target },
        { kind: "poster", path: posterPath },
      ]);
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  },
};

/** PNG frames to a GIF with gifenc, in Chromium's page context where the library was tested. */
async function encodeGif(pngs, delayMs) {
  const { default: gifenc } = await import("gifenc");
  const { GIFEncoder, quantize, applyPalette } = gifenc;
  const b = await chromium();
  const p = await b.newPage();
  try {
    const gif = GIFEncoder();
    for (const png of pngs) {
      const data = await p.evaluate(async (b64) => {
        const img = new Image();
        img.src = `data:image/png;base64,${b64}`;
        await img.decode();
        const c = document.createElement("canvas");
        c.width = img.width;
        c.height = img.height;
        const ctx = c.getContext("2d");
        ctx.drawImage(img, 0, 0);
        return { data: Array.from(ctx.getImageData(0, 0, c.width, c.height).data), w: c.width, h: c.height };
      }, png.toString("base64"));
      const rgba = Uint8Array.from(data.data);
      const palette = quantize(rgba, 256);
      gif.writeFrame(applyPalette(rgba, palette), data.w, data.h, { palette, delay: delayMs });
    }
    gif.finish();
    return Buffer.from(gif.bytes());
  } finally {
    await p.close().catch(() => {});
  }
}
