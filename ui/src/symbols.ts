// SPDX-License-Identifier: GPL-3.0-or-later
// A digital signal's symbols as its decoder sees them (pure parts,
// unit-tested): the constellation (where each symbol fell) and the eye
// diagram (the signal around each bit, laid over each other). The panels
// draw them with ctl/symbols.tsx.

/** The decoders with a diagram per signal. */
export type SymDecoder = "psk" | "dgps" | "rtty";

/** Points of a trace of the eye (crates/fsk: analyze::EYE), two bits
 * wide with the decision in the middle. */
export const EYE = 25;
/** The plots reach this far from the middle (a symbol: 1). */
export const EXTENT = 1.6;

/** How often a worker posts its symbols (ms). */
const EVERY = 250;

/** In a worker: which signal's symbols are wanted, and when. */
export class SymWanted {
  private id: number | null = null;
  private last = 0;

  want(id: number | null): void {
    this.id = id;
    this.last = 0;
  }

  /** The signal to post now, or null. */
  due(now: number): number | null {
    if (this.id === null || now - this.last < EVERY) return null;
    this.last = now;
    return this.id;
  }
}

/** A worker's symbols: `length` floats at `ptr`, copied out. */
export function symCopy(m: WebAssembly.Memory, ptr: number, length: number): Float32Array {
  return new Float32Array(m.buffer, ptr, length).slice();
}

/** Where (x, y) goes on a plot of w by h, `extent` from its middle to
 * its edges; the outside is kept at the edge. */
export function place(x: number, y: number, w: number, h: number, extent = EXTENT): [number, number] {
  const f = (v: number) => Math.min(1, Math.max(-1, v / extent));
  return [(w / 2) * (1 + f(x)), (h / 2) * (1 - f(y))];
}

/** The eye's traces: polylines on a plot of w by h, scaled so that the
 * average bit is 1 where it is decided. */
export function eyeLines(d: Float32Array, w: number, h: number): [number, number][][] {
  const n = Math.floor(d.length / EYE);
  let level = 0;
  for (let i = 0; i < n; i++) level += Math.abs(d[i * EYE + (EYE - 1) / 2]) / n;
  level ||= 1;
  return Array.from({ length: n }, (_, i) =>
    Array.from({ length: EYE }, (_, k) => [(w * k) / (EYE - 1), place(0, d[i * EYE + k] / level, w, h, 2)[1]] as [number, number]),
  );
}

/** The angles (radians) a clean signal's symbols have: `n` of them from
 * `first` on. */
export function ideal(n: number, first = 0): number[] {
  return Array.from({ length: n }, (_, k) => first + (2 * Math.PI * k) / n);
}

/** HFDL's phases at a rate: BPSK to 600 bps, QPSK at 1200, 8PSK at 1800. */
export function hfdlPhases(bps: number): number {
  return bps >= 1800 ? 8 : bps >= 1200 ? 4 : 2;
}
