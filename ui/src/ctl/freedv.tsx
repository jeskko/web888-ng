// SPDX-License-Identifier: GPL-3.0-or-later
// FreeDV digital voice (RADE V2) decoded in this browser from this
// receiver's audio (USB or LSB) and played in place of it: beside the waterfall,
// whether there is a signal and how good, which way to tune to one that is
// off, who sends it, the stations on the air (`/api/freedv/stations`: the FreeDV
// Reporter's, when the receiver's owner has it on), and the overs heard.

import { useEffect, useState } from "preact/hooks";
import { formatKhz } from "../fmt.ts";
import { t } from "../i18n.ts";
import { Light } from "./light.tsx";
import { FREEDV_KHZ, freedvDecodes, freedvFits, overTime, sortStations, type FreedvStations } from "../freedv.ts";
import { api, clearFreedv, freedvError, freedvNow, freedvOn, freedvOvers, freedvQuiet, pickFreedv, setFreedv, setFreedvQuiet, setFreedvSide, st, tune } from "../state.ts";

const hhmmss = (utc: number) => new Date(utc * 1000).toISOString().slice(11, 19);
const signed = (v: number) => (Math.round(v) < 0 ? "−" : "+") + Math.abs(Math.round(v));

/** How far the stations are that the reporter has named. */
const distances = new Map<string, number>();

/** Rows shown until "Show all". */
const FEW = 8;

/** The stations on the air, the likeliest to be heard first; a press tunes
 * to one. Asked for only while shown: the receiver follows the reporter as
 * long as somebody asks. */
function Stations() {
  const [d, setD] = useState<FreedvStations | null>(null);
  const [all, setAll] = useState(false);
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let gone = false;
    const load = async () => {
      let next = 10_000;
      if (!document.hidden) {
        try {
          const r = await fetch(api("api/freedv/stations"));
          const v = r.ok ? ((await r.json()) as FreedvStations) : null;
          if (gone) return;
          for (const s of v?.stations ?? []) if (s.km !== null) distances.set(s.call, s.km);
          setD(v);
          if (!v?.enabled) return; // not on this receiver
          next = v.connected ? 3000 : v.error ? 10_000 : 1000;
        } catch {
          // the receiver is away; the page says so elsewhere
        }
      }
      if (!gone) timer = setTimeout(load, next);
    };
    void load();
    return () => {
      gone = true;
      clearTimeout(timer);
    };
  }, []);
  if (!d?.enabled) return null;
  const list = sortStations(d.stations);
  const shown = all ? list : list.slice(0, FEW);
  return (
    <section class="freedv-stations" aria-label={t("Stations on the air")}>
      <h4>
        {t("Stations on the air")}{" "}
        <a href="https://qso.freedv.org" target="_blank" rel="noreferrer" title={t("Where FreeDV stations tell their frequency and whom they hear")}>
          FreeDV Reporter
        </a>
      </h4>
      {!d.connected ? (
        <p class="dim">{d.error ? t("The FreeDV Reporter doesn't answer.") : t("Loading…")}</p>
      ) : list.length === 0 ? (
        <p class="dim">{t("Nobody has transmitted in the last hour.")}</p>
      ) : (
        <table class="freedv-overs num">
          <thead>
            <tr>
              <th>{t("Station")}</th>
              <th>kHz</th>
              <th>km</th>
              <th title={t("The chance of hearing it here")}>{t("Chance")}</th>
              <th title={t("When it last transmitted")}>{t("Last")}</th>
            </tr>
          </thead>
          <tbody>
            {shown.map((s) => {
              const no = !freedvDecodes(s);
              return (
                <tr key={`${s.call} ${s.hz}`} class={`${s.tx ? "live" : ""} ${no ? "dim" : ""} ${st.value?.hz === s.hz ? "here" : ""}`}>
                  <td>
                    <button class="link" onClick={() => pickFreedv(s.hz, s.sideband ?? "usb")} title={no ? t("It sends {mode}, which isn't decoded here.", { mode: s.mode }) : t("Tune to it")}>
                      {s.call}
                    </button>
                  </td>
                  <td>
                    {formatKhz(s.hz).slice(0, -2)}
                    {s.sideband === "lsb" && " LSB"}
                  </td>
                  <td title={s.grid}>{s.km ?? "–"}</td>
                  <td>{no ? s.mode : <Light chance={s.chance} word />}</td>
                  <td>{s.tx ? t("now") : t("{n} min", { n: Math.max(1, Math.round(s.ago / 60)) })}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
      {d.connected && list.length > FEW && (
        <button class="link" aria-expanded={all} onClick={() => setAll(!all)}>
          {all ? t("Show fewer") : t("Show all {n}", { n: list.length })}
        </button>
      )}
    </section>
  );
}

export function FreedvPanel() {
  if (!freedvOn.value) return null;
  const s = st.value;
  const now = freedvNow.value;
  const ssb = s?.mode === "usb" || s?.mode === "lsb";
  // audio too high is a signal too low in LSB
  const up = s?.mode === "lsb" ? -1 : 1;
  return (
    <aside class="spots freedv">
      <div class="spots-bar">
        <strong>FreeDV</strong>
        <select value="" onChange={(e) => pickFreedv(Number(e.currentTarget.value))} title={t("The usual FreeDV frequencies")}>
          <option value="" disabled>
            {t("Frequency…")}
          </option>
          {FREEDV_KHZ.map((k) => (
            <option value={String(k * 1000)}>{k.toFixed(1)}</option>
          ))}
        </select>
        {(["usb", "lsb"] as const).map((m) => (
          <button class={s?.mode === m ? "on" : ""} aria-pressed={s?.mode === m} onClick={() => setFreedvSide(m)} title={t("The sideband. If the speech is garbled, try the other one.")}>
            {m.toUpperCase()}
          </button>
        ))}
        {/* i18n: over = one transmission of a conversation, from pressing the microphone button to letting go */}
        <button onClick={clearFreedv} title={t("Clear the list of overs")}>
          {t("Clear")}
        </button>
        <button class="close" onClick={() => setFreedv(false)} title={t("Stop decoding")} aria-label={t("Stop decoding")}>
          ✕
        </button>
      </div>
      <div class="spots-list">
        {freedvError.value && <p class="warn" role="alert">{freedvError.value}</p>}
        {s && !ssb && <p class="dim">{t("FreeDV is decoded in USB or LSB: choose one.")}</p>}
        {s && ssb && !freedvFits(s.lo, s.hi) && <p class="dim">{t("The passband cuts the signal: it takes 1000 to 1940 Hz.")}</p>}
        {ssb && !freedvError.value && (
          <p class="freedv-now" role="status">
            {!now ? (
              <span class="dim">{t("Loading the decoder…")}</span>
            ) : now.sync && !now.mistuned ? (
              <>
                <strong class="freedv-sync">{t("Decoding")}</strong>
                {now.call && (
                  <>
                    {" "}
                    <strong title={t("The call sign the signal itself carries")}>{now.call}</strong>
                  </>
                )}
                <span class="num" title={t("Signal to noise in 3 kHz, and how far the signal is from its place")}>
                  {" "}
                  {now.snr.toFixed(0)} dB · {signed(up * now.offset)} Hz
                </span>
              </>
            ) : now.mistuned ? (
              <>
                {up * now.mistuned > 0 ? t("A signal is there, but too high to decode.") : t("A signal is there, but too low to decode.")}{" "}
                {s && (
                  <button onClick={() => tune(s.hz + up * Math.round(now.offset))} title={t("Move the dial to the signal")}>
                    {t("Tune {hz} Hz", { hz: signed(up * now.offset) })}
                  </button>
                )}
              </>
            ) : (
              <span class="dim">{t("No FreeDV signal here.")}</span>
            )}
          </p>
        )}
        <Stations />
        <label title={t("Play nothing while no FreeDV signal is decoded; otherwise the radio's own sound")}>
          <input type="checkbox" checked={freedvQuiet.value} onChange={(e) => setFreedvQuiet(e.currentTarget.checked)} /> {t("Silence between overs")}
        </label>
        {freedvOvers.value.length > 0 && (
          <table class="freedv-overs num">
            <thead>
              <tr>
                <th>UTC</th>
                <th title={t("The call sign the signal itself carries: it takes some 5 to 15 seconds to receive")}>{t("Station")}</th>
                <th>kHz</th>
                <th>{t("Length")}</th>
                <th>SNR</th>
              </tr>
            </thead>
            <tbody>
              {freedvOvers.value.map((o) => (
                <tr key={o.from} class={o.live ? "live" : ""}>
                  <td>{hhmmss(o.from)}</td>
                  <td title={distances.has(o.call) ? `${distances.get(o.call)} km` : undefined}>{o.call || "–"}</td>
                  <td>{formatKhz(o.hz).slice(0, -2)}</td>
                  <td>{overTime(o)}</td>
                  <td>{o.snr.toFixed(0)} dB</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </aside>
  );
}
