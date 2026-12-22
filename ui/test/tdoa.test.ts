// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { boxAround, boxLon, current, carriers, resolveTarget, gridFor, heatRgba, IqBuffer, maxLag, parsePos, parseTarget, shift, targetUrl, type TimedFrame, common, isKiwi, RWM, CAL_STATIONS, calWindow, skyDelay, pathDelay, pulseEdge, calOffset, type Seg, antennaGainDb, strongestMode, modesAt, modeName, type SkyMode } from "../src/tdoa/core.ts";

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
  assert.deepEqual(parseTarget("sdr.example.org"), { kind: "host", to: "sdr.example.org" });
  assert.deepEqual(parseTarget("10.0.0.2:8080/"), { kind: "host", to: "10.0.0.2:8080" });
  assert.deepEqual(parseTarget("http://sdr.example.org:8073/"), { kind: "host", to: "sdr.example.org:8073" });
  assert.deepEqual(parseTarget("[2001:db8::1]:9000"), { kind: "host", to: "[2001:db8::1]:9000" });
  assert.deepEqual(parseTarget("ws://sdr.example.org:8073"), { kind: "direct", url: "ws://sdr.example.org:8073/ws" });
  assert.equal(parseTarget("a b"), null);
  assert.equal(parseTarget("x/y"), null);
  assert.equal(targetUrl({ kind: "direct", url: "wss://h:1/ws" }, "wss://rx.example/ws"), "wss://h:1/ws");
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

test("the box across 180 degrees", () => {
  // Auckland and Honolulu: 27 degrees over the date line, not 333 the other way
  const b = boxAround([[-36.8, 174.8], [21.3, -157.9]], 100);
  assert.ok(b.lon0 < 174.8 && b.lon0 > 172 && b.lon1 > 202.1 && b.lon1 < 205);
  near(boxLon(b, -170), 190, 1e-9);
  near(boxLon(b, 175), 175, 1e-9);
  assert.ok(boxLon(b, 100) > b.lon1);
  const all = boxAround([[0, -100], [0, 100]], 30_000);
  near(all.lon1 - all.lon0, 360, 1e-9);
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
  const site = { standalone: true, https: true };
  const unit = { standalone: false, https: true };
  const lan = { standalone: false, https: false };
  // the browser always connects itself
  assert.deepEqual(resolveTarget("sdr.example.org", site), { kind: "direct", url: "wss://sdr.example.org/ws" });
  assert.deepEqual(resolveTarget("https://sdr.example.org/", site), { kind: "direct", url: "wss://sdr.example.org/ws" });
  assert.deepEqual(resolveTarget("https://example.org/rx/", site), { kind: "direct", url: "wss://example.org/rx/ws" });
  assert.equal(resolveTarget("", site), null);
  assert.equal(resolveTarget("http://10.0.0.2:8073", site), null); // mixed content
  assert.equal(resolveTarget("http://10.0.0.2:8073", unit), null);
  assert.deepEqual(resolveTarget("wss://x.example/ws", site), { kind: "direct", url: "wss://x.example/ws" });
  assert.deepEqual(resolveTarget("", unit), { kind: "self" });
  assert.deepEqual(resolveTarget("10.0.0.2:8073", unit), { kind: "direct", url: "wss://10.0.0.2:8073/ws" });
  assert.deepEqual(resolveTarget("https://sdr.example.org", unit), { kind: "direct", url: "wss://sdr.example.org/ws" });
  // a plain-HTTP page (or the desktop app) reaches http:// receivers
  assert.deepEqual(resolveTarget("http://10.0.0.2:8073", lan), { kind: "direct", url: "ws://10.0.0.2:8073/ws" });
  assert.deepEqual(resolveTarget("10.0.0.2:8073", lan), { kind: "direct", url: "ws://10.0.0.2:8073/ws" });
});

test("KiwiSDRs: in the desktop app only", () => {
  assert.deepEqual(parseTarget("kiwi://kiwi.example.org"), { kind: "direct", url: "kiwi://kiwi.example.org:8073" });
  assert.deepEqual(parseTarget("KIWI://kiwi.example.org:8074/"), { kind: "direct", url: "kiwi://kiwi.example.org:8074" });
  assert.equal(parseTarget("kiwi://a b"), null);
  assert.equal(parseTarget("kiwi:x"), null);
  const browser = { standalone: true, https: true };
  const app = { standalone: true, https: false, native: true };
  assert.equal(resolveTarget("kiwi://kiwi.example.org", browser), null);
  assert.deepEqual(resolveTarget("kiwi://kiwi.example.org", app), { kind: "direct", url: "kiwi://kiwi.example.org:8073" });
  assert.ok(isKiwi(" kiwi://x") && !isKiwi("ws://kiwi"));
});

test("the receivers' common rate and band", () => {
  // a unit's 60 kS/s bin 18 kHz below the dial, a Kiwi's 12 kS/s at the dial
  const rxs = [
    { offset: 0, rate: 60_000 },
    { offset: 18_000, rate: 12_000 },
  ];
  assert.deepEqual(common([16_000, 21_000], rxs), { fs: 60_000, band: [16_000, 21_000] });
  assert.deepEqual(common([-21_000, 21_000], rxs), { fs: 60_000, band: [13_200, 21_000] });
  assert.equal(common([-5000, 5000], rxs), null);
  assert.deepEqual(common([-2500, 2500], [{ offset: 0, rate: 60_000 }]), { fs: 60_000, band: [-2500, 2500] });
});

test("RWM's windows and the sky-wave delay from Taldom", () => {
  const h = Date.UTC(2026, 11, 20, 12, 0, 0) / 1000;
  assert.deepEqual(calWindow(RWM, h + 5 * 60), { on: false, start: h + 600, end: h + 1200 });
  assert.deepEqual(calWindow(RWM, h + 600), { on: true, start: h + 600, end: h + 1200 });
  assert.deepEqual(calWindow(RWM, h + 1199.5), { on: true, start: h + 600, end: h + 1200 });
  assert.deepEqual(calWindow(RWM, h + 1200), { on: false, start: h + 2400, end: h + 3000 });
  assert.deepEqual(calWindow(RWM, h + 2450).on, true);
  assert.deepEqual(calWindow(RWM, h + 3000), { on: false, start: h + 4200, end: h + 4800 });
  // the values the Python model gave (µs): one hop, one hop, two hops
  near(skyDelay(RWM.at, [60.17, 24.94]) * 1e6, 3276.9, 0.5);
  near(skyDelay(RWM.at, [47.5, 19.04]) * 1e6, 5763.9, 0.5);
  near(skyDelay(RWM.at, [38.72, -9.14]) * 1e6, 13745.5, 0.5);
  // a GPS-timed receiver where the model and the pulse put it: no offset
  const at: [number, number] = [60.17, 24.94];
  near(calOffset(RWM, { edge: skyDelay(RWM.at, at) + RWM.edge, stepDb: 20, seconds: 30, spread: 1e-5 }, at), 0, 1e-12);
});

/** `secs` seconds of a carrier `df` Hz off centre keyed on at each second
 * plus `edge` s for 0.1 s (a 0.5 ms rise), under noise and a steady
 * carrier 1613.7 Hz away. */
function rwmRun(rate: number, df: number, edge: number, secs: number, t0 = 1_800_000_000.3): Seg {
  const len = Math.round(secs * rate);
  const iq = new Float32Array(2 * len);
  let seed = 7;
  const rnd = () => {
    seed = (seed * 1103515245 + 12345) >>> 0;
    return seed / 2 ** 32 - 0.5;
  };
  for (let k = 0; k < len; k++) {
    const t = (t0 % 1) + k / rate; // (whole seconds dropped: their phase is whole turns)
    const into = t - Math.floor(t) - edge;
    // a 0.5 ms linear rise centred on the edge
    const a = 0.05 + 0.95 * Math.min(1, Math.max(0, (into + 0.25e-3) / 0.5e-3)) * (into < 0.1 ? 1 : 0);
    const ph = 2 * Math.PI * df * t + 0.3;
    const ph2 = 2 * Math.PI * (df + 1613.7) * t;
    iq[2 * k] = a * Math.cos(ph) + 0.3 * Math.cos(ph2) + 0.4 * rnd();
    iq[2 * k + 1] = a * Math.sin(ph) + 0.3 * Math.sin(ph2) + 0.4 * rnd();
  }
  return { t0, rate, iq };
}

test("RWM's pulse edge on the second fold", () => {
  for (const [rate, df] of [[12_000, 0], [60_000, -7_250]] as const) {
    const e = pulseEdge([rwmRun(rate, df, 0.004, 20)], df);
    assert.ok(e, `rate ${rate}`);
    near(e.edge, 0.004, 25e-6);
    assert.ok(e.stepDb > 10, `step ${e.stepDb}`);
    assert.ok(e.seconds >= 17, `seconds ${e.seconds}`);
    assert.ok(e.spread < 20e-6, `spread ${e.spread}`);
  }
  // a run split by a gap still folds on UTC seconds
  const a = rwmRun(12_000, 0, 0.0055, 9, 1_800_000_000.1);
  const b = rwmRun(12_000, 0, 0.0055, 9, 1_800_000_010.6);
  near(pulseEdge([a, b], 0)!.edge, 0.0055, 25e-6);
  // no pulses: no edge, or nothing like one
  assert.equal(pulseEdge([rwmRun(12_000, 0, 0.004, 5)], 0), null);
});

test("the stations' marked minutes", () => {
  const h = Date.UTC(2026, 11, 20, 12, 0, 0) / 1000;
  const bpm = CAL_STATIONS.find((s) => s.id === "bpm")!;
  const wwv = CAL_STATIONS.find((s) => s.id === "wwv")!;
  assert.deepEqual(calWindow(bpm, h + 39 * 60 + 5), { on: true, start: h + 30 * 60, end: h + 40 * 60 });
  assert.deepEqual(calWindow(bpm, h + 42 * 60), { on: false, start: h + 45 * 60, end: h + 55 * 60 });
  assert.deepEqual(calWindow(bpm, h + 57 * 60), { on: false, start: h + 60 * 60, end: h + 70 * 60 });
  const w = calWindow(wwv, h + 17);
  assert.ok(w.on && w.start < h && w.end > h + 60);
});

/** `secs` seconds of an AM carrier `df` Hz off centre whose tone bursts
 * (`tone` Hz, `len` s) start at each second plus `at` s, under noise. */
function ticks(rate: number, df: number, bursts: { tone: number; len: number; at: number }[], secs: number, t0 = 1_800_000_000.7): Seg {
  const len = Math.round(secs * rate);
  const iq = new Float32Array(2 * len);
  let seed = 11;
  const rnd = () => {
    seed = (seed * 1103515245 + 12345) >>> 0;
    return seed / 2 ** 32 - 0.5;
  };
  for (let k = 0; k < len; k++) {
    const t = (t0 % 1) + k / rate;
    const sec = t - Math.floor(t);
    let a = 1;
    for (const b of bursts) {
      const into = sec - b.at;
      if (into >= 0 && into < b.len) a += 0.5 * Math.sin(2 * Math.PI * b.tone * into);
    }
    const ph = 2 * Math.PI * df * t + 1;
    iq[2 * k] = a * Math.cos(ph) + 0.2 * rnd();
    iq[2 * k + 1] = a * Math.sin(ph) + 0.2 * rnd();
  }
  return { t0, rate, iq };
}

test("ticks on the second fold: WWV's and WWVH's apart, BPM's early", () => {
  const wwv = CAL_STATIONS.find((s) => s.id === "wwv")!;
  const wwvh = CAL_STATIONS.find((s) => s.id === "wwvh")!;
  const bpm = CAL_STATIONS.find((s) => s.id === "bpm")!;
  // both on one dial, 14 ms apart: each tick read on its own tone
  // (within ~10 ms of each other they disturb each other's edges)
  for (const [rate, df] of [[12_000, 0], [60_000, 4_000]] as const) {
    const run = ticks(rate, df, [{ tone: 1000, len: 0.005, at: 0.0062 }, { tone: 1200, len: 0.005, at: 0.0202 }], 20);
    const a = pulseEdge([run], df, wwv.marker, wwv.skip, 0.006)!;
    const b = pulseEdge([run], df, wwvh.marker, wwvh.skip, 0.02)!;
    near(a.edge, 0.0062, 30e-6);
    near(b.edge, 0.0202, 30e-6);
    assert.ok(a.stepDb > 10 && b.stepDb > 10, `${a.stepDb} ${b.stepDb}`);
  }
  // BPM: 20 ms early, then a 7 ms path
  const run = ticks(12_000, 0, [{ tone: 1000, len: 0.01, at: 0.987 }], 20);
  const e = pulseEdge([run], 0, bpm.marker, bpm.skip, 0.007 + bpm.edge)!;
  near(e.edge, -0.013, 30e-6);
  // a receiver 7.27 ms away reading it 0.5 ms late: that offset
  const far: [number, number] = [34.36, 132.35];
  near(calOffset(bpm, { ...e, edge: bpm.edge + skyDelay(bpm.at, far) + 0.0005 }, far), 0.0005, 1e-12);
});

test("LF drops on the second fold, on the ground wave's path", () => {
  const dcf = CAL_STATIONS.find((s) => s.id === "dcf77")!;
  const msf = CAL_STATIONS.find((s) => s.id === "msf")!;
  for (const [st, low] of [[dcf, 0.15], [msf, 0]] as const)
    for (const [rate, df] of [[12_000, 0], [60_000, -2_500]] as const) {
      const len = 20 * rate;
      const t0 = 1_800_000_000.4;
      const iq = new Float32Array(2 * len);
      let seed = 5;
      const rnd = () => {
        seed = (seed * 1103515245 + 12345) >>> 0;
        return seed / 2 ** 32 - 0.5;
      };
      for (let k = 0; k < len; k++) {
        const t = (t0 % 1) + k / rate;
        const into = t - Math.floor(t) - 0.0023;
        // a 0.5 ms linear fall centred on the edge, low for 0.1 s
        const a = into < 0.1 ? 1 - (1 - low) * Math.min(1, Math.max(0, (into + 0.25e-3) / 0.5e-3)) : 1;
        const ph = 2 * Math.PI * df * t;
        iq[2 * k] = a * Math.cos(ph) + 0.05 * rnd();
        iq[2 * k + 1] = a * Math.sin(ph) + 0.05 * rnd();
      }
      const e = pulseEdge([{ t0, rate, iq }], df, st.marker, st.skip, 0.002)!;
      assert.ok(e, `${st.name} ${rate}`);
      near(e.edge, 0.0023, 25e-6);
      assert.ok(e.stepDb > 10, `${st.name} step ${e.stepDb}`);
    }
  // the ground wave: 1000 km at c
  const at: [number, number] = [50.0156, 23.0];
  near(pathDelay(dcf, at), (1000 * 1000) / 299_792_458, 15e-6);
});

test("antenna gains over average ground", () => {
  // against a direct evaluation of the same formulas
  for (const [a, e, f, g] of [
    ["v", 10, 5e6, -0.765],
    ["v", 45, 14.1e6, 0.344],
    ["h10", 10, 5e6, -8.203],
    ["h10", 80, 5e6, 3.712],
    ["h5", 20, 7.1e6, -5.305],
    ["h20", 15, 14.1e6, 5.447],
  ] as const)
    near(antennaGainDb(a, e, f)!, g, 0.01);
  assert.equal(antennaGainDb("", 10, 5e6), null);
  // a vertical favours the low angle, a low wire the high one
  assert.ok(antennaGainDb("v", 8, 5e6)! > antennaGainDb("h10", 8, 5e6)! + 5);
  assert.ok(antennaGainDb("h10", 70, 5e6)! > antennaGainDb("v", 70, 5e6)! + 3);
});

test("the strongest mode at the antenna", () => {
  const low: SkyMode = { hops: 1, layer: "F2", elev_deg: 8, delay_ms: 7.2, vheight_km: 300, loss_db: 130 };
  const high: SkyMode = { hops: 2, layer: "F2", elev_deg: 70, delay_ms: 8, vheight_km: 300, loss_db: 133 };
  assert.equal(strongestMode([low, high], "", 5e6)!.mode, low);
  assert.equal(strongestMode([low, high], "", 5e6)!.next, high);
  assert.equal(strongestMode([low, high], "h10", 5e6)!.mode, high);
  assert.equal(strongestMode([low, high], "v", 5e6)!.next, null);
  assert.equal(strongestMode([], "v", 5e6), null);
  assert.equal(modeName(low), "1F2 8°");
  const hours = Array.from({ length: 24 }, (_, h) => [{ ...low, delay_ms: h }]);
  assert.equal(modesAt(hours, 16.6 * 3600)[0].delay_ms, 17);
  assert.equal(modesAt(hours, 23.7 * 3600)[0].delay_ms, 0);
});

test("a receiver that stopped doesn't hold the others back", () => {
  const end = (r: { end: number }) => r.end;
  const [a, b, c] = [{ end: 1000 }, { end: 998.5 }, { end: 960 }];
  assert.deepEqual(current([a, b, c], end), [a, b]);
  assert.deepEqual(current([c], end), [c]);
  assert.deepEqual(current([], end), []);
});
