// SPDX-License-Identifier: GPL-3.0-or-later
// The TDoA page's logic without the DOM (doc/m9-tdoa.md): each receiver's
// wide IQ kept with its antenna times, the common window cut out of
// them for the engine (crates/tdoa-wasm in tdoa/worker.ts), receivers'
// addresses and positions as typed, the map's area and the heatmap's
// colours.

import { distanceKm, gridToLatLon, type LatLon } from "../geo.ts";

/** One wide IQ frame as kept: its first sample's frame number and antenna time. */
export interface TimedFrame {
  frame: number;
  time: number;
  centre: number;
  rate: number;
  /** I, Q interleaved. */
  iq: Float32Array;
}

/** A run of evenly spaced samples (between gaps), for the engine. */
export interface Seg {
  t0: number;
  rate: number;
  iq: Float32Array;
}

/** A frame whose time is off from its sample count by more than this (s) starts a new run. */
const JUMP_S = 0.002;

/** A receiver this far (s) behind the newest has stopped. */
export const LAG_S = 6;

/** The receivers whose IQ still comes, by the end of what each has: one
 * that stopped would hold the common window at its last sample. */
export function current<T>(rs: T[], end: (r: T) => number): T[] {
  const newest = Math.max(...rs.map(end));
  return rs.filter((r) => end(r) >= newest - LAG_S);
}

/** A receiver's wide IQ of the last `keepS` seconds, by antenna time. */
export class IqBuffer {
  frames: TimedFrame[] = [];
  keepS: number;

  constructor(keepS = 40) {
    this.keepS = keepS;
  }

  /** A new frame; a frame of another bin (the dial moved out of it) starts afresh. */
  push(f: TimedFrame): void {
    const last = this.frames[this.frames.length - 1];
    if (last && (last.centre !== f.centre || last.rate !== f.rate || f.time < last.time)) this.frames = [];
    this.frames.push(f);
    const t = f.time - this.keepS;
    let k = 0;
    while (k < this.frames.length && this.frames[k].time < t) k++;
    if (k) this.frames.splice(0, k);
  }

  clear(): void {
    this.frames = [];
  }

  get centre(): number | null {
    return this.frames.length ? this.frames[this.frames.length - 1].centre : null;
  }

  /** The antenna time just after the last sample held, or null. */
  get end(): number | null {
    const f = this.frames[this.frames.length - 1];
    return f ? f.time + f.iq.length / 2 / f.rate : null;
  }

  get start(): number | null {
    return this.frames.length ? this.frames[0].time : null;
  }

  /** The samples between antenna times t0 and t1, as runs: a new run
   * after lost frames or a jump in time. A run's rate comes from its
   * frames' times (the ADC clock as the timebase measured it) when they
   * span a second or more, else the nominal rate. */
  window(t0: number, t1: number): Seg[] {
    const runs: TimedFrame[][] = [];
    let run: TimedFrame[] = [];
    for (const f of this.frames) {
      const n = f.iq.length / 2;
      if (f.time + n / f.rate <= t0 || f.time >= t1) continue;
      const prev = run[run.length - 1];
      if (prev) {
        const pn = prev.iq.length / 2;
        const contiguous = f.frame === prev.frame + pn && Math.abs(f.time - (prev.time + pn / prev.rate)) < JUMP_S;
        if (!contiguous) {
          runs.push(run);
          run = [];
        }
      }
      run.push(f);
    }
    if (run.length) runs.push(run);
    const out: Seg[] = [];
    for (const r of runs) {
      const a = r[0];
      const b = r[r.length - 1];
      let rate = a.rate;
      if (b.time - a.time >= 1) {
        const fitted = (b.frame - a.frame) / (b.time - a.time);
        if (Math.abs(fitted / a.rate - 1) < 50e-6) rate = fitted;
      }
      // cut to [t0, t1)
      const total = (b.frame - a.frame) + b.iq.length / 2;
      // (a hair of tolerance: times that are whole samples stay whole)
      const i0 = Math.max(0, Math.ceil((t0 - a.time) * rate - 1e-6));
      const i1 = Math.min(total, Math.floor((t1 - a.time) * rate + 1e-6));
      if (i1 - i0 < 64) continue;
      const iq = new Float32Array(2 * (i1 - i0));
      for (const f of r) {
        const off = f.frame - a.frame; // this frame's first sample in the run
        const n = f.iq.length / 2;
        const s0 = Math.max(off, i0);
        const s1 = Math.min(off + n, i1);
        if (s1 <= s0) continue;
        iq.set(f.iq.subarray(2 * (s0 - off), 2 * (s1 - off)), 2 * (s0 - i0));
      }
      out.push({ t0: a.time + i0 / rate, rate, iq });
    }
    return out;
  }
}

/** Shifts runs by `df` Hz (a receiver whose bin is centred elsewhere),
 * with the phase from antenna time so runs stay coherent with each other. */
export function shift(segs: Seg[], df: number): Seg[] {
  if (df === 0) return segs;
  return segs.map((s) => {
    const iq = new Float32Array(s.iq.length);
    const w = -2 * Math.PI * df;
    for (let k = 0; k < s.iq.length / 2; k++) {
      const ph = w * (s.t0 % 1 + k / s.rate);
      const c = Math.cos(ph);
      const d = Math.sin(ph);
      const re = s.iq[2 * k];
      const im = s.iq[2 * k + 1];
      iq[2 * k] = re * c - im * d;
      iq[2 * k + 1] = re * d + im * c;
    }
    return { ...s, iq };
  });
}

/** FFT length for finding carriers (about 7 Hz lines at 60 kS/s). */
const CARRIER_N = 8192;

/** Steady carriers in `band` (Hz from the centre): lines standing
 * `minDb` above the band's median level in the power spectrum averaged
 * over the runs, at most `max` of the strongest, each as a range `half`
 * Hz either side. A carrier has no timing in it but most of the power:
 * two of them in the band make the correlation a ripple at their
 * difference frequency, which buries the modulation's peak. */
export function carriers(segs: Seg[], band: [number, number], minDb = 15, half = 60, max = 12): [number, number][] {
  const n = CARRIER_N;
  const acc = new Float64Array(n);
  let count = 0;
  let rate = 0;
  const re = new Float32Array(n);
  const im = new Float32Array(n);
  for (const s of segs) {
    rate = s.rate;
    const len = s.iq.length / 2;
    for (let o = 0; o + n <= len && count < 64; o += n) {
      for (let k = 0; k < n; k++) {
        const w = 0.5 - 0.5 * Math.cos((2 * Math.PI * k) / n);
        re[k] = s.iq[2 * (o + k)] * w;
        im[k] = s.iq[2 * (o + k) + 1] * w;
      }
      fftInPlace(re, im);
      for (let k = 0; k < n; k++) acc[k] += re[k] * re[k] + im[k] * im[k];
      count++;
    }
  }
  if (!count || !rate) return [];
  const df = rate / n;
  const freq = (k: number) => (k < n / 2 ? k : k - n) * df;
  const inBand: number[] = [];
  for (let k = 0; k < n; k++) if (freq(k) >= band[0] && freq(k) <= band[1]) inBand.push(k);
  if (inBand.length < 16) return [];
  const levels = inBand.map((k) => acc[k]).sort((a, b) => a - b);
  const thr = levels[levels.length >> 1] * 10 ** (minDb / 10);
  const peaks: { f: number; p: number }[] = [];
  for (const k of inBand) {
    const p = acc[k];
    if (p > thr && p >= acc[(k + n - 1) % n] && p >= acc[(k + 1) % n]) peaks.push({ f: freq(k), p });
  }
  peaks.sort((a, b) => b.p - a.p);
  return peaks.slice(0, max).map((x) => [x.f - half, x.f + half] as [number, number]);
}

/** In-place radix-2 FFT (length a power of two). */
function fftInPlace(re: Float32Array, im: Float32Array): void {
  const n = re.length;
  for (let i = 1, j = 0; i < n; i++) {
    let bit = n >> 1;
    for (; j & bit; bit >>= 1) j ^= bit;
    j ^= bit;
    if (i < j) {
      [re[i], re[j]] = [re[j], re[i]];
      [im[i], im[j]] = [im[j], im[i]];
    }
  }
  for (let len = 2; len <= n; len <<= 1) {
    const a = (-2 * Math.PI) / len;
    for (let i = 0; i < n; i += len) {
      for (let k = 0; k < len / 2; k++) {
        const wr = Math.cos(a * k);
        const wi = Math.sin(a * k);
        const xr = re[i + k + len / 2] * wr - im[i + k + len / 2] * wi;
        const xi = re[i + k + len / 2] * wi + im[i + k + len / 2] * wr;
        re[i + k + len / 2] = re[i + k] - xr;
        im[i + k + len / 2] = im[i + k] - xi;
        re[i + k] += xr;
        im[i + k] += xi;
      }
    }
  }
}

/** What a typed receiver address is: this receiver (""), a bare
 * HOST[:PORT] (http:// URLs taken apart: the scheme is the page's), a
 * WebSocket URL to open directly, or a KiwiSDR (`kiwi://HOST[:PORT]`,
 * opened by the desktop app's adapter, web888-desktop). */
export type Target = { kind: "self" } | { kind: "host"; to: string } | { kind: "direct"; url: string };
/** How the page reaches a receiver: its own, or a WebSocket URL. */
export type Reach = { kind: "self" } | { kind: "direct"; url: string };

export function parseTarget(s: string): Target | null {
  s = s.trim();
  if (!s) return { kind: "self" };
  const kiwi = /^kiwi:\/\/(\[[0-9a-fA-F:]+\]|[A-Za-z0-9.-]+)(:\d{1,5})?\/?$/i.exec(s);
  if (kiwi) return { kind: "direct", url: `kiwi://${kiwi[1]}${kiwi[2] ?? ":8073"}` };
  if (/^kiwi:/i.test(s)) return null;
  if (/^wss?:\/\//i.test(s)) {
    try {
      const u = new URL(s);
      if (!/\/ws$/.test(u.pathname)) u.pathname = u.pathname.replace(/\/?$/, "/ws");
      return { kind: "direct", url: u.href };
    } catch {
      return null;
    }
  }
  if (/^https?:\/\//i.test(s)) {
    try {
      const u = new URL(s);
      return { kind: "host", to: u.port ? `${u.hostname}:${u.port}` : u.protocol === "https:" ? `${u.hostname}:443` : u.hostname };
    } catch {
      return null;
    }
  }
  s = s.replace(/\/+$/, "");
  return /^(\[[0-9a-fA-F:]+\]|[A-Za-z0-9.-]+)(:\d{1,5})?$/.test(s) ? { kind: "host", to: s } : null;
}

/** Where the page runs: on a web888 receiver (`standalone` false) or on
 * a site of its own (no receiver behind it), over HTTPS or not, and in
 * the desktop app (`native`: its sockets, KiwiSDRs too). */
export interface PageCtx {
  standalone: boolean;
  https: boolean;
  native?: boolean;
}

/** A KiwiSDR's address (`kiwi://`). */
export const isKiwi = (addr: string): boolean => /^\s*kiwi:/i.test(addr);

/** How to reach a typed receiver from this page: the browser always
 * connects itself. A `wss://`/`ws://` URL as it is; `https://HOST` as
 * `wss://HOST/ws`; `http://HOST` as `ws://HOST/ws`, except from an HTTPS
 * page (browsers refuse it as mixed content); a bare `HOST[:PORT]` with
 * the page's own scheme. Null: not an address, unreachable from here, or
 * "this receiver" on a site that has none. */
export function resolveTarget(addr: string, ctx: PageCtx): Reach | null {
  const s = addr.trim();
  const t = parseTarget(s);
  if (!t) return null;
  if (t.kind === "self") return ctx.standalone ? null : t;
  if (t.kind === "direct") return t.url.startsWith("kiwi:") && !ctx.native ? null : t;
  const direct = (scheme: "ws" | "wss", hostPort: string, path = "/"): Reach => ({ kind: "direct", url: `${scheme}://${hostPort}${path.replace(/\/?$/, "/")}ws` });
  if (/^https:\/\//i.test(s)) {
    const u = new URL(s);
    return direct("wss", u.host, u.pathname);
  }
  if (/^http:\/\//i.test(s)) {
    const u = new URL(s);
    return ctx.https ? null : direct("ws", u.host, u.pathname);
  }
  return direct(ctx.https ? "wss" : "ws", t.to);
}

/** The receivers' common ground for the engine: the grid's rate (the
 * highest: the engine's interpolation only upsamples cleanly) and the
 * band (Hz from the common centre) cut to what every receiver covers,
 * `frac` of its rate either side of its own centre. Null: no common band. */
export function common(band: [number, number], rxs: { offset: number; rate: number }[], frac = 0.4): { fs: number; band: [number, number] } | null {
  let [lo, hi] = band;
  for (const r of rxs) {
    lo = Math.max(lo, r.offset - frac * r.rate);
    hi = Math.min(hi, r.offset + frac * r.rate);
  }
  if (!(lo < hi)) return null;
  return { fs: Math.max(...rxs.map((r) => r.rate)), band: [lo, hi] };
}

/** The WebSocket URL for a target, from the page's own `/ws` URL. */
export function targetUrl(t: Reach, ownWs: string): string {
  return t.kind === "self" ? ownWs : t.url;
}

/** A position typed as "lat, lon" (decimal degrees) or a Maidenhead locator. */
export function parsePos(s: string): LatLon | null {
  s = s.trim();
  const m = /^(-?\d+(?:\.\d+)?)\s*[,; ]\s*(-?\d+(?:\.\d+)?)$/.exec(s);
  if (m) {
    const lat = Number(m[1]);
    const lon = Number(m[2]);
    return Math.abs(lat) <= 90 && Math.abs(lon) <= 180 ? [lat, lon] : null;
  }
  return gridToLatLon(s);
}

export function formatPos(p: LatLon): string {
  return `${p[0].toFixed(5)}, ${p[1].toFixed(5)}`;
}

/** The map's box: around the receivers, `km` beyond them on every side;
 * across 180° when that is the shorter way round (its edges run past ±180). */
export interface Box {
  lat0: number;
  lon0: number;
  lat1: number;
  lon1: number;
}

export function boxAround(points: LatLon[], km: number): Box {
  const lats = points.map((p) => p[0]);
  const [west, east] = lonSpan(points.map((p) => p[1]));
  const lat0 = Math.min(...lats);
  const lat1 = Math.max(...lats);
  const dlat = km / 111.2;
  const mid = Math.max(0.2, Math.cos((((lat0 + lat1) / 2) * Math.PI) / 180));
  // at most once round
  const dlon = Math.min(km / (111.3 * mid), (360 - (east - west)) / 2);
  return {
    lat0: Math.max(-85, lat0 - dlat),
    lat1: Math.min(85, lat1 + dlat),
    lon0: west - dlon,
    lon1: east + dlon,
  };
}

/** The shortest stretch of longitude holding all of `lons`: its west and
 * east ends, the east over 180 when it crosses there. */
function lonSpan(lons: number[]): [number, number] {
  const s = [...lons].sort((a, b) => a - b);
  let gap = s[0] + 360 - s[s.length - 1];
  let span: [number, number] = [s[0], s[s.length - 1]];
  for (let i = 1; i < s.length; i++) {
    if (s[i] - s[i - 1] > gap) {
      gap = s[i] - s[i - 1];
      span = [s[i], s[i - 1] + 360];
    }
  }
  return span;
}

/** `lon` as the box counts it: 0-360° east of its west edge. */
export function boxLon(b: Box, lon: number): number {
  return b.lon0 + ((((lon - b.lon0) % 360) + 360) % 360);
}

/** The grid's size for a box: about `cells` cells, square in km. */
export function gridFor(b: Box, cells = 24000): { nlat: number; nlon: number } {
  const mid = Math.max(0.2, Math.cos((((b.lat0 + b.lat1) / 2) * Math.PI) / 180));
  const h = b.lat1 - b.lat0;
  const w = (b.lon1 - b.lon0) * mid;
  const nlat = Math.max(8, Math.round(Math.sqrt((cells * h) / Math.max(w, 1e-6))));
  const nlon = Math.max(8, Math.round(cells / nlat));
  return { nlat, nlon };
}

/** The largest time difference two receivers can see (s): their distance over c. */
export function maxLag(a: LatLon, b: LatLon): number {
  return (distanceKm(a, b) * 1000) / 299_792_458;
}

/** The heatmap as RGBA, row 0 at the top (north): scores 0..1 through
 * the palette, transparent where low, opaque near the best. `rows` run
 * from lat0 (south) as the engine gives them. */
export function heatRgba(score: Float32Array, nlat: number, nlon: number, cmap: Uint8Array): Uint8ClampedArray {
  const out = new Uint8ClampedArray(nlat * nlon * 4);
  let best = 0;
  for (const v of score) if (v > best) best = v;
  if (best <= 0) return out;
  for (let r = 0; r < nlat; r++) {
    const src = (nlat - 1 - r) * nlon;
    for (let c = 0; c < nlon; c++) {
      const v = score[src + c] / best;
      const i = Math.round(Math.min(1, Math.max(0, v)) * 255);
      const o = 4 * (r * nlon + c);
      out[o] = cmap[4 * i];
      out[o + 1] = cmap[4 * i + 1];
      out[o + 2] = cmap[4 * i + 2];
      // fades in from 30 % of the best: the ridges stand out on the map
      out[o + 3] = Math.round(220 * Math.min(1, Math.max(0, (v - 0.3) / 0.6)));
    }
  }
  return out;
}

/** The engine's answer (crates/tdoa-wasm `td_run`). */
export interface PairResult {
  a: number;
  b: number;
  lag0: number;
  step: number;
  blocks: number;
  peak_lag: number;
  peak: number;
  floor: number;
  q: number;
  peaks: { lag: number; power: number; width: number; sig: number }[];
  power: number[];
}

export interface FixResult {
  lat: number;
  lon: number;
  score: number;
  extent_km: number;
}

export interface RunResult {
  error?: string;
  t0?: number;
  n?: number;
  pairs?: PairResult[];
  fixes?: FixResult[];
}

/** What the worker is asked to do. */
export interface RunRequest {
  id: number;
  receivers: { lat: number; lon: number; delay: number; segs: Seg[] }[];
  fs: number;
  block: number;
  margin: number;
  band: [number, number];
  /** Left out (Hz from the centre): steady carriers. */
  notches: [number, number][];
  phat: boolean;
  box: Box;
  nlat: number;
  nlon: number;
}

export interface RunReply {
  id: number;
  result?: RunResult;
  map?: Float32Array;
  ms?: number;
  error?: string;
}

// ---- calibration on time stations ----

/** A time station whose seconds are marked (doc/m9-tdoa.md §3.5). */
export interface CalStation {
  id: string;
  name: string;
  at: LatLon;
  khz: number[];
  marker: Marker;
  /** Where a receiver on time finds the marker's edge against the path
   * model (s): the station's own advance, its marker's rise and the
   * model's error together. */
  edge: number;
  /** Whether minute `m` of the hour (UTC) carries the marks. */
  minute: (m: number) => boolean;
  /** Seconds of the minute without a mark, or with another one. */
  skip?: (sec: number) => boolean;
  /** What the edge constant rests on. */
  basis: string;
  /** Ground wave (LF): the path is the distance at c, not the sky wave's. */
  ground?: boolean;
}

/** The stations, west to east. */
export const CAL_STATIONS: CalStation[] = [
  {
    // WWVH: Kekaha, Kauai; a 5 ms 1200 Hz tick (6 cycles) at each second
    id: "wwvh",
    name: "WWVH",
    at: [21.9886, -159.7636],
    khz: [2500, 5000, 10000, 15000],
    marker: { kind: "tick", tone: 1200, len: 0.005 },
    edge: 0,
    minute: () => true,
    skip: (s) => s === 0 || s === 29 || s === 59,
    basis: "the tick starts on the second; not yet seen folded (New Zealand's Kiwis, 7300 km, scattered by ms)",
  },
  {
    // WWV: Fort Collins; a 5 ms 1000 Hz tick at each second but 29 and
    // 59 (second 0: the minute's 0.8 s tone)
    id: "wwv",
    name: "WWV",
    at: [40.6806, -105.0403],
    khz: [2500, 5000, 10000, 15000, 20000],
    marker: { kind: "tick", tone: 1000, len: 0.005 },
    edge: 0,
    minute: () => true,
    skip: (s) => s === 0 || s === 29 || s === 59,
    basis: "the tick starts on the second; GPS Kiwis at 700 and 1500 km (2026-11-22, 10 MHz): +2.1 and +1.5 ms, the Kiwis' own lateness and the layer",
  },
  {
    // MSF: Anthorn; the carrier off 0.1-0.5 s from each second's start
    id: "msf",
    name: "MSF",
    at: [54.9116, -3.2785],
    khz: [60],
    marker: { kind: "drop", fall: 0.005 },
    edge: 0.3e-3,
    minute: () => true,
    ground: true,
    basis: "GPS Kiwis on the ground wave by day (2026-12-21 10:34-10:50, three folds): 130 km +0.305/+0.299 ms (±2 us), 300 km +0.21 to +0.29 ms; at night the sky wave moves it 0.2-0.7 ms",
  },
  {
    // DCF77: Mainflingen; the carrier lowered to 15 % for 0.1 or 0.2 s
    // from each second's start but 59
    id: "dcf77",
    name: "DCF77",
    at: [50.0156, 9.0108],
    khz: [77.5],
    marker: { kind: "drop", fall: 0.005 },
    edge: 0.21e-3,
    minute: () => true,
    skip: (s) => s === 59,
    ground: true,
    basis: "GPS Kiwis on the ground wave by day (2026-12-21 10:32-10:50, three folds): 111 km +0.19 to +0.24 ms (±13-23 us; +0.23 at night too), 750 km +0.08 to -0.08 ms (moving: the sky wave mixing in); the web888 units at 1900-2000 km too weak by day",
  },
  {
    // RWM: Taldom; the carrier keyed on 0.1 s at each second
    id: "rwm",
    name: "RWM",
    at: [56.733, 37.633],
    khz: [4996, 9996, 14996],
    marker: { kind: "carrier" },
    edge: -0.24e-3,
    minute: (m) => (m >= 10 && m < 20) || (m >= 40 && m < 50),
    skip: (s) => s === 0,
    basis: "two GPS-timed web888 units on one-hop paths, nine windows on 4996 kHz (2026-12-20): -0.18 to -0.35 ms",
  },
  {
    // BPM: Pucheng; a 10 ms 1000 Hz tick at each second, sent 20 ms
    // before UTC's; UT1's ticks (100 ms) or the call sign in the other
    // minutes
    id: "bpm",
    name: "BPM",
    at: [34.948, 109.543],
    khz: [2500, 5000, 10000, 15000],
    marker: { kind: "tick", tone: 1000, len: 0.01 },
    edge: -20e-3,
    minute: (m) => m % 15 < 10,
    skip: (s) => s === 0,
    basis: "sent 20 ms early; GPS Kiwis in Hiroshima and Taiwan (2026-11-22, 10 MHz): -17.75 and -17.82 ms (+2.2 ms over the advance, as WWV's +2.1: the Kiwis' lateness and the layer); UTC ticks seen in minutes 39 and 45-47, none in 40-44, the rest of the schedule as published",
  },
];

export const RWM = CAL_STATIONS.find((s) => s.id === "rwm")!;

/** A receiver's offset (s) from a station's edge: what its times run
 * late by, to subtract (a receiver's delay). */
export function calOffset(st: CalStation, e: Edge, at: LatLon): number {
  return e.edge - pathDelay(st, at) - st.edge;
}

/** The model's delay (s) from a station to `at`: its ground wave at c, or
 * the sky wave's ([`skyDelay`]). */
export function pathDelay(st: CalStation, at: LatLon): number {
  return st.ground ? (distanceKm(st.at, at) * 1000) / 299_792_458 : skyDelay(st.at, at);
}

/** The station's marks around `t` (UTC s): whether they are on, and the
 * run of marked minutes they are in or the next one ([start, end) UTC
 * s; a station marking every minute: the hour around `t`). */
export function calWindow(st: CalStation, t: number): { on: boolean; start: number; end: number } {
  const m0 = Math.floor(t / 60);
  const on = (m: number) => st.minute(((m % 60) + 60) % 60);
  let k = m0;
  if (!on(k)) {
    for (let i = 0; i < 60 && !on(k); i++) k++;
    if (!on(k)) return { on: false, start: Infinity, end: Infinity };
  }
  let a = k;
  for (let i = 0; i < 60 && on(a - 1); i++) a--;
  let b = k + 1;
  for (let i = 0; i < 60 && on(b); i++) b++;
  return { on: k === m0, start: a * 60, end: b * 60 };
}

/** The group delay (s) of the fewest-hop F-layer path from `a` to `b`
 * (hops at most 3500 km, a mirror at `h` km): the sky-wave model the
 * stations' pulses are measured against (RWM's to 0.05 ms on a one-hop
 * path by day; a night's or a short path's layer is higher). */
export function skyDelay(a: LatLon, b: LatLon, h = 250): number {
  const R = 6371;
  const d = distanceKm(a, b);
  const hops = Math.max(1, Math.ceil(d / 3500));
  const th = d / hops / 2 / R;
  const x = Math.sqrt(R * R + (R + h) ** 2 - 2 * R * (R + h) * Math.cos(th));
  return (2 * hops * x) / 299_792.458;
}

// ---- sky-wave modes and receiving antennas ----

/** One sky-wave mode of a path at an hour (`/api/propagation/modes`,
 * VOACAP from the CCIR maps). */
export interface SkyMode {
  hops: number;
  layer: string;
  elev_deg: number;
  delay_ms: number;
  vheight_km: number;
  /** The path's median loss (dB) between isotropic antennas. */
  loss_db: number;
}

/** A receiver's antenna, for its gain at a mode's elevation: unknown, a
 * ground-mounted vertical, or a horizontal wire at 5, 10 or 20 m. */
export type Antenna = "" | "v" | "h5" | "h10" | "h20";
export const ANTENNAS: Antenna[] = ["", "v", "h5", "h10", "h20"];

type C = [number, number];
const cadd = (a: C, b: C): C => [a[0] + b[0], a[1] + b[1]];
const csub = (a: C, b: C): C => [a[0] - b[0], a[1] - b[1]];
const cmul = (a: C, b: C): C => [a[0] * b[0] - a[1] * b[1], a[0] * b[1] + a[1] * b[0]];
const cdiv = (a: C, b: C): C => {
  const d = b[0] * b[0] + b[1] * b[1];
  return [(a[0] * b[0] + a[1] * b[1]) / d, (a[1] * b[0] - a[0] * b[1]) / d];
};
const csqrt = (a: C): C => {
  const r = Math.hypot(a[0], a[1]);
  return [Math.sqrt((r + a[0]) / 2), (a[1] < 0 ? -1 : 1) * Math.sqrt(Math.max(0, (r - a[0]) / 2))];
};
const cabs = (a: C) => Math.hypot(a[0], a[1]);

/** The antenna's gain (dB, against the same antenna in free space)
 * toward `elevDeg` on `hz`, from its reflection in average ground (εr
 * 13, σ 5 mS/m): a vertical's field cos θ·|1 + Γv|, a horizontal wire's
 * |1 + Γh·e^(−j2kh sin θ)| broadside. Null: the antenna unknown. */
export function antennaGainDb(ant: Antenna, elevDeg: number, hz: number): number | null {
  if (!ant) return null;
  const lam = 299_792_458 / hz;
  const th = (Math.max(elevDeg, 0.1) * Math.PI) / 180;
  const s = Math.sin(th);
  const c = Math.cos(th);
  const ec: C = [13, -60 * 0.005 * lam];
  const r = csqrt(csub(ec, [c * c, 0]));
  let field: number;
  if (ant === "v") {
    const es = cmul(ec, [s, 0]);
    field = c * cabs(cadd([1, 0], cdiv(csub(es, r), cadd(es, r))));
  } else {
    const h = Number(ant.slice(1));
    const g = cdiv(csub([s, 0], r), cadd([s, 0], r));
    const ph = (-4 * Math.PI * h * s) / lam;
    field = cabs(cadd([1, 0], cmul(g, [Math.cos(ph), Math.sin(ph)])));
  }
  return 20 * Math.log10(Math.max(field, 1e-6));
}

/** The modes at the UTC hour nearest `t` (s) from a path's 24 hours. */
export function modesAt(hours: SkyMode[][], t: number): SkyMode[] {
  return hours[Math.round((((t / 3600) % 24) + 24) % 24) % 24] ?? [];
}

/** The strongest mode at the antenna (the least loss less its gain), its
 * gain there, and the next mode if it comes within 6 dB (the two
 * compete: the edge may take either's delay). Null: no mode. */
export function strongestMode(modes: SkyMode[], ant: Antenna, hz: number): { mode: SkyMode; gain: number | null; next: SkyMode | null } | null {
  const level = (m: SkyMode) => -m.loss_db + (antennaGainDb(ant, m.elev_deg, hz) ?? 0);
  const v = [...modes].sort((a, b) => level(b) - level(a));
  if (!v.length) return null;
  const next = v.length > 1 && level(v[0]) - level(v[1]) < 6 ? v[1] : null;
  return { mode: v[0], gain: antennaGainDb(ant, v[0].elev_deg, hz), next };
}

/** A mode as "1F2 22°". */
export const modeName = (m: SkyMode): string => `${m.hops}${m.layer} ${Math.round(m.elev_deg)}°`;

/** A pulse edge found on the second fold. */
export interface Edge {
  /** The rising edge after the UTC second (s). */
  edge: number;
  /** The pulse's step over the level before it (dB). */
  stepDb: number;
  /** Seconds folded. */
  seconds: number;
  /** The edge's spread (s): five parts' standard deviation over √5. */
  spread: number;
}

/** Fold grid points per second. */
const FOLD = 20_000;

/** What marks each second: the carrier keyed on (RWM), a tone burst
 * `len` s long (AM: its two sidebands `tone` Hz either side of the
 * carrier; WWV, WWVH, BPM), or the carrier lowered, falling over about
 * `fall` s (the LF stations' narrow antennas: DCF77, MSF). */
export type Marker = { kind: "carrier" } | { kind: "tick"; tone: number; len: number } | { kind: "drop"; fall: number };

/** The rising edge of each second's marker, `df` Hz from the runs'
 * centre, folded on the UTC second (seconds `skip` says, by their
 * number in the minute, left out; seconds far off the median level too).
 *
 * The level: for a carrier, its amplitude through a centred 1 ms average
 * (an odd sample count); for a tick, the sum of its sidebands' amplitudes
 * through a centred average of the tick's length (the matched filter:
 * nulls every 1/len Hz off the tone, the carrier and WWVH's 1200 Hz
 * among them for a 5 ms 1000 Hz tick), as power: the noise only adds
 * to it, where its amplitude would be biased most at the floor (on a
 * 5 ms rise that read 0.16 ms late at a 20 dB step). Either way a clean
 * marker's start is where the amplitude crosses half way (a tick's: a
 * quarter of the way up in power from the floor, taken as noise; its
 * peak from the fold itself, the 11-point average lowering a point),
 * its rise as long as the average. WWV's and WWVH's ticks within ~10
 * ms of each other disturb each other's edges. Then an 11-point average on the fold, the steepest rise
 * within ±30 ms of `around`, and where it crosses half way from the
 * level before the rise to the peak after it (`around`: the search's
 * centre, s after the second, the expected arrival). A clean step reads true
 * at any rate (the first scripts squared the average, which read
 * 0.22-0.29 ms late depending on the rate); a real pulse's own rise puts
 * receivers about 0.2 ms before the sky-wave model for RWM. Null: too
 * little. */
export function pulseEdge(segs: Seg[], df: number, marker: Marker = { kind: "carrier" }, skip?: (sec: number) => boolean, around = 0): Edge | null {
  const n = FOLD;
  const rows: Float32Array[] = [];
  const rise = marker.kind === "carrier" ? 1e-3 : marker.kind === "drop" ? marker.fall : marker.len;
  // a tick's level as power (noise only adds to it) and its half
  // amplitude a quarter of the way up from the floor (all noise there);
  // a carrier's as amplitude (its floor is the carrier left on)
  const tick = marker.kind === "tick";
  const frac = tick ? 0.25 : 0.5;
  for (const s of segs) {
    const len = s.iq.length / 2;
    const m = marker.kind === "tick" ? Math.max(1, Math.round(marker.len * s.rate)) : 2 * Math.round(s.rate / 2000) + 1;
    const shifts = marker.kind === "tick" ? [df + marker.tone, df - marker.tone] : [df];
    // the level: sample k of `p` is the average over k-m+1..k, centred
    // on k - (m-1)/2
    const p = new Float32Array(len);
    for (const f of shifts) {
      const w = -2 * Math.PI * f;
      let sr = 0;
      let si = 0;
      const re = new Float32Array(len);
      const im = new Float32Array(len);
      for (let k = 0; k < len; k++) {
        const ph = w * ((s.t0 % 1) + k / s.rate);
        const c = Math.cos(ph);
        const d = Math.sin(ph);
        re[k] = s.iq[2 * k] * c - s.iq[2 * k + 1] * d;
        im[k] = s.iq[2 * k] * d + s.iq[2 * k + 1] * c;
        sr += re[k];
        si += im[k];
        if (k >= m) {
          sr -= re[k - m];
          si -= im[k - m];
        }
        p[k] += tick ? (sr / m) ** 2 + (si / m) ** 2 : Math.hypot(sr / m, si / m);
      }
    }
    const lead = (m - 1) / 2;
    // each whole second inside the run (half a second either side)
    const t1 = s.t0 + len / s.rate;
    for (let sec = Math.ceil(s.t0 + 0.5); sec + 0.5 + (lead + 1) / s.rate < t1; sec++) {
      if (skip?.(((sec % 60) + 60) % 60)) continue;
      const row = new Float32Array(n);
      for (let j = 0; j < n; j++) {
        const pos = (sec - 0.5 + j / n - s.t0) * s.rate + lead;
        const k = Math.floor(pos);
        if (k < m - 1 || k + 1 >= len) {
          row[j] = p[Math.min(len - 1, Math.max(m - 1, k))];
          continue;
        }
        const f = pos - k;
        row[j] = p[k] * (1 - f) + p[k + 1] * f;
      }
      rows.push(row);
    }
  }
  if (rows.length < 8) return null;
  const tot = rows.map((r) => r.reduce((a, b) => a + b, 0) / n);
  const med = [...tot].sort((a, b) => a - b)[Math.floor(tot.length / 2)];
  const kept = rows.filter((_, k) => med > 0 && tot[k] > 0 && Math.abs(Math.log(tot[k] / med)) < 1);
  if (kept.length < 8) return null;
  const smooth = (f: Float32Array) => {
    const out = new Float32Array(n);
    let acc = 0;
    // centred 11-point average
    for (let j = 0; j < n + 5; j++) {
      if (j < n) acc += f[j];
      if (j - 11 >= 0) acc -= f[j - 11];
      const at = j - 5;
      if (at >= 0 && at < n) out[at] = acc / 11;
    }
    return out;
  };
  const mean = (rs: Float32Array[]) => {
    const f = new Float32Array(n);
    for (const r of rs) for (let j = 0; j < n; j++) f[j] += r[j] / rs.length;
    return f;
  };
  const ms = (x: number) => Math.round(x * 1e-3 * n);
  const R = ms(rise * 1e3);
  const half = (f: Float32Array, sm: Float32Array, j0: number): { t: number; lo: number; hi: number } | null => {
    let lo = 0;
    for (let j = j0 - R - ms(3); j < j0 - R; j++) lo += f[j] / ms(3);
    let hi = -Infinity;
    // (a tick's peak is a point, which the average lowers: the fold's own)
    for (let j = j0; j < j0 + R + ms(3); j++) hi = Math.max(hi, tick ? f[j] : sm[j]);
    if (!(hi > lo)) return null;
    const h = lo + frac * (hi - lo);
    for (let j = Math.max(1, j0 - R - ms(2)); j < j0 + R + ms(2); j++) {
      if (sm[j] > h) return { t: (j - 1 + (h - sm[j - 1]) / (sm[j] - sm[j - 1])) / n - 0.5, lo, hi };
    }
    return null;
  };
  // a drop: its level turned over, its fall read as a rise
  const drop = marker.kind === "drop";
  if (drop) for (const r of kept) for (let j = 0; j < n; j++) r[j] = -r[j];
  const f = mean(kept);
  const sm = smooth(f);
  const c = n / 2 + Math.round(Math.max(-0.4, Math.min(0.4, around)) * n);
  const w = ms(30);
  let j0 = c - w;
  let best = -Infinity;
  for (let j = c - w; j < c + w; j++) {
    const dv = (sm[j + 1] - sm[j - 1]) / 2;
    if (dv > best) {
      best = dv;
      j0 = j;
    }
  }
  const e = half(f, sm, j0);
  if (!e) return null;
  // the spread: the same on five parts
  const parts: number[] = [];
  for (let q = 0; q < 5; q++) {
    const rs = kept.slice(Math.floor((q * kept.length) / 5), Math.floor(((q + 1) * kept.length) / 5));
    if (!rs.length) continue;
    const fq = mean(rs);
    const pq = half(fq, smooth(fq), j0);
    if (pq) parts.push(pq.t);
  }
  const pm = parts.reduce((a, b) => a + b, 0) / Math.max(1, parts.length);
  const sd = parts.length > 1 ? Math.sqrt(parts.reduce((a, b) => a + (b - pm) ** 2, 0) / parts.length) : NaN;
  return { edge: e.t, stepDb: (tick ? 10 : 20) * Math.log10(drop ? Math.abs(e.lo) / Math.max(Math.abs(e.hi), 1e-30) : e.hi / Math.max(e.lo, 1e-30)), seconds: kept.length, spread: sd / Math.sqrt(5) };
}
