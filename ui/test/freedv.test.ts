// SPDX-License-Identifier: GPL-3.0-or-later
import { test } from "node:test";
import assert from "node:assert/strict";
import { chanceTitle, type Chance } from "../src/chance.ts";
import { applyFreedv, freedvFits, freedvStatus, overTime, sortStations, type FreedvOver, type FreedvStation } from "../src/freedv.ts";

test("the worker's status", () => {
  assert.deepEqual(freedvStatus([1, 7.5, -12, 0]), { sync: true, snr: 7.5, offset: -12, mistuned: 0, call: "" });
  assert.deepEqual(freedvStatus([0, -30, 70, 1]), { sync: false, snr: -30, offset: 70, mistuned: 1, call: "" });
});

test("overs: begun, followed, ended, too short, retuned", () => {
  const on = (snr: number) => freedvStatus([1, snr, 0, 0]);
  const off = freedvStatus([0, -20, 0, 0]);
  let o: FreedvOver[] = [];
  assert.equal(applyFreedv(o, off, 1, 14_236_000), o);
  for (let t = 10; t <= 75; t++) o = applyFreedv(o, on(t < 42 ? 4 : 8), t, 14_236_000);
  assert.equal(o.length, 1);
  assert.ok(o[0].live);
  o = applyFreedv(o, off, 76, 14_236_000);
  assert.deepEqual([o.length, o[0].live, o[0].from, o[0].to], [1, false, 10, 75]);
  assert.ok(Math.abs(o[0].snr - 6.06) < 0.01);
  assert.equal(overTime(o[0]), "1:05");
  // half a second isn't an over
  o = applyFreedv(applyFreedv(o, on(3), 80, 14_236_000), on(3), 80.5, 14_236_000);
  assert.equal(o.length, 2);
  o = applyFreedv(o, off, 81, 14_236_000);
  assert.equal(o.length, 1);
  // on the wrong carriers: garble, not an over
  o = applyFreedv(applyFreedv(o, on(3), 85, 14_236_000), on(3), 87, 14_236_000);
  assert.equal(o.length, 2);
  o = applyFreedv(o, freedvStatus([1, 3, 125, 1]), 87.5, 14_236_000);
  assert.equal(o.length, 1);
  // another frequency: another over
  o = applyFreedv(applyFreedv(o, on(3), 90, 14_236_000), on(3), 95, 14_236_000);
  o = applyFreedv(o, on(9), 96, 7_177_000);
  assert.deepEqual(o.map((x) => [x.hz, x.live]), [[7_177_000, true], [14_236_000, false], [14_236_000, false]]);
});

test("overs: who sends them", () => {
  const on = (call = "") => freedvStatus([1, 5, 0, 0], call);
  let o: FreedvOver[] = [];
  for (let t = 0; t < 10; t++) o = applyFreedv(o, on(), t, 14_236_000);
  assert.equal(o[0].call, "");
  o = applyFreedv(o, on("N0CALL"), 10, 14_236_000);
  assert.deepEqual([o.length, o[0].call, o[0].from], [1, "N0CALL", 0]);
  // another station right after it, before the receiver lost the signal
  for (let t = 11; t < 15; t++) o = applyFreedv(o, on("N0CALL/P"), t, 14_236_000);
  o = applyFreedv(o, freedvStatus([0, -20, 0, 0], "N0CALL/P"), 15, 14_236_000);
  assert.deepEqual(o.map((x) => [x.call, x.from, x.to, x.live]), [["N0CALL/P", 11, 14, false], ["N0CALL", 0, 10, false]]);
});

test("the passband", () => {
  assert.ok(freedvFits(300, 2700));
  assert.ok(freedvFits(-2700, -300));
  assert.ok(!freedvFits(-1800, -300));
  assert.ok(!freedvFits(300, 1800));
});

test("stations: the best to tune to first", () => {
  const chance = (f: number): Chance => ({ level: f >= 0.5 ? "likely" : f >= 0.1 ? "possible" : "unlikely", forecast: f, near: null });
  const near: Chance = { level: "likely", forecast: 0.02, near: { by: "N0CALL", km: 300, snr: 4, ago: 20 } };
  const s = (call: string, o: Partial<FreedvStation> = {}): FreedvStation => ({ call, grid: "FN42", hz: 14_236_000, sideband: "usb", mode: "RADEV2", tx: false, ago: 60, km: 100, bearing: 0, chance: chance(0.3), heard_by: 0, ...o });
  const l = [s("OLD", { mode: "RADEV1", tx: true, chance: near }), s("FAR", { chance: chance(0.01) }), s("LATE", { ago: 900 }), s("SOON"), s("NOW", { tx: true, ago: 0, chance: chance(0.05) }), s("NEAR", { chance: near }), s("NONE", { chance: null })];
  assert.deepEqual(
    sortStations(l).map((x) => x.call),
    ["NOW", "NEAR", "SOON", "LATE", "NONE", "FAR", "OLD"],
  );
  assert.equal(l[0].call, "OLD");
});

test("the traffic light says what it rests on", () => {
  assert.equal(chanceTitle({ level: "likely", forecast: 0, near: { by: "N0CALL", km: 300, ago: 20 } }), "Reception here likely: N0CALL, 300 km from this receiver, hears it");
  assert.equal(chanceTitle({ level: "possible", forecast: 0.234, near: null }), "Reception here possible: by the propagation forecast, an ordinary station gets through on 23 % of days at this hour");
});
