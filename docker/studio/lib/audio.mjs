// Audio: a composed score written as WAV and MIDI in pure JS, a waveform PNG, and an MP3 when ffmpeg is present.
//
// No synthesizer binary and no sample library: the notes are generated from a chord progression and a melody, then
// rendered with a small additive synth. That keeps the whole group MIT and offline, and makes the result reproducible
// from the same arguments.
import path from "node:path";
import { tool, at, side, save, made, page, head, escape, hasFfmpeg, ffmpeg, shoot, ensureDir } from "./util.mjs";

const RATE = 44_100;
const NOTE = { C: 0, D: 2, E: 4, F: 5, G: 7, A: 9, B: 11 };
const SCALES = {
  major: [0, 2, 4, 5, 7, 9, 11],
  minor: [0, 2, 3, 5, 7, 8, 10],
  dorian: [0, 2, 3, 5, 7, 9, 10],
  lydian: [0, 2, 4, 6, 7, 9, 11],
};
const ROMAN = { I: 0, II: 1, III: 2, IV: 3, V: 4, VI: 5, VII: 6 };
const DEFAULT_PROGRESSION = { major: "I-V-VI-IV", minor: "i-VI-III-VII", dorian: "i-IV-i-VII", lydian: "I-II-V-I" };

/** A note name ("A", "F#", "Bb") to a MIDI number at octave `oct`. */
function midi(name, oct = 3) {
  const m = String(name).match(/^([A-G])([#b]?)$/i);
  if (!m) throw new Error(`"${name}" is not a note; use C, D, E, F, G, A, B with an optional # or b`);
  const base = NOTE[m[1].toUpperCase()] + (m[2] === "#" ? 1 : m[2] === "b" ? -1 : 0);
  return 12 * (oct + 1) + base;
}

/** A roman numeral to a scale degree and a chord, in the key's scale. */
export function chord(token, root, scale) {
  const m = String(token).match(/^(VII|VI|V|IV|III|II|I)([°+]?)$/i);
  if (!m) throw new Error(`"${token}" is not a roman numeral like IV or vi`);
  const upper = m[1].toUpperCase();
  const degree = ROMAN[upper];
  const minorChord = m[1] === m[1].toLowerCase() && m[1].length > 0;
  const semis = scale[degree % 7] + 12 * Math.floor(degree / 7);
  const third = scale[(degree + 2) % 7] + 12 * Math.floor((degree + 2) / 7) - semis;
  const fifth = scale[(degree + 4) % 7] + 12 * Math.floor((degree + 4) / 7) - semis;
  return [root + semis, root + semis + (m[2] === "°" ? Math.min(3, third) : minorChord ? 3 : third), root + semis + fifth];
}

/** A short melody over the progression: the scale's notes, rhythm by position, an octave up. */
function melody(progression, root, scale, bars, bpm) {
  const notes = [];
  const beatsPerBar = 4;
  const steps = [0, 1, 2, 4, 5, 6]; // which half-beats carry a note in each bar
  const scaleNotes = scale.map((s) => root + 12 + s);
  for (let bar = 0; bar < bars; bar++) {
    for (const [i, step] of steps.entries()) {
      if ((bar + i) % 4 === 3) continue; // leave a rest, so it breathes
      const idx = (bar * 3 + i * 2) % scaleNotes.length;
      const start = (bar * beatsPerBar + step * 0.5) * (60 / bpm);
      const len = (step === 0 || step === 4 ? 0.45 : 0.28);
      notes.push({ freq: hz(scaleNotes[idx]), start, len, vel: 0.26 + (i % 3) * 0.05, voice: "melody" });
    }
  }
  return notes;
}

const hz = (m) => 440 * Math.pow(2, (m - 69) / 12);

/** One note rendered additively, with a small attack and exponential decay. */
function addNote(buf, { freq, start, len, vel, voice }) {
  const from = Math.floor(start * RATE);
  const n = Math.floor(len * RATE);
  const attack = Math.min(0.012, len / 6) * RATE;
  const harmonics = voice === "pad" ? [1, 2, 3] : voice === "pulse" ? [1, 3, 5] : [1, 2, 4];
  for (let i = 0; i < n && from + i < buf.length; i++) {
    const t = i / RATE;
    const env = (i < attack ? i / attack : 1) * Math.exp((-t * (voice === "pad" ? 1.6 : 3.4)) / Math.max(0.2, len));
    let s = 0;
    for (const [k, h] of harmonics.entries()) s += Math.sin(2 * Math.PI * freq * h * t) / (k + 1.6);
    const v = s * env * vel;
    const at0 = from + i;
    buf[at0] += v;
    if (at0 + 1 < buf.length) buf[at0 + 1] += v * 0.12; // a touch of stereo spread
  }
}

/** A 16-bit PCM WAV. */
function wav(samples) {
  const buffer = Buffer.alloc(44 + samples.length * 2);
  buffer.write("RIFF", 0);
  buffer.writeUInt32LE(36 + samples.length * 2, 4);
  buffer.write("WAVE", 8);
  buffer.write("fmt ", 12);
  buffer.writeUInt32LE(16, 16);
  buffer.writeUInt16LE(1, 20);
  buffer.writeUInt16LE(1, 22);
  buffer.writeUInt32LE(RATE, 24);
  buffer.writeUInt32LE(RATE * 2, 28);
  buffer.writeUInt16LE(2, 32);
  buffer.writeUInt16LE(16, 34);
  buffer.write("data", 36);
  buffer.writeUInt32LE(samples.length * 2, 40);
  for (let i = 0; i < samples.length; i++) {
    const s = Math.max(-1, Math.min(1, samples[i]));
    buffer.writeInt16LE(Math.round(s * 32767), 44 + i * 2);
  }
  return buffer;
}

/** A standard MIDI file with one track: the chords and the melody, so a person can open it in anything. */
export function midiFile(events, bpm) {
  const ppq = 480;
  const bytes = [];
  const varLen = (n) => {
    const out = [n & 0x7f];
    n >>= 7;
    while (n) {
      out.unshift((n & 0x7f) | 0x80);
      n >>= 7;
    }
    return out;
  };
  const track = [];
  let last = 0;
  const sorted = events.slice().sort((a, b) => a.tick - b.tick || a.kind - b.kind);
  for (const e of sorted) {
    track.push(...varLen(Math.max(0, e.tick - last)));
    last = e.tick;
    track.push(e.status, ...e.bytes);
  }
  track.push(...varLen(0), 0xff, 0x2f, 0x00);
  const header = [0x4d, 0x54, 0x68, 0x64, 0, 0, 0, 6, 0, 1, 0, 1, (ppq >> 8) & 0xff, ppq & 0xff];
  const size = track.length;
  const chunk = [0x4d, 0x54, 0x72, 0x6b, (size >> 24) & 0xff, (size >> 16) & 0xff, (size >> 8) & 0xff, size & 0xff];
  bytes.push(...header, ...chunk, ...track);
  return Buffer.from(bytes);
}

export const audio = {
  name: "audio",
  summary: "audio: a composed score as WAV and MIDI, a waveform, and MP3 when ffmpeg is present",
  tools: [
    tool("audio_compose", "Compose a score from a chord progression: WAV, MIDI, MP3 and a waveform.", {
      path: { type: "string", description: "Where to write it, e.g. 'audio/theme.wav'" },
      title: { type: "string", description: "The piece's name" },
      key: { type: "string", description: "Root note (default 'A')" },
      mode: { type: "string", enum: ["major", "minor", "dorian", "lydian"], description: "Default 'minor'" },
      bpm: { type: "number", description: "Tempo (default 96)" },
      bars: { type: "number", description: "Bars, up to 32 (default 8)" },
      progression: { type: "string", description: "Roman numerals, e.g. 'i-VI-III-VII'" },
      octave: { type: "number", description: "The chord root's octave (default 3)" },
    }, ["path"]),
    tool("audio_waveform", "Draw the waveform (and a level meter) of a WAV as PNG.", {
      path: { type: "string", description: "The .wav to draw" },
    }, ["path"]),
  ],
  async run(name, args) {
    if (name === "audio_compose") {
      const mode = SCALES[args.mode] ? args.mode : "minor";
      const scale = SCALES[mode];
      const root = midi(args.key || "A", Number(args.octave) || 3);
      const bpm = Math.min(200, Math.max(40, Number(args.bpm) || 96));
      const bars = Math.min(32, Math.max(1, Number(args.bars) || 8));
      const tokens = String(args.progression || DEFAULT_PROGRESSION[mode]).split(/[-–\s]+/).filter(Boolean);
      if (!tokens.length) throw new Error("give a progression like 'i-VI-III-VII'");
      const beat = (60 / bpm) * 4;
      const total = beat * bars;
      const samples = new Float32Array(Math.ceil(total * RATE) + RATE);
      const notes = [];
      const ticks = [];
      const ppq = 480;

      for (let bar = 0; bar < bars; bar++) {
        const tones = chord(tokens[bar % tokens.length], root, scale);
        tones.forEach((m, voice) => {
          notes.push({ freq: hz(m), start: bar * beat, len: beat * 0.96, vel: voice === 0 ? 0.2 : 0.12, voice: "pad" });
        });
        // A root pulse on each beat: the thing that makes it feel like a score and not a drone.
        for (let b = 0; b < 4; b++) {
          notes.push({ freq: hz(tones[0] - 12), start: bar * beat + b * (beat / 4), len: 0.16, vel: 0.14, voice: "pluck" });
        }
        // MIDI: the chord held for the bar.
        const t0 = bar * beat;
        tones.forEach((m) => {
          ticks.push({ tick: Math.round((t0 / (60 / bpm)) * ppq), kind: 1, status: 0x90, bytes: [m, 72] });
          ticks.push({ tick: Math.round(((t0 + beat * 0.94) / (60 / bpm)) * ppq), kind: 0, status: 0x80, bytes: [m, 0] });
        });
      }
      for (const n of melody(tokens, root, scale, bars, bpm)) {
        notes.push(n);
        ticks.push({ tick: Math.round((n.start / (60 / bpm)) * ppq), kind: 1, status: 0x90, bytes: [Math.round(69 + 12 * Math.log2(n.freq / 440)), 64] });
        ticks.push({ tick: Math.round(((n.start + n.len) / (60 / bpm)) * ppq), kind: 0, status: 0x80, bytes: [Math.round(69 + 12 * Math.log2(n.freq / 440)), 0] });
      }

      for (const n of notes) addNote(samples, n);
      let peak = 0;
      for (const s of samples) peak = Math.max(peak, Math.abs(s));
      const gain = peak > 0 ? Math.min(1, 0.86 / peak) : 1;
      for (let i = 0; i < samples.length; i++) samples[i] *= gain;
      // A short fade so the file ends cleanly.
      const fade = Math.min(samples.length, RATE * 0.6);
      for (let i = 0; i < fade; i++) samples[samples.length - 1 - i] *= i / fade;

      const base = args.path.replace(/\.[^.]+$/, "");
      const wavPath = at(base + ".wav");
      await save(wavPath, wav(samples));
      const midiPath = at(base + ".mid");
      await save(midiPath, midiFile(ticks, bpm));
      const files = [{ kind: "audio", path: wavPath }, { kind: "midi", path: midiPath }];

      if (await hasFfmpeg()) {
        const mp3Path = at(base + ".mp3");
        await ensureDir(mp3Path);
        await ffmpeg(["-i", wavPath, "-codec:a", "libmp3lame", "-qscale:a", "4", mp3Path]);
        files.unshift({ kind: "audio", path: mp3Path });
      }

      const wavePath = side(args.path, "png");
      await save(wavePath, await shoot(waveformHtml(args.title || path.basename(base), samples, bpm, tokens), { width: 1120, height: 400, scale: 2 }));
      files.push({ kind: "preview", path: wavePath });
      const length = (samples.length / RATE).toFixed(1);
      return made(`Composed ${args.title || path.basename(base)}: ${bars} bars, ${bpm} bpm, ${mode} in ${args.key || "A"}, ${length}s.`, files);
    }
    if (name === "audio_waveform") {
      const { readFile } = await import("node:fs/promises");
      const buf = await readFile(at(args.path));
      const samples = new Float32Array((buf.length - 44) / 2);
      for (let i = 0; i < samples.length; i++) samples[i] = buf.readInt16LE(44 + i * 2) / 32768;
      const target = side(args.path, "png");
      await save(target, await shoot(waveformHtml(path.basename(args.path), samples, 96, []), { width: 1120, height: 400, scale: 2 }));
      return made(`Drew the waveform of ${args.path}.`, [{ kind: "preview", path: target }]);
    }
    throw new Error(`audio has no tool "${name}"`);
  },
};

/** The waveform as a page: an envelope per column, plus the progression underneath. */
function waveformHtml(title, samples, bpm, tokens) {
  const cols = 900;
  const step = Math.max(1, Math.floor(samples.length / cols));
  const peaks = [];
  for (let i = 0; i < cols; i++) {
    let peak = 0;
    for (let k = i * step; k < (i + 1) * step && k < samples.length; k++) peak = Math.max(peak, Math.abs(samples[k]));
    peaks.push(peak);
  }
  const bars = peaks.map((p, i) => `<i style="height:${Math.max(2, p * 100)}%;${i % 2 ? "" : "opacity:.55"}"></i>`).join("");
  const seconds = (samples.length / RATE).toFixed(1);
  return page(title, `${head(title, `audio · ${seconds}s · ${bpm} bpm`)}<main>
    <div class="wave">${bars}</div>
    <div class="axis">${tokens.length ? tokens.join("  ·  ") : ""}</div></main>`, {
    css: `
      main{padding:22px 26px}
      .wave{display:flex;align-items:center;gap:1px;height:190px}
      .wave i{flex:1;background:linear-gradient(180deg,#95BF47,#4C6FFF);border-radius:1px;min-width:1px}
      .axis{margin-top:14px;font:600 12px ui-monospace,Menlo,monospace;color:var(--text2);letter-spacing:.06em}
    `,
  });
}
