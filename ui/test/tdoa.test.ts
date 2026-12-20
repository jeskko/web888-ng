// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { boxAround, carriers, resolveTarget, gridFor, heatRgba, IqBuffer, maxLag, parsePos, parseTarget, shift, targetUrl, type TimedFrame } from "../src/tdoa/core.ts";

const near = (a: number, b: number, eps: number) => assert.ok(Math.abs(a - b) <= eps, `${a} vs ${b}`);
const RATE = 60_000;

/** Frames of 2048 samples whose I is the sample's index (to see what was cut). */
function frames(first: number, count: number, t0: number, frame0 = 0): TimedFrame[] {
  return Array.from({ length: count }, (_, k) => {
    const frame = frame0 + (first + k) * 2048;
    const iq = new Float32Array(4096);
    for (let j = 0; j < 2048; j++) iq[2 * j] = frame + j;
    return { frame, time: t0 + (frame - frame0) / RATE, centre: 7e6, rate: RATE, iq };
  });
}

test("the window between two antenna times, cut from the frames", () => {
  const b = new IqBuffer(40);
  for (const f of frames(0, 100, 1000)) b.push(f);
  near(b.end!, 1000 + (100 * 2048) / RATE, 1e-9);
  const segs = b.window(1001, 1002);
  assert.equal(segs.length, 1);
  const s = segs[0];
  near(s.t0, 1001, 1 / RATE);
  assert.equal(s.iq.length / 2, RATE);
  assert.equal(s.iq[0], Math.round((s.t0 - 1000) * RATE)); // the sample at t0
  assert.equal(s.iq[2 * (RATE - 1)], s.iq[0] + RATE - 1); // contiguous across frames
});

test("lost frames and time jumps start a new run; old frames go", () => {
  const b = new IqBuffer(40);
  const all = frames(0, 60, 1000);
  all.splice(30, 2); // two frames lost
  for (const f of all) b.push(f);
  const segs = b.window(1000, 1003);
  assert.equal(segs.length, 2);
  near(segs[1].t0, 1000 + (32 * 2048) / RATE, 1e-9);
  // a jump in time without lost frames (a clock step)
  const c = new IqBuffer(40);
  const fs = frames(0, 40, 1000);
  for (const f of fs.slice(20)) f.time += 0.01;
  for (const f of fs) c.push(f);
  assert.equal(c.window(1000, 1002).length, 2);
  // kept for keepS only
  const d = new IqBuffer(1);
  for (const f of frames(0, 100, 1000)) d.push(f);
  assert.ok(d.start! > d.end! - 1.1);
  // another bin starts afresh
  d.push({ ...frames(100, 1, 1000)[0], centre: 7.04e6 });
  assert.equal(d.frames.length, 1);
});

test("a run's rate from its frames' times", () => {
  const b = new IqBuffer(40);
  const fast = 1 + 2e-6; // the ADC clock 2 ppm fast: frames' times come sooner
  for (const f of frames(0, 90, 1000)) b.push({ ...f, time: 1000 + (f.time - 1000) / fast });
  const s = b.window(1000, 1003)[0];
  near(s.rate / RATE, fast, 1e-9);
});

test("shifting a run moves a tone", () => {
  const n = 600;
  const iq = new Float32Array(2 * n);
  for (let k = 0; k < n; k++) {
    iq[2 * k] = Math.cos((2 * Math.PI * 1000 * k) / RATE);
    iq[2 * k + 1] = Math.sin((2 * Math.PI * 1000 * k) / RATE);
  }
  const [s] = shift([{ t0: 5, rate: RATE, iq }], 1000);
  for (let k = 0; k < n; k++) {
    near(s.iq[2 * k], s.iq[0], 1e-4);
    near(s.iq[2 * k + 1], s.iq[1], 1e-4);
  }
});

test("receiver addresses", () => {
  assert.deepEqual(parseTarget(""), { kind: "self" });
  assert.deepEqual(parseTarget("sdr.example.org"), { kind: "relay", to: "sdr.example.org" });
  assert.deepEqual(parseTarget("10.0.0.2:8080/"), { kind: "relay", to: "10.0.0.2:8080" });
  assert.deepEqual(parseTarget("http://sdr.example.org:8073/"), { kind: "relay", to: "sdr.example.org:8073" });
  assert.deepEqual(parseTarget("[2001:db8::1]:9000"), { kind: "relay", to: "[2001:db8::1]:9000" });
  assert.deepEqual(parseTarget("ws://sdr.example.org:8073"), { kind: "direct", url: "ws://sdr.example.org:8073/ws" });
  assert.equal(parseTarget("a b"), null);
  assert.equal(parseTarget("x/y"), null);
  assert.equal(targetUrl({ kind: "relay", to: "h:1" }, "wss://rx.example/ws"), "wss://rx.example/ws/relay?to=h%3A1");
  assert.equal(targetUrl({ kind: "self" }, "ws://rx/ws"), "ws://rx/ws");
});

test("positions", () => {
  assert.deepEqual(parsePos("65.5, 28.25"), [65.5, 28.25]);
  assert.deepEqual(parsePos("-33.9 151.2"), [-33.9, 151.2]);
  assert.deepEqual(parsePos("FN42"), [42.5, -71]);
  assert.equal(parsePos("95, 10"), null);
  assert.equal(parsePos("nowhere"), null);
});

test("the map's box, grid and the heatmap's rows", () => {
  const b = boxAround([[60, 20], [62, 30]], 1000);
  near(b.lat0, 60 - 1000 / 111.2, 1e-9);
  assert.ok(b.lon0 < 20 && b.lon1 > 30);
  const g = gridFor(b, 10_000);
  near(g.nlat * g.nlon, 10_000, 300);
  // Helsinki to Tampere, about 162 km: 540 µs
  near(maxLag([60.17, 24.94], [61.5, 23.76]) * 1e6, 540, 5);
  // row 0 of the engine is the south: it ends up at the bottom
  const score = new Float32Array([0, 0, 1, 1]); // 2x2, north row best
  const img = heatRgba(score, 2, 2, new Uint8Array(1024).fill(255));
  assert.ok(img[3] > 0 && img[3 + 8] === 0);
});

test("steady carriers found in the band", () => {
  const n = 3 * 8192;
  const iq = new Float32Array(2 * n);
  let seed = 7;
  const rnd = () => ((seed = (seed * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff - 0.5) * 0.1;
  for (let k = 0; k < n; k++) {
    const a = (2 * Math.PI * 5000 * k) / RATE;
    const b = (2 * Math.PI * -12000 * k) / RATE;
    iq[2 * k] = Math.cos(a) + 0.5 * Math.cos(b) + rnd();
    iq[2 * k + 1] = Math.sin(a) + 0.5 * Math.sin(b) + rnd();
  }
  const segs = [{ t0: 0, rate: RATE, iq }];
  const c = carriers(segs, [-20000, 20000]);
  assert.equal(c.length, 2);
  near((c[0][0] + c[0][1]) / 2, 5000, 8);
  near((c[1][0] + c[1][1]) / 2, -12000, 8);
  assert.deepEqual(carriers(segs, [0, 4000]), []);
});

test("how the page reaches a receiver", () => {
  const site = { standalone: true, https: true, relay: false };
  const unit = { standalone: false, https: true, relay: true };
  const lan = { standalone: false, https: false, relay: true };
  // a site of its own: the browser connects itself
  assert.deepEqual(resolveTarget("sdr.example.org", site), { kind: "direct", url: "wss://sdr.example.org/ws" });
  assert.deepEqual(resolveTarget("https://sdr.example.org/", site), { kind: "direct", url: "wss://sdr.example.org/ws" });
  assert.deepEqual(resolveTarget("https://example.org/rx/", site), { kind: "direct", url: "wss://example.org/rx/ws" });
  assert.equal(resolveTarget("", site), null);
  assert.equal(resolveTarget("http://10.0.0.2:8073", site), null); // mixed content, no relay
  assert.deepEqual(resolveTarget("wss://x.example/ws", site), { kind: "direct", url: "wss://x.example/ws" });
  // on a receiver: its relay for bare addresses and http:// from HTTPS
  assert.deepEqual(resolveTarget("", unit), { kind: "self" });
  assert.deepEqual(resolveTarget("10.0.0.2:8073", unit), { kind: "relay", to: "10.0.0.2:8073" });
  assert.deepEqual(resolveTarget("http://10.0.0.2:8073", unit), { kind: "relay", to: "10.0.0.2:8073" });
  assert.deepEqual(resolveTarget("https://sdr.example.org", unit), { kind: "direct", url: "wss://sdr.example.org/ws" });
  // a plain-HTTP page reaches http:// receivers itself
  assert.deepEqual(resolveTarget("http://10.0.0.2:8073", lan), { kind: "direct", url: "ws://10.0.0.2:8073/ws" });
  assert.deepEqual(resolveTarget("10.0.0.2:8073", { ...lan, relay: false }), { kind: "direct", url: "ws://10.0.0.2:8073/ws" });
});
