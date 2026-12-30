// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { applyPactor, PACTOR_KEEP, type PactorHeard } from "../src/pactor.ts";
import { pactorPoints } from "../src/map.ts";
import { GridBook } from "../src/geo.ts";

const call = (extra: Partial<PactorHeard> = {}): PactorHeard => ({ t: 10, end: 11, hz: 1500, snr: 5, kind: "call", to: "N0CALL", from: null, ...extra });
const D = 14_095_000;

test("a call's caller comes to its line", () => {
  let l = applyPactor([], { calls: [call()], now: 16 }, 1000, D, 1);
  assert.deepEqual([l.length, l[0].utc, l[0].rf, l[0].from, l[0].times], [1, 994, 14_096_500, null, 1]);
  l = applyPactor(l, { calls: [call({ from: "K1ABC", end: 20 })], now: 26 }, 1010, D, 1);
  assert.deepEqual([l.length, l[0].from, l[0].times, l[0].utc], [1, "K1ABC", 1, 994]);
  // called again, not answered (on LSB): a line of its own; again, and it counts
  l = applyPactor(l, { calls: [call()], now: 16 }, 1100, 14_098_000, -1);
  l = applyPactor(l, { calls: [call({ hz: 1525 })], now: 16 }, 1200, D, 1);
  assert.deepEqual(l.map((c) => [c.from, c.times, c.utc]), [[null, 2, 1194], ["K1ABC", 1, 994]]);
  // this time answered: with the one before
  l = applyPactor(l, { calls: [call({ hz: 1525, from: "K1ABC" })], now: 26 }, 1210, D, 1);
  assert.deepEqual(l.map((c) => [c.from, c.times]), [["K1ABC", 3]]);
  for (let i = 0; i < PACTOR_KEEP; i++) l = applyPactor(l, { calls: [call({ to: `K${i}ABC` })], now: 16 }, 1400, D, 1);
  assert.equal(l.length, PACTOR_KEEP);
});

test("on the map: who was heard, not who was called", () => {
  const book = new GridBook();
  book.note("K1ABC", "FN42");
  book.note("N0CALL", "FN31");
  const calls = [call(), call({ to: "W9XYZ", from: "K1ABC-3" }), call({ kind: "free", to: null, from: "K2ABC" })];
  const p = pactorPoints(applyPactor([], { calls, now: 16 }, 1000, D, 1), book, null, 500);
  assert.deepEqual(p.map((x) => [x.call, x.grid, x.tune?.hz]), [["K1ABC-3", "FN42", D]]);
});
