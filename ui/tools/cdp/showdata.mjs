// SPDX-License-Identifier: GPL-3.0-or-later
// "Show data" of the VARA and packet panels: turn the decoder on, pick a
// channel, wait, tick the box, wait, untick it. Checks that the box is there
// only with `[limits] show_data`, off at first and after a reload, and that
// nothing is left once it is unticked. Prints how many frames were shown,
// their first lines with SHOW=1 (made signals only: real ones may be
// private); saves showdata-NAME.png in OUT.
//   CHROME=... node showdata.mjs URL vara|packet [KHZ] [SECONDS]
import { launch, q, sleep, decoder, lit } from "./lib.mjs";
const [url, name = "packet", khz = name === "vara" ? "14105" : "14103.3", secs = "30"] = process.argv.slice(2);
const out = process.env.OUT ?? ".";
const p = await launch({ width: Number(process.env.W ?? 1400), height: Number(process.env.H ?? 900), autoplay: true });
let bad = 0;
const check = (what, ok) => {
  console.log(`${ok ? "ok" : "FAILED"}: ${what}`);
  if (!ok) bad++;
};
const box = `.${name} .spots-bar input[type=checkbox]`;
const frames = () => p.ev(`document.querySelectorAll(${lit(`.${name} .frame-data .hfdl-msg`)}).length`);
const start = async () => {
  await sleep(3000);
  await p.ev(`${q(".start")}?.click()`);
  await sleep(1500);
};
await p.goto(url);
await start();
const allowed = await p.ev(`fetch("api/info").then((r) => r.json()).then((i) => i.rules.show_data)`);
await decoder(p, name === "vara" ? "VARA" : "Packet");
await sleep(500);
await p.ev(`(() => { const s = ${q(`.${name} select`)}; s.value = ${lit(khz)}; s.dispatchEvent(new Event('change', { bubbles: true })); })()`);
check(`the box is ${allowed ? "" : "not "}there`, (await p.ev(`!!${q(box)}`)) === allowed);
if (allowed) {
  check("off at first", (await p.ev(`${q(box)}.checked`)) === false);
  await sleep(Number(secs) * 1000);
  check("nothing shown before", (await frames()) === 0);
  await p.ev(`${q(box)}.click()`);
  await sleep(200);
  check("nothing from before it was ticked", (await frames()) === 0);
  await sleep(Number(secs) * 1000);
  const n = await frames();
  check(`${n} frames shown`, n > 0);
  if (process.env.SHOW) console.log(await p.ev(`[...document.querySelectorAll(${lit(`.${name} .hfdl-msg`)})].map((d) => d.innerText).join('\\n')`));
  await p.shot(`${out}/showdata-${name}.png`);
  await p.ev(`${q(box)}.click()`);
  await sleep(300);
  check("gone when unticked", (await p.ev(`!${q(`.${name} .frame-data`)}`)) === true);
  await p.ev(`${q(box)}.click()`);
  await p.goto(url);
  await start();
  check("the decoder is remembered, the box isn't", (await p.ev(`${q(box)}?.checked`)) === false);
}
p.close();
process.exitCode = bad ? 1 : 0;
