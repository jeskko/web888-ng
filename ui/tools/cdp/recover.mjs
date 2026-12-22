// SPDX-License-Identifier: GPL-3.0-or-later
// What the page does when something under it breaks: the graphics context
// lost and given back (the waterfall starts anew), a connection gone
// silent (web888d stopped with SIGSTOP: noticed within 25 s, made again
// after SIGCONT), a decoder whose code throws (its panel says so). It
// starts web888d itself, with a copy of the UI whose PSK decoder is broken.
//   CHROME=... SERVE="./target/release/web888d serve ... --ui-dir DIR" node recover.mjs URL
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { decoder, launch, q, sleep } from "./lib.mjs";
const [url] = process.argv.slice(2);
const [cmd, ...args] = process.env.SERVE.split(" ");
writeFileSync(join(args[args.indexOf("--ui-dir") + 1], "psk-worker.js"), `throw new Error("broken for the test");`);
const server = spawn(cmd, args, { stdio: "ignore" });
process.on("exit", () => (server.kill("SIGCONT"), server.kill()));
await sleep(2000);
let failed = 0;
const check = (what, ok, more = "") => {
  if (!ok) failed++;
  console.log(ok ? "ok  " : "FAIL", what, more);
};
const p = await launch({ autoplay: true });
await p.goto(url);
await sleep(3000);
await p.ev(`${q(".start")}?.click()`);
await sleep(3000);

/** Colours in the waterfall's top part as the page shows it. */
const colours = async () => {
  const box = JSON.parse(await p.ev(`JSON.stringify((() => { const r = window.wfc.getBoundingClientRect(); return { x: r.x + 60, y: r.y + 2, width: 300, height: 20, scale: 1 }; })())`));
  const r = await p.cdp("Page.captureScreenshot", { format: "png", clip: box });
  return p.ev(`(async () => {
    const b = await createImageBitmap(new Blob([Uint8Array.from(atob("${r.result.data}"), (c) => c.charCodeAt(0))]));
    const c = new OffscreenCanvas(b.width, b.height).getContext("2d");
    c.drawImage(b, 0, 0);
    const d = new Uint32Array(c.getImageData(0, 0, b.width, b.height).data.buffer);
    return new Set(d).size;
  })()`);
};
await p.ev(`(() => { window.wfc = [...document.querySelectorAll("canvas")].find((c) => c.getContext("webgl2")); })()`);
const before = await colours();
check("a waterfall", before > 5, `${before} colours`);
await p.ev(`(() => { window.lose = wfc.getContext("webgl2").getExtension("WEBGL_lose_context"); lose.loseContext(); })()`);
await sleep(1000);
check("its context lost", await p.ev(`wfc.getContext("webgl2").isContextLost()`));
const gone = await colours();
check("... and nothing drawn", gone < before / 2, `${gone} colours`);
await p.ev(`lose.restoreContext()`);
await sleep(3000);
const after = await colours();
if (process.env.OUT) await p.shot(join(process.env.OUT, "recover.png"));
check("... and back, drawing again", after > 5, `${after} colours`);

await decoder(p, "PSK");
await sleep(2000);
const said = await p.ev(`[...document.querySelectorAll('p.warn[role="alert"]')].map((e) => e.textContent).join(" ")`);
check("a broken decoder is said", /The decoder stopped .*broken for the test/.test(said), said);

const conn = () => p.ev(`${q(".conn")}?.className`);
const until = async (what, s) => {
  const t0 = Date.now();
  while (Date.now() - t0 < s * 1000) {
    if ((await conn()).includes(what)) return ((Date.now() - t0) / 1000).toFixed(1);
    await sleep(250);
  }
  return null;
};
check("connected", (await conn()).includes("open"), await conn());
server.kill("SIGSTOP");
const lost = await until("closed", 35);
check("a silent server is noticed", lost !== null, `after ${lost} s`);
server.kill("SIGCONT");
const back = await until("open", 20);
check("... and connected to again", back !== null, `after ${back} s`);
await p.close();
console.log(failed ? `${failed} failed` : "all passed");
process.exit(failed ? 1 : 0);
