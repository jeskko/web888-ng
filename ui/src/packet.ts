// SPDX-License-Identifier: GPL-3.0-or-later
// Who is on packet radio, heard in the browser (pure parts, unit-tested):
// the worker's frames (packet/worker.ts, the web888-ax25 crate in
// WebAssembly) merged into a list of stations. What they send isn't in it,
// but for the position in an APRS report. (For tests it can be shown apart:
// framedata.ts.)

import type { DataFrame } from "./framedata.ts";

/** A frame, as the worker posts it. */
export interface PacketFrame {
  /** Its start and end, s of audio since the last retune. */
  t: number;
  end: number;
  /** The middle of its tones in the audio (Hz). */
  hz: number;
  /** In 2500 Hz (dB). */
  snr: number;
  /** Sent to everybody, a call for a link, or something within a link. */
  kind: "beacon" | "call" | "link";
  from: string;
  /** The other station, or what a beacon is for ("ID", "APRS"). */
  to: string;
  /** The digipeater that repeated it last. */
  via: string | null;
  /** The station that was on the air (null: it went by an alias). */
  heard: string | null;
  /** Latitude and longitude of the sender. */
  pos: [number, number] | null;
  /** Its type ("UI", "I S3 R5"), and how many bytes of text it has. */
  what: string;
  bytes: number;
  /** What it says, in hex: only when asked for. */
  data: string | null;
}

export interface PacketRun {
  frames: PacketFrame[];
  now: number;
}

/** A sender as listed: its latest frame, and how many there have been. */
export interface PacketStation {
  key: string;
  call: string;
  kind: PacketFrame["kind"];
  to: string;
  via: string | null;
  pos: [number, number] | null;
  /** UTC s it was last heard, and where: the middle of its tones (Hz). */
  utc: number;
  rf: number;
  snr: number;
  times: number;
  what: string;
  bytes: number;
}

/** Stations kept. */
export const PACKET_KEEP = 200;

/** Where the tones' middle is above the dial by custom (1600 and 1800 Hz). */
export const PACKET_MIDDLE = 1700;
/** Channels: the tones' middle, kHz. */
export const PACKET_CHANNELS: { khz: number; name: string }[] = [
  { khz: 10149.3, name: "APRS" },
  { khz: 14103.3, name: "Network 105" },
];

/** The list after a run, the latest first. `dial` is the receiver's, `side`
 * the sideband's sign (0 on FM: the channel is the dial), `now` UTC seconds.
 * A position given before is kept. */
export function applyPacket(prev: PacketStation[], run: PacketRun, now: number, dial: number, side: number): PacketStation[] {
  let out = prev;
  for (const f of run.frames) {
    const rf = dial + side * f.hz;
    // (the same station within a channel's width: one line)
    const old = out.find((s) => s.call === f.from && Math.abs(s.rf - rf) < 500);
    const s: PacketStation = {
      key: old?.key ?? `${f.from} ${rf}`,
      call: f.from,
      kind: f.kind,
      to: f.to,
      via: f.via,
      pos: f.pos ?? old?.pos ?? null,
      utc: now - (run.now - f.t),
      rf,
      snr: f.snr,
      times: (old?.times ?? 0) + 1,
      what: f.what,
      bytes: f.bytes,
    };
    out = [s, ...out.filter((o) => o !== old)];
  }
  return out.slice(0, PACKET_KEEP);
}

/** What the frames say, where it was asked for. */
export function packetData(run: PacketRun, now: number, dial: number, side: number): Omit<DataFrame, "key">[] {
  return run.frames.flatMap((f) =>
    f.data ? [{ utc: now - (run.now - f.t), rf: dial + side * f.hz, from: f.from, to: f.to, what: f.what, bytes: f.bytes, compressed: false, expanded: false, data: f.data }] : [],
  );
}
