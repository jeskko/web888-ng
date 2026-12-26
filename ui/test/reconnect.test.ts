// SPDX-License-Identifier: GPL-3.0-or-later
// The page's session over a connection that breaks: `state.ts` itself
// against a small stand-in for web888d (its sessions start from the
// server's defaults; a reply carries its request's id).
import assert from "node:assert/strict";
import { test } from "node:test";
import { resumeMsgs, resumeState, RESUME_ID } from "../src/resume.ts";
import type { State } from "../src/proto.ts";

const DEFAULTS: State = {
  hz: 7_074_000, mode: "lsb", lo: -3000, hi: -300, pitch: 0,
  agc: true, gain_db: 100, agc_speed: "medium", agc_hang_ms: 300, agc_decay_db_s: 20,
  nb: 0, nr: 0, notch: false, squelch: false, squelch_db: -100,
  audio_rate: 12_000, codec: "pcm16", share: true, listen: null, name: "",
  wf: { center_hz: 7_100_000, decim: 128, bins: 1024, fps: 20 },
};
const RADIO = {
  backend: "sim", variant: "hf", adc_hz: 122.88e6, rx_rate: 12_000,
  rf_lo: 0, rf_hi: 61.44e6, wf_decim_min: 2, wf_decim_max: 16_384,
};

const g = globalThis as any;
/** The server: up or not, its password, and the sockets made. */
const srv = { up: true, auth: { role: null as string | null, listener_password: false, open_channels: 0 }, sockets: [] as FakeSocket[] };

class FakeSocket {
  static OPEN = 1;
  readyState = 0;
  onopen: any; onclose: any; onmessage: any;
  s: State = structuredClone(DEFAULTS);
  constructor() {
    srv.sockets.push(this);
    setTimeout(() => {
      if (!srv.up || (srv.auth.listener_password && !srv.auth.role && !srv.auth.open_channels)) return this.drop();
      this.readyState = 1;
      this.onopen();
      this.rx({ type: "hello", server: "s", audio_rate: 12_000, audio_rates: [12_000, 24_000], radio: RADIO, limits: { bins_max: 4096, fps_max: 30 }, session: srv.sockets.length, codecs: ["pcm16", "mulaw"] });
      this.rx({ type: "state", ...this.s });
      this.rx({ type: "lease", granted: true, position: 0 });
    }, 1);
  }
  rx(m: object): void {
    if (this.readyState === 1) this.onmessage({ data: JSON.stringify(m) });
  }
  send(text: string): void {
    const { type, id, ...m } = JSON.parse(text);
    if (type === "tune") this.s.hz = m.hz;
    else if (type === "wf") this.s.wf = m;
    else if (type === "share") this.s.share = m.on;
    else if (type === "mode" || type === "audio") Object.assign(this.s, m);
    else return;
    const answer = { type: "state", ...structuredClone(this.s), ...(id !== undefined ? { id } : {}) };
    setTimeout(() => this.rx(answer), 5);
  }
  close(): void {
    this.readyState = 3;
  }
  /** The connection ends (or never opens). */
  drop(): void {
    this.readyState = 3;
    this.onclose?.({ code: 1006, reason: "" });
  }
}

let hash = "";
g.window = g;
g.matchMedia = () => ({ matches: false }); // no touch screen
g.location = { hash: "", protocol: "http:", host: "rx", pathname: "/", href: "http://rx/" };
g.document = { documentElement: {}, baseURI: "http://rx/", addEventListener() {} };
g.addEventListener ??= () => {};
g.history = { replaceState: (_: unknown, __: unknown, u: string) => (hash = u) };
Object.defineProperty(g, "localStorage", { value: { getItem: () => null, setItem() {} }, configurable: true });
g.WebSocket = FakeSocket;
g.fetch = async () => {
  if (!srv.up) throw new Error("refused");
  return { ok: true, json: async () => ({ ...srv.auth, sources: [], markers: [], newer: null }), arrayBuffer: async () => new ArrayBuffer(0) };
};
// the page's own intervals mustn't keep the test running
const every = g.setInterval;
g.setInterval = (...a: unknown[]) => every(...a).unref();

const S = await import("../src/state.ts");
const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));
const until = async (what: string, f: () => boolean) => {
  for (let i = 0; i < 400; i++) {
    if (f()) return;
    await wait(10);
  }
  assert.fail(what);
};
const last = () => srv.sockets[srv.sockets.length - 1];

test("a receiver without a password: refused connects are tried again, never a login", async () => {
  await S.start();
  await until("connected", () => S.conn.value === "open");
  srv.up = false;
  last().drop();
  const n = srv.sockets.length;
  await until("a refused try", () => srv.sockets.length > n && S.conn.value === "closed");
  await wait(20);
  assert.equal(S.needLogin.value, false);
  srv.up = true;
  await until("connected again", () => S.conn.value === "open");
  assert.equal(S.needLogin.value, false);
});

test("a reconnect goes on where the listener was, without passing the defaults", async () => {
  S.setModePassband("am", -4000, 4500);
  S.tune(9_420_000);
  S.setAudio({ squelch: true, nr: 0.5, agc: false, gain_db: 40 });
  S.setShare(false);
  S.setView({ ...S.st.value!.wf, center_hz: 9_500_000, decim: 256, bins: 2048 });
  await wait(150);
  const seen: string[] = [];
  const off = S.st.subscribe((s) => seen.push(`${s?.hz} ${s?.mode}`));
  const n = srv.sockets.length;
  last().drop();
  await until("connected again", () => srv.sockets.length > n && S.conn.value === "open");
  await wait(100);
  off();
  for (const s of [S.st.value!, last().s]) {
    assert.deepEqual(
      [s.hz, s.mode, s.lo, s.hi, s.squelch, s.nr, s.agc, s.gain_db, s.share],
      [9_420_000, "am", -4000, 4500, true, 0.5, false, 40, false],
    );
    assert.deepEqual([s.wf.center_hz, s.wf.decim, s.wf.bins], [9_500_000, 256, 2048]);
  }
  assert.deepEqual([...new Set(seen)], ["9420000 am"]);
  // the codec is asked for as ever, and later changes work
  assert.equal(last().s.codec, "mulaw");
  S.tune(9_425_000);
  await wait(400);
  assert.equal(S.st.value!.hz, 9_425_000);
  assert.match(hash, /f=9425&m=am/);
});

test("a password set meanwhile is asked for, unless visitors are let in", async () => {
  srv.auth = { role: null, listener_password: true, open_channels: 2 };
  let n = srv.sockets.length;
  srv.up = false;
  last().drop();
  await until("a refused try", () => srv.sockets.length > n && S.conn.value === "closed");
  srv.up = true;
  await until("connected as a visitor", () => S.conn.value === "open");
  assert.equal(S.needLogin.value, false);
  srv.auth.open_channels = 0;
  n = srv.sockets.length;
  last().drop();
  await until("the login", () => S.needLogin.value);
  assert.equal(srv.sockets.length, n + 1);
});

test("another band's radio keeps its own dial and view, the audio settings stay", () => {
  const old: State = { ...DEFAULTS, hz: 14_100_000, mode: "usb", nr: 0.7, listen: 12, wf: { ...DEFAULTS.wf, bins: 2048 } };
  const fresh: State = { ...DEFAULTS, hz: 144_800_000, wf: { ...DEFAULTS.wf, center_hz: 145e6 } };
  const s = resumeState(old, fresh, { rf_lo: 98.3e6, rf_hi: 147.5e6 });
  assert.deepEqual([s.hz, s.wf.center_hz, s.wf.bins, s.mode, s.nr, s.listen], [144_800_000, 145e6, 2048, "usb", 0.7, null]);
  const msgs = resumeMsgs(s);
  assert.equal(msgs[0].type, "share");
  assert.deepEqual(msgs.map((m) => m.id), [undefined, undefined, undefined, undefined, RESUME_ID]);
});
