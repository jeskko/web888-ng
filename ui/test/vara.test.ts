// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { applyVara, VARA_KEEP, VARA_NONE, varaBase, varaData, type VaraFrame } from "../src/vara.ts";
import { varaPoints } from "../src/map.ts";
import { GridBook } from "../src/geo.ts";

const fr = (extra: Partial<VaraFrame> = {}): VaraFrame => ({ t: 10, end: 15, off: 0, snr: 5, bw: 500, kind: "beacon", from: "N0CALL", to: null, grid: "FN42aa", pos: null, level: 2, bytes: 19, compressed: false, data: null, expanded: false, ...extra });
const D = 14_105_000;

test("a station is one line per dial; traffic is counted", () => {
  let h = applyVara(VARA_NONE, { frames: [fr(), fr({ kind: "data", from: null, grid: null })], now: 16 }, 1000, D);
  assert.deepEqual([h.stations.length, h.traffic, h.stations[0].utc], [1, 1, 994]);
  h = applyVara(h, { frames: [fr({ from: "W9XYZ-5", grid: null, kind: "cq", off: 11.7 })], now: 16 }, 1100, D);
  h = applyVara(h, { frames: [fr({ kind: "to", to: "K1ABC", grid: null })], now: 16 }, 1200, D);
  // heard again: moves up, keeps the locator it gave before
  assert.deepEqual(h.stations.map((s) => [s.call, s.times, s.grid, s.to, s.rf]), [["N0CALL", 2, "FN42aa", "K1ABC", D], ["W9XYZ-5", 1, null, null, D + 12]]);
  h = applyVara(h, { frames: [fr()], now: 16 }, 1300, 7_105_000);
  assert.equal(h.stations.length, 3);
  for (let i = 0; i < VARA_KEEP; i++) h = applyVara(h, { frames: [fr({ from: `K${i}ABC` })], now: 16 }, 1400, D);
  assert.equal(h.stations.length, VARA_KEEP);
});

test("what they say is apart from the list, and only where it was asked for", () => {
  const run = { frames: [fr(), fr({ kind: "data", from: null, grid: null, level: 4, bw: 2300, bytes: 5, compressed: true, expanded: true, data: "48656c6c6f" })], now: 16 };
  const h = applyVara(VARA_NONE, run, 1000, D);
  assert.equal(h.last, "2300 Hz L4, 5 B");
  assert.ok(!JSON.stringify(h).includes("48656c6c6f"));
  assert.deepEqual(varaData(run, 1000, D), [{ utc: 994, rf: D, from: null, to: null, what: "2300 Hz L4", bytes: 5, compressed: true, expanded: true, data: "48656c6c6f" }]);
});

test("on the map: by locator, by position, or by another mode's locator", () => {
  const book = new GridBook();
  book.note("W9XYZ", "EN52");
  const frames = [fr(), fr({ from: "W9XYZ-5", grid: null }), fr({ from: "K1ABC", grid: null, kind: "to", to: "APRS", pos: [42.5, -71.5] }), fr({ from: "K2ABC", grid: null })];
  const { stations } = applyVara(VARA_NONE, { frames, now: 16 }, 1000, D);
  const p = varaPoints(stations, book, null, 500);
  assert.deepEqual(p.map((x) => [x.call, x.grid, x.band]).sort(), [["K1ABC", undefined, "20m"], ["N0CALL", "FN42aa", "20m"], ["W9XYZ-5", "EN52", "20m"]]);
  assert.equal(varaPoints(stations, book, null, 2000).length, 0);
  assert.equal(varaBase("K1ABC-R"), "K1ABC");
});
