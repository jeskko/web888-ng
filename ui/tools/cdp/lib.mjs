// SPDX-License-Identifier: GPL-3.0-or-later
// Headless Chromium over the DevTools protocol, for checking the web UI
// against a running web888d. Always muted (audio would otherwise play on
// the machine's speakers). See README.md.
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Start Chromium (`CHROME`, or the first argument) and attach to its page. */
export async function launch({ width = 1400, height = 900, dpr = 1, autoplay = false } = {}) {
  const chrome = process.env.CHROME;
  if (!chrome) throw new Error("set CHROME to a Chromium binary (e.g. Playwright's cached chrome)");
  const port = Number(process.env.CDP_PORT ?? 9333);
  const args = [
    "--headless=new",
    "--no-sandbox",
    `--remote-debugging-port=${port}`,
    "--use-angle=swiftshader",
    "--enable-unsafe-swiftshader",
    "--mute-audio",
    "--ignore-certificate-errors",
    `--window-size=${width},${height}`,
  ];
  if (autoplay) args.push("--autoplay-policy=no-user-gesture-required");
  // e.g. "--host-resolver-rules=MAP web888.test 127.0.0.1": a plain-HTTP
  // page that isn't localhost (no secure context: the audio fallback)
  if (process.env.CHROME_ARGS) args.push(...process.env.CHROME_ARGS.split("|"));
  const proc = spawn(chrome, [...args, "about:blank"], { stdio: "ignore" });
  // however the script ends (an error, a timeout's signal), the browser
  // goes too: a stray one keeps the DevTools port and the next run
  // drives its old page
  process.on("exit", () => proc.kill("SIGKILL"));
  for (const sig of ["SIGINT", "SIGTERM"]) process.once(sig, () => process.exit(1));
  let list;
  for (let i = 0; i < 50 && !list; i++) {
    try {
      list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
    } catch {
      await sleep(200);
    }
  }
  if (!list) throw new Error(`no DevTools on port ${port}`);
  const ws = new WebSocket(list.find((t) => t.type === "page").webSocketDebuggerUrl);
  await new Promise((r) => (ws.onopen = r));
  let id = 0;
  const pending = new Map();
  ws.onmessage = (e) => {
    const m = JSON.parse(e.data);
    if (m.id && pending.has(m.id)) {
      pending.get(m.id)(m);
      pending.delete(m.id);
    } else if (m.method === "Runtime.exceptionThrown") {
      console.log("EXCEPTION:", m.params.exceptionDetails.exception?.description ?? m.params.exceptionDetails.text);
    } else if (m.method === "Runtime.consoleAPICalled" && ["error", "warning"].includes(m.params.type)) {
      console.log(`console.${m.params.type}:`, m.params.args.map((a) => a.value ?? a.description).join(" "));
    }
  };
  const cdp = (method, params = {}) =>
    new Promise((r) => {
      const i = ++id;
      pending.set(i, r);
      ws.send(JSON.stringify({ id: i, method, params }));
    });
  await cdp("Runtime.enable");
  await cdp("Page.enable");
  // the status bar's figures shown: the scripts read them
  await cdp("Page.addScriptToEvaluateOnNewDocument", { source: `try { localStorage.getItem("web888.figures") ?? localStorage.setItem("web888.figures", "1") } catch {}` });
  await cdp("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: dpr, mobile: false });
  const page = {
    cdp,
    /** Evaluate a JS expression in the page (awaits promises). */
    ev: async (expr) =>
      (await cdp("Runtime.evaluate", { expression: expr, awaitPromise: true, returnByValue: true })).result?.result?.value,
    goto: (url) => cdp("Page.navigate", { url }),
    shot: async (path) => {
      const r = await cdp("Page.captureScreenshot", { format: "png" });
      writeFileSync(path, Buffer.from(r.result.data, "base64"));
    },
    mouse: (type, x, y, extra = {}) =>
      cdp("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1, ...extra }),
    /** Focus (and select) the element `expr` evaluates to, then type `text`. */
    type: async (expr, text) => {
      await page.ev(`(() => { const e = ${expr}; e.focus(); e.select?.(); })()`);
      await cdp("Input.insertText", { text });
    },
    close: () => {
      ws.close();
      proc.kill();
    },
  };
  return page;
}

/** A value as a JS string expression for page code: percent-encoded and
 * decoded in the page, so no character of it can end the literal (as
 * JSON.stringify's can: U+2028, "</script>"). */
export const lit = (s) => `decodeURIComponent("${encodeURIComponent(String(s))}")`;

/** A selector as a JS expression for `type`. */
export const q = (sel) => `document.querySelector(${lit(sel)})`;

/** Turns a panel beside the waterfall on (or off) from the header's
 * Panels list, by its label there ("Spots", "Map", "AF", "FT8/FT4/FT2/WSPR",
 * "CW", "RTTY", "PSK", "JS8", "HFDL", "FAX/SSTV", "Signal ID", "JTTY"). */
export async function decoder(p, label, on = true) {
  await p.ev(`document.querySelector(".decoders-pop") || document.querySelector("header button.decoders").click()`);
  await sleep(200);
  await p.ev(`(() => { const c = document.querySelector('.decoders-pop input[data-dec="' + ${lit(label)} + '"]'); if (c.checked !== ${on}) c.click(); })()`);
  await sleep(200);
  await p.ev(`document.querySelector(".decoders-pop") && document.querySelector("header button.decoders").click()`);
}

/** Opens the map with only this browser's decodes shown (all bands, the
 * last 3 h), prints the stations on it, and saves `file`. */
export async function mapShot(p, file) {
  if (!(await p.ev(`!!document.querySelector("aside.map")`))) await decoder(p, "Map");
  await sleep(2500);
  // one at a time: each change renders the bar again
  for (const n of ["Skimmers", "Browser", "DX spots"]) {
    await p.ev(`(() => { const l = [...document.querySelectorAll(".map .spots-bar label")].find((x) => x.textContent.trim() === ${lit(n)}); const c = l?.querySelector("input"); if (c && c.checked !== ${n === "Browser"}) c.click(); })()`);
    await sleep(300);
  }
  await p.ev(`(() => { const s = [...document.querySelectorAll(".map .spots-bar select")].find((x) => x.title === "Show the stations heard within this time"); s.value = "180"; s.dispatchEvent(new Event("change", { bubbles: true })); })()`);
  await sleep(1500);
  console.log("map: stations shown", await p.ev(`${q(".map .spots-bar .num")}?.textContent`));
  await p.shot(file);
}

/** Opens the first signal's constellation or eye diagram, if none is
 * open, and prints how many of its pixels are drawn on. */
export async function openSym(p, button) {
  await p.ev(`document.querySelector('.sym-cells, .sym-eye') || document.querySelector(${lit(button)})?.click()`);
  await sleep(1500);
  console.log("diagram:", await p.ev(`(() => { const c = document.querySelector('.sym-cells, .sym-eye'); if (!c) return "none"; const d = c.getContext("2d").getImageData(0, 0, c.width, c.height).data; let n = 0; for (let i = 3; i < d.length; i += 4) if (d[i]) n++; return c.className + " " + n + " px"; })()`));
}
