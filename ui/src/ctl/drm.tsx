// SPDX-License-Identifier: GPL-3.0-or-later
// DRM broadcasts decoded in this browser from the channel's I/Q and played
// in place of it: beside the waterfall, the station and its texts, how the
// reception is, the constellation, and the DRM broadcasts on the air now
// (`/api/markers?emission=drm`: EiBi's schedule).

import { useEffect, useRef, useState } from "preact/hooks";
import { drmCountry, drmLanguage, drmName, DRM_RATE, type DrmStation, type DrmStatus } from "../drm.ts";
import { formatKhz } from "../fmt.ts";
import { lang, t } from "../i18n.ts";
import { Light } from "./light.tsx";
import { api, audioRates, drmCells, drmError, drmHeard, drmNow, drmOn, drmSound, drmTune, drmTuned, pickDrm, setDrm, setDrmService, st } from "../state.ts";

/** The schedule's DRM broadcasts, by frequency; a press tunes to one. */
function Stations() {
  const [list, setList] = useState<DrmStation[] | null>(null);
  useEffect(() => {
    let gone = false;
    let timer = 0;
    let soon = 0;
    const load = async () => {
      let wait = 300_000;
      try {
        const r = await fetch(api("api/markers?lo=0&hi=32000000&src=eibi&emission=drm"));
        if (r.ok) {
          const d = (await r.json()) as { markers: DrmStation[]; pending?: number };
          if (!gone) setList(d.markers);
          // forecasts being worked out
          if (d.pending && soon++ < 12) wait = 5000;
        }
      } catch {
        // the receiver is away; the page says so elsewhere
      }
      if (!gone) timer = window.setTimeout(() => void load(), wait);
    };
    void load();
    return () => {
      gone = true;
      clearTimeout(timer);
    };
  }, []);
  if (!list) return null;
  return (
    <section class="freedv-stations" aria-label={t("On the air now")}>
      <h4 title={t("Shortwave broadcasts on the air now (EiBi schedules)")}>{t("On the air now")}</h4>
      {list.length === 0 ? (
        <p class="dim">{t("No DRM broadcast, by the schedule.")}</p>
      ) : (
        <table class="freedv-overs num">
          <thead>
            <tr>
              <th>kHz</th>
              <th>{t("Station")}</th>
              <th title={t("The chance of hearing it here")}>{t("Chance")}</th>
              <th>UTC</th>
            </tr>
          </thead>
          <tbody>
            {list.map((s) => (
              <tr key={`${s.hz} ${s.name}`} class={st.value?.hz === s.hz ? "here" : ""}>
                <td>
                  <button class="link" onClick={() => pickDrm(s.hz)} title={t("Tune to it")}>
                    {formatKhz(s.hz).slice(0, -4)}
                  </button>
                </td>
                <td title={s.note}>{s.name.replace(/ DRM$/, "")}</td>
                <td>
                  <Light chance={s.chance} broadcast word />
                </td>
                <td>{s.schedule}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </section>
  );
}

/** The audio's cells where they fell: tight clusters, a clean signal. */
function Constellation() {
  const box = useRef<HTMLCanvasElement>(null);
  const cells = drmCells.value;
  useEffect(() => {
    const c = box.current;
    const g = c?.getContext("2d");
    if (!c || !g) return;
    const n = c.width;
    g.clearRect(0, 0, n, n);
    const style = getComputedStyle(c);
    g.strokeStyle = style.borderColor;
    g.beginPath();
    g.moveTo(n / 2, 0);
    g.lineTo(n / 2, n);
    g.moveTo(0, n / 2);
    g.lineTo(n, n / 2);
    g.stroke();
    if (!cells) return;
    g.fillStyle = style.color;
    g.globalAlpha = 0.6;
    for (let i = 0; i + 1 < cells.length; i += 2) {
      const x = n / 2 + (cells[i] / 1.6) * (n / 2);
      const y = n / 2 - (cells[i + 1] / 1.6) * (n / 2);
      g.fillRect(x - 1, y - 1, 2, 2);
    }
    g.globalAlpha = 1;
  }, [cells]);
  // i18n: constellation = plot of a digital signal's received symbols
  return <canvas ref={box} class="drm-cells" width={220} height={220} role="img" aria-label={t("Constellation")} title={t("Constellation: the clearer the clusters, the cleaner the signal")} />;
}

function state(d: DrmStatus): { text: string; good: boolean } {
  const heard = d.services.find((s) => s.short === d.heard);
  const part = drmHeard.value;
  if (!d.locked || !d.mode) return { text: t("No DRM signal here."), good: false };
  if (!heard?.audio) return { text: d.fac > 0.5 ? t("A signal is there; waiting for its details…") : t("A signal is there, but too weak to decode."), good: false };
  if (heard.closed) return { text: t("The broadcast is encrypted."), good: false };
  if (!heard.audio.supported) return { text: t("This kind of sound isn't decoded here."), good: false };
  if (!drmSound.value) return { text: t("This receiver has no decoder for DRM's sound."), good: false };
  if (d.audio[1] === 0 && d.audio[0] < 30) return { text: t("Waiting for the sound…"), good: false };
  if (part === null || part < 0.02) return { text: t("The sound doesn't come through."), good: false };
  if (part < 0.97) return { text: t("The sound breaks up."), good: true };
  return { text: t("Decoding"), good: true };
}

export function DrmPanel() {
  if (!drmOn.value) return null;
  const s = st.value;
  const d = drmNow.value;
  const can = audioRates.value.includes(DRM_RATE);
  const tuned = !!s && drmTuned(s);
  const now = d && state(d);
  const main = d?.services.find((v) => v.short === d.heard) ?? d?.services[0];
  const sounds = d?.services.filter((v) => v.audio) ?? [];
  const about = main ? [drmLanguage(main, lang.value), drmCountry(main, lang.value)].filter(Boolean).join(" · ") : "";
  return (
    <aside class="spots drm">
      <div class="spots-bar">
        <strong>DRM</strong>
        <button class="close" onClick={() => setDrm(false)} title={t("Stop decoding")} aria-label={t("Stop decoding")}>
          ✕
        </button>
      </div>
      <div class="spots-list">
        {drmError.value && <p class="warn" role="alert">{drmError.value}</p>}
        {!can && <p class="dim">{t("DRM needs 24 kHz audio, which this receiver doesn't give now.")}</p>}
        {can && s && !tuned && (
          <p>
            {t("DRM is decoded from I/Q.")}{" "}
            <button onClick={drmTune}>{t("Receive I/Q")}</button>
          </p>
        )}
        {tuned && !drmError.value && (
          <>
            {main && (d?.mode || main.label) && (
              <div class="drm-station">
                <strong>{drmName(main)}</strong>
                {about && <span class="dim"> {about}</span>}
                {main.text && <p class="drm-text">{main.text}</p>}
              </div>
            )}
            {sounds.length > 1 && (
              <div class="drm-services" role="group" aria-label={t("Programmes")}>
                {sounds.map((v) => (
                  <button class={v.short === d?.heard ? "on" : ""} aria-pressed={v.short === d?.heard} onClick={() => setDrmService(v.short)}>
                    {drmName(v)}
                  </button>
                ))}
              </div>
            )}
            <p class="freedv-now" role="status">
              {now ? now.good ? <strong class="freedv-sync">{now.text}</strong> : <span class="dim">{now.text}</span> : <span class="dim">{t("Loading the decoder…")}</span>}
            </p>
            {d?.mode && (
              <div class="drm-signal">
                <Constellation />
                <dl class="num">
                  <dt title={t("Signal to noise in the broadcast's bandwidth")}>SNR</dt>
                  <dd>{d.snr.toFixed(0)} dB</dd>
                  <dt title={t("The robustness mode (A to D, D stands the most fading), the bandwidth and the modulation")}>{t("Mode")}</dt>
                  <dd>
                    {d.mode}
                    {d.khz && ` · ${d.khz} kHz`}
                    {d.qam && ` · ${d.qam}-QAM`}
                  </dd>
                  {main?.audio && (
                    <>
                      <dt>{t("Sound")}</dt>
                      <dd>
                        {main.audio.coding} {main.audio.kbps.toFixed(1)} kbit/s
                      </dd>
                    </>
                  )}
                  <dt title={t("How far apart the signal's paths arrive")}>{t("Echoes")}</dt>
                  <dd>{d.delay.toFixed(1)} ms</dd>
                  <dt title={t("How fast the signal fades")}>{t("Fading")}</dt>
                  <dd>{d.doppler.toFixed(1)} Hz</dd>
                  <dt title={t("How far the signal is from its place")}>{t("Offset")}</dt>
                  <dd>{d.offset.toFixed(1)} Hz</dd>
                  {d.time !== undefined && (
                    // as sent: UTC by the standard, local time from some
                    <>
                      <dt title={t("The time the station sends, to the minute")}>{t("Its clock")}</dt>
                      <dd>{new Date(d.time * 1000).toISOString().slice(0, 16).replace("T", " ")}</dd>
                    </>
                  )}
                </dl>
              </div>
            )}
          </>
        )}
        <Stations />
      </div>
    </aside>
  );
}
