// SPDX-License-Identifier: GPL-3.0-or-later
// DRM (Digital Radio Mondiale) in the browser (pure parts, unit-tested):
// the receiver's state as the worker gives it (drm/worker.ts, the
// web888-drm crate in WebAssembly), names for its codes, and the queue
// that evens the sound out: it comes 400 ms at a time.

import type { Chance } from "./chance.ts";

/** What a DRM signal takes: I/Q at 24 kS/s, and the passband. */
export const DRM_RATE = 24000;
export const DRM_HALF = 6000;

export interface DrmAudio {
  coding: "AAC" | "xHE-AAC" | "";
  kbps: number;
  /** Hz and samples a frame, decoded. */
  rate: number;
  frame: number;
  supported: boolean;
}

export interface DrmService {
  short: number;
  id: number;
  label: string;
  /** DRM's number of the language, and ISO 639-2 and 3166 codes, if sent. */
  language: number;
  code: string;
  country: string;
  text: string;
  closed: boolean;
  /** None: a data service. */
  audio?: DrmAudio;
}

/** The receiver's `drm_status()`. */
export interface DrmStatus {
  /** A signal is followed; `mode` once it has said what it is. */
  locked: boolean;
  mode: "A" | "B" | "C" | "D" | null;
  /** Signal to noise (dB), Hz off, the paths' spread (ms), fading (Hz). */
  snr: number;
  offset: number;
  delay: number;
  doppler: number;
  /** Parts received right, 0 to 1. */
  fac: number;
  sdc: number;
  /** Audio frames, and the good ones. */
  audio: [number, number];
  test: boolean;
  khz?: number;
  qam?: 4 | 16 | 64;
  /** The station's clock (UTC s, whole minutes) and local offset (min). */
  time?: number;
  local?: number;
  /** The service heard. */
  heard?: number;
  services: DrmService[];
}

/** DRM's language numbers (ETSI ES 201 980, table 18), as ISO codes. */
const LANGUAGES = ["", "ar", "bn", "zh", "nl", "en", "fr", "de", "hi", "ja", "jv", "ko", "pt", "ru", "es", ""];

/** A name in the page's language, "" if unknown. */
function named(type: "language" | "region", code: string, lang: string): string {
  if (!code) return "";
  try {
    const n = new Intl.DisplayNames([lang], { type, fallback: "none" }).of(type === "region" ? code.toUpperCase() : code);
    return n ?? "";
  } catch {
    return "";
  }
}

export function drmLanguage(s: DrmService, lang: string): string {
  return named("language", LANGUAGES[s.language] || s.code, lang);
}

export function drmCountry(s: DrmService, lang: string): string {
  // "--" where the station leaves it out
  return /^[a-z]{2}$/i.test(s.country) ? named("region", s.country, lang) : "";
}

/** A service's name to show: its label, else its number. */
export function drmName(s: DrmService): string {
  return s.label.trim() || s.id.toString(16).toUpperCase().padStart(6, "0");
}

/** The part of the audio that came through between two states (0 to 1);
 * null: none was due. */
export function drmPart(before: [number, number], now: [number, number]): number | null {
  const n = now[0] - before[0];
  return n > 0 ? Math.max(0, now[1] - before[1]) / n : null;
}

/** Sound that comes in lumps to an even flow. Starts when `FILL` s are
 * there, and again if it ever ran out. */
export class DrmFlow {
  static readonly FILL = 0.6;
  static readonly MOST = 1.6;
  private q: Float32Array[] = [];
  private at = 0;
  /** Samples (all channels') waiting. */
  private have = 0;
  private owed = 0;
  private running = false;
  /** The next sound follows a gap: faded in. */
  private gap = true;
  rate = 12000;
  channels = 1;

  /** Another format: what waits is dropped. */
  format(rate: number, channels: number): void {
    if (rate === this.rate && channels === this.channels) return;
    this.clear();
    this.rate = rate;
    this.channels = channels;
  }

  clear(): void {
    this.q = [];
    this.at = this.have = this.owed = 0;
    this.running = false;
    this.gap = true;
  }

  get seconds(): number {
    return this.have / this.channels / this.rate;
  }

  /** Decoded sound (interleaved). */
  push(pcm: Float32Array): void {
    if (this.gap) {
      this.gap = false;
      const n = Math.min(pcm.length, 128 * this.channels);
      for (let i = 0; i < n; i++) pcm[i] *= i / n;
    }
    this.q.push(pcm);
    this.have += pcm.length;
  }

  /** A frame of `samples` that didn't come through: silence in its place. */
  lost(samples: number): void {
    const p = new Float32Array(samples * this.channels);
    const tail = this.q[this.q.length - 1];
    if (tail && !this.gap) {
      // from where the sound broke off
      const n = Math.min(samples, 128);
      for (let c = 0; c < this.channels; c++) {
        const v = tail[tail.length - this.channels + c] ?? 0;
        for (let i = 0; i < n; i++) p[i * this.channels + c] = v * (1 - (i + 1) / n);
      }
    }
    this.q.push(p);
    this.have += p.length;
    this.gap = true;
  }

  /** The next `seconds` of sound. */
  pull(seconds: number): Float32Array {
    this.owed += seconds * this.rate;
    const n = Math.floor(this.owed);
    this.owed -= n;
    const out = new Float32Array(n * this.channels);
    if (!this.running && this.seconds >= DrmFlow.FILL) this.running = true;
    // the station's clock and ours differ: once in hours there is too much
    while (this.seconds > DrmFlow.MOST) this.take(new Float32Array(Math.floor(0.1 * this.rate) * this.channels));
    if (!this.running) return out;
    if (this.take(out) < out.length) {
      this.running = false;
      this.gap = true;
    }
    return out;
  }

  private take(out: Float32Array): number {
    let k = 0;
    while (k < out.length && this.q.length > 0) {
      const h = this.q[0];
      const m = Math.min(out.length - k, h.length - this.at);
      out.set(h.subarray(this.at, this.at + m), k);
      k += m;
      this.at += m;
      if (this.at === h.length) {
        this.q.shift();
        this.at = 0;
      }
    }
    this.have -= k;
    return k;
  }
}

/** The receiver's audio frames (`drm_frames()`), one after another. */
export function drmFrames(b: Uint8Array): { data: Uint8Array; good: boolean }[] {
  const out: { data: Uint8Array; good: boolean }[] = [];
  const v = new DataView(b.buffer, b.byteOffset, b.byteLength);
  for (let p = 0; p + 4 <= b.length; ) {
    const h = v.getUint32(p, true);
    const n = h & 0x7fffffff;
    out.push({ data: b.subarray(p + 4, p + 4 + n), good: h >>> 31 === 1 });
    p += 4 + n;
  }
  return out;
}

/** A broadcast of the schedule (`/api/markers?emission=drm`). */
export interface DrmStation {
  hz: number;
  name: string;
  note?: string;
  schedule?: string;
  /** The chance of hearing it here now. */
  chance?: Chance | null;
}
