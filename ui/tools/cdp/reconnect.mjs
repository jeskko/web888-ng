// SPDX-License-Identifier: GPL-3.0-or-later
// A server restart under an open page: it starts web888d itself, tunes and
// changes settings, stops it for DOWN seconds (default 20), starts it
// again, and prints the page's state before, during and after: the page
// reconnects by itself, without a password form, with the same settings.
//   CHROME=... SERVE="./target/release/web888d serve ..." node reconnect.mjs URL
import { spawn } from "node:child_process";
import { launch, q, sleep } from "./lib.mjs";
const [url] = process.argv.slice(2);
const down = Number(process.env.DOWN ?? 20) * 1000;
const [cmd, ...args] = process.env.SERVE.split(" ");
let server;
const start = () => (server = spawn(cmd, args, { stdio: "ignore" }));
const stop = () => new Promise((r) => (server.once("exit", r), server.kill()));
process.on("exit", () => server?.kill());
start();
await sleep(2000);
const p = await launch({ autoplay: true });
await p.goto(url);
await sleep(3000);
await p.ev(`${q(".start")}?.click()`);
await sleep(1000);
const key = async (k) => {
  const text = k.length === 1 ? { text: k } : {};
  await p.cdp("Input.dispatchKeyEvent", { type: "keyDown", key: k, code: k, ...text });
  await p.cdp("Input.dispatchKeyEvent", { type: "keyUp", key: k, code: k });
  await sleep(300);
};
const look = async (when) => {
  const s = await p.ev(`JSON.stringify({
    conn: ${q(".conn")}?.textContent,
    dial: ${q(".freq")}?.textContent,
    on: [...document.querySelectorAll("button.on")].map((b) => b.textContent.trim()).slice(0, 12),
    password: !!${q("input[type=password]")},
    hash: location.hash,
  })`);
  console.log(when.padEnd(8), s);
  return JSON.parse(s);
};
await look("fresh");
// a step up from the address's dial, and AM
await key("ArrowRight");
await key("a");
await sleep(1500);
const before = await look("set");
await stop();
await sleep(down);
const gone = await look("down");
start();
let after;
for (let i = 0; i < 40; i++) {
  await sleep(1000);
  if ((await p.ev(`${q(".conn")}?.textContent`)) === before.conn) break;
}
await sleep(1500);
after = await look("after");
const same = JSON.stringify(before) === JSON.stringify(after);
console.log(same && !gone.password ? "OK: the same as before" : "DIFFERENT");
p.close();
await stop();
process.exit(same && !gone.password ? 0 : 1);
