// SPDX-License-Identifier: GPL-3.0-or-later
// The TDoA page as a site of its own (doc/m9-tdoa.md §2.4): the files it
// needs from dist/ (`pnpm build` first) into OUTDIR, the page as
// index.html. Put a receivers.json beside them for the receivers the
// site offers (receivers.example.json shows the form), and list the
// site's origin in each receiver's `[web] allowed_origins`.
//
//   node scripts/tdoa-site.mjs OUTDIR
import { copyFile, mkdir, readdir, writeFile } from "node:fs/promises";
import { join } from "node:path";

const out = process.argv[2];
if (!out) {
  console.error("usage: node scripts/tdoa-site.mjs OUTDIR");
  process.exit(2);
}
const dist = "dist";
await mkdir(join(out, "map"), { recursive: true });
await mkdir(join(out, "i18n"), { recursive: true });
await copyFile(join(dist, "tdoa.html"), join(out, "index.html"));
for (const f of ["tdoa.js", "tdoa-worker.js", "tdoa.wasm", "worklet.js", "style.css", "map/countries-50m.json"]) await copyFile(join(dist, f), join(out, f));
for (const f of await readdir(join(dist, "i18n"))) await copyFile(join(dist, "i18n", f), join(out, "i18n", f));
const example = {
  receivers: [
    { name: "Receiver A", url: "https://rx-a.example.org", pos: "FN42aa" },
    { name: "Receiver B", url: "https://rx-b.example.org", pos: "42.123, -71.456", delay_us: 0 },
  ],
};
await writeFile(join(out, "receivers.example.json"), JSON.stringify(example, null, 1) + "\n");
console.log(`${out}: the TDoA site (add receivers.json)`);
