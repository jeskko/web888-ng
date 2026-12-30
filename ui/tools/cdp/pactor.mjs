// SPDX-License-Identifier: GPL-3.0-or-later
// PACTOR calls in the page: start audio, tune (dial, kHz, USB), turn PACTOR
// on, print the calls every 15 s; saves pactor.png in OUT.
//   CHROME=... node pactor.mjs URL [DIAL_KHZ] [SECONDS]
import { launch, q, sleep, decoder } from "./lib.mjs";
const [url, dial = "14095", secs = "60"] = process.argv.slice(2);
const out = process.env.OUT ?? ".";
const p = await launch({ width: Number(process.env.W ?? 1400), height: Number(process.env.H ?? 900), autoplay: true });
await p.goto(`${url.replace(/#.*/, "")}#f=${dial}&m=usb`);
await sleep(3000);
await p.ev(`${q(".start")}?.click()`);
await sleep(1500);
await decoder(p, "PACTOR");
const t0 = Date.now();
while (Date.now() - t0 < Number(secs) * 1000) {
  await sleep(15000);
  console.log(`--- ${Math.round((Date.now() - t0) / 1000)} s, listed ${await p.ev(`${q(".pactor .spots-bar .num")}?.textContent`)}`);
  console.log(await p.ev(`[...document.querySelectorAll('.pactor .hfdl-msg')].slice(0, 8).map((d) => d.innerText.replace(/\\n/g, '\\n  ')).join('\\n')`));
}
console.log("freq:", await p.ev(`${q(".freq")}.textContent`), "mode:", await p.ev(`${q("header button.on")}?.textContent`));
await p.shot(`${out}/pactor.png`);
p.close();
