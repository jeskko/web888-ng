// SPDX-License-Identifier: GPL-3.0-or-later
// A carrier's fine spectrum (pure, unit-tested): the carrier found in the
// passband, mixed to 0 Hz out of the wide IQ and brought down to ~117
// samples a second, an hour of which is kept; lines of its spectrum made
// from that at any span and speed, and what stands beside the carrier.
//
// What moves shifts the frequency: the ionosphere's layers by a fraction
// of a hertz, aircraft by up to tens, the irregularities of an aurora
// spread it over as much. Sound in the sidebands is no shift: it stands on
// both sides of the carrier alike (`Sides.alike`), what is scattered
// doesn't.

import { fft } from "./view/afspec.ts";

/** Wide IQ to fine: two FIR stages. */
const DIV1 = 16;
const DIV2 = 32;
const DIV = DIV1 * DIV2;
/** Flat to this far from the carrier (Hz, at 60 kS/s). */
export const DOP_HALF = 50;
/** What is kept (s). */
export const DOP_KEEP = 3600;

/** The spans offered (Hz to each side) and their transforms (samples at
 * ~117 S/s: 256 is 2.2 s). */
export const DOP_SPANS = [
  { half: 50, n: 256 },
  { half: 20, n: 512 },
  { half: 5, n: 2048 },
] as const;
/** Seconds a line. */
export const DOP_SPEEDS = [1, 5, 15] as const;

/** A low-pass (windowed sinc, Blackman), gain 1 at 0 Hz; `fc`: of the rate. */
export function lowpass(taps: number, fc: number): Float32Array {
  const h = new Float32Array(taps);
  let sum = 0;
  for (let i = 0; i < taps; i++) {
    const x = i - (taps - 1) / 2;
    const u = (2 * Math.PI * i) / (taps - 1);
    const w = 0.42 - 0.5 * Math.cos(u) + 0.08 * Math.cos(2 * u);
    h[i] = (x === 0 ? 2 * fc : Math.sin(2 * Math.PI * fc * x) / (Math.PI * x)) * w;
    sum += h[i];
  }
  return h.map((v) => v / sum);
}

/** Complex FIR with decimation. */
class Fir {
  private re: Float32Array;
  private im: Float32Array;
  private at = 0;
  private wait: number;
  private h: Float32Array;
  private div: number;
  constructor(h: Float32Array, div: number) {
    this.h = h;
    this.div = div;
    this.wait = div;
    // twice over, so that a run of taps is always in one piece
    this.re = new Float32Array(2 * h.length);
    this.im = new Float32Array(2 * h.length);
  }
  /** One sample in; true when one is due out (`outRe`, `outIm`). */
  outRe = 0;
  outIm = 0;
  push(re: number, im: number): boolean {
    const n = this.h.length;
    this.re[this.at] = this.re[this.at + n] = re;
    this.im[this.at] = this.im[this.at + n] = im;
    this.at = (this.at + 1) % n;
    if (--this.wait) return false;
    this.wait = this.div;
    let a = 0;
    let b = 0;
    for (let i = 0, k = this.at; i < n; i++, k++) {
      a += this.h[i] * this.re[k];
      b += this.h[i] * this.im[k];
    }
    this.outRe = a;
    this.outIm = b;
    return true;
  }
}

/** The carrier at `offset` Hz in wide IQ, at a rate of `rate / 512`. */
export class Narrow {
  readonly rate: number;
  private a: Fir;
  private b: Fir;
  private c = 1;
  private s = 0;
  private dc: number;
  private ds: number;
  constructor(offset: number, rate: number) {
    this.rate = rate / DIV;
    this.a = new Fir(lowpass(96, 0.25 / DIV1), DIV1);
    this.b = new Fir(lowpass(1400, 0.5 / DIV2), DIV2);
    const w = (-2 * Math.PI * offset) / rate;
    this.dc = Math.cos(w);
    this.ds = Math.sin(w);
  }
  /** The samples this block completes (I, Q interleaved). */
  push(iq: Float32Array): number[] {
    const out: number[] = [];
    let { c, s } = this;
    for (let i = 0; i < iq.length; i += 2) {
      if (this.a.push(iq[i] * c - iq[i + 1] * s, iq[i] * s + iq[i + 1] * c) && this.b.push(this.a.outRe, this.a.outIm)) {
        out.push(this.b.outRe, this.b.outIm);
      }
      const t = c * this.dc - s * this.ds;
      s = c * this.ds + s * this.dc;
      c = t;
    }
    const m = Math.hypot(c, s);
    this.c = c / m;
    this.s = s / m;
    return out;
  }
}

/** A window with side lobes below -90 dB (Blackman-Harris, 4 terms). */
function window4(n: number): Float32Array {
  return Float32Array.from({ length: n }, (_, i) => {
    const u = (2 * Math.PI * i) / n;
    return 0.35875 - 0.48829 * Math.cos(u) + 0.14128 * Math.cos(2 * u) - 0.01168 * Math.cos(3 * u);
  });
}
const windows = new Map<number, Float32Array>();
function win(n: number): Float32Array {
  let w = windows.get(n);
  if (!w) windows.set(n, (w = window4(n)));
  return w;
}

/** Powers, -rate/2 first, of `n` samples padded to `2n` points. */
function powers(x: (k: number) => [number, number], n: number): Float64Array {
  const m = 2 * n;
  const re = new Float32Array(m);
  const im = new Float32Array(m);
  const w = win(n);
  for (let i = 0; i < n; i++) {
    const [a, b] = x(i);
    re[i] = a * w[i];
    im[i] = b * w[i];
  }
  fft(re, im);
  return Float64Array.from({ length: m }, (_, i) => {
    const k = (i + n) % m;
    return re[k] * re[k] + im[k] * im[k];
  });
}

/** Where a peak at point `k` really is (points, from its neighbours). */
function between(p: Float64Array, k: number): number {
  if (k < 1 || k + 1 >= p.length) return k;
  const [a, b, c] = [p[k - 1], p[k], p[k + 1]].map((v) => Math.log(v + 1e-300));
  const d = a - 2 * b + c;
  return d < 0 ? k + (0.5 * (a - c)) / d : k;
}

const median = (v: ArrayLike<number>) => Float64Array.from(v).sort()[v.length >> 1];

const FIND_N = 32768;
const FIND_BLOCKS = 4;

/** Looks for the strongest steady line of a range (~2 s at 60 kS/s). */
export class CarrierFinder {
  private buf = new Float32Array(2 * FIND_N);
  private fill = 0;
  private sum: Float64Array | null = null;
  private blocks = 0;
  /** `lo..hi`: Hz from the bin's centre. */
  private lo: number;
  private hi: number;
  constructor(lo: number, hi: number) {
    this.lo = lo;
    this.hi = hi;
  }
  /** The line (Hz from the centre), null if none stands out, or
   * undefined while it still listens. */
  push(iq: Float32Array, rate: number): number | null | undefined {
    for (let i = 0; i < iq.length; i++) {
      this.buf[this.fill++] = iq[i];
      if (this.fill < this.buf.length) continue;
      this.fill = 0;
      const p = powers((k) => [this.buf[2 * k], this.buf[2 * k + 1]], FIND_N);
      if (this.sum) for (let k = 0; k < p.length; k++) this.sum[k] += p[k];
      else this.sum = p;
      if (++this.blocks < FIND_BLOCKS) continue;
      const s = this.sum;
      this.sum = null;
      this.blocks = 0;
      const df = rate / s.length;
      const at = (f: number) => Math.min(s.length - 1, Math.max(0, Math.round(f / df) + s.length / 2));
      const a = at(this.lo);
      const b = at(this.hi);
      let best = a;
      for (let k = a; k <= b; k++) if (s[k] > s[best]) best = k;
      // 15 dB over the range's usual level: noise alone stays below ~8
      if (s[best] < 31.6 * median(s.subarray(a, b + 1))) return null;
      return (between(s, best) - s.length / 2) * df;
    }
    return undefined;
  }
}

/** The last hour of a carrier's narrow IQ. */
export class DopplerStore {
  readonly rate: number;
  private iq: Float32Array;
  /** Samples ever taken. */
  count = 0;
  constructor(rate: number, keep = DOP_KEEP) {
    this.rate = rate;
    this.iq = new Float32Array(2 * Math.ceil(rate * keep));
  }
  get size(): number {
    return this.iq.length / 2;
  }
  push(v: ArrayLike<number>): void {
    for (let i = 0; i + 1 < v.length; i += 2) {
      const k = this.count++ % this.size;
      this.iq[2 * k] = v[i];
      this.iq[2 * k + 1] = v[i + 1];
    }
  }
  /** Nothing came for `n` samples. */
  skip(n: number): void {
    this.push(new Float32Array(2 * Math.min(Math.max(0, n), this.size)));
  }
  /** Whether samples `from..from + n` are (still) here. */
  has(from: number, n: number): boolean {
    return from >= Math.max(0, this.count - this.size) && from + n <= this.count;
  }
  at(k: number): [number, number] {
    const i = k % this.size;
    return [this.iq[2 * i], this.iq[2 * i + 1]];
  }
}

export interface DopLine {
  /** dB, lowest frequency first. */
  db: Float32Array;
  /** Hz from the carrier as found, of the first and the last point. */
  f0: number;
  f1: number;
}

/** Line number `row` of `every` seconds (the average over them), `half`
 * Hz to each side; null if its samples aren't here. */
export function dopLine(s: DopplerStore, row: number, every: number, half: number, n: number): DopLine | null {
  const step = s.rate * every;
  const end = Math.round((row + 1) * step);
  // spectra half a window apart, ending within this line
  const looks = Math.max(1, Math.round((2 * step) / n));
  if (!s.has(end - n, n)) return null;
  const m = 2 * n;
  const df = s.rate / m;
  const k = Math.min(n, Math.floor(half / df));
  const sum = new Float64Array(2 * k);
  let got = 0;
  for (let i = 0; i < looks; i++) {
    const from = end - n - Math.round((i * step) / looks);
    if (!s.has(from, n)) break;
    const p = powers((j) => s.at(from + j), n);
    for (let j = 0; j < 2 * k; j++) sum[j] += p[n - k + j];
    got++;
  }
  return { db: Float32Array.from(sum, (v) => 10 * Math.log10(v / got + 1e-20)), f0: -k * df, f1: (k - 1) * df };
}

/** How many lines of `every` seconds there are so far. */
export const dopRows = (s: DopplerStore, every: number) => Math.floor(s.count / (s.rate * every));

/** The noise a line stands on (dB): its quietest fifth. */
export function dopFloor(l: DopLine): number {
  return Float32Array.from(l.db).sort()[Math.floor(l.db.length / 5)];
}

/** The carrier now: Hz from where it was found, over the last ~17 s. */
export function carrierNow(s: DopplerStore): number | null {
  const n = 2048;
  if (!s.has(s.count - n, n)) return null;
  const p = powers((j) => s.at(s.count - n + j), n);
  let best = 0;
  for (let k = 1; k < p.length; k++) if (p[k] > p[best]) best = k;
  return p[best] > 0 ? ((between(p, best) - n) * s.rate) / (2 * n) : null;
}

/** What stands 5 to 40 Hz beside the carrier. */
export interface Sides {
  /** The mean level above and below the carrier, dB over the noise. */
  up: number;
  down: number;
  /** 0..1: how far one side mirrors the other, as AM's sound does. */
  alike: number;
}

const SIDE_N = 128;

/** The sides over the last `seconds`, null until there is enough. */
export function sides(s: DopplerStore, seconds = 60): Sides | null {
  const n = SIDE_N;
  const hop = n / 2;
  const looks = Math.floor((seconds * s.rate - n) / hop);
  if (looks < 20 || !s.has(s.count - n - (looks - 1) * hop, n)) return null;
  const df = s.rate / n;
  const w = win(n);
  const a = Math.ceil(5 / df);
  const b = Math.floor(40 / df);
  const m = b - a + 1;
  const up = new Float64Array(m);
  const down = new Float64Array(m);
  const xr = new Float64Array(m);
  const xi = new Float64Array(m);
  const noise: number[] = [];
  const re = new Float32Array(n);
  const im = new Float32Array(n);
  const edge = Math.floor(DOP_HALF / df);
  for (let i = 0; i < looks; i++) {
    const from = s.count - n - i * hop;
    for (let j = 0; j < n; j++) {
      const [x, y] = s.at(from + j);
      re[j] = x * w[j];
      im[j] = y * w[j];
    }
    fft(re, im);
    // the carrier's own phase: what the sides are measured against
    let c = 0;
    for (const k of [1, 2, n - 2, n - 1]) if (re[k] ** 2 + im[k] ** 2 > re[c] ** 2 + im[c] ** 2) c = k;
    const g = Math.hypot(re[c], im[c]) || 1;
    const [cr, ci] = [re[c] / g, im[c] / g];
    const side = (k: number): [number, number] => {
      const q = (c + k + n) % n;
      return [re[q] * cr + im[q] * ci, im[q] * cr - re[q] * ci];
    };
    for (let k = 0; k < m; k++) {
      const [ur, ui] = side(a + k);
      const [lr, li] = side(-a - k);
      up[k] += ur * ur + ui * ui;
      down[k] += lr * lr + li * li;
      // against the lower side's conjugate
      xr[k] += ur * lr - ui * li;
      xi[k] += ur * li + ui * lr;
    }
    for (const k of [edge, edge - 1, edge - 2]) {
      for (const [x, y] of [side(k), side(-k)]) noise.push(x * x + y * y);
    }
  }
  // the median of an exponential spread is ln 2 of its mean
  const floor = median(noise) / Math.LN2 + 1e-300;
  const mean = (v: Float64Array) => v.reduce((x, y) => x + y, 0) / m / looks;
  let alike = 0;
  for (let k = 0; k < m; k++) alike += Math.hypot(xr[k], xi[k]) / Math.sqrt(up[k] * down[k] + 1e-300) / m;
  return { up: 10 * Math.log10(mean(up) / floor + 1e-10), down: 10 * Math.log10(mean(down) / floor + 1e-10), alike };
}

/** What the sides are: nothing over the noise, sound, neither side like
 * the other, or some of both. */
export type SideKind = "quiet" | "sound" | "scatter" | "mixed";
export function sideKind(s: Sides): SideKind {
  if (Math.max(s.up, s.down) < 4) return "quiet";
  return s.alike > 0.6 ? "sound" : s.alike < 0.25 ? "scatter" : "mixed";
}
