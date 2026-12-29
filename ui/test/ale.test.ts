// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { aleGroup, ALE_KEEP, applyAle, type AleTx } from "../src/ale.ts";

const tx = (id: number, extra: Partial<AleTx> = {}): AleTx => ({
  id, t: 10, end: 12, hz: 750, snr: 5, words: 5, lost: 0, done: true, kind: "sound", to: [], from: "N0CALL", open: false, msg: [], cmd: [], crc: false, gaps: false, ...extra,
});

test("a transmission is updated until it's done", () => {
  let l = applyAle([], { tx: [tx(1, { done: false, from: null, kind: "part" })], now: 12 }, 1000, 7_102_000, 3);
  assert.deepEqual([l.length, l[0].utc, l[0].rf], [1, 998, 7_102_000]);
  l = applyAle(l, { tx: [tx(1, { hz: 790.4 })], now: 13 }, 1001, 7_102_000, 3);
  assert.deepEqual([l.length, l[0].from, l[0].rf, l[0].utc], [1, "N0CALL", 7_102_040, 998]);
  // another stream's ids start again
  l = applyAle(l, { tx: [tx(1, { kind: "call", to: ["ABC"] })], now: 12 }, 1100, 3_596_000, 4);
  assert.deepEqual(l.map((m) => m.key), ["4:1", "3:1"]);
});

test("a station's soundings on a channel are one line", () => {
  let l = applyAle([], { tx: [tx(1)], now: 12 }, 1000, 7_102_000, 1);
  l = applyAle(l, { tx: [tx(2, { from: "W9XYZ" }), tx(3, { done: false })], now: 12 }, 1600, 7_102_000, 1);
  assert.equal(l.length, 3);
  l = applyAle(l, { tx: [tx(3)], now: 14 }, 1602, 7_102_000, 1);
  assert.deepEqual(l.map((m) => [m.from, m.times, m.utc]), [["N0CALL", 2, 1598], ["W9XYZ", 1, 1598]]);
  l = applyAle(l, { tx: [tx(4, { hz: 1000 }), tx(5, { from: "N0C…" }), tx(6, { from: "N0C…" })], now: 14 }, 1700, 7_102_000, 1);
  assert.equal(l.length, 5);
  for (let i = 10; i < 10 + ALE_KEEP; i++) l = applyAle(l, { tx: [tx(i, { kind: "call" })], now: 14 }, 1700, 7_102_000, 1);
  assert.equal(l.length, ALE_KEEP);
});

test("addresses to several stations", () => {
  assert.deepEqual(aleGroup("@?@"), { who: "all", ending: "" });
  assert.deepEqual(aleGroup("@@?"), { who: "any", ending: "" });
  assert.deepEqual(aleGroup("@A@"), { who: "all", ending: "A" });
  assert.deepEqual(aleGroup("@@A"), { who: "any", ending: "A" });
  assert.deepEqual(aleGroup("@AB"), { who: "any", ending: "AB" });
  assert.equal(aleGroup("ABC"), null);
});
