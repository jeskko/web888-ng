// SPDX-License-Identifier: GPL-3.0-or-later
// Who is on VARA HF, heard in the browser (pure parts, unit-tested): the
// worker's frames (vara/worker.ts, the web888-vara crate in WebAssembly)
// merged into a list of stations. What they send each other isn't in it: of
// such frames only their number, and the last one's kind. (For tests it can
// be shown apart: framedata.ts.)

import type { DataFrame } from "./framedata.ts";

/** A frame, as the worker posts it. */
export interface VaraFrame {
  /** Its start and end, s of audio since the last retune. */
  t: number;
  end: number;
  /** How far off the usual place (Hz). */
  off: number;
  /** In 2500 Hz (dB). */
  snr: number;
  bw: number;
  level: number;
  /** How many bytes it carries. */
  bytes: number;
  compressed: boolean;
  /** A beacon, a call to anyone, something sent openly to a station or
   * group, a link's opening, or traffic. */
  kind: "beacon" | "cq" | "to" | "open" | "data";
  from: string | null;
  to: string | null;
  grid: string | null;
  /** Latitude and longitude, of an APRS report. */
  pos: [number, number] | null;
  /** What it says, in hex: only when asked for. */
  data: string | null;
  /** It is compressed and `data` is its text. */
  expanded: boolean;
}

export interface VaraRun {
  frames: VaraFrame[];
  now: number;
}

/** A station as listed: what it sent last, on a dial. */
export interface VaraStation {
  key: string;
  call: string;
  kind: Exclude<VaraFrame["kind"], "data">;
  to: string | null;
  grid: string | null;
  pos: [number, number] | null;
  /** UTC s it was last heard, and the dial (USB, Hz) it is on. */
  utc: number;
  rf: number;
  snr: number;
  bw: number;
  times: number;
}

export interface VaraHeard {
  stations: VaraStation[];
  /** Frames of traffic, and the last one's level and length. */
  traffic: number;
  last: string;
}

export const VARA_NONE: VaraHeard = { stations: [], traffic: 0, last: "" };
/** Stations kept. */
export const VARA_KEEP = 200;

/** Where the chat programs (VarAC) call and send beacons: USB dials, kHz. */
export const VARA_CHANNELS = [3595, 7105, 10133, 14105];

/** The list after a run, the latest first. `dial` is the receiver's, `now`
 * UTC seconds. A station heard again on a dial moves up, and what it said
 * of its place before is kept. */
export function applyVara(prev: VaraHeard, run: VaraRun, now: number, dial: number): VaraHeard {
  let { stations, traffic, last } = prev;
  for (const f of run.frames) {
    if (f.kind === "data" || !f.from) {
      traffic++;
      last = `${varaWhat(f)}, ${f.bytes} B`;
      continue;
    }
    const key = `${f.from} ${dial}`;
    const old = stations.find((s) => s.key === key);
    const s: VaraStation = {
      key,
      call: f.from,
      kind: f.kind,
      to: f.to,
      grid: f.grid ?? old?.grid ?? null,
      pos: f.pos ?? old?.pos ?? null,
      utc: now - (run.now - f.t),
      rf: Math.round(dial + f.off),
      snr: f.snr,
      bw: f.bw,
      times: (old?.times ?? 0) + 1,
    };
    stations = [s, ...stations.filter((o) => o !== old)];
  }
  return { stations: stations.slice(0, VARA_KEEP), traffic, last };
}

/** A frame's bandwidth and level ("2300 Hz L4"; 15: the call after a CQ). */
export const varaWhat = (f: VaraFrame) => `${f.bw} Hz L${f.level}`;

/** What the frames say, where it was asked for. */
export function varaData(run: VaraRun, now: number, dial: number): Omit<DataFrame, "key">[] {
  return run.frames.flatMap((f) =>
    f.data ? [{ utc: now - (run.now - f.t), rf: Math.round(dial + f.off), from: f.from, to: f.to, what: varaWhat(f), bytes: f.bytes, compressed: f.compressed, expanded: f.expanded, data: f.data }] : [],
  );
}

/** A call without its SSID ("K1ABC-9"): as other modes know it. */
export const varaBase = (call: string) => call.replace(/-[A-Z0-9]{1,2}$/, "");
