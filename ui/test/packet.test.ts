// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { applyPacket, PACKET_KEEP, packetData, type PacketFrame } from "../src/packet.ts";
import { packetPoints } from "../src/map.ts";
import { GridBook } from "../src/geo.ts";

const fr = (extra: Partial<PacketFrame> = {}): PacketFrame => ({ t: 10, end: 12, hz: 1700, snr: 5, kind: "beacon", from: "N0CALL-7", to: "APRS", via: null, heard: "N0CALL-7", pos: null, what: "UI", bytes: 20, data: null, ...extra });
const D = 14_101_600;

test("a station is one line per channel, whichever the sideband", () => {
  let l = applyPacket([], { frames: [fr({ pos: [42.35, -71.98] })], now: 16 }, 1000, D, 1);
  assert.deepEqual([l.length, l[0].utc, l[0].rf], [1, 994, 14_103_300]);
  l = applyPacket(l, { frames: [fr({ from: "K1ABC", to: "W9XYZ", kind: "call" })], now: 16 }, 1100, D, 1);
  // heard again, on LSB: moves up, keeps its place
  l = applyPacket(l, { frames: [fr({ hz: 1725, via: "W9XYZ-1" })], now: 16 }, 1200, 14_105_000, -1);
  assert.deepEqual(l.map((s) => [s.call, s.times, s.rf, s.via]), [["N0CALL-7", 2, 14_103_275, "W9XYZ-1"], ["K1ABC", 1, 14_103_300, null]]);
  assert.deepEqual(l[0].pos, [42.35, -71.98]);
  // on FM the channel is the dial
  l = applyPacket(l, { frames: [fr()], now: 16 }, 1300, 144_800_000, 0);
  assert.deepEqual([l.length, l[0].rf], [3, 144_800_000]);
  for (let i = 0; i < PACKET_KEEP; i++) l = applyPacket(l, { frames: [fr({ from: `K${i}ABC` })], now: 16 }, 1400, D, 1);
  assert.equal(l.length, PACKET_KEEP);
});

test("what they say is apart from the list, and only where it was asked for", () => {
  const run = { frames: [fr(), fr({ what: "I S3 R5", bytes: 2, data: "6869" })], now: 16 };
  const l = applyPacket([], run, 1000, D, 1);
  assert.deepEqual([l[0].what, l[0].bytes], ["I S3 R5", 2]);
  assert.ok(!JSON.stringify(l).includes("6869"));
  assert.deepEqual(packetData(run, 1000, D, 1).map((f) => [f.utc, f.rf, f.from, f.to, f.what, f.data]), [[994, 14_103_300, "N0CALL-7", "APRS", "I S3 R5", "6869"]]);
});

test("on the map: by position, or by another mode's locator", () => {
  const book = new GridBook();
  book.note("K1ABC", "FN42");
  const frames = [fr({ pos: [42.35, -71.98] }), fr({ from: "K1ABC-3" }), fr({ from: "W9XYZ" })];
  const p = packetPoints(applyPacket([], { frames, now: 16 }, 1000, D, 1), book, null, 500);
  assert.deepEqual(p.map((x) => [x.call, x.grid, x.tune?.hz]).sort(), [["K1ABC-3", "FN42", D], ["N0CALL-7", undefined, D]]);
});
