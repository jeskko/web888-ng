// SPDX-License-Identifier: GPL-3.0-or-later
// IQ recording in the browser: the channelizer bin around the dial (wide
// IQ, 16-bit frames: crates/web/src/wideiq.rs) collected for a while and
// saved as a file to study offline as heard on this receiver.
//
// * Samples lost on the way (frame numbers skip) are filled with zeros, so
//   time in the file stays time on air; the count is reported.
// * .cs16: interleaved little-endian i16 I/Q, no header (GNU Radio, numpy;
//   `web888d --backend iq` takes 480 kS/s and up, so resample by 8 to
//   replay one). .wav: the same as stereo 16-bit PCM (I left, Q right) for
//   SDR programs. .sigmf: a SigMF archive (https://sigmf.org; a tar of
//   NAME/NAME.sigmf-meta and NAME/NAME.sigmf-data, ci16_le), the meta
//   with each capture's antenna time (`core:datetime`, from the bins'
//   timebase: GPS when the receiver has a fix), the receiver's clock
//   (`web888:timebase`) and the scale back to the server's levels; what
//   tools/web888-client's `wide --sigmf` writes. All are scaled to the
//   recording's peak (-1 dBFS); the name says when (UTC: the first
//   sample's antenna time where the server gives it), the centre and the
//   rate: 2026-11-16_041230_7080k_60k_web888.cs16.

import { tarFile } from "./tar.ts";
import { wavFile } from "./wav.ts";

/** Longest recording (s): 60 kS/s complex as f32 is 480 kB/s here. */
export const REC_MAX_S = 300;
/** Longest run of lost samples filled with zeros (s); a longer one is cut short. */
const MAX_FILL_S = 5;

export interface RecFrame {
  frame: number;
  centre: number;
  rate: number;
  /** The first sample's UTC (s) at the antenna, when the server gives it. */
  time?: number;
  iq: Float32Array;
}

export type RecFormat = "cs16" | "wav" | "sigmf";
export const REC_FORMATS: RecFormat[] = ["cs16", "wav", "sigmf"];

/** A SigMF capture: where it starts in the file and its antenna time. */
export interface Capture {
  sample: number;
  time?: number;
}

/** The receiver's clock, as its timebase message said (`doc/api.md` §8.5). */
export interface RecClock {
  source: string;
  uncertainty?: number;
  adc_ppm?: number;
}

/** A capture starts again when a frame's time is off from the samples' count by more (s). */
const JUMP_S = 0.002;

export class IqRecorder {
  centre = 0;
  rate = 0;
  /** Complex samples held (zeros for lost ones included). */
  samples = 0;
  /** Complex samples lost on the way (filled with zeros). */
  lost = 0;
  private chunks: Float32Array[] = [];
  private next: number | null = null;
  private peak = 0;
  /** SigMF captures: the first sample, then after lost samples or a jump in time. */
  readonly captures: Capture[] = [];
  /** The time the next sample should have (s), or null. */
  private nextTime: number | null = null;

  /** Unix ms when recording began (the file's name). */
  readonly start: number;
  /** Length to stop at (s). */
  readonly maxS: number;

  constructor(start: number, maxS = REC_MAX_S) {
    this.start = start;
    this.maxS = maxS;
  }

  get seconds(): number {
    return this.rate ? this.samples / this.rate : 0;
  }

  get full(): boolean {
    return this.rate > 0 && this.samples >= this.maxS * this.rate;
  }

  /** Add a frame; false if it isn't this recording's bin (ignored). */
  push(f: RecFrame): boolean {
    if (this.rate === 0) {
      this.centre = f.centre;
      this.rate = f.rate;
    } else if (f.centre !== this.centre || f.rate !== this.rate) return false;
    if (this.full) return true;
    let gap = false;
    if (this.next !== null && f.frame > this.next) {
      const miss = f.frame - this.next;
      const fill = Math.min(miss, Math.round(MAX_FILL_S * this.rate));
      this.lost += miss;
      this.chunks.push(new Float32Array(2 * fill));
      this.samples += fill;
      gap = true;
    }
    const room = Math.max(0, Math.round(this.maxS * this.rate) - this.samples);
    const n = Math.min(f.iq.length / 2, room);
    if (n === 0) return true;
    const jump = f.time !== undefined && (this.nextTime === null || Math.abs(f.time - this.nextTime) > JUMP_S);
    if (this.captures.length === 0 || gap || jump) this.captures.push({ sample: this.samples, time: f.time });
    this.nextTime = f.time === undefined ? null : f.time + n / this.rate;
    const iq = n * 2 === f.iq.length ? f.iq.slice() : f.iq.slice(0, 2 * n);
    for (const v of iq) {
      const a = Math.abs(v);
      if (a > this.peak) this.peak = a;
    }
    this.chunks.push(iq);
    this.samples += n;
    this.next = f.frame + f.iq.length / 2;
    return true;
  }

  /** The first sample's antenna time (s), else when recording began. */
  get startS(): number {
    return this.captures[0]?.time ?? this.start / 1000;
  }

  /** i16 per the server's level (1.0: a full-scale sine); 0 when silent. */
  get gain(): number {
    return this.peak > 0 ? (32767 * 0.891) / this.peak : 0;
  }

  /** The samples as i16 I/Q pairs, peak at -1 dBFS. */
  pcm16(): Int16Array {
    const out = new Int16Array(2 * this.samples);
    const k = this.gain;
    let o = 0;
    for (const c of this.chunks) {
      for (let i = 0; i < c.length; i++) out[o++] = Math.round(c[i] * k);
    }
    return out;
  }

  /** The file: its bytes and name (`clock` and `hw` go into SigMF's meta). */
  file(format: RecFormat, clock: RecClock | null = null, hw = "web888"): { bytes: Uint8Array; name: string } {
    const pcm = this.pcm16();
    const data = new Uint8Array(pcm.buffer, pcm.byteOffset, pcm.byteLength);
    const name = recName(this.startS * 1000, this.centre, this.rate, format);
    if (format === "cs16") return { bytes: data, name };
    if (format === "wav") return { bytes: wavFile(data, Math.round(this.rate), 2), name };
    const base = name.replace(/\.sigmf$/, "");
    const meta = new TextEncoder().encode(JSON.stringify(this.sigmfMeta(clock, hw), null, 2) + "\n");
    const mtime = Math.floor(this.startS);
    return {
      bytes: tarFile([
        { name: `${base}/${base}.sigmf-meta`, data: meta, mtime },
        { name: `${base}/${base}.sigmf-data`, data, mtime },
      ]),
      name,
    };
  }

  /** SigMF's meta for the samples (as tools/web888-client writes it). */
  sigmfMeta(clock: RecClock | null, hw: string): object {
    const ppm = clock?.adc_ppm;
    const g: Record<string, unknown> = {
      "core:datatype": "ci16_le",
      "core:sample_rate": this.rate,
      "core:version": "1.2.0",
      "core:num_channels": 1,
      "core:recorder": "web888 web page",
      "core:hw": hw,
      "core:description": "web888 wide IQ: one channelizer bin, clean within ±21 kHz of its centre",
      "core:extensions": [{ name: "web888", version: "0.1.0", optional: true }],
      // a sample is the stored value times this (1.0: a full-scale sine)
      "web888:scale": this.gain > 0 ? 1 / this.gain : 0,
    };
    if (clock) {
      const tb: RecClock = { source: clock.source };
      if (clock.uncertainty !== undefined) tb.uncertainty = clock.uncertainty;
      if (ppm !== undefined) tb.adc_ppm = ppm;
      g["web888:timebase"] = tb;
    }
    const captures = this.captures.map((c) => {
      const o: Record<string, unknown> = { "core:sample_start": c.sample };
      // a bin is a fixed fraction of the real ADC clock: its true centre
      // is off by the clock's error (none once the clock is locked to GPS)
      if (ppm !== undefined) {
        o["core:frequency"] = this.centre * (1 + ppm * 1e-6);
        o["web888:nominal_frequency"] = this.centre;
      } else o["core:frequency"] = this.centre;
      if (c.time !== undefined) o["core:datetime"] = isoTime(c.time);
      return o;
    });
    return { global: g, captures, annotations: [] };
  }
}

const p2 = (v: number) => String(v).padStart(2, "0");

/** 2026-11-16T04:12:30.123456Z: UTC to the microsecond. */
export function isoTime(s: number): string {
  let whole = Math.floor(s);
  let us = Math.round((s - whole) * 1e6);
  if (us === 1_000_000) {
    whole += 1;
    us = 0;
  }
  const d = new Date(whole * 1000);
  return `${d.getUTCFullYear()}-${p2(d.getUTCMonth() + 1)}-${p2(d.getUTCDate())}T${p2(d.getUTCHours())}:${p2(d.getUTCMinutes())}:${p2(d.getUTCSeconds())}.${String(us).padStart(6, "0")}Z`;
}

/** 2026-11-16_041230_7080k_60k_web888.cs16 (UTC). */
export function recName(startMs: number, centre: number, rate: number, ext: string): string {
  const d = new Date(Math.floor(startMs / 1000) * 1000);
  const when = `${d.getUTCFullYear()}-${p2(d.getUTCMonth() + 1)}-${p2(d.getUTCDate())}_${p2(d.getUTCHours())}${p2(d.getUTCMinutes())}${p2(d.getUTCSeconds())}`;
  const k = (hz: number) => `${Math.round(hz / 100) / 10}k`;
  return `${when}_${k(centre)}_${k(rate)}_web888.${ext}`;
}
