// SPDX-License-Identifier: GPL-3.0-or-later
import { test } from "node:test";
import assert from "node:assert/strict";
import { CarrierFinder, carrierNow, dopFloor, dopLine, DopplerStore, dopRows, Narrow, sideKind, sides } from "../src/doppler.ts";

const RATE = 60_000;
/** A repeatable Gaussian source. */
function gauss(seed: number): () => number {
  let s = seed;
  const u = () => ((s = (s * 48271) % 2147483647) / 2147483647);
  return () => Math.sqrt(-2 * Math.log(u())) * Math.cos(2 * Math.PI * u());
}
/** Wide IQ: `f(t)` gives I and Q, plus noise. */
function wide(seconds: number, f: (t: number) => [number, number], noise = 1e-3): Float32Array {
  const g = gauss(7);
  const x = new Float32Array(2 * Math.round(seconds * RATE));
  for (let i = 0; i < x.length / 2; i++) {
    const [a, b] = f(i / RATE);
    x[2 * i] = a + noise * g();
    x[2 * i + 1] = b + noise * g();
  }
  return x;
}
const tone = (f: number, a = 1) => (t: number): [number, number] => [a * Math.cos(2 * Math.PI * f * t), a * Math.sin(2 * Math.PI * f * t)];
const rate = RATE / 512;

test("the carrier is found in its range, to a fraction of a hertz", () => {
  // a stronger one outside the range doesn't count
  const a = tone(3210.4, 0.1);
  const b = tone(-9000, 1);
  const x = wide(2.3, (t) => [a(t)[0] + b(t)[0], a(t)[1] + b(t)[1]]);
  const f = new CarrierFinder(0, 6000).push(x, RATE);
  assert.ok(f != null && Math.abs(f - 3210.4) < 0.1, `${f}`);
});

test("noise alone is no carrier; too little says nothing yet", () => {
  const x = wide(2.3, () => [0, 0]);
  assert.equal(new CarrierFinder(-3000, 3000).push(x, RATE), null);
  assert.equal(new CarrierFinder(-3000, 3000).push(x.subarray(0, 60_000), RATE), undefined);
});

test("narrowed: the carrier at its level, what is 40 Hz off kept, 500 Hz off gone", () => {
  const level = (off: number) => {
    const y = new Narrow(1000, RATE).push(wide(2, tone(1000 + off), 0));
    const k = y.length - 2;
    return 20 * Math.log10(Math.hypot(y[k], y[k + 1]) + 1e-12);
  };
  assert.ok(Math.abs(level(0)) < 0.1, `${level(0)}`);
  assert.ok(Math.abs(level(40)) < 0.5, `${level(40)}`);
  assert.ok(level(75) < -60, `${level(75)}`);
  assert.ok(level(500) < -70 && level(3750) < -70, `${level(500)} ${level(3750)}`);
});

test("a line: a weak echo 12 Hz up stands at 12 Hz", () => {
  const n = new Narrow(0, RATE);
  const s = new DopplerStore(n.rate);
  const e = tone(12, 0.01);
  s.push(n.push(wide(8, (t) => [1 + e(t)[0], e(t)[1]])));
  const l = dopLine(s, dopRows(s, 1) - 1, 1, 20, 512)!;
  const f = (k: number) => l.f0 + ((l.f1 - l.f0) * k) / (l.db.length - 1);
  let best = -1;
  l.db.forEach((v, k) => f(k) > 5 && (best < 0 || v > l.db[best]) && (best = k));
  assert.ok(Math.abs(f(best) - 12) < 0.15, `${f(best)}`);
  assert.ok(l.db[best] - dopFloor(l) > 15);
  assert.equal(dopLine(s, 0, 1, 20, 512), null); // its window starts before the samples
});

test("the carrier's drift is followed to a hundredth", () => {
  const s = new DopplerStore(rate);
  const y: number[] = [];
  for (let i = 0; i < 3000; i++) y.push(...tone(0.37)(i / rate));
  s.push(y);
  assert.ok(Math.abs(carrierNow(s)! - 0.37) < 0.01, `${carrierNow(s)}`);
});

/** A minute of a carrier with `side(t)` beside it, at the narrow rate. */
function minute(side: (k: number) => [number, number]): DopplerStore {
  const g = gauss(3);
  const s = new DopplerStore(rate);
  const y: number[] = [];
  for (let k = 0; k < 65 * rate; k++) {
    const [a, b] = side(k);
    y.push(1 + a + 1e-4 * g(), b + 1e-4 * g());
  }
  s.push(y);
  return s;
}
/** Noise of ~20 Hz bandwidth around `f`. */
function band(seed: number, f: number): (k: number) => [number, number] {
  const g = gauss(seed);
  let a = 0;
  let b = 0;
  return (k) => {
    a += 0.4 * (g() - a);
    b += 0.4 * (g() - b);
    const [c, d] = tone(f)(k / rate);
    return [0.01 * (a * c - b * d), 0.01 * (a * d + b * c)];
  };
}

test("sound is alike on both sides, scatter isn't", () => {
  const snd = band(11, 15);
  const am = sides(minute((k) => [snd(k)[0], 0]))!; // in phase with the carrier
  assert.ok(am.alike > 0.9 && Math.abs(am.up - am.down) < 1, JSON.stringify(am));
  assert.equal(sideKind(am), "sound");
  const sc = sides(minute(band(12, 15)))!;
  assert.ok(sc.alike < 0.25 && sc.up > sc.down + 5, JSON.stringify(sc));
  assert.equal(sideKind(sc), "scatter");
  const no = sides(minute(() => [0, 0]))!;
  assert.ok(Math.abs(no.up) < 2 && Math.abs(no.down) < 2, JSON.stringify(no));
  assert.equal(sideKind(no), "quiet");
  assert.equal(sides(new DopplerStore(rate)), null);
});

test("the store keeps its length, and a gap is silence", () => {
  const s = new DopplerStore(10, 10);
  s.push(Array.from({ length: 240 }, () => 1));
  assert.equal(s.count, 120);
  assert.ok(!s.has(19, 5) && s.has(20, 100) && !s.has(20, 101));
  s.skip(5);
  assert.deepEqual(s.at(124), [0, 0]);
  s.skip(1e9); // no longer than it keeps
  assert.equal(s.count, 225);
});
