// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { addData, DATA_KEEP, readable, type DataFrame } from "../src/framedata.ts";

const hex = (s: string | number[]) => Buffer.from(typeof s === "string" ? Buffer.from(s) : Uint8Array.from(s)).toString("hex");
const f = (data: string): Omit<DataFrame, "key"> => ({ utc: 1, rf: 2, from: null, to: null, what: "UI", bytes: 1, compressed: false, expanded: false, data });

test("text as text, the rest in hex", () => {
  assert.deepEqual(readable(hex("Hello\r\nyou\r")), { text: "Hello\nyou\n", hex: false });
  assert.deepEqual(readable(hex("Hyvää päivää")), { text: "Hyvää päivää", hex: false });
  // Latin-1, as old programs send it
  assert.deepEqual(readable(hex([...Buffer.from("Hyvää yötä kaikille", "latin1")])), { text: "Hyvää yötä kaikille", hex: false });
  assert.deepEqual(readable(hex([0x00, 0xff, 0x13, 0x80])), { text: "00 ff 13 80", hex: true });
  assert.deepEqual(readable(""), { text: "", hex: true });
  // what turns the text's direction or hides is shown as a dot
  assert.deepEqual(readable(hex("abcdefghijklmnopqrst\u202euvwxyz")), { text: "abcdefghijklmnopqrst·uvwxyz", hex: false });
  let random = 0;
  let seed = 1;
  for (let i = 0; i < 200; i++) {
    const b = Array.from({ length: 40 }, () => (seed = (seed * 48271) % 2147483647) >> 8 & 255);
    random += Number(readable(hex(b)).hex);
  }
  assert.equal(random, 200);
});

test("the latest first, a hundred kept", () => {
  let l: DataFrame[] = [];
  assert.equal(addData(l, []), l);
  l = addData(l, [f("01"), f("02")]);
  assert.deepEqual(l.map((x) => x.data), ["02", "01"]);
  for (let i = 0; i < DATA_KEEP; i++) l = addData(l, [f("03")]);
  assert.equal(l.length, DATA_KEEP);
  assert.equal(new Set(l.map((x) => x.key)).size, DATA_KEEP);
});
