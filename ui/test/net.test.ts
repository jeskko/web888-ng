// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { mock, test } from "node:test";
import { Conn } from "../src/net.ts";

/** A WebSocket whose other end is the test. */
class Fake {
  static OPEN = 1;
  static all: Fake[] = [];
  readyState = 0;
  binaryType = "";
  sent: { type: string }[] = [];
  closed = false;
  onopen: (() => void) | null = null;
  onmessage: ((e: { data: string }) => void) | null = null;
  onclose: ((e: { code: number; reason: string }) => void) | null = null;
  constructor() {
    Fake.all.push(this);
  }
  send(s: string) {
    this.sent.push(JSON.parse(s));
  }
  /** As over a dead connection: no close event for a long time. */
  close() {
    this.closed = true;
  }
  open() {
    this.readyState = 1;
    this.onopen?.();
  }
}

test("a connection gone silent is given up and made again; a live one stays", () => {
  mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  const g = globalThis as unknown as { WebSocket: unknown; window: unknown };
  const old = { WebSocket: g.WebSocket, window: g.window };
  g.WebSocket = Fake;
  g.window = globalThis;
  try {
    const states: string[] = [];
    const none = () => {};
    const c = new Conn("ws://x/ws", { onState: (s) => states.push(s), onMessage: none, onAudio: none, onWf: none, onLatency: none });
    c.connect();
    const a = Fake.all[0];
    a.open();
    // answered: a minute and more
    for (let k = 0; k < 15; k++) {
      mock.timers.tick(5000);
      a.onmessage!({ data: JSON.stringify({ type: "pong", t: 0 }) });
    }
    assert.equal(a.sent.filter((m) => m.type === "ping").length, 15);
    assert.deepEqual(states, ["connecting", "open"]);
    // silence
    mock.timers.tick(20_000);
    assert.equal(a.closed, false);
    mock.timers.tick(5000);
    assert.equal(a.closed, true);
    assert.deepEqual(states, ["connecting", "open", "closed"]);
    mock.timers.tick(1000);
    assert.equal(Fake.all.length, 2);
    Fake.all[1].open();
    assert.deepEqual(states.slice(3), ["connecting", "open"]);
    // the old one's timer is gone; the new one has its own
    mock.timers.tick(5000);
    assert.equal(Fake.all[1].sent.filter((m) => m.type === "ping").length, 1);
    assert.equal(a.sent.filter((m) => m.type === "ping").length, 19);
    c.stop();
  } finally {
    Object.assign(g, old);
    mock.timers.reset();
  }
});
