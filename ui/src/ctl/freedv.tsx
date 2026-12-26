// SPDX-License-Identifier: GPL-3.0-or-later
// FreeDV digital voice (RADE V2) decoded in this browser from this
// receiver's audio (USB or LSB) and played in place of it: beside the waterfall,
// whether there is a signal and how good, which way to tune to one that is
// off, and the overs heard.

import { formatKhz } from "../fmt.ts";
import { t } from "../i18n.ts";
import { FREEDV_KHZ, freedvFits, overTime } from "../freedv.ts";
import { clearFreedv, freedvError, freedvNow, freedvOn, freedvOvers, freedvQuiet, pickFreedv, setFreedv, setFreedvQuiet, setFreedvSide, st, tune } from "../state.ts";

const hhmmss = (utc: number) => new Date(utc * 1000).toISOString().slice(11, 19);
const signed = (v: number) => (Math.round(v) < 0 ? "−" : "+") + Math.abs(Math.round(v));

export function FreedvCtl() {
  const on = freedvOn.value;
  return (
    <div class="group">
      <button class={on ? "on" : ""} aria-pressed={on} onClick={() => setFreedv(!on)} title={t("Decode FreeDV digital voice (RADE V2) in this browser and play it")}>
        FreeDV
      </button>
    </div>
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
        <label title={t("Play nothing while no FreeDV signal is decoded; otherwise the radio's own sound")}>
          <input type="checkbox" checked={freedvQuiet.value} onChange={(e) => setFreedvQuiet(e.currentTarget.checked)} /> {t("Silence between overs")}
        </label>
        {freedvOvers.value.length > 0 && (
          <table class="freedv-overs num">
            <thead>
              <tr>
                <th>UTC</th>
                <th>kHz</th>
                <th>{t("Length")}</th>
                <th>SNR</th>
              </tr>
            </thead>
            <tbody>
              {freedvOvers.value.map((o) => (
                <tr key={o.from} class={o.live ? "live" : ""}>
                  <td>{hhmmss(o.from)}</td>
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
