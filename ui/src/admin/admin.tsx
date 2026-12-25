// SPDX-License-Identifier: GPL-3.0-or-later
// The admin pages under #/admin (server/doc/m3-multi-user.md §7): status
// dashboard, sessions, configuration, passwords. They poll the admin API;
// the receiver page is separate (no WebSocket here).

import { signal } from "@preact/signals";
import { useEffect, useRef, useState } from "preact/hooks";
import { formatKhz } from "../fmt.ts";
import { N_, t, tc, tn, tx } from "../i18n.ts";
import { call, get, href, loggedOut, putText, type ApiToken, type Auth, type Changes, type LeaseRow, type Session, type Skimmers, type Stats, type UpdateView } from "./api.ts";
import { ClockPage } from "./clock.tsx";
import { ConfigPage } from "./configform.tsx";
import { part, partFromHash } from "./part.ts";
import { ago, Health, usePoll, useSome } from "./util.tsx";
import { httpsOnly, httpsUrl } from "../url.ts";

type Tab = "status" | "clock" | "sessions" | "config" | "labels" | "info" | "passwords" | "update" | "logs";
// i18n: names of the admin page's tabs
/** The tabs of a few cards: a capped width (style.css `.page.narrow`). */
const NARROW: Tab[] = ["sessions", "labels", "info", "passwords", "update"];

const TABS: { id: Tab; name: string }[] = [
  { id: "status", name: N_("Status") },
  { id: "clock", name: N_("Clock") },
  { id: "sessions", name: N_("Sessions") },
  { id: "config", name: N_("Configuration") },
  { id: "labels", name: N_("Labels") },
  { id: "info", name: N_("Info page") },
  { id: "passwords", name: N_("Passwords") },
  { id: "update", name: N_("Update") },
  { id: "logs", name: N_("Logs") },
];

/** `#/admin/<tab>[/<part>]`: the part is the configuration's section or
 * the log shown. */
function tabFromHash(): Tab {
  const id = location.hash.split("/")[2] as Tab;
  return TABS.some((x) => x.id === id) ? id : "status";
}

const tab = signal<Tab>(tabFromHash());
window.addEventListener("hashchange", () => {
  tab.value = tabFromHash();
  part.value = partFromHash();
});

const khz = (hz: number | null) => (hz === null ? "–" : `${formatKhz(hz)} kHz`);

async function restart(): Promise<void> {
  if (!confirm(t("Restart web888d? Everyone is disconnected for a few seconds."))) return;
  await call("POST", "api/admin/restart").catch((e: Error) => alert(e.message));
  // come back when it's up again
  const t0 = Date.now();
  const wait = async () => {
    await new Promise((r) => setTimeout(r, 2000));
    try {
      await get("api/auth");
      location.reload();
    } catch {
      if (Date.now() - t0 < 60_000) await wait();
    }
  };
  await wait();
}

function Login({ auth, onDone }: { auth: Auth; onDone(): void }) {
  const [pw, setPw] = useState("");
  const [err, setErr] = useState("");
  if (!auth.admin_password) {
    return (
      <div class="admin-login">
        <h2>{t("web888d admin")}</h2>
        <p>{t("No admin password is set. On the unit's console run")}</p>
        <pre>web888d passwd</pre>
        <p>
          {tx("or put the password (one line, at least 8 characters) in {file} on the SD card and restart.", { file: <code>/boot/web888d-admin</code> })}
        </p>
      </div>
    );
  }
  const submit = async (e: Event) => {
    e.preventDefault();
    setErr("");
    try {
      await call("POST", "api/login", { password: pw, admin: true });
      onDone();
    } catch (x) {
      setErr((x as Error).message);
    }
  };
  return (
    <form class="admin-login" onSubmit={submit}>
      <h2>{t("web888d admin")}</h2>
      <input
        type="password"
        aria-label={t("Admin password")}
        placeholder={t("Admin password")}
        autocomplete="current-password"
        autofocus
        value={pw}
        onInput={(e) => setPw((e.target as HTMLInputElement).value)}
      />
      <button type="submit" class="primary" disabled={!pw}>
        {t("Log in")}
      </button>
      {err && <p class="warn">{err}</p>}
      {!window.isSecureContext && (
        <p class="warn">
          {/* i18n: {https} is a link "https" to the same page over HTTPS */}
          {tx("Plain HTTP: the password crosses the network unencrypted. Use {https}.", {
            https: <a href={httpsUrl(location)}>https</a>,
          })}
        </p>
      )}
      <p>
        <a href="#">{t("Back to the receiver")}</a>
      </p>
    </form>
  );
}

function StatusPage() {
  const [stats, setStats] = useState<Stats | null>(null);
  const [leases, setLeases] = useState<{ channels: number; leases: LeaseRow[] } | null>(null);
  const prev = useRef<{ t: number; s: Stats } | null>(null);
  const [rates, setRates] = useState<{ frames: number; busy: number[]; overloads: number } | null>(null);
  const [skim, setSkim] = useState<Skimmers | null>(null);
  const [ovl, setOvl] = useState<Ovl | null>(null);
  usePoll(async () => {
    const [s, l, k, o] = await Promise.all([
      get<Stats>("api/admin/stats"),
      get<{ channels: number; leases: LeaseRow[] }>("api/admin/leases"),
      get<Skimmers>("api/admin/skimmers"),
      get<Ovl>("api/admin/ovl").catch(() => null),
    ]);
    setSkim(k);
    setOvl(o);
    const now = performance.now();
    const p = prev.current;
    if (p) {
      const dt = (now - p.t) / 1000;
      setRates({
        frames: (s.hw.rx_frames - p.s.hw.rx_frames) / dt,
        overloads: (s.hw.adc_overloads - p.s.hw.adc_overloads) / dt,
        busy: s.pool.map((w, k) => (100 * (w.busy_s - (p.s.pool[k]?.busy_s ?? 0))) / dt),
      });
    }
    prev.current = { t: now, s };
    setStats(s);
    setLeases(l);
  }, 2000);
  if (!stats || !leases) return <p class="dim">{t("Loading…")}</p>;
  const queue = leases.leases.filter((l) => l.waiting !== null);
  const bands = skim?.available ? (skim.bands ?? []) : [];
  const shed = bands.filter((b) => b.enabled && b.granted === false).length;
  const src = stats.hw.clock_source;
  const problems = [
    !stats.hw.hw_rate_ok && t("Samples from the radio come too slowly: the hardware or its driver is falling behind."),
    rates !== null && rates.overloads > 0 && t("The ADC is overloaded now: strong signals distort every listener's audio. The RF attenuator helps."),
    shed > 0 && tn("{n} skimmer is off for lack of CPU time.", "{n} skimmers are off for lack of CPU time.", shed),
    queue.length > 0 && tn("{n} listener waits for a receiver.", "{n} listeners wait for a receiver.", queue.length),
  ];
  return (
    <>
      <Health
        title={problems.some(Boolean) ? t("The receiver needs a look") : t("The receiver is working")}
        problems={problems}
        facts={tn("{n} listener", "{n} listeners", stats.sessions)}
      >
        <button onClick={() => void restart()}>{t("Restart web888d…")}</button>
      </Health>
      <div class="dash">
        <div class="col">
          <section class="card">
            <h3>{t("Radio")}</h3>
            <dl>
              <dt>{t("RF attenuator")}</dt>
              <dd>
                <AttenCtl set={stats.hw.atten_db} cfg={stats.hw.atten_cfg_db} />
              </dd>
              {stats.hw.adc_dither !== undefined && (
                <>
                  <dt>{t("ADC")}</dt>
                  <dd>
                    <AdcCtl dither={!!stats.hw.adc_dither} pga={!!stats.hw.adc_pga} />
                  </dd>
                </>
              )}
              <dt>{t("Frames lost")}</dt>
              {/* i18n: ring = the ring buffer between the hardware reader and the DSP; frame = one block of samples from the ADC */}
              <dd class={stats.hw.rx_lost_frames ? "warn" : ""} title={t("RX frames lost to ring overruns: the reader fell behind, a gap in every listener's audio")}>
                {stats.hw.rx_lost_frames}
              </dd>
              <dt>{t("ADC overloads")}</dt>
              {/* i18n: ADC = the analogue-to-digital converter; it overloads (clips) when the signal is too strong; a block = a chunk of samples read from it */}
              <dd class={rates && rates.overloads > 0 ? "warn" : ""} title={t("RX blocks read while the ADC clipped: strong signals distort every listener's audio. The RF attenuator helps.")}>
                {tn("{n} block", "{n} blocks", stats.hw.adc_overloads)}
                {rates && rates.overloads > 0 ? " " + t("({rate}/s now)", { rate: rates.overloads.toFixed(1) }) : ""}
              </dd>
              <dt>{t("ADC clock")}</dt>
              {/* i18n: the ADC clock's correction and what it comes from */}
              <dd>
                {stats.hw.clock_ppm === 0 && src !== "pps" && src !== "timecode" ? t("not corrected") : `${stats.hw.clock_ppm >= 0 ? "+" : ""}${stats.hw.clock_ppm.toFixed(3)} ppm`}
                {(src === "pps" || src === "timecode") && <span class="dim"> {src === "pps" ? t("by GPS") : t("by the time-code stations")}</span>}
              </dd>
            </dl>
          </section>
          <CpuCard stats={stats} busy={rates?.busy ?? null} />
        </div>
        <div class="col">
          {skim?.available && <SkimCard skim={skim} />}
        </div>
        <div class="col">
          <ChannelsCard total={leases.channels} leases={leases.leases} />
          {ovl && <OvlCard o={ovl} />}
        </div>
      </div>
    </>
  );
}

/** The CPU by thread, the busiest first; the DSP workers and the
 * waterfall views folded away. */
function CpuCard({ stats, busy }: { stats: Stats; busy: number[] | null }) {
  const threads = [...stats.threads].sort((a, b) => (b.cpu_pct ?? 0) - (a.cpu_pct ?? 0));
  const [some, more] = useSome(threads, 6);
  return (
    <section class="card">
      <h3>{t("CPU per thread")}</h3>
      <table title={t("% of one core since the last refresh, summed over threads of a name.")}>
        <thead>
          <tr>
            <th>{t("thread")}</th>
            <th class="r">{tc("CPU use", "now")}</th>
            <th class="r">{tc("CPU use", "total")}</th>
          </tr>
        </thead>
        <tbody>
          {some.map((th) => (
            <tr key={th.name}>
              <td>{th.name}</td>
              <td class="r">{th.cpu_pct === null ? "…" : `${th.cpu_pct.toFixed(1)} %`}</td>
              <td class="r">{th.cpu_s.toFixed(0)} s</td>
            </tr>
          ))}
        </tbody>
      </table>
      {more}
      <details>
        <summary>{t("DSP workers")}</summary>
        <table>
          <thead>
            <tr>
              <th>#</th>
              {/* i18n: DSP worker = a thread that does the signal processing; jobs = work items it ran; busy = share of time working; shed = jobs skipped because it was overloaded; drops rx/wf = audio and waterfall blocks dropped (wf = waterfall) */}
              <th class="r">{t("jobs")}</th>
              {/* i18n: the share of time a DSP worker thread spends working (a column head) */}
              <th class="r">{tc("DSP worker", "busy")}</th>
              <th class="r">{t("shed")}</th>
              <th class="r">{t("drops rx/wf")}</th>
            </tr>
          </thead>
          <tbody>
            {stats.pool.map((w, k) => (
              <tr key={k}>
                <td>{k}</td>
                <td class="r">{w.jobs}</td>
                <td class="r">{busy ? `${busy[k].toFixed(1)} %` : "…"}</td>
                <td class={`r ${w.shed > 0 ? "warn" : ""}`}>{w.shed}</td>
                <td class="r">
                  {w.rx_dropped}/{w.wf_dropped}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
        <h4>{t("Waterfall views")}</h4>
        {stats.wf_views.length === 0 ? (
          <p class="dim">{t("none")}</p>
        ) : (
          <table>
            <tbody>
              {stats.wf_views.map((v, k) => (
                <tr key={k}>
                  <td class="r">{khz(v.hz)}</td>
                  <td class="r">{v.fps} fps</td>
                  <td class="r">
                    {/* i18n: time-shared = the waterfall is shared between several listeners, taking turns */}
                    {v.shared
                      ? tn("{n} session, time-shared", "{n} sessions, time-shared", v.sessions.length)
                      : tn("{n} session", "{n} sessions", v.sessions.length)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </details>
    </section>
  );
}

/** The RX channels in use: the listeners' first, then the skimmers' and
 * the time-code stations'; the queue under them. */
function ChannelsCard({ total, leases }: { total: number; leases: LeaseRow[] }) {
  // the receiver's own (skimmers, time codes) after everyone else's
  const own = (l: LeaseRow) => l.class === "skimmer" || l.label.startsWith("time code");
  const used = leases.filter((l) => l.channel !== null).sort((a, b) => Number(own(a)) - Number(own(b)) || a.channel! - b.channel!);
  const queue = leases.filter((l) => l.waiting !== null).sort((a, b) => a.waiting! - b.waiting!);
  const [some, more] = useSome(used, 8);
  return (
    <section class="card">
      <h3 class="head">
        {t("RX channels")}
        <span class="meta">{t("{used} of {total} in use", { used: used.length, total })}</span>
      </h3>
      {used.length > 0 && (
        <table>
          <tbody>
            {some.map((l) => (
              <tr key={l.id}>
                <td>{l.channel}</td>
                <td>{l.label}</td>
                <td class="r">{khz(l.hz)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {more}
      {queue.length > 0 && (
        <>
          <h4>{t("Waiting")}</h4>
          <ol>
            {queue.map((l) => (
              <li key={l.id}>{l.label}</li>
            ))}
          </ol>
        </>
      )}
    </section>
  );
}

const ATTEN_STEPS = [3, 6, 10, 15, 20, 25, 31.5];
/** The level the attenuator goes back in at. */
const attenLevel = { v: 10 };

/** The RF attenuator: in or out, and its level. It acts on every
 * listener's signals at once, so it's here and not on the receiver page;
 * saved to the configuration (`radio.atten_db`). */
function AttenCtl({ set, cfg }: { set: number; cfg: number }) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  if (cfg > 0) attenLevel.v = cfg;
  const put = async (db: number) => {
    setBusy(true);
    setErr(null);
    try {
      await call("POST", "api/admin/atten", { db });
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  const on = cfg > 0;
  return (
    <>
      <label title={t("Weakens every signal before the ADC, for all listeners: against overloads from strong signals")}>
        {/* i18n: "in" = the attenuator is switched in (active), a checkbox label */}
        <input type="checkbox" checked={on} disabled={busy} onChange={() => void put(on ? 0 : attenLevel.v)} /> {tc("attenuator switched in", "in")}
      </label>{" "}
      <select
        aria-label={t("Attenuation")}
        value={String(attenLevel.v)}
        disabled={busy}
        onChange={(e) => {
          attenLevel.v = Number(e.currentTarget.value);
          if (on) void put(attenLevel.v);
        }}
      >
        {(ATTEN_STEPS.includes(attenLevel.v) ? ATTEN_STEPS : [...ATTEN_STEPS, attenLevel.v].sort((a, b) => a - b)).map((d) => (
          <option key={d} value={String(d)}>
            {d} dB
          </option>
        ))}
      </select>
      {set !== cfg && <span class="warn"> {t("now {db} dB (set by an HPSDR client)", { db: set })}</span>}
      {err && <span class="warn"> {err}</span>}
    </>
  );
}

/** The ADC's dither and PGA, for every listener at once; saved to the
 * configuration (`radio.adc_dither`, `radio.adc_pga`). */
function AdcCtl({ dither, pga }: { dither: boolean; pga: boolean }) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const put = async (b: { dither?: boolean; pga?: boolean }) => {
    setBusy(true);
    setErr(null);
    try {
      await call("POST", "api/admin/adc", b);
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      {/* i18n: dither = noise added in the ADC to linearise it; spurs/birdies = unwanted steady tones */}
      <label title={t("The ADC's dither: spreads its own spurs (birdies) into the noise, at a little more noise")}>
        <input type="checkbox" checked={dither} disabled={busy} onChange={() => void put({ dither: !dither })} /> {t("dither")}
      </label>{" "}
      {/* i18n: PGA = the ADC's programmable gain amplifier; full scale = the input voltage at which the ADC clips; dBFS = decibels relative to the ADC's full scale */}
      <label title={t("The ADC's PGA: 1.5 V full scale instead of 2.25 V, every signal ~3.5 dB higher (and overloads that much sooner); the dBFS levels move with it")}>
        <input type="checkbox" checked={pga} disabled={busy} onChange={() => void put({ pga: !pga })} /> {t("PGA (+3.5 dB)")}
      </label>
      {err && <span class="warn"> {err}</span>}
    </>
  );
}

interface OvlBin {
  bin: number;
  hz: number;
  peak_hz: number;
  dbfs: number;
  rise_db: number;
  share: number;
}
interface OvlEvent {
  start: number;
  seconds: number;
  blocks: number;
  clocks: number;
  peak_dbfs: number | null;
  analysis: { kind: "carrier" | "several" | "broadband" | "spread" | "brief" | "unknown"; strongest: OvlBin[]; median_rise_db: number; total_dbfs: number };
  carrier: { hz: number; dbfs: number; snr_db: number } | null;
  /** The ADC's samples around it, if kept (absent: an older web888d). */
  samples?: { utc: number; trigger_us: number; clipped: number; clipped_us: number; file: string } | null;
}
interface Ovl {
  spectrum: boolean;
  blocks: number;
  clocks: number;
  /** The ADC clock's PLL lost its lock (open bitstream; absent: an older
   * web888d). */
  pll_unlocks?: number;
  peak_dbfs: number | null;
  events: OvlEvent[];
}

// i18n: causes of an ADC overload; carrier = a steady unmodulated signal; impulse = a very short broadband pulse
const KIND: Record<OvlEvent["analysis"]["kind"], string> = {
  carrier: N_("a carrier"),
  several: N_("several signals"),
  broadband: N_("broadband (an impulse)"),
  spread: N_("no single cause"),
  brief: N_("brief: a click or switching spike (too short to show in the band's power)"),
  unknown: "–",
};

/** What an overload event's cause was, in words. */
export function ovlCause(e: OvlEvent): string {
  const a = e.analysis;
  const mhz = (hz: number) => `${(hz / 1e6).toFixed(3)} MHz`;
  if (e.carrier) return t("carrier at {khz} kHz, {dbfs} dBFS", { khz: (e.carrier.hz / 1e3).toFixed(3), dbfs: e.carrier.dbfs.toFixed(0) });
  const b = a.strongest[0];
  // i18n: the percentage is the share of the overload's power at that frequency
  if (a.kind === "carrier" && b) return t("carrier near {mhz}, {dbfs} dBFS ({share} %)", { mhz: mhz(b.peak_hz), dbfs: b.dbfs.toFixed(0), share: Math.round(b.share * 100) });
  if (a.kind === "several") return t("several: {list}", { list: a.strongest.map((s) => mhz(s.peak_hz)).join(", ") });
  // i18n: broadband = the noise level rises across the whole band by this many dB
  if (a.kind === "broadband") return t("broadband, +{db} dB everywhere", { db: a.median_rise_db.toFixed(0) });
  if (a.kind === "spread" && b) return t("no single cause; strongest {mhz} ({share} %)", { mhz: mhz(b.peak_hz), share: Math.round(b.share * 100) });
  return t(KIND[a.kind]);
}

/** The ADC overload events (`/api/admin/ovl`), newest first. */
function OvlCard({ o }: { o: Ovl }) {
  const when = (s: number) => new Date(s * 1000).toISOString().slice(5, 19).replace("T", " ");
  const [some, more] = useSome(o.events.slice(0, 30), 5);
  return (
    <section class="card">
      <h3>{t("ADC overloads")}</h3>
      <p class="dim">
        {o.events.length === 0 ? t("None since web888d started.") : t("The last {n} (UTC).", { n: o.events.length })}{" "}
        {t("Peak sample now: {level}.", { level: o.peak_dbfs === null ? t("unknown") : `${o.peak_dbfs.toFixed(1)} dBFS` })}
        {/* i18n: channelizer = the FPGA filter bank that splits the band into channels; the overload causes come from its spectrum */}
        {!o.spectrum && " " + t("No channelizer: the causes aren't analysed.")}
        {/* i18n: PLL = the FPGA's clock circuit locked to the ADC clock */}
        {!!o.pll_unlocks && <span class="warn"> {t("The ADC clock's PLL lost its lock (times since power-on: {n}).", { n: o.pll_unlocks })}</span>}
      </p>
      {o.events.length > 0 && (
        <table class="ovl-events">
          <thead>
            <tr>
              <th>{t("When")}</th>
              <th>{t("Length")}</th>
              {/* i18n: clocks = ADC sample clock cycles */}
              <th title={t("ADC clocks with the overflow pin high")}>{t("Clocks")}</th>
              <th>{t("Cause")}</th>
            </tr>
          </thead>
          <tbody>
            {some.map((e) => (
              <tr key={e.start}>
                <td>{when(e.start)}</td>
                <td>{e.seconds.toFixed(1)} s</td>
                <td>{e.clocks}</td>
                <td>
                  {ovlCause(e)}
                  {e.samples && (
                    <>
                      {" "}
                      <a
                        href={`api/admin/ovl/samples/${e.samples.file}`}
                        download
                        // i18n: full scale = the ADC's largest value; the time is from the first such sample to the last
                        title={t("The ADC's samples around it, a WAV file: {n} at full scale within {us} µs", { n: e.samples.clipped, us: e.samples.clipped_us.toFixed(1) })}
                      >
                        {/* i18n: a link to a file of the ADC's samples */}
                        {t("samples")}
                      </a>
                    </>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {more}
    </section>
  );
}

function SkimCard({ skim }: { skim: Skimmers }) {
  const bands = skim.bands ?? [];
  const p = skim.pskreporter;
  return (
    <section class="card">
      {/* i18n: skimmer = a background decoder that listens to a band (FT8, WSPR...) and reports the spots it hears */}
      <h3 class="head">
        {t("Skimmers")}
        {bands.length > 0 && <span class="meta">{t("{n} of {total} running", { n: bands.filter((b) => b.running && b.granted !== false).length, total: bands.length })}</span>}
      </h3>
      {bands.length === 0 ? (
        <p class="dim">{t("None yet.")} <a href="#/admin/config/skimmer">{t("Set them up")}</a></p>
      ) : (
        <table>
          <thead>
            <tr>
              {/* i18n: slot = one decoding period of the digital mode (15 s for FT8, 2 min for WSPR); spots = decoded stations reported */}
              <th>{t("band")}</th>
              <th class="r">{t("spots/slot")}</th>
              <th class="r">{t("CPU/slot")}</th>
              <th class="r">{tc("skimmer", "last")}</th>
            </tr>
          </thead>
          <tbody>
            {bands.map((b, k) => {
              // i18n: states of a skimmer; idle = outside its configured hours; waiting = no receiver channel free yet
              const state = !b.enabled
                ? tc("skimmer state", "off")
                : !b.running
                  ? t("idle (hours {hours})", { hours: b.hours })
                  : b.granted
                    ? tc("skimmer state", "running")
                    : tc("skimmer state", "waiting");
              // the last slot decoded, by its start: a WSPR one is up to
              // 6 minutes old before the next is done (2 min each, and as
              // long to decode)
              const old = b.mode.toLowerCase() === "wspr" ? 360 : 60;
              const late = b.running && b.granted && (!b.last_slot || Date.now() / 1000 - b.last_slot > old);
              return (
                <tr key={k} class={b.running ? "" : "dim"}>
                  <td>
                    {b.mode.toUpperCase()} {formatKhz(b.dial).slice(0, -4)} {b.band && <span class="dim">{b.band}</span>}
                    {/* only what isn't as it should be */}
                    {!(b.running && b.granted) && <span class={b.running ? "warn" : ""}> {state}</span>}
                  </td>
                  <td class="r">{b.slots ? (b.spots! / b.slots).toFixed(1) : "–"}</td>
                  <td class="r">{b.slots ? `${(b.cpu_per_slot_s! * 1e3).toFixed(0)} ms` : "–"}</td>
                  <td class={`r ${late ? "warn" : ""}`}>{b.last_slot ? t("{when} ago", { when: ago(b.last_slot) }) : "–"}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
      {bands.some((b) => (b.dropped ?? 0) + (b.cut_short ?? 0) > 0) && (
        <p class="warn">
          {t("Behind: {dropped} slots dropped, {cut} cut short by the deadline.", {
            dropped: bands.reduce((a, b) => a + (b.dropped ?? 0), 0),
            cut: bands.reduce((a, b) => a + (b.cut_short ?? 0), 0),
          })}
        </p>
      )}
      <h4>PSKReporter</h4>
      {!p || !p.enabled ? (
        <p class="dim">
          {!skim.callsign || (skim.locator ?? "").length < 4
            ? t("Not uploading: the station needs a callsign and a locator.")
            : t("Not uploading.")}{" "}
          <a href={`#/admin/config/${!skim.callsign || (skim.locator ?? "").length < 4 ? "station" : "report"}`}>{t("Set it up")}</a>
        </p>
      ) : (
        <dl>
          {/* i18n: "As": the callsign and locator the reports are sent under */}
          <dt>{tc("reporting identity", "As")}</dt>
          <dd>
            {skim.callsign} {skim.locator}
          </dd>
          <dt>{t("Sent")}</dt>
          <dd>
            {p.last_sent
              ? tn("{n} report, last {when} ago", "{n} reports, last {when} ago", p.reports, { when: ago(p.last_sent) })
              : tn("{n} report", "{n} reports", p.reports)}
          </dd>
          <dt>{tc("upload queue", "Waiting")}</dt>
          <dd>{p.pending}</dd>
          <dt>{t("Not sent")}</dt>
          <dd>
            {/* i18n: reasons for not sending a spot: already reported in the last hour; decoded with low confidence and not heard again; the radio is not live (a recording) */}
            {t("{recent} reported within the hour, {unconfirmed} uncertain and not heard again, {notlive} not live", {
              recent: p.skipped_recent,
              unconfirmed: p.skipped_unconfirmed ?? 0,
              notlive: p.skipped_not_live,
            })}
          </dd>
          {p.last_error && (
            <>
              <dt>{t("Error")}</dt>
              <dd class="warn">{p.last_error}</dd>
            </>
          )}
        </dl>
      )}
      {/* nothing to upload there without a WSPR skimmer */}
      {(skim.wsprnet?.enabled || bands.some((b) => b.mode.toLowerCase() === "wspr")) && <h4>WSPRnet</h4>}
      {!skim.wsprnet?.enabled ? (
        bands.some((b) => b.mode.toLowerCase() === "wspr") && (
          <p class="dim">
            {t("Not uploading.")} <a href="#/admin/config/report">{t("Set it up")}</a>
          </p>
        )
      ) : (
        <dl>
          <dt>{t("Sent")}</dt>
          <dd>
            {skim.wsprnet.last_sent
              ? tn("{n} spot, last {when} ago", "{n} spots, last {when} ago", skim.wsprnet.sent, { when: ago(skim.wsprnet.last_sent) })
              : tn("{n} spot", "{n} spots", skim.wsprnet.sent)}
          </dd>
          <dt>{tc("upload queue", "Waiting")}</dt>
          <dd>{skim.wsprnet.pending}</dd>
          {skim.wsprnet.last_reply && (
            <>
              <dt>{t("Reply")}</dt>
              <dd class="dim">{skim.wsprnet.last_reply}</dd>
            </>
          )}
          {(skim.wsprnet.failed > 0 || skim.wsprnet.last_error) && (
            <>
              <dt>{t("Failed")}</dt>
              <dd class="warn">
                {skim.wsprnet.failed}
                {skim.wsprnet.last_error ? ` (${skim.wsprnet.last_error})` : ""}
              </dd>
            </>
          )}
        </dl>
      )}
      {!skim.live && <p class="warn">{t("This radio isn't live (a recording or a simulation): no spots are uploaded.")}</p>}
    </section>
  );
}

/** The receiver column: its channel, or its place in the queue. */
function sessionRx(s: Session): string {
  return s.channel !== null ? t("channel {n}", { n: s.channel }) : s.waiting !== null ? t("#{n} in queue", { n: s.waiting }) : "–";
}

function SessionsPage() {
  const [list, setList] = useState<Session[] | null>(null);
  const [err, setErr] = useState("");
  const refresh = async () => {
    const r = await get<{ sessions: Session[] }>("api/admin/sessions");
    setList(r.sessions);
  };
  usePoll(refresh, 2000);
  const kick = async (s: Session) => {
    if (!confirm(t("Disconnect session {id} ({ip})?", { id: s.id, ip: s.ip }))) return;
    setErr("");
    await call("POST", `api/admin/sessions/${s.id}/kick`).catch((e: Error) => setErr(e.message));
    setTimeout(() => void refresh(), 300);
  };
  const ban = async (s: Session) => {
    if (!confirm(t("Ban {ip}? Its sessions end now and new ones are refused (Configuration: limits.blocked lifts it).", { ip: s.ip }))) return;
    setErr("");
    await call("POST", `api/admin/sessions/${s.id}/ban`).catch((e: Error) => setErr(e.message));
    setTimeout(() => void refresh(), 300);
  };
  if (!list) return <p class="dim">{t("Loading…")}</p>;
  return (
    <div>
      {err && <p class="warn">{err}</p>}
      {list.length === 0 ? (
        <p class="dim">{t("No web sessions.")}</p>
      ) : (
        <table class="wide">
          <thead>
            <tr>
              <th>#</th>
              <th>{t("address")}</th>
              {/* i18n: class = the kind of session (listener, admin, ...) */}
              <th>{tc("session", "class")}</th>
              {/* i18n: "for" = how long the session has lasted */}
              <th>{tc("session duration", "for")}</th>
              <th class="r">{t("frequency")}</th>
              <th>{tc("session", "mode")}</th>
              {/* i18n: receiver = which receiver channel the session uses, or its place in the queue */}
              <th>{tc("session", "receiver")}</th>
              {/* i18n: shared = whether the listener shares their frequency with the others */}
              <th>{tc("session", "shared")}</th>
              {/* i18n: drops a/wf = dropped audio and waterfall blocks */}
              <th class="r">{t("drops a/wf")}</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {list.map((s) => (
              <tr key={s.id}>
                <td>{s.id}</td>
                <td>{s.ip}</td>
                <td>{s.token ? t("{class} (token {name})", { class: s.class, name: s.token }) : s.class}</td>
                <td>{ago(s.since)}</td>
                <td class="r">{khz(s.hz)}</td>
                <td>{s.mode ?? "–"}</td>
                <td>
                  {s.listen !== null
                    ? t("{rx}, listening to #{n}", { rx: sessionRx(s), n: s.listen })
                    : sessionRx(s)}
                </td>
                <td>{s.share ? t("yes") : t("no")}</td>
                <td class="r">
                  {s.audio_drops}/{s.wf_drops}
                </td>
                <td>
                  <button onClick={() => void kick(s)}>{t("Kick")}</button>{" "}
                  {s.class !== "admin" && (
                    <button class="danger" onClick={() => void ban(s)} title={t("End its sessions and refuse its address from now on")}>
                      {t("Ban")}
                    </button>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
}

interface LabelInfo {
  region: number;
  eibi_season: string;
  sources: { id: string; count: number }[];
}

/** The station's own label list: download, upload (checked by the server
 * before it is saved), and what the bundled lists hold. */
function LabelsPage() {
  const [info, setInfo] = useState<LabelInfo | null>(null);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const load = () => get<LabelInfo>("api/markers/info").then(setInfo);
  useEffect(() => void load(), []);
  const count = (id: string) => info?.sources.find((s) => s.id === id)?.count ?? 0;
  const upload = async (e: Event) => {
    const input = e.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    input.value = "";
    if (!file) return;
    setMsg(null);
    try {
      const r = await putText<{ count: number }>("api/admin/markers", await file.text(), "text/csv");
      setMsg({ ok: true, text: tn("Saved: {n} label from {file}.", "Saved: {n} labels from {file}.", r.count, { file: file.name }) });
      await load();
    } catch (err) {
      setMsg({ ok: false, text: t("{file}: {error}. The list was not changed.", { file: file.name, error: (err as Error).message }) });
    }
  };
  return (
    <div class="cards">
      <section class="card">
        <h3>{t("The station's labels")}</h3>
        {/* i18n: labels = the frequency labels (markers) on the receiver's scale */}
        <p>{tn("{n} label. Listeners see them in yellow (Labels: Station).", "{n} labels. Listeners see them in yellow (Labels: Station).", count("own"))}</p>
        <p class="actions">
          <label class="file">
            {t("Upload a new list")} <input type="file" accept=".csv,text/csv,text/plain" onChange={(e) => void upload(e)} />
          </label>
          <a href={href("api/admin/markers")} download="markers.csv">
            {t("Download markers.csv")}
          </a>
        </p>
        {msg && <p class={msg.ok ? "ok" : "warn"}>{msg.text}</p>}
        <p class="dim">
          {/* i18n: the {..} placeholders are CSV column names, shown as code; keep them as they are */}
          {tx(
            "A CSV file, as a spreadsheet saves it (comma or semicolon). The first line names the columns: {khz} and {name} are needed; {mode} (usb, lsb, cw or am; default am), {note}, {category}, {emission}, {schedule} and {dial_khz} may follow. An upload replaces the whole list.",
            {
              khz: <code>khz</code>,
              name: <code>name</code>,
              mode: <code>mode</code>,
              note: <code>note</code>,
              category: <code>category</code>,
              emission: <code>emission</code>,
              schedule: <code>schedule</code>,
              dial_khz: <code>dial_khz</code>,
            },
          )}
        </p>
      </section>
      <section class="card">
        <h3>{t("Bundled lists")}</h3>
        <table>
          <tbody>
            <tr>
              <td>{t("Broadcast (EiBi {season})", { season: info?.eibi_season ?? "" })}</td>
              <td class="num">{count("eibi")}</td>
            </tr>
            <tr>
              <td>{t("Utility")}</td>
              <td class="num">{count("utility")}</td>
            </tr>
            <tr>
              <td>{t("Amateur")}</td>
              <td class="num">{count("amateur")}</td>
            </tr>
          </tbody>
        </table>
        <p class="dim">
          {t("Listeners choose what they see. The band ribbon and the amateur frequencies follow IARU region {region} (Configuration: markers.region) until a listener picks another.", { region: info?.region ?? "?" })}
        </p>
      </section>
    </div>
  );
}

/** The listeners' info page: its photo here; its words in Configuration
 * (info, kiwi.name and location, station). */
function InfoPage() {
  const [photo, setPhoto] = useState<boolean | null>(null);
  const [v, setV] = useState(0);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const load = () => get<{ photo: boolean }>("api/info").then((i) => setPhoto(i.photo));
  useEffect(() => void load(), []);
  const upload = async (e: Event) => {
    const input = e.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    input.value = "";
    if (!file) return;
    setMsg(null);
    try {
      await putText("api/admin/info/photo", file, file.type || "application/octet-stream");
      setMsg({ ok: true, text: t("Saved {file}.", { file: file.name }) });
      setV(v + 1);
      await load();
    } catch (err) {
      setMsg({ ok: false, text: `${file.name}: ${(err as Error).message}` });
    }
  };
  const remove = async () => {
    if (!confirm(t("Remove the photo?"))) return;
    await call("DELETE", "api/admin/info/photo").catch((e: Error) => setMsg({ ok: false, text: e.message }));
    await load();
  };
  return (
    <div class="cards">
      <section class="card">
        <h3>{t("Photo")}</h3>
        {photo && <img class="info-photo" src={`${href("api/info/photo")}?v=${v}`} alt={t("The receiver's photo")} />}
        <p class="actions">
          <label class="file">
            {photo ? t("Replace the photo") : t("Upload a photo")} <input type="file" accept="image/jpeg,image/png,image/webp" onChange={(e) => void upload(e)} />
          </label>
          {photo && (
            <button class="danger" onClick={() => void remove()}>
              {t("Remove the photo")}
            </button>
          )}
        </p>
        {msg && <p class={msg.ok ? "ok" : "warn"}>{msg.text}</p>}
        <p class="dim">{t("JPEG, PNG or WebP, at most 3 MB: the antenna, the station, the view. Kept beside the configuration file.")}</p>
      </section>
      <section class="card">
        <h3>{t("What it says")}</h3>
        <p>
          {tx(
            "Listeners open it with {info} on the receiver page: the station, your words, the photo and the limits. The words are in Configuration, under Info, Station and Kiwi.",
            { info: <b>{t("Info")}</b> },
          )}
        </p>
        <p class="actions">
          <a href="#/admin/config/info">{t("Change it")}</a>
          <a href="./#info">{t("See it as listeners do")}</a>
        </p>
      </section>
    </div>
  );
}

function PasswordsPage() {
  const [auth, setAuth] = useState<Auth | null>(null);
  const [a1, setA1] = useState("");
  const [a2, setA2] = useState("");
  const [l1, setL1] = useState("");
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const load = () => get<Auth>("api/auth").then(setAuth);
  useEffect(() => void load(), []);
  const send = async (role: "admin" | "listener", password: string | null, done: string) => {
    setMsg(null);
    try {
      await call("POST", "api/admin/password", { role, password });
      setMsg({ ok: true, text: done });
      setA1("");
      setA2("");
      setL1("");
      await load();
    } catch (e) {
      setMsg({ ok: false, text: (e as Error).message });
    }
  };
  const val = (f: (v: string) => void) => (e: Event) => f((e.target as HTMLInputElement).value);
  return (
    <div class="cards">
      <section class="card">
        <h3>{t("Admin password")}</h3>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void send("admin", a1, t("Admin password changed; other admin logins have ended."));
          }}
        >
          <label class="fld">
            {t("New password")}
            <input type="password" autocomplete="new-password" value={a1} onInput={val(setA1)} />
          </label>
          <label class="fld">
            {t("New password again")}
            <input type="password" autocomplete="new-password" value={a2} onInput={val(setA2)} />
          </label>
          <button type="submit" disabled={a1.length < 8 || a1 !== a2}>
            {t("Change the password")}
          </button>
          <p class="dim">
            {t("At least 8 characters.")}
            {a2 && a1 !== a2 ? " " + t("The two differ.") : ""}
          </p>
        </form>
      </section>
      <section class="card">
        <h3>{t("Listener password")}</h3>
        <p>
          {auth?.listener_password
            ? t("Set: listeners need it (or the admin password) to use the receiver.")
            : t("Not set: anyone who reaches the page can listen.")}
        </p>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void send("listener", l1, t("Listener password set; listeners logged in with the old one must log in again."));
          }}
        >
          <label class="fld">
            {t("New password")}
            <input type="password" autocomplete="new-password" value={l1} onInput={val(setL1)} />
          </label>
          <button type="submit" disabled={!l1}>
            {auth?.listener_password ? t("Change the password") : t("Set the password")}
          </button>
          {auth?.listener_password && (
            <button type="button" class="danger" onClick={() => void send("listener", null, t("Listener password removed: the receiver is open."))}>
              {t("Remove the password")}
            </button>
          )}
        </form>
      </section>
      {msg && <p class={msg.ok ? "ok" : "warn"}>{msg.text}</p>}
      <TokensCard />
    </div>
  );
}

// i18n: what an API token's scope lets a program do
const SCOPES: { id: ApiToken["scope"]; name: string; what: string }[] = [
  { id: "read", name: N_("read"), what: N_("spots, labels, info and propagation; no receiver") },
  { id: "listen", name: N_("listen"), what: N_("also a receiver, as a listener") },
  { id: "admin", name: N_("admin"), what: N_("also everything the admin can do") },
];
const EXPIRY_DAYS = [0, 30, 90, 365];

const utcDay = (s: number) => new Date(s * 1000).toISOString().slice(0, 10);

/** API tokens for programs (doc/api.md §8.3): made here, the
 * secret shown once; listed and revoked. */
function TokensCard() {
  const [list, setList] = useState<ApiToken[] | null>(null);
  const [name, setName] = useState("");
  const [scope, setScope] = useState<ApiToken["scope"]>("listen");
  const [days, setDays] = useState(0);
  const [unlimited, setUnlimited] = useState(false);
  const [made, setMade] = useState<{ name: string; token: string } | null>(null);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const load = () =>
    get<{ tokens: ApiToken[] }>("api/admin/tokens")
      .then((r) => setList(r.tokens))
      .catch((e: Error) => setMsg({ ok: false, text: e.message }));
  useEffect(() => void load(), []);
  const create = async () => {
    setMsg(null);
    try {
      const r = await call<{ token: string; name: string }>("POST", "api/admin/tokens", {
        name: name.trim(),
        scope,
        expires_days: days || null,
        unlimited,
      });
      setMade({ name: r.name, token: r.token });
      setName("");
      await load();
    } catch (e) {
      setMsg({ ok: false, text: (e as Error).message });
    }
  };
  const revoke = async (tk: ApiToken) => {
    if (!confirm(t("Revoke the token {name}? Programs using it lose access, and its sessions end.", { name: tk.name }))) return;
    setMsg(null);
    try {
      await call("DELETE", `api/admin/tokens/${encodeURIComponent(tk.name)}`);
      if (made?.name === tk.name) setMade(null);
      await load();
    } catch (e) {
      setMsg({ ok: false, text: (e as Error).message });
    }
  };
  const scopeName = (id: string) => t(SCOPES.find((x) => x.id === id)?.name ?? id);
  return (
    <section class="card tokens">
      <h3>{t("API tokens")}</h3>
      <p class="dim">
        {tx("For programs that use the receiver: they send the token as {header}. See {doc}.", {
          header: <code>Authorization: Bearer &lt;token&gt;</code>,
          doc: (
            <a href="https://github.com/jeskko/web888-ng/blob/main/doc/api.md" target="_blank" rel="noopener">
              doc/api.md
            </a>
          ),
        })}
      </p>
      {list && list.length > 0 && (
        <table class="wide">
          <thead>
            <tr>
              <th>{t("name")}</th>
              {/* i18n: scope = what an API token may do */}
              <th>{tc("token", "scope")}</th>
              <th>{t("made")}</th>
              <th>{t("expires")}</th>
              {/* i18n: limits = the per-address, session and idle limits */}
              <th>{tc("token", "limits")}</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {list.map((tk) => (
              <tr key={tk.name}>
                <td>{tk.name}</td>
                <td>{scopeName(tk.scope)}</td>
                <td>{utcDay(tk.created)}</td>
                <td>{tk.expires ? utcDay(tk.expires) : t("never")}</td>
                <td>{tk.unlimited ? t("none") : t("as listeners")}</td>
                <td>
                  <button class="danger" onClick={() => void revoke(tk)}>{t("Revoke")}</button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {list && list.length === 0 && <p class="dim">{t("No tokens.")}</p>}
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void create();
        }}
      >
        <label class="fld">
          {t("Token name")}
          <input type="text" maxLength={32} value={name} onInput={(e) => setName((e.target as HTMLInputElement).value)} />
        </label>
        <label class="fld">
          {t("Scope")}
          <select value={scope} onChange={(e) => setScope((e.target as HTMLSelectElement).value as ApiToken["scope"])}>
            {SCOPES.map((x) => (
              <option key={x.id} value={x.id}>
                {t(x.name)}: {t(x.what)}
              </option>
            ))}
          </select>
        </label>
        <label class="fld">
          {t("Expires")}
          <select value={days} onChange={(e) => setDays(Number((e.target as HTMLSelectElement).value))}>
            {EXPIRY_DAYS.map((d) => (
              <option key={d} value={d}>
                {d ? tn("in {n} day", "in {n} days", d) : t("never")}
              </option>
            ))}
          </select>
        </label>
        <label title={t("Its sessions skip the per-address, session, idle and daily limits (a recorder)")}>
          <input type="checkbox" checked={unlimited} onChange={(e) => setUnlimited((e.target as HTMLInputElement).checked)} /> {t("no limits")}
        </label>
        <button type="submit" disabled={!name.trim()}>
          {t("Make a token")}
        </button>
      </form>
      {made && (
        <div class="token-made" role="status">
          <p>{t("The token {name}: copy it now, it isn't shown again.", { name: made.name })}</p>
          <input readOnly aria-label={t("The new token")} value={made.token} onFocus={(e) => (e.target as HTMLInputElement).select()} data-autofocus />
          <button
            type="button"
            onClick={() => {
              void navigator.clipboard?.writeText(made.token).then(
                () => setMsg({ ok: true, text: t("Copied.") }),
                () => setMsg({ ok: false, text: t("Copying didn't work: select the text and copy it.") }),
              );
            }}
          >
            {t("Copy")}
          </button>
        </div>
      )}
      {msg && <p class={msg.ok ? "ok" : "warn"}>{msg.text}</p>}
    </section>
  );
}

const mb = (n: number) => `${(n / 1e6).toFixed(0)} MB`;
const day = (iso: string | null) => (iso ? iso.slice(0, 16).replace("T", " ") + " UTC" : "–");

/** Wait for the unit to come back after a reboot, then reload. */
async function backAfterReboot(): Promise<void> {
  const t0 = Date.now();
  // it goes down first
  await new Promise((r) => setTimeout(r, 15_000));
  while (Date.now() - t0 < 15 * 60_000) {
    try {
      await get("api/auth");
      location.reload();
      return;
    } catch {
      await new Promise((r) => setTimeout(r, 5000));
    }
  }
}

/** OS updates: the running version, the newest release, its install
 * into the other root slot and the reboot into it. */
function UpdatePage() {
  const [v, setV] = useState<UpdateView | null>(null);
  const [busy, setBusy] = useState("");
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [rebooting, setRebooting] = useState(false);
  const running = v?.install.phase === "running";
  usePoll(
    async () => {
      if (!rebooting) setV(await get<UpdateView>("api/admin/update"));
    },
    running ? 1000 : 10_000,
  );
  const act = async (what: string, f: () => Promise<UpdateView | null>) => {
    setBusy(what);
    setMsg(null);
    try {
      const r = await f();
      if (r) setV(r);
    } catch (e) {
      setMsg({ ok: false, text: (e as Error).message });
    } finally {
      setBusy("");
    }
  };
  if (!v) return <p class="dim">{t("Loading…")}</p>;
  if (!v.available) {
    return (
      <div class="cards">
        <section class="card">
          <h3>{t("OS updates")}</h3>
          <p>{t("Not available: {why}.", { why: v.why ?? "" })}</p>
        </section>
      </div>
    );
  }
  const i = v.install;
  const rel = v.latest;
  const check = () => act("check", () => call<UpdateView>("POST", "api/admin/update/check"));
  const install = (version: string) => {
    // i18n: root slot = one of the two A/B system partitions; the update is written to the one not running
    if (!confirm(t("Install web888-ng {version} into the other root slot? The receiver keeps running; a reboot then starts the new system.", { version }))) return;
    void act("install", () => call<UpdateView>("POST", "api/admin/update/install", { version }));
  };
  const reboot = () => {
    if (!confirm(t("Reboot the unit now? Everyone is disconnected; it is back in a minute or two."))) return;
    void act("reboot", async () => {
      await call("POST", "api/admin/update/reboot");
      setRebooting(true);
      void backAfterReboot();
      return null;
    });
  };
  if (rebooting) {
    return (
      <div class="cards">
        <section class="card">
          <h3>{t("Rebooting")}</h3>
          <p>
            {i.phase === "done"
              ? t("The unit is restarting into web888-ng {version}. This page reloads when it is back.", { version: i.version })
              : t("The unit is restarting. This page reloads when it is back.")}
          </p>
          <p class="dim">
            {t("If the new system doesn't come up, the unit goes back to the old one by itself after three tries (a few minutes).")}
          </p>
        </section>
      </div>
    );
  }
  return (
    <div class="cards">
      <section class="card">
        <h3>{tc("operating system", "OS")}</h3>
        <dl>
          <dt>{tc("software version", "Running")}</dt>
          <dd>
            {/* i18n: slot = one of the two A/B system partitions (RAUC slots) */}
            {v.booted ? t("web888-ng {version}, slot {slot}", { version: v.current ?? "?", slot: v.booted }) : `web888-ng ${v.current ?? "?"}`}
          </dd>
          <dt>{t("Newest release")}</dt>
          <dd>
            {rel ? (
              <>
                {httpsOnly(rel.page) ? (
                  <a href={httpsOnly(rel.page)} target="_blank" rel="noopener">
                    {rel.version}
                  </a>
                ) : (
                  rel.version
                )}{" "}
                <span class="dim">
                  {rel.prerelease
                    ? t("({date}, {size}, pre-release)", { date: day(rel.published), size: mb(rel.size) })
                    : t("({date}, {size})", { date: day(rel.published), size: mb(rel.size) })}
                </span>
              </>
            ) : v.checked ? (
              t("none found")
            ) : (
              t("not looked yet")
            )}
          </dd>
          {/* i18n: "Checked": when the server last looked on GitHub for a new release */}
          <dt>{tc("update", "Checked")}</dt>
          <dd>
            {v.checked ? t("{when} ago", { when: ago(v.checked) }) : t("never")}
            {v.check_hours > 0 && v.enabled ? <span class="dim"> {t("(by itself every {n} h)", { n: v.check_hours })}</span> : null}
          </dd>
        </dl>
        {v.check_error && <p class="warn">{t("Looking for releases failed: {error}", { error: v.check_error })}</p>}
        {!v.enabled && <p class="warn">{t("Updates are off (Configuration: update.enabled).")}</p>}
        <p>
          <button onClick={() => void check()} disabled={!!busy || !v.enabled}>
            {busy === "check" ? t("Checking…") : t("Check for updates")}
          </button>{" "}
          {rel && v.newer && i.phase !== "done" && (
            <button class="primary" onClick={() => install(rel.version)} disabled={!!busy || running || !v.enabled}>
              {t("Install {version}", { version: rel.version })}
            </button>
          )}
          {rel && !v.newer && v.checked && <span class="ok">{t("Up to date.")}</span>}
        </p>
        {rel && !v.newer && i.phase === "idle" && (
          <p class="dim">
            {tx("{link} (into the other slot, as an update would).", {
              link: (
                <a
                  href="#"
                  onClick={(e) => {
                    e.preventDefault();
                    install(rel.version);
                  }}
                >
                  {t("Install {version} again", { version: rel.version })}
                </a>
              ),
            })}
          </p>
        )}
        {rel?.notes && (
          <details>
            <summary>{t("Release notes")}</summary>
            <pre class="notes">{rel.notes}</pre>
          </details>
        )}
      </section>
      {i.phase !== "idle" && (
        <section class="card">
          <h3>{t("Install {version}", { version: i.version })}</h3>
          {i.phase === "running" && (
            <>
              <progress max={100} value={i.percent} />
              <p>
                {i.percent} % · {i.step}
              </p>
              <p class="dim">{t("Streamed from the release and checked as it goes; the receiver keeps running.")}</p>
            </>
          )}
          {i.phase === "done" && (
            <>
              <p class="ok">
                {i.ended && i.started
                  ? t("Installed in {n} min. Reboot to start it.", { n: Math.round((i.ended - i.started) / 60) })
                  : t("Installed. Reboot to start it.")}
              </p>
              <p>
                <button class="primary" onClick={reboot} disabled={!!busy}>
                  {t("Reboot now")}
                </button>
              </p>
              <p class="dim">{t("The new system boots first, with three tries; once web888d runs for a minute it is kept. Settings stay.")}</p>
            </>
          )}
          {i.phase === "failed" && <p class="warn">{t("Failed: {error}. The running system is unchanged.", { error: i.error })}</p>}
          {i.log.length > 0 && (
            <details open={i.phase === "failed"}>
              <summary>RAUC</summary>
              <pre class="notes">{i.log.join("\n")}</pre>
            </details>
          )}
        </section>
      )}
      <section class="card">
        {/* i18n: root slot = one of the two A/B system partitions (RAUC slots); the update goes to the one not running */}
        <h3>{t("Root slots")}</h3>
        {v.status_error && <p class="warn">{v.status_error}</p>}
        <table>
          <thead>
            <tr>
              <th>{t("Slot")}</th>
              <th>{t("State")}</th>
              {/* i18n: Boot = the slot's boot status (good, bad, ...) */}
              <th>{tc("slot", "Boot")}</th>
              <th>{t("Version")}</th>
              <th>{t("Installed (UTC)")}</th>
            </tr>
          </thead>
          <tbody>
            {v.slots.map((s) => (
              <tr>
                <td>
                  {s.bootname ?? s.name} <span class="dim">{s.name}</span>
                </td>
                <td>{s.state ?? "–"}</td>
                <td class={s.boot_status === "bad" ? "warn" : ""}>{s.boot_status ?? "–"}</td>
                <td>{s.version ?? "–"}</td>
                <td>{s.installed ? s.installed.slice(0, 16).replace("T", " ") : "–"}</td>
              </tr>
            ))}
          </tbody>
        </table>
        <p class="dim">
          {t("An update goes into the slot not running; the old one stays as it was, to go back to.")}
        </p>
      </section>
      {msg && <p class={msg.ok ? "ok" : "warn"}>{msg.text}</p>}
    </div>
  );
}

/** Settings backup (a JSON file to download) and restore (one uploaded). */
function BackupCard() {
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const restore = async (f: File) => {
    setMsg(null);
    let text: string;
    try {
      text = await f.text();
      JSON.parse(text);
    } catch {
      setMsg({ ok: false, text: t("{file}: not a settings backup (JSON)", { file: f.name }) });
      return;
    }
    if (!confirm(t("Restore the settings from {file}? The configuration, the passwords and the own labels are replaced by the file's.", { file: f.name }))) return;
    setBusy(true);
    try {
      const r = await call<Changes & { labels: number | null; from: { server: string; created: number }; warnings?: string[] }>(
        "POST",
        "api/admin/restore",
        JSON.parse(text),
      );
      const when = new Date(r.from.created * 1000).toISOString().slice(0, 16).replace("T", " ");
      // i18n: the parts are joined with "; " into one report
      const parts = [t("Restored the settings saved by web888d {server} on {when} UTC", { server: r.from.server, when })];
      if (r.labels !== null) parts.push(tn("{n} own label", "{n} own labels", r.labels));
      if (r.restart.length) parts.push(t("restart web888d for: {what}", { what: r.restart.join(", ") }));
      if (r.warnings?.length) parts.push(t("left out (this server can't use them): {what}", { what: r.warnings.join("; ") }));
      setMsg({ ok: true, text: parts.join("; ") + "." });
    } catch (e) {
      setMsg({ ok: false, text: t("Not restored: {error}", { error: (e as Error).message }) });
    } finally {
      setBusy(false);
    }
  };
  return (
    <div class="cards">
      <section class="card">
        <h3>{t("Backup")}</h3>
        <p class="actions">
          <a href={href("api/admin/backup")} download>
            {t("Download the settings")}
          </a>
          <label class="file">
            {busy ? t("Restoring…") : t("Restore from a file")}{" "}
            <input
              type="file"
              accept=".json,application/json"
              disabled={busy}
              onChange={(e) => {
                const f = (e.currentTarget as HTMLInputElement).files?.[0];
                (e.currentTarget as HTMLInputElement).value = "";
                if (f) void restore(f);
              }}
            />
          </label>
        </p>
        {msg && <p class={msg.ok ? "ok" : "warn"}>{msg.text}</p>}
        <p class="dim">
          {t("One file with this page's configuration, the passwords (as hashes: keep the file private) and the own labels. The card's own settings (network, tunnels, SSH key) are in web888.txt on the card, not here.")}
        </p>
      </section>
    </div>
  );
}

interface BootLoader {
  available: boolean;
  state?: "current" | "update" | "unsupported";
  reason?: string;
  blocked?: string;
  slot?: string;
  shipped_version?: string;
  installed_spl?: string;
  installed_uboot?: string;
  shipped_spl?: string;
  shipped_uboot?: string;
  old_kept?: string;
}

/** The card's boot loader: written from the running slot's copy when the
 * owner asks (os docs/updates.md). */
function BootLoaderCard() {
  const [b, setB] = useState<BootLoader | null>(null);
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  usePoll(async () => {
    if (!busy) setB(await get<BootLoader>("api/admin/bootloader"));
  }, 30_000);
  if (!b) return null;
  const short = (h?: string) => (h ? h.slice(0, 12) : "?");
  const install = async () => {
    if (
      !confirm(
        // i18n: boot loader = the first software the unit runs at power-up (SPL + U-Boot on the SD card)
        t(
          "Write the boot loader to the card now?\n\nUnlike the system, the boot loader has no second copy to fall back to. If the unit loses power while it is written, or the new boot loader doesn't start, the unit won't boot until the card is fixed on a computer (rename boot.bin.old and u-boot.img.old back) or re-imaged. Download a settings backup first, and have a card reader at hand.\n\nThe receiver keeps running; the new boot loader starts at the next reboot.",
        ),
      )
    )
      return;
    setBusy(true);
    setMsg(null);
    try {
      const r = await call<{ output: string }>("POST", "api/admin/bootloader/install");
      setMsg({ ok: true, text: r.output.split("\n").pop() ?? t("done") });
      setB(await get<BootLoader>("api/admin/bootloader"));
    } catch (e) {
      setMsg({ ok: false, text: (e as Error).message });
    } finally {
      setBusy(false);
    }
  };
  return (
    <div class="cards">
      <section class="card">
        <h3>{t("Boot loader")}</h3>
        {!b.available || b.state === "unsupported" ? (
          <p class="dim">{t("Not updated from here: {reason}.", { reason: b.reason ?? "" })}</p>
        ) : (
          <>
            <dl>
              <dt>{t("On the card")}</dt>
              <dd>
                {b.state === "current" ? (
                  <span class="ok" title={t("SPL {spl}, U-Boot {uboot}", { spl: short(b.installed_spl), uboot: short(b.installed_uboot) })}>
                    {b.shipped_version ? t("this system's (web888-ng {version})", { version: b.shipped_version }) : t("this system's")}
                  </span>
                ) : (
                  <span class="warn">{t("another one")}</span>
                )}{" "}
                <span class="dim" hidden={b.state === "current"}>
                  {/* i18n: SPL = the first-stage boot loader (secondary program loader); the values are short hashes of the two files */}
                  {t("SPL {spl}, U-Boot {uboot}", { spl: short(b.installed_spl), uboot: short(b.installed_uboot) })}
                </span>
              </dd>
              {b.state === "update" && (
                <>
                  <dt>{t("This system's")}</dt>
                  <dd>
                    web888-ng {b.shipped_version ?? "?"}{" "}
                    <span class="dim">
                      {t("SPL {spl}, U-Boot {uboot}", { spl: short(b.shipped_spl), uboot: short(b.shipped_uboot) })}
                    </span>
                  </dd>
                </>
              )}
              {b.old_kept && (
                <>
                  <dt>{t("Kept")}</dt>
                  <dd class="dim">{t("boot.bin.old, u-boot.img.old (the one before)")}</dd>
                </>
              )}
            </dl>
            {b.state === "update" && (
              <>
                {b.blocked && <p class="warn">{t("Not now: {reason}.", { reason: b.blocked })}</p>}
                <p>
                  <button class="primary" onClick={() => void install()} disabled={busy || !!b.blocked}>
                    {busy ? t("Writing…") : t("Write it to the card…")}
                  </button>
                </p>
                <p class="dim">
                  {t("Not needed for the system to run: a newer boot loader comes with some releases (their notes say why). Be prepared to re-image the card if something unexpected happens.")}
                </p>
              </>
            )}
          </>
        )}
        {msg && <p class={msg.ok ? "ok" : "warn"}>{msg.text}</p>}
      </section>
    </div>
  );
}

type LogSource = "web888d" | "boot" | "kernel" | "setup";
// i18n: log sources; "System (this boot)" = the system log since the unit last booted; Kernel = the operating system kernel's log
const LOG_SOURCES: { id: LogSource; name: string }[] = [
  { id: "web888d", name: "web888d" },
  { id: "boot", name: N_("System (this boot)") },
  { id: "kernel", name: N_("Kernel") },
  { id: "setup", name: "web888-setup.log" },
];

interface Logs {
  source: LogSource;
  lines: string[];
  error?: string;
  sources: Record<LogSource, boolean>;
}

/** The system's logs: the last lines of one source, refreshed. */
function LogsPage() {
  const src = LOG_SOURCES.find((s) => s.id === part.value)?.id ?? "web888d";
  const setSrc = (s: LogSource) => (location.hash = `#/admin/logs/${s}`);
  const [n, setN] = useState(300);
  const [filter, setFilter] = useState("");
  const [follow, setFollow] = useState(true);
  const [logs, setLogs] = useState<Logs | null>(null);
  const [err, setErr] = useState("");
  const pre = useRef<HTMLPreElement>(null);
  usePoll(
    async () => {
      if (!follow && logs?.source === src) return;
      try {
        setLogs(await get<Logs>(`api/admin/logs?source=${src}&lines=${n}`));
        setErr("");
      } catch (e) {
        setErr((e as Error).message);
      }
    },
    5000,
  );
  // a new source or length: at once
  useEffect(() => {
    get<Logs>(`api/admin/logs?source=${src}&lines=${n}`)
      .then((l) => {
        setLogs(l);
        setErr("");
      })
      .catch((e: Error) => setErr(e.message));
  }, [src, n]);
  const f = filter.trim().toLowerCase();
  const lines = (logs?.source === src ? logs.lines : []).filter((l) => !f || l.toLowerCase().includes(f));
  useEffect(() => {
    if (follow && pre.current) pre.current.scrollTop = pre.current.scrollHeight;
  }, [logs, follow, filter]);
  const save = () => {
    const blob = new Blob([lines.join("\n") + "\n"], { type: "text/plain" });
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob);
    a.download = `web888-${src}-${new Date().toISOString().slice(0, 19).replace(/[:T]/g, "-")}.log`;
    a.click();
    URL.revokeObjectURL(a.href);
  };
  return (
    <div class="logs">
      <div class="logbar">
        <nav class="seg">
          {LOG_SOURCES.map((s) => (
            <button
              key={s.id}
              class={src === s.id ? "on" : ""} aria-pressed={!!(src === s.id)}
              disabled={logs ? !logs.sources[s.id] : false}
              title={logs && !logs.sources[s.id] ? t("not on this system") : ""}
              onClick={() => setSrc(s.id)}
            >
              {t(s.name)}
            </button>
          ))}
        </nav>
        <select aria-label={t("How many lines")} value={n} onChange={(e) => setN(Number((e.currentTarget as HTMLSelectElement).value))}>
          {[100, 300, 1000, 5000].map((k) => (
            <option value={k}>{t("{n} lines", { n: k })}</option>
          ))}
        </select>
        <input type="search" aria-label={t("Filter the lines")} placeholder={t("Filter")} value={filter} onInput={(e) => setFilter((e.currentTarget as HTMLInputElement).value)} />
        <label>
          <input type="checkbox" checked={follow} onChange={(e) => setFollow((e.currentTarget as HTMLInputElement).checked)} /> {t("Follow")}
        </label>
        <button onClick={save} disabled={!lines.length}>
          {t("Download")}
        </button>
      </div>
      {err && <p class="warn">{err}</p>}
      {logs?.error && logs.source === src && <p class="warn">{logs.error}</p>}
      {logs && logs.source === src && !logs.error && !lines.length && (
        <p class="dim">{logs.lines.length ? t("No line matches the filter.") : t("No lines yet.")}</p>
      )}
      <pre class="log" ref={pre}>
        {lines.join("\n")}
      </pre>
    </div>
  );
}

export function AdminApp() {
  const [auth, setAuth] = useState<Auth | null>(null);
  const [err, setErr] = useState("");
  const refresh = () => {
    loggedOut.value = false;
    get<Auth>("api/auth")
      .then(setAuth)
      .catch((e: Error) => setErr(e.message));
  };
  useEffect(refresh, []);
  // the tab bar scrolls sideways on a phone: keep the open tab in sight
  useEffect(() => {
    document.querySelector(".admin header nav .on")?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [tab.value, auth]);
  // a refused call: the login ended
  useEffect(() => {
    if (loggedOut.value) refresh();
  }, [loggedOut.value]);
  if (err) return <p class="warn admin-login">{err}</p>;
  if (!auth) return <p class="dim admin-login">{t("Loading…")}</p>;
  if (auth.role !== "admin") return <Login auth={auth} onDone={refresh} />;
  const logout = async () => {
    await call("POST", "api/logout").catch(() => {});
    refresh();
  };
  return (
    <div class="admin">
      <header>
        <strong>{t("web888d admin")}</strong>
        <nav aria-label={t("Admin pages")}>
          {TABS.map((tb) => (
            <button key={tb.id} class={tab.value === tb.id ? "on" : ""} aria-current={tab.value === tb.id ? "page" : undefined} onClick={() => (location.hash = `#/admin/${tb.id}`)}>
              {t(tb.name)}
            </button>
          ))}
        </nav>
        <span class="spacer" />
        <a href="#">{t("Receiver")}</a>
        <button onClick={() => void logout()}>{t("Log out")}</button>
      </header>
      <div class={`page ${NARROW.includes(tab.value) ? "narrow" : ""}`}>
        {tab.value === "status" && <StatusPage />}
        {tab.value === "clock" && <ClockPage />}
        {tab.value === "sessions" && <SessionsPage />}
        {tab.value === "config" && (
          <ConfigPage onRestart={() => void restart()} backup={<BackupCard />} />
        )}
        {tab.value === "labels" && <LabelsPage />}
        {tab.value === "info" && <InfoPage />}
        {tab.value === "passwords" && <PasswordsPage />}
        {tab.value === "update" && (
          <>
            <UpdatePage />
            <BootLoaderCard />
          </>
        )}
        {tab.value === "logs" && <LogsPage />}
      </div>
    </div>
  );
}
