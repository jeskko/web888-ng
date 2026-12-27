// SPDX-License-Identifier: GPL-3.0-or-later
// Space weather: a few figures in the status bar, which open the
// propagation panel, and the panel's section with all of it.

import { signal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import { t, tc } from "../i18n.ts";
import { briefText, dayName, kpLevel, scaleLevel, scaleWord, spaceNotes, type KpNow, type Space, type SpaceNow } from "../space.ts";
import { api } from "../state.ts";
import { propOpen } from "./prop.tsx";

/** How often the page asks (ms); sooner while newer figures are on their way. */
export const SPACE_EVERY = 300_000;
export const SPACE_SOON = 3_000;

const brief = signal<SpaceNow | null>(null);

/** Asks now and every so often while mounted, but not in a hidden tab. */
function useBrief() {
  useEffect(() => {
    let timer = 0;
    let soon = 0;
    let last = 0;
    let gone = false;
    const load = async () => {
      clearTimeout(timer);
      if (document.hidden) return;
      last = Date.now();
      let wait = SPACE_EVERY;
      try {
        const r = await fetch(api("api/spaceweather"));
        // (an older receiver has none, or a login is needed first)
        if (r.ok) {
          brief.value = (await r.json()) as SpaceNow;
          if (brief.value.pending && soon++ < 5) wait = SPACE_SOON;
          else soon = 0;
        }
      } catch {
        // the bar keeps the last figures
      }
      if (!gone) timer = window.setTimeout(load, wait);
    };
    const shown = () => {
      if (!document.hidden && Date.now() - last > SPACE_EVERY) void load();
    };
    document.addEventListener("visibilitychange", shown);
    void load();
    return () => {
      gone = true;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", shown);
    };
  }, []);
}

/** "SFI 96 · A 14 · Kp 1.3", and a storm's or blackout's mark. */
export function SpaceBar() {
  useBrief();
  const s = brief.value;
  if (!s?.enabled) return null;
  const { figures, alerts } = briefText(s);
  if (figures.length + alerts.length === 0) return null;
  return (
    <button
      type="button"
      class="link space-bar"
      aria-haspopup="dialog"
      onClick={() => (propOpen.value = true)}
      title={t("Space weather (NOAA): the solar flux (SFI), yesterday's planetary A index and the planetary K index now; a storm or radio blackout shows as R, S or G with its strength, 1 to 5. Click for more, and for the propagation forecast.")}
    >
      {figures.join(" · ")}
      {alerts.map((a) => (
        <span key={a} class="warn">
          {" "}
          {a}
        </span>
      ))}
    </button>
  );
}

/** The planetary K index, three hours a bar. */
function KpChart({ kp }: { kp: NonNullable<Space["kp"]> }) {
  const now = kp.findLastIndex((b) => !b.forecast);
  return (
    <figure class="kp">
      <figcaption>
        {t("Planetary K index (Kp), 3 hours a bar")} <span class="dim">{t("paler: forecast; from 5 up a geomagnetic storm")}</span>
      </figcaption>
      <div class="kp-plot">
        <span class="kp-storm" aria-hidden="true">
          <i>5</i>
        </span>
        {kp.map((b, i) => {
          const h = b.time.slice(11, 13);
          const what = b.forecast ? t("{day} {hour} UTC: Kp {kp}, forecast", { day: dayName(b.time), hour: h, kp: b.kp.toFixed(1) }) : t("{day} {hour} UTC: Kp {kp}", { day: dayName(b.time), hour: h, kp: b.kp.toFixed(1) });
          return (
            <span key={b.time} class={`kp-slot${h === "00" ? " day" : ""}`} title={what}>
              <span class={`kp-bar ${kpLevel(b.kp)}${b.forecast ? " later" : ""}`} style={{ height: `${Math.max(2, (b.kp / 9) * 100).toFixed(0)}%` }}>
                {i === now && <b>{b.kp.toFixed(1)}</b>}
              </span>
              {h === "00" && <i class="kp-day">{dayName(b.time)}</i>}
              <span class="sr-only">{what}</span>
            </span>
          );
        })}
      </div>
    </figure>
  );
}

/** NOAA's three scales: now, and the chances of the next days. */
function Scales({ c }: { c: NonNullable<Space["scales"]> }) {
  const pct = (v: number | null) => (v === null ? "–" : `${v} %`);
  const row = (k: "r" | "s" | "g", name: string, what: string, day: (d: (typeof c.days)[number]) => string) => (
    <tr>
      <th title={what}>{name}</th>
      <td>
        <span class={`disc ${scaleLevel(c[k])}`} aria-hidden="true" /> {k.toUpperCase()}
        {c[k]} <span class="dim">{scaleWord(c[k])}</span>
      </td>
      {c.days.map((d) => (
        <td key={d.date}>{day(d)}</td>
      ))}
    </tr>
  );
  return (
    <table class="space-scales">
      <thead>
        <tr>
          <th />
          <th>{t("now")}</th>
          {c.days.map((d) => (
            <th key={d.date}>{dayName(d.date)}</th>
          ))}
        </tr>
      </thead>
      <tbody>
        {row("r", t("Radio blackout"), t("Solar flares absorb HF on the sunlit side of the Earth. The days: the chance of a flare that strong (R1 or more)."), (d) => pct(d.r1_pct))}
        {row("s", t("Radiation storm"), t("Protons from the Sun absorb HF over the polar regions. The days: the chance of a storm (S1 or more)."), (d) => pct(d.s1_pct))}
        {row("g", t("Geomagnetic storm"), t("Disturbs the ionosphere, most near the auroral zones. The days: the strongest storm forecast."), (d) => (d.g === null ? "–" : `G${d.g}`))}
      </tbody>
    </table>
  );
}

/** The panel's section. */
export function SpaceSection({ s, kp, thin }: { s: Space; kp: KpNow | null; thin: string[] }) {
  const notes = spaceNotes(s, kp, thin);
  const facts: [string, string, string][] = [];
  if (s.indices) {
    facts.push([t("Solar flux (SFI)"), `${Math.round(s.indices.sfi)}`, t("The Sun's radio noise at 10.7 cm: the higher, the better the high bands. About 70 at the solar cycle's minimum, over 150 near its maximum.")]);
    if (s.indices.a !== null) facts.push([t("A index"), `${Math.round(s.indices.a)}`, t("How disturbed the Earth's magnetic field was over the whole of yesterday (planetary): quiet below 8, a storm from 30.")]);
  }
  if (s.xray) {
    const f = s.xray.flare && s.xray.flare_time ? ` (${t("last flare {class} at {time} UTC", { class: s.xray.flare, time: s.xray.flare_time.slice(11, 16) })})` : "";
    facts.push([t("Solar X-rays"), `${s.xray.class}${f}`, t("By flare class: A, B, C, M, X, each ten times the one before. From M1 a radio blackout.")]);
  }
  if (s.wind_kms || s.bz_nt) {
    const v = [s.wind_kms && `${Math.round(s.wind_kms.value)} km/s`, s.bz_nt && `Bz ${Math.round(s.bz_nt.value)} nT`].filter(Boolean).join(", ");
    facts.push([t("Solar wind"), v, t("Usually 300 to 500 km/s. Bz is its magnetic field's north-south part: negative (south) lets the wind disturb the Earth's field.")]);
  }
  if (s.aurora_pct) facts.push([t("Aurora here"), `${Math.round(s.aurora_pct.here)} %`, t("The chance of aurora overhead at the receiver (NOAA's OVATION model). Signals through it are weak and fluttery.")]);
  if (s.absorbed_mhz) {
    const d = s.absorbed_mhz.here;
    facts.push([t("Absorption here"), d < 1 ? tc("absorption", "none") : t("up to {mhz} MHz", { mhz: Math.round(d) }), t("The highest frequency that solar X-rays or protons weaken by 1 dB or more on the way through the D layer over the receiver (NOAA's D-RAP model).")]);
  }
  return (
    <section class="space">
      <h4>{t("Space weather")}</h4>
      {notes.map((n) => (
        <p key={n}>{n}</p>
      ))}
      {s.scales && <Scales c={s.scales} />}
      {facts.length > 0 && (
        <dl class="space-facts">
          {facts.map(([k, v, what]) => (
            <div key={k} title={what}>
              <dt>{k}</dt>
              <dd>{v}</dd>
            </div>
          ))}
        </dl>
      )}
      {s.kp && <KpChart kp={s.kp} />}
      <p class="dim prop-basis">
        {t("From NOAA's Space Weather Prediction Center. The forecast above is for undisturbed days and doesn't follow it.")}
        {s.errors && s.errors.length > 0 && ` ${s.errors.join("; ")}`}
      </p>
    </section>
  );
}
