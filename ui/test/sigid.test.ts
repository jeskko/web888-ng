// SPDX-License-Identifier: GPL-3.0-or-later
import { test } from "node:test";
import assert from "node:assert/strict";
import { CLASS_INFO, RSID_KEEP, addRsid, rsidClass, toSigRows, type SigRun } from "../src/sigid.ts";

const run: SigRun = {
  sig: [
    { id: 2, hz: 1500, lo: 1300, hi: 1700, db: 20, runs: 1, top: [["ft8", 0.9], ["ft4", 0.05], ["something-new", 0.01]] },
    { id: 1, hz: 700, lo: 680, hi: 720, db: 30, runs: 0, top: [] },
  ],
};

test("sigid: rows by RF, the LSB edges in order, unknown classes dropped", () => {
  const usb = toSigRows(run, (a) => 7_074_000 + a);
  assert.deepEqual(usb.map((r) => r.id), [1, 2]);
  assert.equal(usb[1].rf, 7_075_500);
  assert.deepEqual(usb[1].top.map((t) => t.cls), ["ft8", "ft4"]);
  assert.equal(usb[0].top.length, 0);
  const lsb = toSigRows(run, (a) => 7_100_000 - a);
  assert.deepEqual(lsb.map((r) => r.id), [2, 1]);
  assert.ok(lsb[0].rfLo < lsb[0].rfHi);
  assert.equal(lsb[0].rfLo, 7_098_300);
});

test("sigid: every class has a label; the decoders opened exist", () => {
  for (const [c, v] of Object.entries(CLASS_INFO)) {
    assert.ok(v.label.length > 0, c);
    assert.ok([null, "cw", "rtty", "psk", "img", "ft8", "ft4", "ft2", "wspr", "hfdl", "ale", "ssb", "am"].includes(v.opens), c);
  }
});

test("rsid: newest first, a repeat is one row, the rows are kept short", () => {
  const usb = (a: number) => 3_583_000 + a;
  const a = addRsid([], [[1470, "Feld Hell", 15]], usb, 1000);
  assert.deepEqual(a, [{ at: 1000, rf: 3_584_470, mode: "Feld Hell" }]);
  assert.equal(addRsid(a, [[1473, "Feld Hell", 14]], usb, 3000).length, 1);
  assert.equal(addRsid(a, [[1470, "Feld Hell", 15]], usb, 60_000).length, 2);
  const b = addRsid(a, [[700, "BPSK31", 13]], usb, 2000);
  assert.deepEqual(b.map((r) => r.mode), ["BPSK31", "Feld Hell"]);
  let c = b;
  for (let i = 0; i < 30; i++) c = addRsid(c, [[700, "BPSK31", 15]], usb, 100_000 * (i + 1));
  assert.equal(c.length, RSID_KEEP);
});

test("rsid: the decoders it opens", () => {
  assert.equal(rsidClass("BPSK63"), "psk31");
  assert.equal(rsidClass("RTTY 45"), "fsk");
  assert.equal(rsidClass("QPSK31"), null);
  assert.equal(rsidClass("Olivia 8/250"), null);
});
