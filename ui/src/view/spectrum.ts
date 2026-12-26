// SPDX-License-Identifier: GPL-3.0-or-later
// Spectrum (Canvas 2D) above the waterfall: the newest line (peak of the
// bins under each pixel), a slow average, dB grid, the frequency scale,
// the receiver's passband and dial marker, other users' markers, the
// skimmers' ranges, their latest spots as labels above the scale,
// frequency labels (stations, activity) along the top, and the band
// ribbon between the plot and the scale.

import { FLAG_NEW_GEN, type WfLine } from "../proto.ts";
import { shownOffset, tickLabel, tickStep } from "../fmt.ts";
import { placeLabels } from "../spots.ts";
import type { RibbonPiece } from "../markers.ts";

export const SCALE_PX = 20;

export interface Passband {
  dial: number;
  lo: number;
  hi: number;
  /** The user's name, drawn by the dial marker. */
  name?: string;
}

/** Another user on the scale; `on`: the one listened along to. */
export interface Marker {
  hz: number;
  on: boolean;
  name?: string;
}

/** A skimmer on the scale: the range it decodes. */
export interface SkimBar {
  lo: number;
  hi: number;
  colour: string;
  /** Waiting for a channel: drawn dimmed. */
  waiting: boolean;
}

/** Spot label colours by mode; skimmer bars use the same. */
export function modeColour(mode: string): string {
  return mode === "WSPR" ? "#ffb37f" : mode === "FT8" ? "#7fd1ff" : "#c89bff";
}

/** Height of the skimmer bars on the scale's bottom edge (CSS px). */
export const SKIM_PX = 4;

/** A spot on the scale: its signal's frequency and label. */
export interface SpotLabel<T = unknown> {
  hz: number;
  text: string;
  /** Not FT8: drawn in another colour (WSPR in a third). */
  other: boolean;
  wspr?: boolean;
  item: T;
}

/** Where a spot's label was drawn (device px), for pointer hits. */
export interface SpotHit<T = unknown> {
  x0: number;
  x1: number;
  y0: number;
  y1: number;
  item: T;
}

/** Spot label rows and row height (CSS px). */
const SPOT_ROWS = 3;
const SPOT_ROW_PX = 13;

/** A frequency label along the top. */
export interface FreqLabel<T = unknown> {
  hz: number;
  text: string;
  colour: string;
  /** A disc before the text, filled so far, in its own colour. */
  light?: { fill: number; colour: string };
  item: T;
}

/** Frequency label rows, row height, and the first row's top (below the
 * users' names) (CSS px). */
const LABEL_ROWS = 3;
const LABEL_ROW_PX = 14;
const LABEL_TOP_PX = 18;

/** A signal named by "label every signal": its extent, a short name,
 * drawn dimmed with "?" when not sure. */
export interface SigMark<T = unknown> {
  lo: number;
  hi: number;
  hz: number;
  text: string;
  colour: string;
  sure: boolean;
  item: T;
}

/** Signal label rows and row height (CSS px), under the frequency
 * labels. */
const SIG_ROWS = 2;
const SIG_ROW_PX = 13;

/** Height of the band ribbon (CSS px). */
export const RIBBON_PX = 12;

/** Where a ribbon piece was drawn (device px), for hover texts. */
export interface RibbonHit {
  x0: number;
  x1: number;
  piece: RibbonPiece;
}

/** Bins wider than this many device pixels are interpolated between their
 * centres (the waterfall's shader does the same). */
export const COARSE_PX = 3;

/** Marker triangle size (CSS px). */
export const MARK_PX = 7;

/** 20th percentile of a line's levels (dB): a robust noise floor. */
export function noiseFloor(l: WfLine): number {
  const h = new Uint32Array(256);
  for (const v of l.levels) h[v]++;
  let acc = 0;
  const want = 0.2 * l.levels.length;
  for (let v = 0; v < 256; v++) {
    acc += h[v];
    if (acc >= want) return l.db0 + v * l.dbStep;
  }
  return l.db0;
}

export class Spectrum {
  private canvas: HTMLCanvasElement;
  private ctx: CanvasRenderingContext2D;
  private last: WfLine | null = null;
  private avg: Float32Array | null = null;
  /** The highest level each bin reached (dB), while peak hold is on. */
  private peak: Float32Array | null = null;
  /** Peak hold: drawn, and kept up to date. */
  peakOn = false;
  /** The spot labels of the last draw. */
  spotHits: SpotHit[] = [];
  /** The frequency labels of the last draw. */
  labelHits: SpotHit[] = [];
  /** The signal labels of the last draw. */
  sigHits: SpotHit[] = [];
  /** The ribbon of the last draw, top pieces last; and its rows. */
  ribbonHits: RibbonHit[] = [];
  ribbonY: [number, number] = [0, 0];

  constructor(canvas: HTMLCanvasElement) {
    this.canvas = canvas;
    this.ctx = canvas.getContext("2d")!;
  }

  push(l: WfLine): void {
    const fresh = !this.avg || !this.last || l.flags & FLAG_NEW_GEN || l.df !== this.last.df;
    const moved = !fresh && (this.avg!.length !== l.levels.length || l.f0 !== this.last!.f0);
    if (fresh) {
      this.avg = new Float32Array(l.levels.length);
      for (let k = 0; k < l.levels.length; k++) this.avg[k] = l.db0 + l.levels[k] * l.dbStep;
    } else if (moved) {
      // the view moved: the average goes along where it overlaps
      const old = this.avg!;
      const shift = (l.f0 - this.last!.f0) / l.df;
      this.avg = new Float32Array(l.levels.length);
      for (let k = 0; k < l.levels.length; k++) {
        const v = l.db0 + l.levels[k] * l.dbStep;
        const j = Math.round(k + shift);
        this.avg[k] = j >= 0 && j < old.length ? old[j] + 0.15 * (v - old[j]) : v;
      }
    } else {
      for (let k = 0; k < l.levels.length; k++) this.avg![k] += 0.15 * (l.db0 + l.levels[k] * l.dbStep - this.avg![k]);
    }
    if (!this.peakOn) this.peak = null;
    else if (fresh || !this.peak) {
      this.peak = new Float32Array(l.levels.length);
      for (let k = 0; k < l.levels.length; k++) this.peak[k] = l.db0 + l.levels[k] * l.dbStep;
    } else if (moved) {
      // the view moved: the peaks go along where it overlaps
      const old = this.peak;
      const shift = (l.f0 - this.last!.f0) / l.df;
      this.peak = new Float32Array(l.levels.length);
      for (let k = 0; k < l.levels.length; k++) {
        const v = l.db0 + l.levels[k] * l.dbStep;
        const j = Math.round(k + shift);
        this.peak[k] = j >= 0 && j < old.length ? Math.max(old[j], v) : v;
      }
    } else {
      const p = this.peak;
      for (let k = 0; k < l.levels.length; k++) p[k] = Math.max(p[k], l.db0 + l.levels[k] * l.dbStep);
    }
    this.last = l;
  }

  /** Start the peaks afresh from the next line. */
  clearPeak(): void {
    this.peak = null;
  }

  /** A small label on a dark box with its top at `y`: starting at `x`,
   * ending there (`left`), or centred on it. */
  private tag(text: string, x: number, y: number, colour: string, dpr: number, left = false, centre = false): void {
    const { ctx } = this;
    ctx.font = `${11 * dpr}px system-ui, sans-serif`;
    ctx.textBaseline = "top";
    const tw = ctx.measureText(text).width;
    const x0 = centre ? x - tw / 2 : left ? x - tw - 6 * dpr : x;
    ctx.fillStyle = "rgba(11, 14, 22, 0.75)";
    ctx.fillRect(x0 - 2 * dpr, y, tw + 4 * dpr, 14 * dpr);
    ctx.fillStyle = colour;
    ctx.fillText(text, x0, y + 2 * dpr);
    ctx.textBaseline = "middle";
    ctx.font = `${10 * dpr}px system-ui, sans-serif`;
  }

  draw(
    start: number,
    span: number,
    minDb: number,
    maxDb: number,
    pb: Passband | null,
    dpr: number,
    marks: Marker[] = [],
    spots: SpotLabel[] = [],
    skims: SkimBar[] = [],
    labels: FreqLabel[] = [],
    ribbon: RibbonPiece[] = [],
    sigs: SigMark[] = [],
  ): void {
    const { ctx, canvas } = this;
    const w = canvas.width;
    const h = canvas.height;
    const sh = SCALE_PX * dpr;
    const rb = ribbon.length ? RIBBON_PX * dpr : 0;
    const ph = h - sh - rb; // plot height
    const sy = ph + rb; // the scale's top
    // show a little below the waterfall floor and well above its top
    const lo = minDb - 10;
    const hi = maxDb + 20;
    const y = (db: number) => ph - ((db - lo) / (hi - lo)) * ph;
    const x = (f: number) => ((f - start) / span) * w;

    ctx.fillStyle = "#0b0e16";
    ctx.fillRect(0, 0, w, h);
    if (!(Number.isFinite(lo) && Number.isFinite(hi) && hi > lo)) return;

    // dB grid
    ctx.font = `${10 * dpr}px system-ui, sans-serif`;
    ctx.lineWidth = 1;
    ctx.strokeStyle = "#1c2433";
    ctx.fillStyle = "#5d6b82";
    ctx.textBaseline = "middle";
    for (let d = Math.ceil(lo / 10) * 10; d <= hi; d += 10) {
      const yy = Math.round(y(d)) + 0.5;
      ctx.beginPath();
      ctx.moveTo(0, yy);
      ctx.lineTo(w, yy);
      ctx.stroke();
      if (d % 20 === 0) ctx.fillText(`${d}`, 4 * dpr, yy);
    }

    // passband
    if (pb) {
      const x0 = x(pb.dial + pb.lo);
      const x1 = x(pb.dial + pb.hi);
      ctx.fillStyle = "rgba(120, 170, 255, 0.16)";
      ctx.fillRect(x0, 0, Math.max(1, x1 - x0), ph);
    }

    // traces
    const l = this.last;
    if (l && this.avg) {
      const bin = (px: number) => (start + (px / w) * span - l.f0) / l.df;
      // bins wider than COARSE_PX pixels (the power line's 30 kHz in a
      // wide view): drawn interpolated
      const coarse = l.df > (COARSE_PX * span) / w;
      const trace = (val: (k: number) => number, style: string, peak: boolean) => {
        ctx.strokeStyle = style;
        ctx.beginPath();
        let pen = false;
        const last = l.levels.length - 1;
        for (let px = 0; px < w; px++) {
          if (coarse) {
            // between the bins' centres: a line, not steps
            const t = bin(px + 0.5);
            if (t < -0.5 || t > last + 0.5) {
              pen = false;
              continue;
            }
            const i = Math.min(Math.max(Math.floor(t), 0), last);
            const j = Math.min(i + 1, last);
            const f = Math.min(Math.max(t - i, 0), 1);
            const yy = y(val(i) + f * (val(j) - val(i)));
            if (pen) ctx.lineTo(px, yy);
            else ctx.moveTo(px, yy);
            pen = true;
            continue;
          }
          const b0 = Math.round(bin(px));
          const b1 = Math.max(b0, Math.round(bin(px + 1)) - 1);
          if (b1 < 0 || b0 >= l.levels.length) {
            pen = false;
            continue;
          }
          let v = peak ? -Infinity : 0;
          let n = 0;
          for (let k = Math.max(0, b0); k <= Math.min(l.levels.length - 1, b1); k++) {
            v = peak ? Math.max(v, val(k)) : v + val(k);
            n++;
          }
          if (!peak) v /= n;
          const yy = y(v);
          if (pen) ctx.lineTo(px, yy);
          else ctx.moveTo(px, yy);
          pen = true;
        }
        ctx.stroke();
      };
      ctx.lineWidth = dpr;
      const avg = this.avg;
      trace((k) => avg[k], "rgba(255, 210, 90, 0.9)", false);
      trace((k) => l.db0 + l.levels[k] * l.dbStep, "rgba(180, 220, 255, 0.45)", true);
      const pk = this.peakOn ? this.peak : null;
      if (pk && pk.length === l.levels.length) trace((k) => pk[k], "rgba(255, 110, 140, 0.85)", true);
    }

    // spots: a tick each, and labels in rows above the scale where they fit
    this.spotHits = [];
    if (spots.length) {
      ctx.font = `${10 * dpr}px system-ui, sans-serif`;
      ctx.textBaseline = "alphabetic";
      ctx.textAlign = "center";
      const rowH = SPOT_ROW_PX * dpr;
      const items = spots.map((s) => ({ item: s, x: x(s.hz), width: ctx.measureText(s.text).width })).filter((s) => s.x >= 0 && s.x <= w);
      for (const p of placeLabels(items, SPOT_ROWS, 4 * dpr)) {
        const s = p.item;
        const colour = s.wspr ? modeColour("WSPR") : s.other ? modeColour("FT4") : modeColour("FT8");
        ctx.fillStyle = colour;
        ctx.fillRect(Math.round(p.x), ph - 3 * dpr, dpr, 3 * dpr);
        if (p.row < 0) continue;
        const base = ph - 4 * dpr - p.row * rowH;
        const tw = ctx.measureText(s.text).width;
        ctx.fillStyle = "rgba(11, 14, 22, 0.7)";
        ctx.fillRect(p.x - tw / 2 - dpr, base - rowH + 2 * dpr, tw + 2 * dpr, rowH);
        ctx.fillStyle = colour;
        ctx.fillText(s.text, p.x, base - dpr);
        this.spotHits.push({ x0: p.x - tw / 2, x1: p.x + tw / 2, y0: base - rowH + 2 * dpr, y1: base + 2 * dpr, item: s.item });
      }
      ctx.textAlign = "start";
      ctx.textBaseline = "middle";
    }

    // dial marker, the user's name beside it
    if (pb) {
      const xd = Math.round(x(pb.dial)) + 0.5;
      ctx.strokeStyle = "#ff5a5a";
      ctx.lineWidth = dpr;
      ctx.beginPath();
      ctx.moveTo(xd, 0);
      ctx.lineTo(xd, ph);
      ctx.stroke();
      if (pb.name) this.tag(pb.name, xd + 3 * dpr, 2 * dpr, "#ff8a8a", dpr, xd > w - 80 * dpr);
    }

    // other users' names over their markers
    for (const u of marks) {
      const xx = x(u.hz);
      if (u.name && xx >= 0 && xx <= w) this.tag(u.name, xx, 2 * dpr, u.on ? "#ffd25a" : "#5ad17a", dpr, false, true);
    }

    // frequency labels in rows along the top, a tick at each frequency
    this.labelHits = [];
    if (labels.length) {
      ctx.font = `${10 * dpr}px system-ui, sans-serif`;
      ctx.textBaseline = "alphabetic";
      ctx.textAlign = "center";
      const rowH = LABEL_ROW_PX * dpr;
      const top = LABEL_TOP_PX * dpr;
      const disc = 7 * dpr; // and a gap
      const wide = (l: FreqLabel) => ctx.measureText(l.text).width + (l.light ? disc + 3 * dpr : 0);
      const items = labels.map((l) => ({ item: l, x: x(l.hz), width: wide(l) })).filter((l) => l.x >= 0 && l.x <= w);
      for (const p of placeLabels(items, LABEL_ROWS, 4 * dpr)) {
        const l = p.item;
        const y0 = top + Math.max(p.row, 0) * rowH;
        ctx.fillStyle = l.colour;
        if (p.row < 0) {
          // no room: a tick under the rows
          ctx.fillRect(Math.round(p.x), top + LABEL_ROWS * rowH, dpr, 3 * dpr);
          continue;
        }
        const tw = wide(l);
        ctx.fillStyle = "rgba(11, 14, 22, 0.7)";
        ctx.fillRect(p.x - tw / 2 - dpr, y0, tw + 2 * dpr, rowH - 2 * dpr);
        const base = y0 + rowH - 5 * dpr;
        ctx.fillStyle = l.colour;
        if (l.light) {
          // the disc at the left end, the text at the right
          ctx.textAlign = "right";
          ctx.fillText(l.text, p.x + tw / 2, base);
          ctx.textAlign = "center";
          const r = disc / 2 - dpr / 2;
          const cx = p.x - tw / 2 + disc / 2;
          const cy = base - 3.5 * dpr;
          ctx.fillStyle = ctx.strokeStyle = l.light.colour;
          ctx.lineWidth = dpr;
          ctx.beginPath();
          ctx.arc(cx, cy, r, 0, 2 * Math.PI);
          ctx.stroke();
          if (l.light.fill > 0) {
            // from the left
            const half = Math.PI * l.light.fill;
            ctx.beginPath();
            ctx.arc(cx, cy, r, Math.PI - half, Math.PI + half);
            ctx.fill();
          }
          ctx.fillStyle = l.colour;
        } else ctx.fillText(l.text, p.x, base);
        ctx.fillRect(Math.round(p.x), y0 + rowH - 2 * dpr, dpr, 3 * dpr);
        this.labelHits.push({ x0: p.x - tw / 2, x1: p.x + tw / 2, y0, y1: y0 + rowH, item: l.item });
      }
      ctx.textAlign = "start";
      ctx.textBaseline = "middle";
    }

    // signal labels under the frequency labels: the name, a line along
    // the signal's extent
    this.sigHits = [];
    if (sigs.length) {
      ctx.font = `${10 * dpr}px system-ui, sans-serif`;
      ctx.textBaseline = "alphabetic";
      ctx.textAlign = "center";
      const rowH = SIG_ROW_PX * dpr;
      const top = (LABEL_TOP_PX + LABEL_ROWS * LABEL_ROW_PX + 4) * dpr;
      const items = sigs
        .map((g) => {
          const text = g.sure ? g.text : `${g.text}?`;
          return { item: { g, text }, x: x(g.hz), width: ctx.measureText(text).width };
        })
        .filter((g) => g.x >= 0 && g.x <= w);
      for (const p of placeLabels(items, SIG_ROWS, 4 * dpr)) {
        const { g, text } = p.item;
        ctx.globalAlpha = g.sure ? 1 : 0.6;
        const y0 = top + Math.max(p.row, 0) * rowH;
        const x0 = Math.max(0, x(g.lo));
        const x1 = Math.min(w, x(g.hi));
        ctx.fillStyle = g.colour;
        // the extent: under the name, or alone where no row had room
        const ly = p.row < 0 ? top + SIG_ROWS * rowH : y0 + rowH - dpr;
        ctx.fillRect(x0, ly, Math.max(2 * dpr, x1 - x0), dpr);
        if (p.row >= 0) {
          const tw = ctx.measureText(text).width;
          ctx.fillStyle = "rgba(11, 14, 22, 0.75)";
          ctx.fillRect(p.x - tw / 2 - dpr, y0, tw + 2 * dpr, rowH - 2 * dpr);
          ctx.fillStyle = g.colour;
          ctx.fillText(text, p.x, y0 + rowH - 4 * dpr);
          this.sigHits.push({ x0: Math.min(p.x - tw / 2, x0), x1: Math.max(p.x + tw / 2, x1), y0, y1: y0 + rowH, item: g.item });
        }
        ctx.globalAlpha = 1;
      }
      ctx.textAlign = "start";
      ctx.textBaseline = "middle";
    }

    // band ribbon between the plot and the scale; band names where they fit
    this.ribbonHits = [];
    this.ribbonY = [ph, sy];
    if (rb) {
      ctx.fillStyle = "#0e121b";
      ctx.fillRect(0, ph, w, rb);
      ctx.font = `${9 * dpr}px system-ui, sans-serif`;
      ctx.textBaseline = "middle";
      for (const r of ribbon) {
        const x0 = Math.max(0, x(r.lo));
        const x1 = Math.min(w, x(r.hi));
        if (x1 <= x0) continue;
        ctx.fillStyle = r.colour;
        ctx.fillRect(x0, ph + dpr, Math.max(dpr, x1 - x0), rb - 2 * dpr);
        this.ribbonHits.push({ x0, x1, piece: r });
      }
      for (const r of ribbon) {
        if (!r.label) continue;
        const x0 = Math.max(0, x(r.lo));
        const tw = ctx.measureText(r.label).width;
        if (Math.min(w, x(r.hi)) - x0 < tw + 6 * dpr) continue;
        ctx.fillStyle = "#e8edf5";
        ctx.fillText(r.label, x0 + 3 * dpr, ph + rb / 2 + dpr / 2);
      }
    }

    // frequency scale
    ctx.fillStyle = "#121722";
    ctx.fillRect(0, sy, w, sh);
    const step = tickStep(span, w / (90 * dpr));
    ctx.strokeStyle = "#5d6b82";
    ctx.fillStyle = "#aab4c5";
    ctx.textBaseline = "middle";
    ctx.textAlign = "center";
    // ticks at round frequencies as shown (a converter's offset added)
    const off = shownOffset();
    for (let f = Math.ceil((start + off) / step) * step; f <= start + span + off; f += step) {
      const xx = Math.round(x(f - off)) + 0.5;
      ctx.beginPath();
      ctx.moveTo(xx, sy);
      ctx.lineTo(xx, sy + 4 * dpr);
      ctx.stroke();
      ctx.fillText(tickLabel(f, step), xx, sy + sh / 2 + 2 * dpr);
    }
    ctx.textAlign = "start";

    // skimmers: bars on the scale's bottom edge, at least 3 px wide
    const kb = SKIM_PX * dpr;
    for (const k of skims) {
      const x0 = x(k.lo);
      const x1 = x(k.hi);
      if (x1 < 0 || x0 > w) continue;
      const wd = Math.max(3 * dpr, x1 - x0);
      ctx.globalAlpha = k.waiting ? 0.35 : 0.9;
      ctx.fillStyle = k.colour;
      ctx.fillRect((x0 + x1) / 2 - wd / 2, h - kb, wd, kb);
    }
    ctx.globalAlpha = 1;

    // other users: triangles on the scale's top edge
    const m = MARK_PX * dpr;
    for (const u of marks) {
      const xx = x(u.hz);
      if (xx < -m || xx > w + m) continue;
      ctx.fillStyle = u.on ? "#ffd25a" : "#5ad17a";
      ctx.beginPath();
      ctx.moveTo(xx - m / 2, sy);
      ctx.lineTo(xx + m / 2, sy);
      ctx.lineTo(xx, sy + m);
      ctx.closePath();
      ctx.fill();
      // the one listened to also has an outline: not told by colour alone
      if (u.on) {
        ctx.strokeStyle = "#ffffff";
        ctx.lineWidth = 1.5 * dpr;
        ctx.stroke();
      }
    }
  }
}
