// SPDX-License-Identifier: GPL-3.0-or-later
// FreeDV (RADE V2) in the browser (pure parts, unit-tested): the usual
// frequencies, the receiver's state as the worker gives it
// (freedv/worker.ts, the web888-rade crate in WebAssembly), and the log
// of overs heard, and the stations on the FreeDV Reporter in the order of
// their chance here.

import type { Chance } from "./chance.ts";

/** The rate of what the worker gives to be heard. */
export const FREEDV_RATE = 16000;

export interface FreedvStatus {
  sync: boolean;
  /** dB in 3 kHz (in sync). */
  snr: number;
  /** The signal's distance from its place (Hz). */
  offset: number;
  /** A signal too far off to decode (in sync too: to garble): 1 too high,
   * -1 too low, 0 none. */
  mistuned: -1 | 0 | 1;
  /** Who sends, as the signal itself says; "" until it is certain. */
  call: string;
}

/** An over heard. */
export interface FreedvOver {
  /** UTC seconds: from, and to (so far). */
  from: number;
  to: number;
  /** The dial (Hz). */
  hz: number;
  /** The mean SNR (dB), over `n` reports. */
  snr: number;
  n: number;
  live: boolean;
  /** Who it was; "" if that didn't become clear. */
  call: string;
}

/** The audio the signal takes: 14 carriers from 1062 to 1875 Hz, and
 * what it may be off. */
export const FREEDV_AUDIO: [number, number] = [1000, 1940];
/** Overs kept; shorter ones (s) weren't any. */
const KEEP = 200;
const SHORTEST = 1;

/** The frequencies of FreeDV's own list (USB dial, kHz). USB is FreeDV's
 * rule on every band, but LSB is heard too on 40 m. Nothing in the signal
 * says which: on the wrong one the receiver syncs, and gives garble. */
export const FREEDV_KHZ = [1867, 3622, 3640, 3690, 3694, 3800, 5368.5, 5403.5, 7174, 7194, 14236, 14240, 18118, 21313, 24933, 28330, 28720];

/** The worker's `rade_status()` and `rade_call()`. */
export function freedvStatus(v: ArrayLike<number>, call = ""): FreedvStatus {
  return { sync: v[0] > 0.5, snr: v[1], offset: v[2], mistuned: Math.sign(v[3]) as -1 | 0 | 1, call };
}

/** The overs (newest first) after a report at `now` (UTC s). */
export function applyFreedv(prev: FreedvOver[], s: FreedvStatus, now: number, hz: number): FreedvOver[] {
  const [head, ...rest] = prev;
  // on the wrong carriers: that was no speech
  if (s.mistuned) return head?.live ? rest : prev;
  if (head?.live) {
    // another call sign: somebody else, whose signal followed at once
    const same = !head.call || !s.call || head.call === s.call;
    if (s.sync && head.hz === hz && same) return [{ ...head, call: s.call || head.call, to: now, snr: (head.snr * head.n + s.snr) / (head.n + 1), n: head.n + 1 }, ...rest];
    const done = head.to - head.from >= SHORTEST ? [{ ...head, live: false }, ...rest] : rest;
    return s.sync ? applyFreedv(done, s, now, hz) : done;
  }
  if (!s.sync) return prev;
  return [{ from: now, to: now, hz, snr: s.snr, n: 1, live: true, call: s.call }, ...prev].slice(0, KEEP);
}

/** Whether a passband (LSB's is negative) lets the whole signal through. */
export function freedvFits(lo: number, hi: number): boolean {
  if (hi <= 0) [lo, hi] = [-hi, -lo];
  return lo <= FREEDV_AUDIO[0] && hi >= FREEDV_AUDIO[1];
}

/** 65 s as "1:05". */
export function overTime(o: FreedvOver): string {
  const s = Math.round(o.to - o.from);
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

/** A station of `GET /api/freedv/stations`. */
export interface FreedvStation {
  call: string;
  grid: string;
  /** The dial. */
  hz: number;
  sideband: "usb" | "lsb" | null;
  mode: string;
  tx: boolean;
  /** Seconds since it last transmitted. */
  ago: number;
  km: number | null;
  bearing: number | null;
  /** The chance of hearing it here. */
  chance: Chance | null;
  heard_by: number;
}

export interface FreedvStations {
  enabled: boolean;
  connected: boolean;
  error?: string | null;
  online?: number;
  stations: FreedvStation[];
}

/** Whether this page decodes what the station sends (not said: probably). */
export function freedvDecodes(s: FreedvStation): boolean {
  return s.mode === "" || s.mode === "RADEV2";
}

/** The stations, the best to tune to first: what can be decoded, then
 * those transmitting, then by the chance, then the latest. */
export function sortStations(l: FreedvStation[]): FreedvStation[] {
  const rank = (s: FreedvStation) => ({ likely: 3, possible: 2, unlikely: 0, none: 1 })[s.chance?.level ?? "none"];
  return [...l].sort((a, b) => Number(freedvDecodes(b)) - Number(freedvDecodes(a)) || Number(b.tx) - Number(a.tx) || rank(b) - rank(a) || (b.chance?.forecast ?? 0) - (a.chance?.forecast ?? 0) || a.ago - b.ago || (a.call < b.call ? -1 : 1));
}
