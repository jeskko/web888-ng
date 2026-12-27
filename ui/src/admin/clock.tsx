// SPDX-License-Identifier: GPL-3.0-or-later
// The admin page's Clock tab (GET api/admin/clock, server/doc/api.md
// §8.5): the system clock as chrony keeps it, chrony's sources (the
// receiver's own LF among its NTP servers), what the receiver sends
// chrony, and the time-code stations it hears.

import { useState } from "preact/hooks";
import { t, tc, tn } from "../i18n.ts";
import { call, get } from "./api.ts";
import { ago, Health, usePoll } from "./util.tsx";

interface Tracking {
  ref_id?: string;
  ref_name?: string;
  stratum?: number;
  slow_s?: number;
  last_offset_s?: number;
  rms_offset_s?: number;
  freq_ppm?: number;
  residual_freq_ppm?: number;
  skew_ppm?: number;
  root_delay_s?: number;
  root_dispersion_s?: number;
  update_interval_s?: number;
  leap?: string;
}
interface ChronySource {
  mode?: string;
  state?: string;
  name?: string;
  stratum?: number;
  poll?: number;
  reach?: number;
  last_rx_s?: number;
  offset_s?: number;
  error_s?: number;
}
interface TcStation {
  t: number;
  station: string;
  /** WWV or WWVH, when the receiver could tell. */
  transmitter?: string | null;
  bin_khz: number;
  carrier_dbfs: number | null;
  snr_db_hz: number | null;
  ok: boolean;
  confirmed: boolean;
  late_ms: number | null;
  adc_ppm: number | null;
  floor_dbfs_hz: number | null;
  raw_ppm: number | null;
  sys_ppm: number | null;
  temp_c: number | null;
  offset_ms: number | null;
  sigma_ms: number | null;
  shed: boolean;
  cpu_pct: number | null;
  minutes: { ok: number; unconfirmed: number; failed: number };
}
interface SyncSource {
  offset: number | null;
  sigma: number | null;
  used: number;
  rejected: number;
}
interface GpsSat {
  system: string;
  prn: number;
  elevation: number | null;
  azimuth: number | null;
  snr: number | null;
  used: boolean;
}
interface GpsCheck {
  check: "position" | "height" | "speed" | "time" | "oscillator" | "signals" | "strengths";
  state: "off" | "waiting" | "ok" | "warn";
  value: number | null;
  limit: number | null;
  since: number | null;
  warnings: number;
}
interface GpsWatch {
  checks: GpsCheck[];
  static_location: boolean;
  place: { lat: number; lon: number; alt_m: number | null; spread_m: number; entered: boolean } | null;
  learning: number | null;
}
interface Gps {
  enabled: boolean;
  locator_used: boolean;
  device: string;
  open: boolean;
  last_error: string | null;
  sentences: number;
  bad: number;
  last_sentence: number | null;
  antenna: string | null;
  texts: string[];
  baud?: number | null;
  baud_set?: boolean;
  fix: {
    valid: boolean;
    mode: number;
    quality: number;
    used: number;
    hdop: number | null;
    lat: number | null;
    lon: number | null;
    alt_m: number | null;
    locator: string | null;
    last: number | null;
    utc: number | null;
    report_offset_s: number | null;
  };
  satellites: GpsSat[];
  pps: {
    device: string;
    open: boolean;
    last_error: string | null;
    edges: number;
    last_edge: number | null;
    offset_s: number | null;
    steady: number;
    unpaired: number;
    breaks: number;
    sent: number;
    send_errors: number;
    chrony_noselect?: boolean;
  };
  watch?: GpsWatch;
}
interface Clock {
  now: number;
  chrony: { available: boolean; tracking?: Tracking | null; sources?: ChronySource[] };
  kernel: { synced: boolean; esterror_s: number; maxerror_s: number; freq_ppm: number } | null;
  timebase: { source: string; uncertainty_s: number; adc_ppm: number | null } | null;
  timesync: {
    sources: Record<string, SyncSource>;
    offset: number | null;
    sigma: number | null;
    n: number;
    sent: number;
    send_errors: number;
    rejected: number;
    pooled?: number;
    dropped?: number;
    last_pool?: number;
  } | null;
  timecode: { stations: TcStation[] } | null;
  gps?: Gps | null;
  pps?: {
    periods: number;
    rejected: number;
    last_period: number | null;
    adc_ppm: number;
    /** What set adc_ppm: "nominal", "pps" or "timecode". */
    adc_source?: string;
  };
  ext_clk?: ExtClk | null;
  ntp_server?: {
    enabled: boolean;
    status: { enabled: boolean; applied: boolean; error: string | null; at: number; networks: string[] } | null;
    requests: number | null;
    dropped: number | null;
  };
}

/** The EXT CLK connector (`[ext_clk]`). */
interface ExtClk {
  reference: "board" | "ext";
  ref_fallback: boolean;
  out_hz: number | null;
  drive_ma: number | null;
  correction_ppb: number;
  corrected_by: "gps" | "held" | "none";
  /** The board oscillator's error (ppb, + fast), from the PPS. */
  oscillator_ppb?: number | null;
  /** The ADC clock's PLL trim (`[gps] discipline_adc`); null: not trimmed, `adc_note` says why. */
  adc_trim_ppb?: number | null;
  adc_residual_ppb?: number | null;
  adc_disciplined_by?: "gps" | "held" | "none";
  adc_note?: string | null;
  restart: boolean;
  error: string | null;
}

/** Seconds as µs or ms, signed when `sign`. */
function secs(s: number | null | undefined, sign = false): string {
  if (s === null || s === undefined || !Number.isFinite(s)) return "–";
  const a = Math.abs(s);
  const p = sign && s > 0 ? "+" : "";
  if (a < 1e-5) return `${p}${(s * 1e6).toFixed(1)} µs`;
  if (a < 1e-3) return `${p}${(s * 1e6).toFixed(0)} µs`;
  if (a < 1) return `${p}${(s * 1e3).toFixed(a < 0.01 ? 2 : 1)} ms`;
  return `${p}${s.toFixed(3)} s`;
}

function stateText(s: string | undefined): string {
  switch (s) {
    // i18n: chrony's states of a time source; selected = the one the clock follows; combined = averaged in with it; falseticker = disagrees with the others
    case "*":
      return t("selected");
    case "+":
      return t("combined");
    case "-":
      return t("not combined");
    case "?":
      return t("unusable");
    case "x":
      return t("a falseticker");
    case "~":
      return t("too variable");
    default:
      return s ?? "–";
  }
}

/** The last 8 polls, oldest first: ■ answered, □ not. */
function reach(r: number | undefined): string {
  if (r === undefined) return "–";
  let s = "";
  for (let k = 7; k >= 0; k--) s += (r >> k) & 1 ? "■" : "□";
  return s;
}

function SystemCard({ c }: { c: Clock }) {
  const tr = c.chrony.tracking;
  const k = c.kernel;
  return (
    <section class="card">
      <h3>{t("System clock")}</h3>
      {!c.chrony.available && <p class="warn">{t("chrony doesn't answer (chronyc): the kernel's view only.")}</p>}
      <dl>
        <dt>{t("Synchronised")}</dt>
        <dd class={k && !k.synced ? "warn" : ""}>{k ? (k.synced ? t("yes") : t("no")) : "–"}</dd>
        {tr && (
          <>
            {/* i18n: the reference = the time source the clock follows now; LF = this receiver's own time-code stations */}
            <dt>{t("Reference")}</dt>
            <dd>
              {tr.ref_name === "LF" || tr.ref_id === "4C460000"
                ? t("LF: this receiver's time-code stations")
                : tr.ref_name === "GPS" || tr.ref_id === "47505300"
                  ? t("GPS: this receiver's GPS and its PPS")
                  : tr.ref_name}
              {tr.stratum !== undefined && <span class="dim"> {t("stratum {n}", { n: tr.stratum })}</span>}
            </dd>
            {/* i18n: how far the system clock is from the reference now, and which way */}
            <dt>{t("Offset")}</dt>
            <dd>
              {tr.slow_s === undefined
                ? "–"
                : tr.slow_s >= 0
                  ? t("{s} slow", { s: secs(tr.slow_s) })
                  : t("{s} fast", { s: secs(-tr.slow_s) })}
              <span class="dim"> {t("(RMS {s})", { s: secs(tr.rms_offset_s) })}</span>
            </dd>
            {/* i18n: the crystal's rate error that chrony corrects; skew = its uncertainty */}
            <dt>{t("Frequency")}</dt>
            <dd>
              {tr.freq_ppm === undefined
                ? "–"
                : tr.freq_ppm < 0
                  ? t("{ppm} ppm slow", { ppm: (-tr.freq_ppm).toFixed(3) })
                  : t("{ppm} ppm fast", { ppm: tr.freq_ppm.toFixed(3) })}
              <span class="dim"> ±{tr.skew_ppm?.toFixed(3)} ppm</span>
            </dd>
            {/* i18n: the largest error the clock may have against true time: half the path's delay plus the dispersion */}
            <dt>{t("Error bound")}</dt>
            <dd>{secs((tr.root_delay_s ?? 0) / 2 + (tr.root_dispersion_s ?? 0))}</dd>
            <dt>{t("Updated every")}</dt>
            <dd>{tr.update_interval_s !== undefined ? `${tr.update_interval_s.toFixed(0)} s` : "–"}</dd>
            {/* i18n: leap second status: Normal, Insert second, Delete second, Not synchronised */}
            {tr.leap && tr.leap !== "Normal" && (
              <>
                <dt>{t("Leap status")}</dt>
                <dd>{tr.leap}</dd>
              </>
            )}
          </>
        )}
        {k && !tr && (
          <>
            <dt>{t("Estimated error")}</dt>
            <dd>{secs(k.esterror_s)}</dd>
            <dt>{t("Frequency")}</dt>
            <dd>{t("{ppm} ppm correction", { ppm: k.freq_ppm.toFixed(3) })}</dd>
          </>
        )}
      </dl>
    </section>
  );
}

function SourcesCard({ c }: { c: Clock }) {
  const src = c.chrony.sources ?? [];
  return (
    <section class="card span2">
      {/* i18n: chrony = the program that keeps the system clock; its sources = NTP servers and reference clocks */}
      <h3>{t("chrony's sources")}</h3>
      {src.length === 0 ? (
        <p class="dim">{t("None.")}</p>
      ) : (
        <table>
          <thead>
            <tr>
              <th>{t("source")}</th>
              <th>{t("state")}</th>
              {/* i18n: reach = which of the last 8 polls got an answer */}
              <th title={t("The last 8 polls, oldest first: ■ answered, □ not")}>{t("reach")}</th>
              <th class="r">{t("last")}</th>
              {/* i18n: the system clock against the source at its last sample (+: the clock is ahead), ± its error bound */}
              <th class="r" title={t("The system clock against the source at its last sample (+: the clock is ahead), ± its error bound")}>
                {t("offset")}
              </th>
            </tr>
          </thead>
          <tbody>
            {src.map((s, k) => (
              <tr key={k} class={s.state === "*" || s.state === "+" ? "" : "dim"}>
                <td>
                  {s.mode === "#" ? (s.name === "LF" ? t("LF (time-code stations)") : s.name === "GPS" ? t("GPS (PPS)") : s.name) : s.name}
                  {s.stratum !== undefined && s.mode !== "#" && <span class="dim"> ({s.stratum})</span>}
                </td>
                <td class={s.state === "x" || s.state === "~" ? "warn" : ""}>{stateText(s.state)}</td>
                <td style="font-family: monospace">{reach(s.reach)}</td>
                <td class="r">{s.last_rx_s !== undefined && s.last_rx_s < 4e9 ? `${s.last_rx_s.toFixed(0)} s` : "–"}</td>
                <td class="r">
                  {secs(s.offset_s, true)} <span class="dim">±{secs(s.error_s)}</span>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </section>
  );
}

function SyncCard({ c }: { c: Clock }) {
  const s = c.timesync;
  if (!s) return null;
  const names = Object.keys(s.sources);
  return (
    <section class="card">
      {/* i18n: what this receiver sends to chrony each minute: its time sources combined */}
      <h3>{t("To chrony")}</h3>
      <dl>
        {/* i18n: the combined sample: the system clock's offset (true time minus the clock's) ± its standard error */}
        <dt>{t("Last sample")}</dt>
        <dd>
          {s.offset === null ? "–" : `${secs(s.offset, true)} ± ${secs(s.sigma)}`}{" "}
          {s.offset !== null && <span class="dim">{tn("from {n} source", "from {n} sources", s.n)}</span>}
        </dd>
        <dt>{t("Samples")}</dt>
        <dd class={s.send_errors > 0 && s.sent === 0 ? "warn" : ""}>
          {t("{sent} sent, {failed} failed (no chrony), {none} minutes with none usable", {
            sent: s.sent,
            failed: s.send_errors,
            none: s.rejected,
          })}
        </dd>
        {/* i18n: minutes whose sources were too unsure alone are averaged together before a sample goes to chrony */}
        <dt>{t("Pooling")}</dt>
        <dd>
          {(s.pooled ?? 0) > 0
            ? tn("{n} unsure minute waiting", "{n} unsure minutes waiting", s.pooled ?? 0)
            : (s.last_pool ?? 0) > 1
              ? tn("last sample from {n} minute", "last sample from {n} minutes", s.last_pool ?? 0)
              : t("none")}
          {(s.dropped ?? 0) > 0 && <span class="dim"> {tn("{n} pool dropped as too unsure", "{n} pools dropped as too unsure", s.dropped ?? 0)}</span>}
        </dd>
      </dl>
      {names.length > 0 && (
        <table>
          <thead>
            <tr>
              <th>{t("source")}</th>
              <th class="r">{t("offset")}</th>
              {/* i18n: minutes the source was in the combined sample / left out of it */}
              <th class="r">{t("used")}</th>
              <th class="r">{t("left out")}</th>
            </tr>
          </thead>
          <tbody>
            {names.map((n) => {
              const v = s.sources[n];
              return (
                <tr key={n}>
                  <td>{n}</td>
                  <td class="r">
                    {secs(v.offset, true)} <span class="dim">±{secs(v.sigma)}</span>
                  </td>
                  <td class="r">{v.used}</td>
                  <td class="r">{v.rejected}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
    </section>
  );
}

function StationsCard({ c }: { c: Clock }) {
  const st = c.timecode?.stations ?? [];
  if (!c.timecode) {
    return (
      <section class="card">
        <h3>{t("Time-code stations")}</h3>
        <p class="dim">{t("Not watched: they are off, or the receiver has no channelizer.")} <a href="#/admin/config/timecode">{t("Set it up")}</a></p>
      </section>
    );
  }
  const first = st[0];
  const bins = [...new Map(st.map((s) => [s.bin_khz, s])).values()];
  const adc = st.filter((s) => s.adc_ppm !== null).map((s) => s.adc_ppm!);
  adc.sort((a, b) => a - b);
  return (
    <section class="card">
      {/* i18n: LF time-code stations (DCF77, MSF, RBU, DCF39 ...) decoded on the receiver */}
      <h3>{t("Time-code stations")}</h3>
      {first && <p class="dim">{t("Minute {when} UTC ({ago} ago).", { when: new Date(first.t * 1000).toISOString().slice(11, 16), ago: ago(first.t + 60) })}</p>}
      <table>
        <thead>
          <tr>
            <th>{t("station")}</th>
            {/* i18n: SNR = signal-to-noise ratio of the carrier in 1 Hz */}
            <th class="r">{t("SNR")}</th>
            {/* i18n: minutes confirmed / decoded but not confirmed / not decoded since the start */}
            <th class="r" title={t("Minutes confirmed / decoded but unconfirmed / not decoded")}>
              {t("minutes")}
            </th>
            {/* i18n: late = how late the station's time arrives by the system clock (ms); for EFR, after its 10 s mark */}
            <th class="r">{t("late")}</th>
            {/* i18n: the system clock's error by this station (true minus system time), ± its scatter */}
            <th class="r" title={t("The system clock's error by this station (true minus system time, ms), ± the scatter of its last minutes")}>
              {t("clock offset")}
            </th>
          </tr>
        </thead>
        <tbody>
          {st.map((s) => (
            <tr key={s.station} class={s.shed ? "dim" : ""}>
              <td>
                {s.transmitter ? s.station.replace("WWV/WWVH", s.transmitter) : s.station} <span class="dim">{s.bin_khz.toFixed(0)}</span>
                {s.shed && <span class="warn"> {t("(shed)")}</span>}
              </td>
              <td class="r">{s.snr_db_hz === null ? "–" : `${s.snr_db_hz.toFixed(0)} dB`}</td>
              <td class="r">
                {s.minutes.ok}/{s.minutes.unconfirmed}/{s.minutes.failed}
              </td>
              <td class={`r ${s.confirmed ? "" : "dim"}`}>{s.late_ms === null ? "–" : `${s.late_ms.toFixed(2)} ms`}</td>
              <td class="r">
                {s.offset_ms === null ? "–" : `${s.offset_ms > 0 ? "+" : ""}${s.offset_ms.toFixed(2)} ms`}{" "}
                {s.sigma_ms !== null && <span class="dim">±{s.sigma_ms.toFixed(2)}</span>}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      <details>
        <summary>{t("Details")}</summary>
        <dl>
          {/* i18n: the noise floor of each frequency bin the stations are watched in */}
          <dt>{t("Noise floor")}</dt>
          <dd>{bins.map((b) => `${b.bin_khz.toFixed(0)} kHz: ${b.floor_dbfs_hz?.toFixed(1) ?? "–"} dBFS/Hz`).join(", ")}</dd>
          {/* i18n: the ADC's sample clock error, measured on the stations' carriers (atomic clocks) */}
          <dt>{t("ADC clock")}</dt>
          <dd>{adc.length ? t("{ppm} ppm (carriers)", { ppm: (adc[Math.floor(adc.length / 2)] > 0 ? "+" : "") + adc[Math.floor(adc.length / 2)].toFixed(3) }) : "–"}</dd>
          {/* i18n: the CPU's crystal as it runs (without NTP's correction) against the ADC clock */}
          <dt>{t("CPU crystal")}</dt>
          <dd>
            {first?.raw_ppm == null ? "–" : t("{ppm} ppm against the ADC clock", { ppm: first.raw_ppm.toFixed(3) })}
            {first?.temp_c != null && <span class="dim"> {first.temp_c.toFixed(1)} °C</span>}
          </dd>
          <dt>{t("Monitor CPU")}</dt>
          <dd>{first?.cpu_pct == null ? "–" : t("{pct} % of a core", { pct: first.cpu_pct.toFixed(1) })}</dd>
        </dl>
      </details>
    </section>
  );
}

/** The board's GPS receiver (`[gps]`) and the PPS: the kernel's edges
 * to chrony, the FPGA's periods to the ADC clock. */
function GpsCard({ c }: { c: Clock }) {
  const g = c.gps;
  const p = c.pps;
  if (!g && !p) return null;
  const f = g?.fix;
  const tracked = (g?.satellites ?? []).filter((s) => s.snr !== null);
  // i18n: the GPS fix: none, 2D (no height), 3D
  const fixText = !f?.valid ? tc("GPS fix", "none") : f.mode >= 3 ? t("3D") : t("2D");
  return (
    <section class="card">
      {/* i18n: the GPS receiver on the board, and its pulse per second (PPS) */}
      <h3>{t("GPS")}</h3>
      {g && !g.enabled && <p class="dim">{t("Off.")} <a href="#/admin/config/gps">{t("Set it up")}</a></p>}
      {g && g.enabled && (!g.open || g.last_error) && (
        <p class="warn">
          {g.device}: {g.last_error ?? t("not open")}
        </p>
      )}
      {g && g.enabled && (
        <dl>
          {/* i18n: the GPS antenna as the receiver reports it: OK, OPEN (not connected), SHORT */}
          <dt>{t("Antenna")}</dt>
          <dd class={g.antenna && g.antenna !== "OK" ? "warn" : ""}>
            {g.antenna === null ? "–" : g.antenna === "OPEN" ? t("open (not connected)") : g.antenna === "SHORT" ? t("short circuit") : g.antenna === "OK" ? t("OK") : g.antenna}
          </dd>
          <dt>{t("Fix")}</dt>
          <dd class={f?.valid ? "" : "warn"}>
            {fixText}
            {f?.valid && (
              <span class="dim">
                {" "}
                {tn("{n} satellite used", "{n} satellites used", f.used)}
                {f.hdop !== null && `, HDOP ${f.hdop.toFixed(1)}`}
                {f.last !== null && `, ${t("{ago} ago", { ago: ago(f.last) })}`}
              </span>
            )}
          </dd>
          {f?.valid && f.lat !== null && f.lon !== null && (
            <>
              {/* i18n: where the GPS says the receiver is */}
              <dt>{t("Position")}</dt>
              <dd>
                {f.lat.toFixed(5)}, {f.lon.toFixed(5)}
                {f.alt_m !== null && ` ${f.alt_m.toFixed(0)} m`} {f.locator && <span class="dim">{f.locator}</span>}
                {g.locator_used && <span class="dim"> {t("(the station's locator)")}</span>}
              </dd>
            </>
          )}
          {/* i18n: satellites in view whose signal the receiver tracks, per system (GPS, GLONASS, BeiDou, Galileo) */}
          <dt>{t("Satellites")}</dt>
          <dd>
            {tracked.length === 0
              ? t("none tracked")
              : satSystems(g.satellites).map(([sys, v], i) => (
                  <span key={sys}>
                    {i > 0 && <br />}
                    {/* i18n: per satellite system (GPS, GLONASS...): satellites the fix uses, those heard (a signal), those in view (above the horizon) */}
                    {sys} {t("{used} used, {heard} heard, {view} in view", { used: v.filter((s) => s.used).length, heard: v.filter((s) => s.snr !== null).length, view: v.length })}
                  </span>
                ))}
          </dd>
          {g.pps.device && (
            <>
              {/* i18n: the PPS edges the kernel timestamps, paired with the GPS receiver's reports */}
              <dt>{t("PPS edges")}</dt>
              <dd class={g.pps.open ? "" : "warn"}>
                {g.pps.open
                  ? t("{n} seen, {steady} s steady", { n: g.pps.edges, steady: g.pps.steady })
                  : `${g.pps.device} (${g.pps.last_error ?? t("not open")})`}
                {(g.pps.unpaired > 0 || g.pps.breaks > 0) && (
                  <span class="dim"> {t("{u} reports without an edge, {b} out of step", { u: g.pps.unpaired, b: g.pps.breaks })}</span>
                )}
              </dd>
              {/* i18n: the system clock's error at the last PPS edge, as sent to chrony (true time minus the clock's) */}
              <dt>{t("To chrony")}</dt>
              <dd class={g.pps.send_errors > 0 && g.pps.sent === 0 ? "warn" : ""}>
                {g.pps.offset_s === null ? "–" : secs(g.pps.offset_s, true)}{" "}
                <span class="dim">{t("{sent} sent, {failed} failed", { sent: g.pps.sent, failed: g.pps.send_errors })}</span>
                {g.pps.chrony_noselect && (
                  // i18n: the GPS went silent, so web888d told chrony not to choose it until it is steady again
                  <div class="warn">{t("Out of chrony's choice until steady again")}</div>
                )}
              </dd>
            </>
          )}
        </dl>
      )}
      {p && (
        <dl>
          {/* i18n: the FPGA's count of ADC clock cycles between PPS edges: the ADC clock's error */}
          <dt>{t("ADC clock (PPS)")}</dt>
          <dd>
            {p.periods === 0 && p.adc_source !== "timecode"
              ? t("no pulses")
              : `${p.adc_ppm >= 0 ? "+" : ""}${p.adc_ppm.toFixed(3)} ppm`}
            {/* i18n: the ADC clock is corrected by the LF time-code stations' carriers (no GPS PPS) */}
            {p.adc_source === "timecode" && <span class="dim"> {t("by the time-code stations")}</span>}
            {p.periods > 0 && (
              <span class="dim"> {t("{n} periods, {r} rejected, last {c}", { n: p.periods, r: p.rejected, c: p.last_period ?? "–" })}</span>
            )}
          </dd>
          {c.ext_clk && <AdcTrim x={c.ext_clk} />}
        </dl>
      )}
      {g && g.enabled && (
        <details>
          <summary>{t("Details")}</summary>
          <dl>
            {/* i18n: the serial port the GPS receiver talks on */}
            <dt>{t("Receiver")}</dt>
            <dd class={g.open && !g.last_error ? "" : "warn"}>
              {g.device} {g.open ? (g.last_error ? `(${g.last_error})` : "") : `(${g.last_error ?? t("not open")})`}
              {g.last_sentence !== null && <span class="dim"> {t("{n} sentences, last {ago} ago", { n: g.sentences, ago: ago(g.last_sentence) })}</span>}
              {g.bad > 0 && <span class="dim">{", "}{tn("{n} unreadable", "{n} unreadable", g.bad)}</span>}
            </dd>
            {g.baud != null && (
              <>
                {/* i18n: the serial line's speed to the GPS receiver */}
                <dt>{t("Speed")}</dt>
                <dd>
                  {g.baud} baud
                  {/* i18n: web888d told the receiver to use this speed when it started (it was at its default, 9600) */}
                  {g.baud_set && <span class="dim"> {t("(set from 9600 at start)")}</span>}
                </dd>
              </>
            )}
            {f?.valid && f.report_offset_s !== null && (
              <>
                {/* i18n: how long after the pulse (PPS) the receiver's report of that second began */}
                <dt>{t("Report")}</dt>
                <dd>
                  {t("{ms} ms after the pulse", { ms: Math.round(-f.report_offset_s * 1000) })}
                </dd>
              </>
            )}
            {g.texts.length > 0 && (
              <>
                {/* i18n: the GPS receiver's own text messages (firmware, model) */}
                <dt>{t("Says")}</dt>
                <dd>{g.texts.join(" · ")}</dd>
              </>
            )}
          </dl>
        </details>
      )}
    </section>
  );
}

/** What a failed check means, in a sentence. */
function checkWarning(k: GpsCheck): string {
  const v = k.value ?? 0;
  switch (k.check) {
    case "position":
      return t("GPS puts the antenna {m} m from its place.", { m: v.toFixed(0) });
    case "height":
      return v >= 0 ? t("GPS puts the antenna {m} m too high.", { m: v.toFixed(0) }) : t("GPS puts the antenna {m} m too low.", { m: (-v).toFixed(0) });
    case "speed":
      return t("GPS says the antenna is moving.");
    case "time":
      return t("GPS time is {d} from the other clocks.", { d: secs(Math.abs(v)) });
    case "oscillator":
      return t("The GPS pulses drift against the board's oscillator.");
    case "signals":
      return t("The GPS signals are {db} dB weaker than usual: jamming, or the antenna.", { db: v.toFixed(0) });
    case "strengths":
      return t("All GPS satellites are equally strong: they may come from one transmitter.");
  }
}

function checkName(k: GpsCheck): string {
  switch (k.check) {
    case "position":
      return t("Position");
    case "height":
      return t("Height");
    case "speed":
      return t("Movement");
    case "time":
      return t("Time");
    case "oscillator":
      return t("Pulse rate");
    case "signals":
      return t("Signal level");
    case "strengths":
      return t("Signal spread");
  }
}

/** A check's figure, and what it is compared to. */
function checkFigure(k: GpsCheck): [string, string] {
  const v = k.value;
  const l = k.limit ?? 0;
  if (v === null) return ["–", ""];
  const signed = (d: number) => `${v > 0 ? "+" : ""}${v.toFixed(d)}`;
  // i18n: a check's limit: the figure before it must stay under {limit}
  const max = (s: string) => t("limit {limit}", { limit: s });
  switch (k.check) {
    case "position":
      return [`${v.toFixed(1)} m`, max(`${l.toFixed(0)} m`)];
    case "height":
      return [`${signed(1)} m`, max(`${l.toFixed(0)} m`)];
    case "speed":
      return [`${v.toFixed(1)} m/s`, max(`${l.toFixed(0)} m/s`)];
    case "time":
      return [secs(v, true), max(secs(l))];
    case "oscillator":
      return [`${signed(1)} ppb`, max(`${l.toFixed(0)} ppb`)];
    case "signals":
      return [`${v > 0 ? "−" : "+"}${Math.abs(v).toFixed(1)} dB`, max(`−${l.toFixed(0)} dB`)];
    case "strengths":
      // i18n: a check's limit: the figure before it must stay over {limit}
      return [`${v.toFixed(1)} dB`, t("at least {limit}", { limit: `${l.toFixed(0)} dB` })];
  }
}

/** Is the GPS believable (`web888_gps::watch`): each check, and the
 * antenna's place it is held to (`[gps] static_location`). */
function GpsChecksCard({ c, reload }: { c: Clock; reload: () => void }) {
  const [err, setErr] = useState<string | null>(null);
  const w = c.gps?.enabled ? c.gps.watch : null;
  if (!w || w.checks.length === 0) return null;
  const again = async () => {
    if (!confirm(t("Forget the antenna's place and learn it again? It takes a day. A false position can't be noticed during the first hour."))) return;
    setErr(null);
    try {
      await call("POST", "api/admin/gps/learn", {});
      reload();
    } catch (e) {
      setErr((e as Error).message);
    }
  };
  const on = w.checks.filter((k) => k.state !== "off");
  return (
    <section class="card">
      {/* i18n: checks whether what the GPS receiver says is believable (jamming, false signals, faults) */}
      <h3>{t("GPS checks")}</h3>
      <dl>
        {on.map((k) => {
          const [v, l] = checkFigure(k);
          return [
            <dt key={k.check}>{checkName(k)}</dt>,
            <dd key={`${k.check}-v`} class={k.state === "warn" ? "warn" : ""}>
              {k.state === "waiting" ? <span class="dim">{t("waiting")}</span> : v} {k.state !== "waiting" && <span class="dim">{l}</span>}
              {/* i18n: how long a warning has lasted: "for 5 min" */}
              {k.state === "warn" && k.since !== null && <div>{t("for {time}", { time: ago(k.since) })}</div>}
              {k.state !== "warn" && k.warnings > 0 && <span class="dim">{", "}{tn("{n} warning", "{n} warnings", k.warnings)}</span>}
            </dd>,
          ];
        })}
        {w.static_location && (
          <>
            {/* i18n: where the GPS antenna is, as learned or given: fixes are compared to it */}
            <dt>{t("Antenna's place")}</dt>
            <dd>
              {w.place ? `${w.place.lat.toFixed(5)}, ${w.place.lon.toFixed(5)}` : "–"}
              {w.place && w.place.alt_m !== null && ` ${w.place.alt_m.toFixed(0)} m`}{" "}
              <span class="dim">
                {w.learning !== null ? t("learning, {pct} %", { pct: Math.floor(w.learning * 100) }) : w.place?.entered ? t("(given)") : t("(learned)")}
              </span>
              {!w.place?.entered && (
                <div>
                  <button onClick={() => void again()}>{t("Learn again")}</button>
                </div>
              )}
            </dd>
          </>
        )}
      </dl>
      {err && <p class="warn">{err}</p>}
      {!w.static_location && (
        <p class="dim">
          {t("Does the antenna stay in one place? Then a false position can be noticed too.")} <a href="#/admin/config/gps">{t("Set it up")}</a>
        </p>
      )}
    </section>
  );
}

/** The ADC clock locked to GPS by trimming the clock chip's PLL
 * (`[gps] discipline_adc`). */
function AdcTrim({ x }: { x: ExtClk }) {
  const ppb = (v: number) => `${v >= 0 ? "+" : "−"}${Math.abs(v).toFixed(1)}`;
  const trim = x.adc_trim_ppb;
  const res = x.adc_residual_ppb;
  return (
    <>
      {/* i18n: the ADC clock itself kept on frequency by trimming the clock chip's PLL against GPS */}
      <dt>{t("ADC clock trim")}</dt>
      <dd>
        {trim === null || trim === undefined
          ? // i18n: {why}: the reason, e.g. "the reference on EXT CLK"
            x.adc_note
            ? t("none: {why}", { why: x.adc_note })
            : "–"
          : x.adc_disciplined_by === "none"
            ? trim === 0
              ? t("off")
              : t("{ppb} ppb, not updated", { ppb: ppb(trim) })
            : // i18n: the board oscillator's error (ppb) taken out of the ADC clock
              `${t("{ppb} ppb taken out", { ppb: ppb(trim) })} ` +
              (x.adc_disciplined_by === "gps" ? t("(GPS)") : t("(held: no GPS now)"))}
        {res !== null && res !== undefined && Math.abs(res) >= 0.05 && (
          // i18n: what the ADC clock is still off by: the clock chip's PLL can't step finer there
          <span class="dim"> {t("{ppb} ppb left (the PLL's finest step)", { ppb: ppb(res) })}</span>
        )}
      </dd>
    </>
  );
}

/** The satellites in view by system, the systems in a fixed order. */
function satSystems(sats: GpsSat[]): [string, GpsSat[]][] {
  const m = new Map<string, GpsSat[]>();
  for (const s of sats) m.set(s.system, [...(m.get(s.system) ?? []), s]);
  const order = (s: string) => {
    const i = ["GPS", "GLONASS", "Galileo", "BeiDou", "QZSS"].indexOf(s);
    return i < 0 ? 99 : i;
  };
  return [...m.entries()].sort((a, b) => order(a[0]) - order(b[0]) || a[0].localeCompare(b[0]));
}

const SAT_COLOR: Record<string, string> = {
  GPS: "#5aa0ff",
  GLONASS: "#ef6f6c",
  Galileo: "#7bc96f",
  BeiDou: "#f2c14e",
  QZSS: "#c38bf0",
};
const satColor = (sys: string) => SAT_COLOR[sys] ?? "#9aa5b8";

/** Where the satellites are: north up, the horizon the outer ring, 30°
 * and 60° elevation inside; filled when the fix uses one, a ring when
 * only heard, faint when in view but not heard. */
function SkyPlot({ sats }: { sats: GpsSat[] }) {
  const R = 100;
  const C = R + 14;
  const at = (s: GpsSat) => {
    const r = (R * (90 - (s.elevation ?? 0))) / 90;
    const a = ((s.azimuth ?? 0) * Math.PI) / 180;
    return [C + r * Math.sin(a), C - r * Math.cos(a)];
  };
  const placed = sats.filter((s) => s.elevation !== null && s.azimuth !== null);
  return (
    // i18n: a sky plot: where the GPS satellites are in the sky
    <svg class="skyplot" viewBox={`0 0 ${2 * C} ${2 * C}`} role="img" aria-label={t("Satellites in the sky")}>
      {[90, 60, 30].map((e) => (
        <circle key={e} cx={C} cy={C} r={(R * (90 - e)) / 90 || 1} class="ring" />
      ))}
      <line x1={C} y1={C - R} x2={C} y2={C + R} class="ring" />
      <line x1={C - R} y1={C} x2={C + R} y2={C} class="ring" />
      {/* i18n: compass point north, on the sky plot */}
      <text x={C} y={10} class="lbl">{tc("compass", "N")}</text>
      {[30, 60].map((e) => (
        <text key={e} x={C + 3} y={C - (R * (90 - e)) / 90 + 11} class="lbl el">{`${e}°`}</text>
      ))}
      {placed.map((s) => {
        const [x, y] = at(s);
        const col = satColor(s.system);
        const heard = s.snr !== null;
        return (
          <g key={`${s.system}${s.prn}`} opacity={heard ? 1 : 0.35}>
            <title>{`${s.system} ${s.prn}: ${s.elevation}°, ${s.azimuth}°${heard ? `, ${s.snr} dB-Hz` : ""}`}</title>
            <circle cx={x} cy={y} r={5} fill={s.used ? col : "none"} stroke={col} stroke-width={1.5} />
            <text x={x + 7} y={y + 4} class="prn">{s.prn}</text>
          </g>
        );
      })}
    </svg>
  );
}

/** The satellites in view: a sky plot and a table. */
function SatellitesCard({ c }: { c: Clock }) {
  const g = c.gps;
  if (!g || !g.enabled || g.satellites.length === 0) return null;
  const systems = satSystems(g.satellites).map(
    ([sys, v]) => [sys, [...v].sort((a, b) => Number(b.used) - Number(a.used) || (b.snr ?? -1) - (a.snr ?? -1) || a.prn - b.prn)] as const,
  );
  return (
    <section class="card">
      <h3 class="head">
        {t("Satellites")}
        <span class="meta">{tn("{n} in the fix", "{n} in the fix", g.satellites.filter((x) => x.used).length)}</span>
      </h3>
      <div class="sats">
        <SkyPlot sats={g.satellites} />
        {/* one table a system, side by side where they fit */}
        {systems.map(([sys, rows]) => (
          <table key={sys}>
            <thead>
              <tr>
                <th>
                  <span class="dot" style={{ background: satColor(sys) }} /> {sys}
                </th>
                {/* i18n: a satellite's elevation, degrees above the horizon (a short column head) */}
                <th class="r" title={t("Elevation")}>
                  {t("El")}
                </th>
                {/* i18n: a satellite's azimuth, compass degrees from north (a short column head) */}
                <th class="r" title={t("Azimuth")}>
                  {t("Az")}
                </th>
                <th class="r unit" colSpan={2}>
                  dB-Hz
                </th>
                {/* i18n: the satellite is used in the position fix (a short column head: a tick) */}
                <th title={t("In fix")}>✓</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((s) => (
                <tr key={`${s.system}${s.prn}`} class={s.snr === null ? "dim" : ""}>
                  <td>{s.prn}</td>
                  <td class="r">{s.elevation === null ? "–" : `${s.elevation}°`}</td>
                  <td class="r">{s.azimuth === null ? "–" : `${s.azimuth}°`}</td>
                  <td class="r">{s.snr ?? "–"}</td>
                  <td class="bar">
                    <span class="snrbar" style={{ width: `${Math.min(50, s.snr ?? 0) * 1.2}px`, background: satColor(s.system) }} />
                  </td>
                  <td>{s.used ? "✓" : ""}</td>
                </tr>
              ))}
            </tbody>
          </table>
        ))}
      </div>
    </section>
  );
}

function TimebaseCard({ c }: { c: Clock }) {
  const tb = c.timebase;
  if (!tb) return null;
  return (
    <section class="card">
      {/* i18n: the receiver's timebase: how sample times map to UTC */}
      <h3>{t("Receiver timebase")}</h3>
      <dl>
        <dt>{t("Source")}</dt>
        <dd>{tb.source}</dd>
        <dt>{t("Uncertainty")}</dt>
        <dd>{secs(tb.uncertainty_s)}</dd>
        {/* i18n: the sample stream's rate against the system clock */}
        <dt>{t("Stream rate")}</dt>
        <dd>{tb.adc_ppm === null ? "–" : `${tb.adc_ppm.toFixed(3)} ppm`}</dd>
      </dl>
    </section>
  );
}

/** The EXT CLK connector: where the ADC clock's reference comes from,
 * and the clock out (`[ext_clk]`, set in the Configuration tab). */
function ExtClkCard({ c }: { c: Clock }) {
  const x = c.ext_clk;
  if (!x) return null;
  return (
    <section class="card">
      {/* i18n: the board's external clock connector (labelled EXT CLK on the box) */}
      <h3>{t("EXT CLK connector")}</h3>
      <dl>
        {/* i18n: what the ADC's clock is made from */}
        <dt>{t("Reference")}</dt>
        <dd>{x.reference === "ext" ? t("10 MHz on EXT CLK") : t("the board's oscillator")}</dd>
        {/* i18n: the clock signal the board sends out on the connector */}
        <dt>{t("Clock out")}</dt>
        <dd>
          {x.out_hz === null
            ? t("off")
            : `${(x.out_hz / 1e6).toFixed(6)} MHz, ${x.drive_ma} mA`}
        </dd>
        {x.out_hz !== null && (
          <>
            {/* i18n: how much the clock out is corrected for the board oscillator's error */}
            <dt>{t("Correction")}</dt>
            <dd>
              {x.corrected_by === "none"
                ? t("none")
                : `${x.correction_ppb >= 0 ? "+" : ""}${x.correction_ppb.toFixed(1)} ppb ` +
                  (x.corrected_by === "gps" ? t("(GPS)") : t("(held: no GPS now)"))}
            </dd>
          </>
        )}
      </dl>
      {x.ref_fallback && (
        <p class="warn">{t("Set to take a 10 MHz reference, but the clock chip didn't lock to it at start: the board's oscillator is used.")}</p>
      )}
      {x.restart && <p class="warn">{t("Switching the reference in or out takes a restart.")}</p>}
      {x.error && <p class="warn">{x.error}</p>}
    </section>
  );
}

/** Serving the clock to the LAN over NTP (`[timesync] serve_lan`): a
 * switch, its risks spelt out before it goes on. */
function ServeCard({ c, reload }: { c: Clock; reload: () => void }) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const ns = c.ntp_server;
  if (!ns) return null;
  const st = ns.status;
  const set = async (on: boolean) => {
    if (
      on &&
      !confirm(
        [
          t("Serve this receiver's clock to the local network over NTP (UDP port 123)?"),
          "",
          "• " + t("Any device on a private or link-local network address (10.x, 172.16-31.x, 192.168.x, 169.254.x, IPv6 fc00::/7, fe80::/10) can then ask it the time — on a shared network (hotel, campsite, event) that is everyone on it."),
          "• " + t("Clients set their clocks by it. Without the Internet the time comes from the time-code stations alone: milliseconds at best, and only while they are received. When chrony has no usable source it says so (unsynchronised) and clients should ignore it."),
          "• " + t("Never forward port 123 to the receiver from the Internet: it would be open to abuse, and addresses from outside aren't served anyway."),
          "• " + t("It costs little CPU, but a flood of requests would load the receiver."),
        ].join("\n"),
      )
    )
      return;
    setBusy(true);
    setErr(null);
    try {
      await call("POST", "api/admin/clock/serve", { enabled: on });
      reload();
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  return (
    <section class="card">
      {/* i18n: NTP = the network time protocol; serving it = other computers on the network set their clocks by this receiver */}
      <h3>{t("NTP for the local network")}</h3>
      <label title={t("Other computers on the local network can set their clocks by this receiver (UDP port 123)")}>
        <input type="checkbox" checked={ns.enabled} disabled={busy} onChange={() => void set(!ns.enabled)} />{" "}
        {t("serve the clock to the local network")}
      </label>
      {err && <p class="warn">{err}</p>}
      {ns.enabled && st && !st.applied && <p class="warn">{t("chrony didn't take it: {e}", { e: st.error ?? "?" })}</p>}
      {ns.enabled && (
        <>
          <p class="warn">{t("Open to every device on private and link-local addresses. Don't forward port 123 from the Internet.")}</p>
          <dl>
            <dt>{t("Networks")}</dt>
            <dd>{st?.networks.join(", ") || "–"}</dd>
            {/* i18n: NTP requests chrony has answered (or dropped) since it started */}
            <dt>{t("Requests")}</dt>
            <dd>
              {ns.requests ?? "–"}
              {ns.dropped ? <span class="dim"> {t("({n} dropped)", { n: ns.dropped })}</span> : null}
            </dd>
          </dl>
        </>
      )}
      {!ns.enabled && <p class="dim">{t("For places without a good Internet connection: the computers there can take their time from the receiver.")}</p>}
    </section>
  );
}

export function ClockPage() {
  const [c, setC] = useState<Clock | null>(null);
  const load = async () => setC(await get<Clock>("api/admin/clock"));
  usePoll(load, 5000);
  if (!c) return <p class="dim">{t("Loading…")}</p>;
  return (
    <>
      <ClockHealth c={c} />
      <div class="dash">
        <div class="col">
          <SystemCard c={c} />
          <TimebaseCard c={c} />
          <ExtClkCard c={c} />
          <ServeCard c={c} reload={() => void load()} />
        </div>
        <div class="col">
          <SourcesCard c={c} />
          <StationsCard c={c} />
          <SyncCard c={c} />
        </div>
        <div class="col">
          <GpsCard c={c} />
          <GpsChecksCard c={c} reload={() => void load()} />
        </div>
      </div>
      <SatellitesCard c={c} />
    </>
  );
}

/** Whether the clock can be trusted, in a sentence; what is amiss under
 * it. The figures are in the cards. */
function ClockHealth({ c }: { c: Clock }) {
  const tr = c.chrony.tracking;
  const k = c.kernel;
  const synced = k ? k.synced : !!tr;
  const ref =
    tr?.ref_name === "LF" || tr?.ref_id === "4C460000"
      ? t("the time-code stations")
      : tr?.ref_name === "GPS" || tr?.ref_id === "47505300"
        ? t("GPS")
        : (tr?.ref_name ?? "");
  const f = c.gps?.enabled ? c.gps.fix : null;
  const st = c.timecode?.stations ?? [];
  const bound = tr ? secs((tr.root_delay_s ?? 0) / 2 + (tr.root_dispersion_s ?? 0)) : null;
  return (
    <Health
      bad={!synced}
      // i18n: {ref}: what the clock follows: GPS, the time-code stations, an NTP server's name
      title={!synced ? t("The clock isn't synchronised") : ref ? t("The clock follows {ref}", { ref }) : t("The clock is synchronised")}
      facts={synced && bound ? t("Within {error} of true time", { error: bound }) : undefined}
      problems={[
        f && !f.valid && t("GPS has no fix."),
        ...(c.gps?.enabled ? (c.gps.watch?.checks ?? []) : []).filter((k) => k.state === "warn").map(checkWarning),
        st.length > 0 && !st.some((x) => x.ok) && t("No time-code station was decoded in the last minute."),
      ]}
    />
  );
}
