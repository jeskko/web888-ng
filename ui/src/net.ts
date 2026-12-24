// SPDX-License-Identifier: GPL-3.0-or-later
// The WebSocket to web888d: JSON messages and binary frames, reconnect
// with backoff (not when the receiver is busy, nor after the server ended
// the session by its time or idle limit), ping for latency and to notice
// a connection that died without a word (Wi-Fi gone, the unit's power cut:
// the browser itself may take many minutes).

import { t } from "./i18n.ts";
import { parseFrame, PROTO, type AudioFrame, type ClientMsg, type IqFrame, type ServerMsg, type WfLine } from "./proto.ts";

export type ConnState = "connecting" | "open" | "closed" | "busy" | "ended";

/** Close codes of sessions the server ended by its limits. */
const CLOSE_TIME_LIMIT = 4001;
const CLOSE_IDLE = 4002;
/** The address's daily time used (`[limits] daily_minutes`). */
const CLOSE_DAILY = 4003;

/** Pings (every `PING_MS`) without anything received since, before the
 * connection is given up. Counted, not timed: a page in the background or
 * a computer waking up runs its timers late. */
const PING_MS = 5000;
const SILENT_PINGS = 4;

export interface ConnHandlers {
  /** `opened`: closed after it had opened (else the connect failed). */
  onState(s: ConnState, why?: string, opened?: boolean): void;
  onMessage(m: ServerMsg): void;
  onAudio(f: AudioFrame): void;
  onWf(l: WfLine): void;
  /** Wide IQ (when asked for). */
  onIq?(f: IqFrame): void;
  onLatency(ms: number): void;
}

export class Conn {
  private ws: WebSocket | null = null;
  private retry = 0;
  private timer: number | undefined;
  private pinger: number | undefined;
  private busy = false;
  private stopped = false;
  private url: string;
  private h: ConnHandlers;

  constructor(url: string, h: ConnHandlers) {
    this.url = url;
    this.h = h;
  }

  connect(): void {
    clearTimeout(this.timer);
    this.busy = false;
    this.stopped = false;
    let opened = false;
    let silent = 0;
    this.h.onState("connecting");
    const ws = new WebSocket(this.url);
    ws.binaryType = "arraybuffer";
    this.ws = ws;
    ws.onopen = () => {
      opened = true;
      this.retry = 0;
      this.h.onState("open");
      this.hello();
      silent = 0;
      this.pinger = window.setInterval(() => {
        if (silent++ >= SILENT_PINGS) {
          // its close event may take as long as the browser's own notice
          clearInterval(this.pinger);
          ws.onclose = ws.onmessage = null;
          ws.close();
          if (this.ws === ws) this.again(true);
          return;
        }
        this.send({ type: "ping", t: performance.now() });
      }, PING_MS);
    };
    ws.onmessage = (e) => {
      silent = 0;
      if (typeof e.data === "string") {
        const m = JSON.parse(e.data) as ServerMsg;
        if (m.type === "busy") this.busy = true;
        if (m.type === "pong") this.h.onLatency(performance.now() - m.t);
        this.h.onMessage(m);
        return;
      }
      const f = parseFrame(e.data as ArrayBuffer);
      if (f?.kind === 1) this.h.onAudio(f);
      else if (f?.kind === 2) this.h.onWf(f);
      else if (f?.kind === 3) this.h.onIq?.(f);
    };
    ws.onclose = (e) => {
      clearInterval(this.pinger);
      if (this.ws !== ws) return;
      this.ws = null;
      if (e.code === CLOSE_TIME_LIMIT || e.code === CLOSE_IDLE || e.code === CLOSE_DAILY) {
        // reconnecting by itself would make the limits moot
        this.h.onState("ended", e.reason || t("session ended"));
        return;
      }
      if (this.busy || e.code === 1013) {
        this.h.onState("busy");
        return;
      }
      this.again(opened);
    };
  }

  /** Lost: connect again after a while. */
  private again(opened: boolean): void {
    this.ws = null;
    const delay = [1000, 2000, 5000, 10000][Math.min(this.retry++, 3)];
    this.timer = window.setTimeout(() => this.connect(), delay);
    this.h.onState("closed", t("reconnecting in {s} s", { s: delay / 1000 }), opened);
  }

  /** No more reconnecting (until `connect`). */
  stop(): void {
    this.stopped = true;
    clearTimeout(this.timer);
    this.ws?.close();
    this.ws = null;
  }

  /** `id`: comes back in the answers (doc/api.md). */
  /** The codecs this page reads; without μ-law the server doesn't send it
   * for Opus when it is short of CPU (three times the bits). */
  hello(opusOnly = this.opusOnly): void {
    this.opusOnly = opusOnly;
    this.send({ type: "hello", proto: PROTO, codecs: opusOnly ? ["opus", "pcm16"] : ["opus", "mulaw", "pcm16"] });
  }
  private opusOnly = false;

  send(m: ClientMsg & { id?: string }): void {
    if (this.ws?.readyState === WebSocket.OPEN) this.ws.send(JSON.stringify(m));
  }
}

/** ws:// or wss:// URL of /ws next to the page. */
export function wsUrl(loc: Location): string {
  const proto = loc.protocol === "https:" ? "wss:" : "ws:";
  const base = loc.pathname.replace(/[^/]*$/, "");
  return `${proto}//${loc.host}${base}ws`;
}
