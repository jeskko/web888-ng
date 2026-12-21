// SPDX-License-Identifier: GPL-3.0-or-later
// One receiver of the TDoA page: its session (this receiver's own /ws,
// another web888 receiver's, or a WebSocket URL), the
// wide IQ with antenna times (doc/api.md §6.4, §8.5) kept for the
// engine, its audio handed to the page, and a waterfall drawn from the IQ
// itself (one stream per receiver, nothing more asked of it).

import { signal } from "@preact/signals";
import { Conn, type ConnState } from "../net.ts";
import type { AudioFrame, IqFrame, Mode, ServerMsg } from "../proto.ts";
import { fft } from "../view/afspec.ts";
import { IqBuffer, type Antenna } from "./core.ts";

export interface RxConf {
  id: string;
  /** "" this receiver, HOST[:PORT], an http(s):// or a ws(s):// URL. */
  addr: string;
  name: string;
  /** "lat, lon" or a locator; "" this receiver's own locator. */
  pos: string;
  /** The receiver's constant delay (µs), subtracted from its times. */
  delayUs: number;
  on: boolean;
  /** Its antenna, for the calibration's sky-wave modes; "" unknown. */
  ant?: Antenna;
}

export interface RxStatus {
  conn: ConnState | "off" | "bad";
  why?: string;
  server?: string;
  lease?: boolean;
  queue?: number;
  wide?: boolean;
  clock?: { source: string; uncertainty?: number; adc_ppm?: number };
  hz?: number;
  mode?: Mode;
  lo?: number;
  hi?: number;
  centre?: number;
  rate?: number;
  /** Frames without antenna times (the server's too old, or no timebase). */
  untimed?: number;
  /** Samples lost on the way. */
  lost: number;
  error?: string;
  /** The level of the dial's channel (dBFS), from the audio frames. */
  rssi?: number;
  /** The receiver's locator (this receiver's own, from /api/info). */
  locator?: string;
  /** The connection has never opened: refused or unreachable. */
  refused?: boolean;
}

/** Waterfall: FFT length, FFTs averaged per line, dB range shown. */
const WF_N = 1024;
const WF_AVG = 3;
const WF_RANGE_DB = 45;
/** The wide stream is asked again when the dial leaves the bin by more (Hz). */
const BIN_HALF = 18_000;

export class Rx {
  conf: RxConf;
  status = signal<RxStatus>({ conn: "off", lost: 0 });
  buf = new IqBuffer(40);
  onAudio: (f: AudioFrame, rx: Rx) => void = () => {};
  /** The waterfall's canvas, set by its component. */
  canvas: HTMLCanvasElement | null = null;
  private conn: Conn | null = null;
  private everOpened = false;
  private want: { hz: number; mode: Mode; lo?: number; hi?: number } | null = null;
  private nextFrame: number | null = null;
  private wideAsked: number | null = null;
  private granted = false;
  private wideOk = false;
  private radioMax = 0;
  // waterfall state
  private wfRe = new Float32Array(WF_N);
  private wfIm = new Float32Array(WF_N);
  private wfAcc = new Float32Array(WF_N);
  private wfFill = 0;
  private wfCount = 0;
  private wfFloor = -120;
  private hann = Float32Array.from({ length: WF_N }, (_, k) => 0.5 - 0.5 * Math.cos((2 * Math.PI * k) / WF_N));
  private cmap: Uint8Array;

  constructor(conf: RxConf, cmap: Uint8Array) {
    this.conf = conf;
    this.cmap = cmap;
  }

  private set(p: Partial<RxStatus>): void {
    this.status.value = { ...this.status.value, ...p };
  }

  /** Connects to `url` (from tdoa/core.ts `resolveTarget`); null: an
   * address this page can't reach. */
  connect(url: string | null): void {
    this.disconnect();
    if (!url) {
      this.set({ conn: "bad", why: "address" });
      return;
    }
    this.everOpened = false;
    this.buf.clear();
    this.nextFrame = null;
    this.wideAsked = null;
    this.granted = false;
    this.wideOk = false;
    this.set({ conn: "connecting", lost: 0, untimed: 0, error: undefined, lease: undefined, clock: undefined });
    this.conn = new Conn(url, {
      onState: (s, why) => {
        if (s === "open") this.everOpened = true;
        // never opened: refused (another site's page not in its
        // allowed_origins) or unreachable; the browser doesn't say which
        this.set({ conn: s, why, refused: s === "closed" && !this.everOpened });
        if (s !== "open") {
          this.granted = false;
          this.wideAsked = null;
        }
      },
      onMessage: (m) => this.message(m),
      onAudio: (f) => {
        this.set({ rssi: f.rssi });
        this.onAudio(f, this);
      },
      onWf: () => {},
      onIq: (f) => this.iq(f),
      onLatency: () => {},
    });
    this.conn.connect();
  }

  disconnect(): void {
    this.conn?.stop();
    this.conn = null;
    this.set({ conn: "off" });
  }

  /** The dial and mode for every receiver of the page. */
  tune(hz: number, mode: Mode, lo?: number, hi?: number): void {
    this.want = { hz, mode, lo, hi };
    if (!this.conn) return;
    this.conn.send({ type: "mode", mode, lo, hi });
    this.conn.send({ type: "tune", hz });
    this.askWide();
  }

  private askWide(): void {
    if (!this.conn || !this.want || !this.granted || !this.wideOk) return;
    const hz = this.want.hz;
    const centre = this.status.value.centre;
    if (this.wideAsked !== null && centre !== undefined && Math.abs(hz - centre) < BIN_HALF) return;
    this.wideAsked = hz;
    this.conn.send({ type: "wide", on: true, hz, bits: 16, timestamps: true });
  }

  private message(m: ServerMsg): void {
    switch (m.type) {
      case "hello":
        this.wideOk = !!m.wide;
        this.radioMax = m.radio.wf_decim_max;
        this.set({ server: m.server, wide: !!m.wide });
        // mu-law audio (no Opus decoder on this page), a token waterfall
        // (the page draws its own from the IQ)
        // (timestamps: the server then reports its clock, `timebase`)
        this.conn?.send({ type: "audio", codec: "mulaw", timestamps: true });
        if (this.want) {
          this.conn?.send({ type: "wf", center_hz: this.want.hz, decim: this.radioMax, bins: 256, fps: 1 });
          this.tune(this.want.hz, this.want.mode, this.want.lo, this.want.hi);
        }
        break;
      case "lease":
        this.granted = m.granted;
        this.set({ lease: m.granted, queue: m.position });
        if (m.granted) {
          this.wideAsked = null;
          this.askWide();
        }
        break;
      case "state":
        this.set({ hz: m.hz, mode: m.mode, lo: m.lo, hi: m.hi });
        break;
      case "timebase":
        this.set({ clock: { source: m.source, uncertainty: m.uncertainty, adc_ppm: m.adc_ppm } });
        break;
      case "error":
        this.set({ error: m.msg });
        break;
      case "busy":
        this.set({ error: m.msg });
        break;
    }
  }

  private iq(f: IqFrame): void {
    const n = f.iq.length / 2;
    if (this.nextFrame !== null && f.frame > this.nextFrame) this.set({ lost: this.status.value.lost + (f.frame - this.nextFrame) });
    this.nextFrame = f.frame + n;
    const s = this.status.value;
    if (s.centre !== f.centre || s.rate !== f.rate) this.set({ centre: f.centre, rate: f.rate });
    if (f.time === undefined) this.set({ untimed: (s.untimed ?? 0) + 1 });
    else this.buf.push({ frame: f.frame, time: f.time, centre: f.centre, rate: f.rate, iq: f.iq });
    this.waterfall(f.iq);
  }

  /** IQ into the waterfall: lines of averaged FFTs, scrolled up the canvas. */
  private waterfall(iq: Float32Array): void {
    const n = iq.length / 2;
    let k = 0;
    while (k < n) {
      const take = Math.min(n - k, WF_N - this.wfFill);
      for (let j = 0; j < take; j++) {
        const w = this.hann[this.wfFill + j];
        this.wfRe[this.wfFill + j] = iq[2 * (k + j)] * w;
        this.wfIm[this.wfFill + j] = iq[2 * (k + j) + 1] * w;
      }
      this.wfFill += take;
      k += take;
      if (this.wfFill < WF_N) break;
      this.wfFill = 0;
      fft(this.wfRe, this.wfIm);
      for (let j = 0; j < WF_N; j++) this.wfAcc[j] += this.wfRe[j] * this.wfRe[j] + this.wfIm[j] * this.wfIm[j];
      if (++this.wfCount === WF_AVG) {
        this.drawLine();
        this.wfAcc.fill(0);
        this.wfCount = 0;
      }
    }
  }

  private drawLine(): void {
    const c = this.canvas;
    if (!c) return;
    const g = c.getContext("2d");
    if (!g) return;
    if (c.width !== WF_N) c.width = WF_N;
    const db = new Float32Array(WF_N);
    // fftshift: negative frequencies on the left
    for (let j = 0; j < WF_N; j++) db[j] = 10 * Math.log10(this.wfAcc[(j + WF_N / 2) % WF_N] / WF_AVG + 1e-20);
    // the floor: a low percentile, followed slowly
    const sorted = Float32Array.from(db).sort();
    const floor = sorted[Math.floor(WF_N * 0.2)];
    this.wfFloor += (floor - this.wfFloor) * (Math.abs(floor - this.wfFloor) > 20 ? 1 : 0.05);
    g.drawImage(c, 0, -1);
    const line = g.createImageData(WF_N, 1);
    for (let j = 0; j < WF_N; j++) {
      const v = Math.round(Math.min(1, Math.max(0, (db[j] - this.wfFloor + 5) / WF_RANGE_DB)) * 255);
      line.data[4 * j] = this.cmap[4 * v];
      line.data[4 * j + 1] = this.cmap[4 * v + 1];
      line.data[4 * j + 2] = this.cmap[4 * v + 2];
      line.data[4 * j + 3] = 255;
    }
    g.putImageData(line, 0, c.height - 1);
  }
}
