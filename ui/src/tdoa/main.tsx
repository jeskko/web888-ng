// SPDX-License-Identifier: GPL-3.0-or-later
// The TDoA page (doc/m9-tdoa.md): web888 receivers tuned together, each
// with a waterfall from its own wide IQ, any one of them to listen to,
// and a map of where the signal at the dial may come from, recomputed
// every few seconds from the last seconds of every receiver's
// GPS-timed IQ (crates/tdoa-wasm in tdoa/worker.ts).

import { initI18n, t, tn } from "../i18n.ts";
import { render } from "preact";
import { signal, useSignal } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import { geoAzimuthalEquidistant, geoGraticule, geoPath, type GeoPermissibleObjects } from "d3-geo";
import { feature } from "topojson-client";
import type { Topology } from "topojson-specification";
import { Player } from "../audio/player.ts";
import { colormap } from "../view/colormap.ts";
import { distanceKm, gridToLatLon, type LatLon } from "../geo.ts";
import { formatKhz, parseFreq } from "../fmt.ts";
import { wsUrl } from "../net.ts";
import { apiUrl } from "../url.ts";
import type { Mode } from "../proto.ts";
import {
  boxAround,
  boxLon,
  carriers,
  formatPos,
  gridFor,
  heatRgba,
  maxLag,
  parsePos,
  resolveTarget,
  isKiwi,
  common,
  current,
  targetUrl,
  type PageCtx,
  shift,
  type Box,
  type PairResult,
  type RunReply,
  type RunRequest,
  type RunResult,
  CAL_STATIONS,
  calWindow,
  pulseEdge,
  calOffset,
  pathDelay,
  type CalStation,
  type Edge,
  ANTENNAS,
  type Antenna,
  type SkyMode,
  modesAt,
  modeName,
  strongestMode,
} from "./core.ts";
import { Rx, type RxConf } from "./rx.ts";

const STORE = "web888.tdoa";

const MODES: Mode[] = ["usb", "lsb", "am", "cw"];
const WINDOWS = [5, 10, 20, 30];
const RANGES = [300, 1000, 2000, 4000, 8000];
type Band = "pass" | "5k" | "10k" | "bin";
const BANDS: { id: Band; label: () => string }[] = [
  { id: "pass", label: () => t("the passband") },
  { id: "5k", label: () => t("±5 kHz") },
  { id: "10k", label: () => t("±10 kHz") },
  { id: "bin", label: () => t("the whole bin") },
];

interface Settings {
  hz: number;
  mode: Mode;
  windowS: number;
  rangeKm: number;
  band: Band;
  marginUs: number;
  block: number;
  phat: boolean;
  live: boolean;
  listen: string;
  receivers: RxConf[];
}

function load(): Settings {
  const d: Settings = {
    hz: 6_070_000,
    mode: "am",
    windowS: 10,
    rangeKm: 2000,
    band: "pass",
    marginUs: 1000,
    block: 1,
    phat: false,
    live: true,
    listen: "self",
    // filled in by main(): this receiver, or the site's list
    receivers: [],
  };
  try {
    const s = JSON.parse(localStorage.getItem(STORE) ?? "null") as Partial<Settings> | null;
    if (s && typeof s === "object") return { ...d, ...s, receivers: Array.isArray(s.receivers) ? s.receivers : [] };
  } catch {
    // a broken store: the defaults
  }
  return d;
}

const SELF: RxConf = { id: "self", addr: "", name: "", pos: "", delayUs: 0, on: true };

/** A site's own receivers (`receivers.json` next to the page, on a site
 * of its own, or the desktop app's; doc/m9-tdoa.md §2.4): `{"receivers": [{"name", "url",
 * "pos", "delay_us"}]}`, `pos` "lat, lon" or a locator. */
async function siteReceivers(): Promise<RxConf[]> {
  try {
    const r = await fetch(apiUrl("receivers.json"));
    if (!r.ok) return [];
    const j = (await r.json()) as { receivers?: { name?: unknown; url?: unknown; pos?: unknown; delay_us?: unknown; antenna?: unknown }[] };
    return (j.receivers ?? [])
      .filter((x) => typeof x.url === "string" && x.url)
      .map((x, k) => ({
        id: `site${k}-${String(x.url)}`,
        addr: String(x.url),
        name: typeof x.name === "string" ? x.name : String(x.url),
        pos: typeof x.pos === "string" ? x.pos : "",
        delayUs: typeof x.delay_us === "number" ? x.delay_us : 0,
        ant: ANTENNAS.includes(x.antenna as Antenna) ? (x.antenna as Antenna) : "",
        on: true,
      }));
  } catch {
    return [];
  }
}

const settings = signal<Settings>(fromUrl(load()));

/** The dial and mode from the link (the receiver's map opens the page with them). */
function fromUrl(s: Settings): Settings {
  const q = new URLSearchParams(location.search);
  const hz = Number(q.get("hz"));
  const mode = q.get("mode") as Mode | null;
  return { ...s, ...(hz > 0 ? { hz } : {}), ...(mode && MODES.includes(mode) ? { mode } : {}) };
}
function save(p: Partial<Settings>): void {
  settings.value = { ...settings.value, ...p };
  localStorage.setItem(STORE, JSON.stringify(settings.value));
}

const cmap = colormap("web888");
const heatMap = colormap("heat");
const ownWs = wsUrl(location);
const rxs = signal<Rx[]>([]);
const ownLocator = signal<string | null>(null);
/** Where the page runs (set by main()). */
/** In the desktop app (web888-desktop): its install.ts sets this. */
const native = !!(globalThis as { web888Native?: boolean }).web888Native;
const page = signal<PageCtx>({ standalone: false, https: location.protocol === "https:", native });
/** The site's own receivers (a site of its own only). */
const siteList = signal<RxConf[]>([]);

/** The WebSocket URL for a receiver from this page, or null. */
function urlFor(c: RxConf): string | null {
  const tg = resolveTarget(c.addr, page.value);
  return tg ? targetUrl(tg, ownWs) : null;
}
const result = signal<{ res: RunResult; map: Float32Array; box: Box; nlat: number; nlon: number; at: LatLon[]; names: string[]; ms: number; t: number } | null>(null);
const engineNote = signal<string>("");
/** Carriers left out of the last analysis. */
const notchCount = signal(0);
const player = new Player();
const audioOn = signal(false);

/** Where a receiver is: its typed position, or this receiver's own locator. */
function posOf(c: RxConf): LatLon | null {
  if (c.pos.trim()) return parsePos(c.pos);
  if (c.addr.trim() === "" && ownLocator.value) return gridToLatLon(ownLocator.value);
  return null;
}

function syncReceivers(): void {
  const confs = settings.value.receivers;
  const old = new Map(rxs.value.map((r) => [r.conf.id, r]));
  const next: Rx[] = [];
  for (const c of confs) {
    let r = old.get(c.id);
    if (r && r.conf.addr !== c.addr) {
      r.disconnect();
      r = undefined;
    }
    if (!r) {
      r = new Rx(c, cmap);
      r.onAudio = (f, rx) => {
        if (audioOn.value && settings.value.listen === rx.conf.id && f.pcm.length) player.push(f.pcm, f.rate, f.stereo);
      };
    }
    old.delete(c.id);
    r.conf = c;
    if (c.on && r.status.value.conn === "off") {
      r.tune(settings.value.hz, settings.value.mode);
      r.connect(urlFor(c));
    } else if (!c.on && r.status.value.conn !== "off") r.disconnect();
    next.push(r);
  }
  for (const r of old.values()) r.disconnect();
  rxs.value = next;
}

function tuneAll(hz: number, mode = settings.value.mode): void {
  save({ hz, mode });
  for (const r of rxs.value) r.tune(hz, mode);
}

// ---- the engine ----

const worker = new Worker("tdoa-worker.js", { type: "module" });
worker.onerror = (e) => {
  busy = false;
  engineNote.value = t("The TDoA engine stopped ({why}). Reload the page.", { why: e.message || "tdoa-worker.js" });
};
let busy = false;
let reqId = 0;
let pending: { box: Box; nlat: number; nlon: number; at: LatLon[]; names: string[] } | null = null;
worker.onmessage = (e: MessageEvent<RunReply>) => {
  const r = e.data;
  busy = false;
  if (r.error) {
    engineNote.value = r.error;
    return;
  }
  if (!r.result || !pending) return;
  if (r.result.error) {
    engineNote.value = r.result.error;
    return;
  }
  engineNote.value = "";
  result.value = { res: r.result, map: r.map ?? new Float32Array(0), ...pending, ms: r.ms ?? 0, t: Date.now() };
};

/** The passband to correlate, Hz from the common centre. */
function band(dialOff: number, rx: Rx | undefined): [number, number] {
  const b = settings.value.band;
  if (b === "bin") return [-21_000, 21_000];
  if (b === "5k") return [dialOff - 5000, dialOff + 5000];
  if (b === "10k") return [dialOff - 10_000, dialOff + 10_000];
  const s = rx?.status.value;
  const lo = s?.lo ?? -2500;
  const hi = s?.hi ?? 2500;
  return [dialOff + Math.min(lo, hi), dialOff + Math.max(lo, hi)];
}

/** Why no analysis now, or null when one was started. */
function analyse(): string | null {
  if (busy) return null;
  const s = settings.value;
  const ready = current(
    rxs.value.filter((r) => r.conf.on && r.buf.end !== null && posOf(r.conf)),
    (r) => r.buf.end!,
  );
  if (ready.length < 2) return t("Two receivers with wide IQ, antenna times and positions are needed.");
  const end = Math.min(...ready.map((r) => r.buf.end!)) - 0.2;
  const t0 = end - s.windowS;
  const use = ready.filter((r) => r.buf.start! <= t0 + s.windowS / 2);
  if (use.length < 2) return t("Collecting the first seconds…");
  const centre = use[0].buf.centre!;
  // a KiwiSDR (12 kS/s around the dial) beside web888 units (60 kS/s around a bin)
  const grid = common(
    band(s.hz - centre, use[0]),
    use.map((r) => ({ offset: r.buf.centre! - centre, rate: r.status.value.rate ?? 60_000 })),
  );
  if (!grid) return t("The receivers' bands don't overlap at this dial.");
  const at = use.map((r) => posOf(r.conf)!);
  const box = boxAround(at, s.rangeKm);
  const { nlat, nlon } = gridFor(box);
  const req: RunRequest = {
    id: ++reqId,
    receivers: use.map((r, k) => ({ lat: at[k][0], lon: at[k][1], delay: r.conf.delayUs * 1e-6, segs: shift(r.buf.window(t0, end), r.buf.centre! - centre) })),
    fs: grid.fs,
    block: s.block,
    margin: s.marginUs * 1e-6,
    band: grid.band,
    notches: [],
    phat: s.phat,
    box,
    nlat,
    nlon,
  };
  req.notches = carriers(req.receivers[0].segs, req.band);
  if (s.mode === "am") {
    // the dial's own carrier, also when it fades under the threshold
    const c = s.hz - centre;
    if (!req.notches.some(([lo, hi]) => lo <= c && c <= hi)) req.notches.push([c - 60, c + 60]);
  }
  notchCount.value = req.notches.length;
  const transfer = req.receivers.flatMap((r) => r.segs.map((x) => x.iq.buffer as ArrayBuffer));
  pending = { box, nlat, nlon, at, names: use.map((r) => r.conf.name || r.conf.addr) };
  busy = true;
  worker.postMessage(req, transfer);
  return null;
}

// ---- components ----

function Header() {
  const s = settings.value;
  const edit = useSignal(formatKhz(s.hz, true));
  useEffect(() => {
    edit.value = formatKhz(s.hz, true);
  }, [s.hz]);
  const go = () => {
    const hz = parseFreq(edit.value);
    if (hz) tuneAll(hz);
  };
  return (
    <header>
      <strong>{t("TDoA")}</strong>
      <div class="group">
        <input
          type="text"
          size={10}
          value={edit.value}
          aria-label={t("Frequency (kHz)")}
          onInput={(e) => (edit.value = (e.target as HTMLInputElement).value)}
          onKeyDown={(e) => e.key === "Enter" && go()}
          onBlur={go}
        />
        <span class="dim">kHz</span>
        {MODES.map((m) => (
          <button key={m} class={s.mode === m ? "on" : ""} aria-pressed={s.mode === m} onClick={() => tuneAll(s.hz, m)}>
            {m.toUpperCase()}
          </button>
        ))}
      </div>
      <div class="group">
        <button
          class={audioOn.value ? "on" : ""}
          aria-pressed={audioOn.value}
          onClick={async () => {
            if (!audioOn.value) await player.start();
            audioOn.value = !audioOn.value;
          }}
        >
          {t("Audio")}
        </button>
        <button class={s.live ? "on" : ""} aria-pressed={s.live} onClick={() => save({ live: !s.live })} title={t("Recompute the map every few seconds")}>
          {t("Live map")}
        </button>
      </div>
      {!page.value.standalone && <a href="./">{t("Back to the receiver")}</a>}
    </header>
  );
}

function statusText(r: Rx): { text: string; cls: string } {
  const s = r.status.value;
  if (s.conn === "off") return { text: t("off"), cls: "dim" };
  if (s.conn === "bad")
    return { text: isKiwi(r.conf.addr) && !native ? t("KiwiSDRs (kiwi://…) need the desktop app (web888-desktop).") : t("bad address"), cls: "bad" };
  if (s.refused && s.conn !== "open")
    return {
      text: native ? `${t("not reachable")}${s.why ? `: ${s.why}` : ""}` : t("not reachable: is {origin} in its [web] allowed_origins?", { origin: location.origin }),
      cls: "bad",
    };
  if (s.conn === "busy" && s.error) return { text: s.error, cls: "bad" };
  if (s.conn !== "open") return { text: s.why ? `${s.conn}: ${s.why}` : s.conn, cls: "warn" };
  if (s.error && !s.centre) return { text: s.error, cls: "bad" };
  if (s.wide === false) return { text: t("no wide IQ on this receiver"), cls: "bad" };
  if (s.lease === false) return { text: t("waiting for a receiver ({n} in line)", { n: s.queue ?? 0 }), cls: "warn" };
  if (!s.centre) return { text: t("starting the wide IQ…"), cls: "warn" };
  if (s.untimed && r.buf.end === null) return { text: isKiwi(r.conf.addr) ? t("no GPS times from this KiwiSDR") : t("no antenna times (server too old?)"), cls: "bad" };
  const clock = s.clock ? (s.clock.source === "gps" ? "GPS" : s.clock.source) : "?";
  const unc = s.clock?.uncertainty !== undefined ? ` ±${s.clock.uncertainty < 1e-3 ? `${(s.clock.uncertainty * 1e6).toFixed(0)} µs` : `${(s.clock.uncertainty * 1e3).toFixed(1)} ms`}` : "";
  return { text: `${t("clock")} ${clock}${unc}${s.lost ? ` · ${t("lost {n}", { n: s.lost })}` : ""}`, cls: s.clock?.source === "gps" ? "ok" : "warn" };
}

function Receivers() {
  const s = settings.value;
  const addr = useSignal("");
  const name = useSignal("");
  const pos = useSignal("");
  const err = useSignal("");
  const update = (id: string, p: Partial<RxConf>) => {
    save({ receivers: s.receivers.map((c) => (c.id === id ? { ...c, ...p } : c)) });
    syncReceivers();
  };
  const add = () => {
    if (!addr.value.trim() || !resolveTarget(addr.value, page.value)) {
      err.value = isKiwi(addr.value) && !native ? t("KiwiSDRs (kiwi://…) need the desktop app (web888-desktop).") : native ? t("Address: HOST, HOST:PORT, a ws:// URL or kiwi://HOST") : t("Address: HOST, HOST:PORT or a ws:// URL");
      return;
    }
    if (pos.value.trim() && !parsePos(pos.value)) {
      err.value = t("Position: \"lat, lon\" or a locator");
      return;
    }
    err.value = "";
    const id = `rx${Date.now().toString(36)}`;
    save({ receivers: [...s.receivers, { id, addr: addr.value.trim(), name: name.value.trim() || addr.value.trim(), pos: pos.value.trim(), delayUs: 0, on: true }] });
    addr.value = name.value = pos.value = "";
    syncReceivers();
  };
  return (
    <section class="tdoa-rx">
      <table>
        <thead>
          <tr>
            <th>{t("On")}</th>
            <th>{t("Listen")}</th>
            <th>{t("Name")}</th>
            <th>{t("Address")}</th>
            <th>{t("Position")}</th>
            <th>{t("Delay µs")}</th>
            <th>{t("Antenna")}</th>
            <th>{t("Status")}</th>
            <th />
          </tr>
        </thead>
        <tbody>
          {rxs.value.map((r) => {
            const c = r.conf;
            const st = statusText(r);
            const p = posOf(c);
            return (
              <tr key={c.id}>
                <td>
                  <input type="checkbox" checked={c.on} aria-label={t("On")} onChange={(e) => update(c.id, { on: (e.target as HTMLInputElement).checked })} />
                </td>
                <td>
                  <input type="radio" name="listen" checked={s.listen === c.id} aria-label={t("Listen")} onChange={() => save({ listen: c.id })} />
                </td>
                <td>
                  <input type="text" size={10} value={c.name} onChange={(e) => update(c.id, { name: (e.target as HTMLInputElement).value })} />
                </td>
                <td class="dim">{c.addr || t("(this one)")}</td>
                <td>
                  <input
                    type="text"
                    size={20}
                    value={c.pos}
                    placeholder={p ? formatPos(p) : t("lat, lon or locator")}
                    class={c.pos && !parsePos(c.pos) ? "bad" : ""}
                    onChange={(e) => update(c.id, { pos: (e.target as HTMLInputElement).value })}
                  />
                </td>
                <td>
                  <input type="text" size={5} value={String(c.delayUs)} onChange={(e) => update(c.id, { delayUs: Number((e.target as HTMLInputElement).value) || 0 })} />
                </td>
                <td>
                  <select
                    value={c.ant ?? ""}
                    aria-label={t("Antenna")}
                    title={t("The receiving antenna: its gain at each sky-wave mode's elevation angle, in the calibration")}
                    onChange={(e) => update(c.id, { ant: (e.target as HTMLSelectElement).value as Antenna })}
                  >
                    {ANTENNAS.map((a) => (
                      <option key={a} value={a}>
                        {antennaLabel(a)}
                      </option>
                    ))}
                  </select>
                </td>
                <td class={st.cls}>{st.text}</td>
                <td>
                  {c.id !== "self" && (
                    <button
                      onClick={() => {
                        save({ receivers: s.receivers.filter((x) => x.id !== c.id) });
                        syncReceivers();
                      }}
                    >
                      {t("Remove")}
                    </button>
                  )}
                </td>
              </tr>
            );
          })}
          <tr>
            <td colSpan={2} />
            <td>
              <input type="text" size={10} placeholder={t("Name")} value={name.value} onInput={(e) => (name.value = (e.target as HTMLInputElement).value)} />
            </td>
            <td>
              <input type="text" size={18} placeholder={t("host:port")} value={addr.value} onInput={(e) => (addr.value = (e.target as HTMLInputElement).value)} />
            </td>
            <td>
              <input type="text" size={20} placeholder={t("lat, lon or locator")} value={pos.value} onInput={(e) => (pos.value = (e.target as HTMLInputElement).value)} />
            </td>
            <td colSpan={2}>
              <button onClick={add}>{t("Add receiver")}</button>{" "}
              {siteList.value.some((x) => !s.receivers.some((c) => c.addr === x.addr)) && (
                <button
                  onClick={() => {
                    save({ receivers: [...s.receivers, ...siteList.value.filter((x) => !s.receivers.some((c) => c.addr === x.addr))] });
                    syncReceivers();
                  }}
                  title={native ? t("Add the app's receivers that aren't in the list") : t("Add this site's receivers that aren't in the list")}
                >
                  {/* i18n: button (desktop app): adds the receivers the app knows */}
                  {native ? t("My receivers") : t("Site's receivers")}
                </button>
              )}{" "}
              <span class="bad">{err.value}</span>
            </td>
            <td />
          </tr>
        </tbody>
      </table>
    </section>
  );
}

function Waterfall({ r }: { r: Rx }) {
  const ref = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    r.canvas = ref.current;
    return () => {
      if (r.canvas === ref.current) r.canvas = null;
    };
  }, [r]);
  const s = r.status.value;
  const st = settings.value;
  const span = s.rate ?? 60_000;
  const centre = s.centre;
  const x = (hz: number) => (centre === undefined ? -1 : (100 * (hz - centre + span / 2)) / span);
  const [b0, b1] = centre === undefined ? [0, 0] : band(st.hz - centre, r);
  const click = (e: MouseEvent) => {
    if (centre === undefined) return;
    const el = e.currentTarget as HTMLElement;
    const f = (e.offsetX / el.clientWidth - 0.5) * span + centre;
    tuneAll(Math.round(f / 10) * 10);
  };
  return (
    <div class="tdoa-wf">
      <div class="tdoa-wf-label">
        <strong>{r.conf.name || r.conf.addr}</strong>
        {centre !== undefined && <span class="dim"> {t("bin {f} kHz", { f: formatKhz(centre, true) })}</span>}
        {s.rssi !== undefined && <span class="dim"> · {s.rssi.toFixed(0)} dBFS</span>}
        {settings.value.listen === r.conf.id && audioOn.value && <span class="ok"> · {t("listening")}</span>}
      </div>
      <div class="tdoa-wf-view" onClick={click}>
        <canvas ref={ref} width={1024} height={120} />
        {centre !== undefined && (
          <>
            <div class="tdoa-band" style={{ left: `${x(centre + b0)}%`, width: `${x(centre + b1) - x(centre + b0)}%` }} />
            <div class="tdoa-dial" style={{ left: `${x(st.hz)}%` }} />
          </>
        )}
      </div>
    </div>
  );
}

/** The countries, loaded once. */
let world: Promise<GeoPermissibleObjects> | null = null;
function loadWorld(): Promise<GeoPermissibleObjects> {
  world ??= (async () => {
    const r = await fetch(apiUrl("map/countries-50m.json"));
    const topo = (await r.json()) as Topology;
    return feature(topo, topo.objects.countries as Parameters<typeof feature>[1]) as unknown as GeoPermissibleObjects;
  })();
  return world;
}

function MapView() {
  const ref = useRef<HTMLCanvasElement>(null);
  const countries = useSignal<GeoPermissibleObjects | null>(null);
  useEffect(() => {
    loadWorld().then((w) => (countries.value = w), () => {});
  }, []);
  const res = result.value;
  const confs = settings.value.receivers.filter((c) => c.on);
  const at = confs.map(posOf).filter((p): p is LatLon => !!p);
  useEffect(() => {
    const c = ref.current;
    if (!c) return;
    const W = c.clientWidth || 640;
    const H = c.clientHeight || 480;
    const dpr = window.devicePixelRatio || 1;
    c.width = Math.round(W * dpr);
    c.height = Math.round(H * dpr);
    const g = c.getContext("2d")!;
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.fillStyle = "#0b0e16";
    g.fillRect(0, 0, W, H);
    const pts = res ? res.at : at;
    if (!pts.length) return;
    const box = res ? res.box : boxAround(pts, settings.value.rangeKm);
    const mid: [number, number] = [(box.lon0 + box.lon1) / 2, (box.lat0 + box.lat1) / 2];
    const corners = {
      type: "MultiPoint",
      coordinates: [
        [box.lon0, box.lat0],
        [box.lon1, box.lat0],
        [box.lon0, box.lat1],
        [box.lon1, box.lat1],
        [mid[0], box.lat0],
        [mid[0], box.lat1],
        [box.lon0, mid[1]],
        [box.lon1, mid[1]],
      ],
    } as GeoPermissibleObjects;
    const proj = geoAzimuthalEquidistant().rotate([-mid[0], -mid[1]]).fitExtent([[8, 8], [W - 8, H - 8]], corners);
    const path = geoPath(proj, g);
    g.strokeStyle = "#1a2232";
    g.lineWidth = 1;
    g.beginPath();
    path(geoGraticule().step([5, 5])());
    g.stroke();
    if (countries.value) {
      g.fillStyle = "#151c2b";
      g.strokeStyle = "#2c3850";
      g.beginPath();
      path(countries.value);
      g.fill();
      g.stroke();
    }
    // the heatmap: every pixel's position looked up in the score grid
    if (res && res.map.length === res.nlat * res.nlon) {
      const img = heatRgba(res.map, res.nlat, res.nlon, heatMap);
      const pw = Math.round(W / 2);
      const ph = Math.round(H / 2);
      const out = g.createImageData(pw, ph);
      const { lat0, lat1, lon0, lon1 } = res.box;
      for (let y = 0; y < ph; y++) {
        for (let x = 0; x < pw; x++) {
          const ll = proj.invert!([(x + 0.5) * (W / pw), (y + 0.5) * (H / ph)]);
          if (!ll) continue;
          const lat = ll[1];
          const lon = boxLon(res.box, ll[0]);
          if (lat < lat0 || lat > lat1 || lon > lon1) continue;
          const row = Math.round(((lat1 - lat) / (lat1 - lat0)) * (res.nlat - 1));
          const col = Math.round(((lon - lon0) / (lon1 - lon0)) * (res.nlon - 1));
          const i = 4 * (row * res.nlon + col);
          const o = 4 * (y * pw + x);
          out.data[o] = img[i];
          out.data[o + 1] = img[i + 1];
          out.data[o + 2] = img[i + 2];
          out.data[o + 3] = img[i + 3];
        }
      }
      const tmp = document.createElement("canvas");
      tmp.width = pw;
      tmp.height = ph;
      tmp.getContext("2d")!.putImageData(out, 0, 0);
      g.imageSmoothingEnabled = true;
      g.drawImage(tmp, 0, 0, W, H);
      // the fixes, with how far each reaches
      for (const [k, f] of (res.res.fixes ?? []).slice(0, 5).entries()) {
        const p = proj([f.lon, f.lat]);
        if (!p) continue;
        g.strokeStyle = k === 0 ? "#ffffff" : "#9aa7bd";
        g.lineWidth = k === 0 ? 2 : 1;
        g.beginPath();
        g.arc(p[0], p[1], 6, 0, 2 * Math.PI);
        g.stroke();
      }
    }
    // the receivers
    g.font = "12px system-ui, sans-serif";
    const names = res ? res.names : confs.filter((c) => posOf(c)).map((c) => c.name || c.addr);
    pts.forEach((p, k) => {
      const q = proj([p[1], p[0]]);
      if (!q) return;
      g.fillStyle = "#5aa0ff";
      g.beginPath();
      g.arc(q[0], q[1], 4, 0, 2 * Math.PI);
      g.fill();
      g.fillStyle = "#d6deeb";
      g.fillText(names[k] ?? "", q[0] + 6, q[1] - 6);
    });
  }, [res, countries.value, at.map((p) => p.join()).join(";"), settings.value.rangeKm]);
  return <canvas ref={ref} class="tdoa-map" aria-label={t("Map of where the signal may come from")} />;
}

function PairPlot({ p, names, at }: { p: PairResult; names: string[]; at: LatLon[] }) {
  const ref = useRef<HTMLCanvasElement>(null);
  const lim = maxLag(at[p.a], at[p.b]);
  useEffect(() => {
    const c = ref.current;
    if (!c) return;
    const W = 320;
    const H = 90;
    const dpr = window.devicePixelRatio || 1;
    c.width = W * dpr;
    c.height = H * dpr;
    const g = c.getContext("2d")!;
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.fillStyle = "#0b0e16";
    g.fillRect(0, 0, W, H);
    const n = p.power.length;
    if (!n) return;
    const l0 = p.lag0;
    const l1 = p.lag0 + p.step * (n - 1);
    const x = (lag: number) => ((lag - l0) / (l1 - l0)) * W;
    const top = Math.max(...p.power, 1e-9);
    // where the geometry allows a transmitter on the ground
    g.fillStyle = "#131926";
    g.fillRect(x(-lim), 0, x(lim) - x(-lim), H);
    g.strokeStyle = "#7b879c";
    g.setLineDash([3, 3]);
    g.beginPath();
    g.moveTo(x(0), 0);
    g.lineTo(x(0), H);
    g.stroke();
    g.setLineDash([]);
    g.strokeStyle = "#5aa0ff";
    g.beginPath();
    p.power.forEach((v, i) => {
      const y = H - 4 - (v / top) * (H - 14);
      if (i) g.lineTo((i / (n - 1)) * W, y);
      else g.moveTo(0, y);
    });
    g.stroke();
    g.strokeStyle = "#ffb347";
    const fy = H - 4 - (p.floor / top) * (H - 14);
    g.beginPath();
    g.moveTo(0, fy);
    g.lineTo(W, fy);
    g.stroke();
    g.fillStyle = "#ffffff";
    for (const k of p.peaks) {
      g.beginPath();
      g.arc(x(k.lag), H - 4 - (k.power / top) * (H - 14), 3, 0, 2 * Math.PI);
      g.fill();
    }
  }, [p]);
  const best = p.peaks[0];
  return (
    <div class="tdoa-pair">
      <div>
        <strong>
          {names[p.a]} → {names[p.b]}
        </strong>{" "}
        <span class="dim">
          {best
            ? t("peak {lag} µs, {x}× the floor, {w} µs wide", { lag: (best.lag * 1e6).toFixed(0), x: (best.power / Math.max(p.floor, 1e-12)).toFixed(1), w: (best.width * 1e6).toFixed(0) })
            : t("no peak above the floor")}
          {" · "}
          {tn("{n} block", "{n} blocks", p.blocks)}
        </span>
      </div>
      <canvas ref={ref} style={{ width: "320px", height: "90px" }} />
      <div class="dim small">{t("lag (µs) {a} to {b}; shaded: within the receivers' distance (±{m} µs)", { a: (p.lag0 * 1e6).toFixed(0), b: ((p.lag0 + p.step * (p.power.length - 1)) * 1e6).toFixed(0), m: (lim * 1e6).toFixed(0) })}</div>
    </div>
  );
}

// ---- calibration on a time station ----

/** Seconds of a station's marks folded; at least this many after its marks start or a retune. */
const CAL_S = 30;
const CAL_MIN_S = 12;
const CAL_SETTLE_S = 3;

interface CalRow {
  id: string;
  name: string;
  edge: Edge | null;
  /** The sky-wave model's delay (s), null without a position. */
  model: number | null;
  offset: number | null;
  /** Whether it held timed IQ over the span, and how many seconds. */
  timed: boolean;
  held: number;
  /** The path's sky-wave modes at the span (VOACAP); null if they
   * can't be had here; absent while asked. */
  modes?: SkyMode[] | null;
}

interface Cal {
  st: CalStation;
  khz: number;
  back: { hz: number; mode: Mode };
  tuned: number;
  rows?: CalRow[];
  /** The UTC span folded. */
  span?: [number, number];
}

const cal = signal<Cal | null>(null);
const calTick = signal(0);

function startCal(st: CalStation, khz: number): void {
  const s = settings.value;
  const back = cal.value?.back ?? { hz: s.hz, mode: s.mode };
  cal.value = { st, khz, back, tuned: Date.now() / 1000 };
  tuneAll(khz * 1000, "am");
}

function endCal(): void {
  const c = cal.value;
  cal.value = null;
  if (c) tuneAll(c.back.hz, c.back.mode);
}

/** The span to fold now: [start, end) UTC, or null while waiting. */
function calSpan(c: Cal, now: number): [number, number] | null {
  const w = calWindow(c.st, now);
  if (!w.on) return null;
  const start = Math.max(w.start, c.tuned) + CAL_SETTLE_S;
  const end = Math.min(start + CAL_S, w.end);
  return end - start >= CAL_MIN_S ? [start, end] : null;
}

/** Folds every receiver's marks once they hold the span. */
function calStep(): void {
  const c = cal.value;
  if (!c || c.rows) return;
  const span = calSpan(c, Date.now() / 1000);
  if (!span) return;
  const late = Date.now() / 1000 > span[1] + 3;
  // every receiver once the span is over (those without times too: a row
  // saying so), else wait for those with times to hold it
  const on = rxs.value.filter((r) => r.conf.on && (late || r.buf.end !== null));
  if (!on.length || (!late && on.some((r) => r.buf.end! < span[1]))) return;
  const rows = on.map((r): CalRow => {
    const at = posOf(r.conf);
    const model = at ? pathDelay(c.st, at) : null;
    const segs = r.buf.window(span[0], span[1]);
    const edge = segs.length && r.buf.centre !== null ? pulseEdge(segs, c.khz * 1000 - r.buf.centre!, c.st.marker, c.st.skip, (model ?? 0) + c.st.edge) : null;
    return { id: r.conf.id, name: r.conf.name || r.conf.addr || t("this receiver"), edge, model, offset: edge && at ? calOffset(c.st, edge, at) : null, timed: segs.length > 0, held: segs.reduce((a, g) => a + g.iq.length / 2 / g.rate, 0) };
  });
  cal.value = { ...c, rows, span };
  fillModes(cal.value);
}

function applyCal(rows: CalRow[]): void {
  const by = new Map(rows.filter((r) => r.offset !== null).map((r) => [r.id, Math.round(r.offset! * 1e6)]));
  save({ receivers: settings.value.receivers.map((c) => (by.has(c.id) ? { ...c, delayUs: by.get(c.id)! } : c)) });
}

/** The page's source of sky-wave modes (after the app's own): this
 * receiver's web888d, else a site's first https:// receiver's. */
function modesUrl(): string | null {
  if (!page.value.standalone) return apiUrl("api/propagation/modes");
  const r = rxs.value.find((x) => /^https:\/\//i.test(x.conf.addr.trim()));
  return r ? `${r.conf.addr.trim().replace(/\/+$/, "")}/api/propagation/modes` : null;
}

type ModesFn = (from: LatLon, to: LatLon, mhz: number, t: number) => Promise<SkyMode[][]>;
const skyCache = new Map<string, Promise<SkyMode[][] | null>>();

/** A path's modes for each UTC hour of `t`'s month, or null. */
function skyModes(from: LatLon, to: LatLon, mhz: number, t: number): Promise<SkyMode[][] | null> {
  const ll = (p: LatLon) => `${p[0].toFixed(3)},${p[1].toFixed(3)}`;
  const key = `${ll(from)}|${ll(to)}|${mhz}|${new Date(t * 1000).toISOString().slice(0, 7)}`;
  let p = skyCache.get(key);
  if (!p) {
    const app = (globalThis as { web888SkyModes?: ModesFn }).web888SkyModes;
    const url = modesUrl();
    const got: Promise<SkyMode[][]> = app
      ? app(from, to, mhz, t)
      : url
        ? fetch(`${url}?from=${ll(from)}&to=${ll(to)}&mhz=${mhz}&t=${Math.round(t)}`)
            .then((r) => (r.ok ? r.json() : Promise.reject(new Error(String(r.status)))))
            .then((j: { hours: SkyMode[][] }) => j.hours)
        : Promise.reject(new Error("no source"));
    p = got.catch(() => {
      skyCache.delete(key);
      return null;
    });
    skyCache.set(key, p);
  }
  return p;
}

/** Asks for each row's modes; fills them in as they come. */
function fillModes(c: Cal): void {
  const span = c.span!;
  const mid = (span[0] + span[1]) / 2;
  const sky = !c.st.ground && c.khz >= 2000 && c.khz <= 30000;
  const set = (id: string, modes: SkyMode[] | null) => {
    const cur = cal.value;
    if (cur?.rows && cur.span === span) cal.value = { ...cur, rows: cur.rows.map((r) => (r.id === id ? { ...r, modes } : r)) };
  };
  for (const r of c.rows!) {
    const conf = rxs.value.find((x) => x.conf.id === r.id)?.conf;
    const at = conf ? posOf(conf) : null;
    if (!sky || !at) set(r.id, null);
    else void skyModes(c.st.at, at, c.khz / 1000, mid).then((h) => set(r.id, h ? modesAt(h, mid) : null));
  }
}

function antennaLabel(a: Antenna): string {
  if (a === "") return t("unknown");
  if (a === "v") return t("vertical");
  return t("wire at {m} m", { m: a.slice(1) });
}

/** A calibration row's mode and its antenna's gain toward it. */
function ModeCells({ row, hz }: { row: CalRow; hz: number }) {
  if (row.modes === undefined)
    return (
      <>
        <td class="dim">…</td>
        <td />
      </>
    );
  if (row.modes === null)
    return (
      <>
        <td>–</td>
        <td />
      </>
    );
  const ant = rxs.value.find((x) => x.conf.id === row.id)?.conf.ant ?? "";
  const s = strongestMode(row.modes, ant, hz);
  if (!s)
    return (
      <>
        <td class="warn">{t("no sky-wave mode")}</td>
        <td />
      </>
    );
  const m = s.mode;
  const about = t("VOACAP: {d} ms, the layer at {h} km, loss {l} dB", { d: m.delay_ms.toFixed(3), h: Math.round(m.vheight_km), l: Math.round(m.loss_db) });
  return (
    <>
      <td title={s.next ? `${about}; ${t("also {mode} within 6 dB ({d} ms)", { mode: modeName(s.next), d: s.next.delay_ms.toFixed(3) })}` : about}>
        {modeName(m)}
        {s.next && <span class="dim"> / {modeName(s.next)}</span>}
      </td>
      <td title={s.gain === null ? t("Set the receiver's antenna in the receivers' table") : undefined}>{s.gain === null ? "?" : `${s.gain >= 0 ? "+" : ""}${s.gain.toFixed(1)} dB`}</td>
    </>
  );
}

const hhmm = (t: number) => new Date(t * 1000).toISOString().slice(11, 16);

/** The stations by their distance from the receivers (the first with a position), with it. */
function calChoices(): { st: CalStation; km: number | null }[] {
  const at = rxs.value.map((r) => posOf(r.conf)).find((p) => p) ?? null;
  return CAL_STATIONS.map((st) => ({ st, km: at ? distanceKm(at, st.at) : null })).sort((a, b) => (a.km ?? 0) - (b.km ?? 0));
}

function Calibrate() {
  const c = cal.value;
  const choices = calChoices();
  const sel = useSignal("");
  useEffect(() => {
    if (!c || c.rows) return;
    const k = window.setInterval(() => {
      calTick.value++;
      calStep();
    }, 1000);
    return () => clearInterval(k);
  }, [c]);
  void calTick.value;
  if (!c) {
    const key = sel.value || `${choices[0].st.id}:${choices[0].st.khz[choices[0].st.khz.length > 2 ? 1 : 0]}`;
    const [id, khz] = key.split(":");
    const st = CAL_STATIONS.find((x) => x.id === id)!;
    return (
      <div class="group">
        <button
          onClick={() => startCal(st, Number(khz))}
          title={t("A time station's second marks, received by every receiver at once, give each receiver's offset: RWM's carrier pulses (minutes 10-19 and 40-49), WWV's and WWVH's ticks, BPM's (sent 20 ms early), DCF77's and MSF's carrier drops (ground wave: by day; at night the sky wave moves them)")}
        >
          {t("Calibrate on")}
        </button>
        <select value={key} onChange={(e) => (sel.value = (e.target as HTMLSelectElement).value)}>
          {choices.map(({ st, km }) =>
            st.khz.map((k) => (
              <option key={`${st.id}:${k}`} value={`${st.id}:${k}`}>
                {st.name} {k} kHz{km !== null ? ` (${Math.round(km).toLocaleString()} km)` : ""}
              </option>
            )),
          )}
        </select>
      </div>
    );
  }
  const now = Date.now() / 1000;
  const span = calSpan(c, now);
  const st = c.st.name;
  let line: string;
  if (c.rows) line = t("{station}'s marks, {a}-{b} UTC:", { station: st, a: hhmm(c.span![0]), b: new Date(c.span![1] * 1000).toISOString().slice(11, 19) });
  else if (span) line = t("Collecting {station}'s marks: {s} of {n} s…", { station: st, s: Math.max(0, Math.min(span[1] - span[0], Math.floor(now - span[0]))).toFixed(0), n: (span[1] - span[0]).toFixed(0) });
  else {
    const w = calWindow(c.st, now);
    const next = w.on ? calWindow(c.st, w.end).start : w.start;
    line = t("Waiting for {station}'s second marks at {time} UTC (in {min} min)…", { station: st, time: hhmm(next), min: Math.max(1, Math.ceil((next - now) / 60)) });
  }
  return (
    <div class="tdoa-cal">
      <div class="group">
        <span>{line}</span>
        {c.rows && c.rows.some((r) => r.offset !== null) && <button onClick={() => applyCal(c.rows!)}>{t("Apply")}</button>}
        {c.rows && <button onClick={() => startCal(c.st, c.khz)}>{t("Again")}</button>}
        <button onClick={endCal}>{t("Back to {f} kHz", { f: formatKhz(c.back.hz, true) })}</button>
      </div>
      {c.rows && (
        <table class="small">
          <thead>
            <tr>
              <th>{t("Receiver")}</th>
              <th>{t("Edge")}</th>
              <th>{t("Model")}</th>
              <th title={t("The strongest sky-wave mode at the receiver's antenna (VOACAP, the hour's median ionosphere): hops, layer, elevation angle")}>{t("Path mode")}</th>
              <th title={t("The receiver's antenna toward that mode, over average ground (dB against free space)")}>{t("Antenna")}</th>
              <th>{t("Offset")}</th>
              <th>{t("Step")}</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {c.rows.map((r) => (
              <tr key={r.id}>
                <td>{r.name}</td>
                <td>{r.edge ? `${(r.edge.edge * 1e3).toFixed(3)} ms ±${(r.edge.spread * 1e6).toFixed(0)} µs` : "–"}</td>
                <td>{r.model !== null ? `${(r.model * 1e3).toFixed(3)} ms` : "–"}</td>
                <ModeCells row={r} hz={c.khz * 1000} />
                <td>{r.offset !== null ? `${(r.offset * 1e6).toFixed(0)} µs` : "–"}</td>
                <td>{r.edge ? `${r.edge.stepDb.toFixed(1)} dB` : ""}</td>
                <td class="warn">
                  {!r.timed
                    ? t("no timed IQ")
                    : !r.edge
                      ? r.held < 12
                        ? t("too little IQ ({s} s): the link dropped?", { s: r.held.toFixed(0) })
                        : t("no pulses found")
                      : r.model === null
                        ? t("no position")
                        : r.edge.stepDb < 3
                          ? t("weak")
                          : Math.abs(r.offset!) > 1e-3
                            ? t("far from the model: another path?")
                            : r.edge.spread > 100e-6
                              ? t("unsteady: try again")
                              : ""}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      <p class="dim small">
        {t(
          "Offset: how late a receiver's times run, from where the marks arrive against a sky-wave model (a 250 km layer, hops up to 3500 km); Apply sets it as each receiver's delay. Calibrate every receiver together: the layer's height moves every offset alike (by night and on short paths it is higher: 0.1-0.7 ms later), which TDoA doesn't see.",
        )}
      </p>
    </div>
  );
}

function Results() {
  const r = result.value;
  const s = settings.value;
  const age = useSignal(0);
  useEffect(() => {
    const k = window.setInterval(() => (age.value = r ? Math.round((Date.now() - r.t) / 1000) : 0), 1000);
    return () => clearInterval(k);
  }, [r]);
  return (
    <section class="tdoa-results">
      <div class="group">
        <label>
          {t("Window")}{" "}
          <select value={s.windowS} onChange={(e) => save({ windowS: Number((e.target as HTMLSelectElement).value) })}>
            {WINDOWS.map((w) => (
              <option key={w} value={w}>
                {w} s
              </option>
            ))}
          </select>
        </label>
        <label>
          {t("Band")}{" "}
          <select value={s.band} onChange={(e) => save({ band: (e.target as HTMLSelectElement).value as Band })}>
            {BANDS.map((b) => (
              <option key={b.id} value={b.id}>
                {b.label()}
              </option>
            ))}
          </select>
        </label>
        <label>
          {t("Map reach")}{" "}
          <select value={s.rangeKm} onChange={(e) => save({ rangeKm: Number((e.target as HTMLSelectElement).value) })}>
            {RANGES.map((k) => (
              <option key={k} value={k}>
                {k} km
              </option>
            ))}
          </select>
        </label>
        <label title={t("Lags searched beyond the receivers' distance: room for sky-wave paths")}>
          {t("Margin")}{" "}
          <select value={s.marginUs} onChange={(e) => save({ marginUs: Number((e.target as HTMLSelectElement).value) })}>
            {[200, 500, 1000, 2000, 5000].map((m) => (
              <option key={m} value={m}>
                {m} µs
              </option>
            ))}
          </select>
        </label>
        <label title={t("Whitened cross-spectrum (GCC-PHAT): sharper peaks for signals whose power sits in a few frequencies")}>
          <input type="checkbox" checked={s.phat} onChange={(e) => save({ phat: (e.target as HTMLInputElement).checked })} /> PHAT
        </label>
        <button onClick={() => (engineNote.value = analyse() ?? "")}>{t("Locate now")}</button>
      </div>
      <Calibrate />
      <p class="warn">{engineNote.value}</p>
      <MapView />
      {r && (
        <>
          <p class="dim">
            {t("{s} s of IQ from {n} receivers, computed in {ms} ms, {age} s ago.", { s: s.windowS, n: r.names.length, ms: r.ms.toFixed(0), age: age.value })}{" "}
            {notchCount.value > 0 && tn("{n} steady carrier left out.", "{n} steady carriers left out.", notchCount.value)}{" "}
            {(r.res.fixes ?? []).slice(0, 3).map((f, k) => (
              <span key={k}>
                {k ? "; " : ""}
                {t("best {lat}, {lon} (reaches {km} km)", { lat: f.lat.toFixed(2), lon: f.lon.toFixed(2), km: f.extent_km.toFixed(0) })}
              </span>
            ))}
          </p>
          <div class="tdoa-pairs">
            {(r.res.pairs ?? []).map((p) => (
              <PairPlot key={`${p.a}-${p.b}`} p={p} names={r.names} at={r.at} />
            ))}
          </div>
        </>
      )}
      <p class="dim small">
        {t(
          "The map assumes paths along the ground. HF sky-wave paths are longer by an amount set by the ionosphere, so a fix can be tens to hundreds of km off; two receivers give a curve, three a fix. A steady carrier has no timing in it; narrow signals (CW, RTTY) give wide or no peaks over short baselines.",
        )}
      </p>
    </section>
  );
}

function App() {
  const s = settings.value;
  return (
    <>
      <Header />
      <main class="tdoa">
        <Receivers />
        <div class="tdoa-left">
          {rxs.value
            .filter((r) => r.conf.on)
            .map((r) => (
              <Waterfall key={r.conf.id} r={r} />
            ))}
          <p class="dim small">
            {t("Dial {f} kHz. Click a waterfall to tune every receiver there.", { f: formatKhz(s.hz, true) })}{" "}
            {rxs.value.length > 1 && (() => {
              const ps = rxs.value.map((r) => posOf(r.conf));
              const a = ps[0];
              return a ? ps.slice(1).map((b, k) => (b ? `${rxs.value[k + 1].conf.name}: ${distanceKm(a, b).toFixed(0)} km. ` : "")) : null;
            })()}
          </p>
        </div>
        <div class="tdoa-right">
          <Results />
        </div>
      </main>
    </>
  );
}

/** On a web888 receiver: its features; null on a site of its own. */
async function probe(): Promise<string[] | null> {
  try {
    const r = await fetch(apiUrl("api/version"));
    if (!r.ok) return null;
    const v = (await r.json()) as { server?: string; features?: string[] };
    return v.server === "web888d" ? (v.features ?? []) : null;
  } catch {
    return null;
  }
}

async function main(): Promise<void> {
  await initI18n();
  const features = await probe();
  page.value = { standalone: features === null, https: location.protocol === "https:", native };
  let rs = settings.value.receivers;
  if (features) {
    try {
      const r = await fetch(apiUrl("api/info"));
      if (r.ok) ownLocator.value = ((await r.json()) as { locator?: string }).locator || null;
    } catch {
      // no locator: the position is typed
    }
    if (!rs.length) rs = [{ ...SELF, name: t("This receiver") }];
  } else {
    // a site of its own: no "this receiver"; its list the first time
    siteList.value = await siteReceivers();
    rs = rs.filter((c) => c.addr.trim() !== "");
    if (!rs.length && !localStorage.getItem(STORE)) rs = siteList.value;
  }
  const listen = rs.some((c) => c.id === settings.value.listen) ? settings.value.listen : (rs[0]?.id ?? "");
  settings.value = { ...settings.value, receivers: rs, listen };
  syncReceivers();
  render(<App />, document.getElementById("app")!);
  window.setInterval(() => {
    if (settings.value.live) {
      const why = analyse();
      if (why) engineNote.value = why;
    }
  }, 4000);
}

void main();
