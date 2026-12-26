// SPDX-License-Identifier: GPL-3.0-or-later
// Keeping a phone's screen on: the page with touch and a stand-in for the
// browser's wake lock that prints each lock taken and freed, through
// start, pause, the setting and another tab; saves awake.png in OUT.
//   CHROME=... node awake.mjs URL
import { launch, q, sleep } from "./lib.mjs";
const [url] = process.argv.slice(2);
const p = await launch({ width: 390, height: 844, autoplay: true });
await p.cdp("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
await p.cdp("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 5 });
await p.cdp("Page.addScriptToEvaluateOnNewDocument", {
  source: `window.log = []; if ("wakeLock" in navigator) WakeLock.prototype.request = async (k) => { log.push("lock " + k); const e = new EventTarget(); e.release = async () => { log.push("free"); e.dispatchEvent(new Event("release")); }; return e; };`,
});
await p.goto(url);
await sleep(4000);
const step = async (what, js) => {
  if (js) await p.ev(js);
  await sleep(700);
  console.log(`${what}:`, await p.ev("log.splice(0).join(', ') || 'nothing'"));
};
console.log("touch:", await p.ev("matchMedia('(pointer: coarse)').matches"), "secure:", await p.ev("isSecureContext"), "API:", await p.ev("'wakeLock' in navigator"));
await step("loaded");
await step("audio started", `(document.querySelector('.start') ?? document.querySelector('.m-dock .go')).click()`);
await step("paused", `document.querySelector('.m-dock .m-row:last-child button').click()`);
await step("playing again", `document.querySelector('.m-dock .m-row:last-child button').click()`);
await p.ev(`document.querySelector('.m-dock .m-row:last-child button:last-child').click()`);
await sleep(500);
await p.ev(`document.querySelector('.m-menu button:last-child').click()`);
await sleep(500);
const set = (v) => `(() => { const s = ${q("select.awake")}; s.value = ${JSON.stringify(v)}; s.dispatchEvent(new Event('change', { bubbles: true })); })()`;
console.log("setting:", await p.ev(`(() => { const s = ${q("select.awake")}; return s && [s.value, s.disabled, s.closest('label').nextSibling.textContent].join(' | '); })()`));
await p.ev(`${q("select.awake")}?.scrollIntoView({ block: 'center' })`);
await sleep(300);
await p.shot(`${process.env.OUT ?? "."}/awake.png`);
await step("set to No", set("off"));
await step("set to As long as it plays", set("play"));
const hide = (h) => `(() => { Object.defineProperty(document, 'hidden', { value: ${h}, configurable: true }); document.dispatchEvent(new Event('visibilitychange')); })()`;
await step("another app", hide(true));
await step("back", hide(false));
p.close();
