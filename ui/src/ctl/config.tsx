// SPDX-License-Identifier: GPL-3.0-or-later
// The listener's own settings in one place: the language, their name and
// whether their frequency is shared, the data saver, the waterfall's
// colours and time marks, and the frequency labels. All remembered in
// this browser (the name and sharing also go to the server). Opened from
// the header's Config button (`#config`); the phone has them in its own
// sheets (ctl/mobile.tsx).

import { signal } from "@preact/signals";
import { announceDecodes, setAnnounceDecodes } from "./speak.ts";
import { useDialog } from "../a11y.ts";
import { useEffect } from "preact/hooks";
import { cssGradient, PALETTE_NAMES, type Palette } from "../view/colormap.ts";
import { NAME_MAX } from "../proto.ts";
import { AWAKE_MODES, type AwakeMode } from "../awake.ts";
import { awakeMode, canAwake, dataSaver, myName, palette, setAwake, setDataSaver, setName, setPalette, setShare, setWfTimes, st, touchDevice, wfTimes } from "../state.ts";
import { languages, langPref, N_, setLanguage, t } from "../i18n.ts";
import { LabelOptions } from "./labels.tsx";

export const configOpen = signal(location.hash === "#config");

// i18n: names of waterfall colour palettes
export const PALETTE_LABELS: Record<Palette, string> = {
  web888: N_("Default"),
  // i18n: the default colours, but brighter at every step for stronger signals (also with colour blindness)
  even: N_("Even brightness (colour-blind safe)"),
  // i18n: Viridis: a perceptually uniform colour scale that people with colour blindness see as well
  viridis: N_("Viridis (colour-blind safe)"),
  heat: N_("Heat"),
  phosphor: N_("Phosphor"),
  grey: N_("Grey"),
};

// i18n: how long a phone's screen is kept on
const AWAKE_LABELS: Record<AwakeMode, string> = {
  off: N_("No"),
  // i18n: (keep the screen on) for 30 minutes from the last touch
  "30": N_("30 minutes from the last touch"),
  play: N_("As long as it plays"),
};

/** The language, the name and sharing, reading out, a phone's screen. */
export function GeneralConfig() {
  const s = st.value;
  return (
    <div class="user-config">
      <label class="config-row">
        {t("Language")}
        <select class="lang" value={langPref.value} onChange={(e) => void setLanguage(e.currentTarget.value)}>
          <option value="">{t("Automatic (the browser's)")}</option>
          {languages.value.map((l) => (
            <option key={l.code} value={l.code} lang={l.code}>
              {l.name}
            </option>
          ))}
        </select>
      </label>
      <label class="config-row" title={t("Shown to the other listeners (at most {n} characters)", { n: NAME_MAX })}>
        {t("Callsign or nickname")}
        <input
          type="text"
          class="name"
          maxLength={NAME_MAX}
          placeholder={t("callsign")}
          value={myName.value}
          onChange={(e) => setName(e.currentTarget.value)}
          onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()}
        />
      </label>
      {s && (
        <label class="config-check">
          <input type="checkbox" class="share" checked={s.share} onChange={(e) => setShare(e.currentTarget.checked)} />
          <span>
            {t("Share my frequency")}
            <span class="hint">
              {s.share ? t("others see it on their scale and may listen along while they wait for a receiver") : t("private: others see that you are here, not where")}
            </span>
          </span>
        </label>
      )}
      <label class="config-check" title={t("a screen reader speaks new CW, RTTY, PSK and JS8 text every few seconds")}>
        <input type="checkbox" class="speak" checked={announceDecodes.value} onChange={(e) => setAnnounceDecodes(e.currentTarget.checked)} />
        <span>
          {t("Read out decoded text")}
          <span class="hint">{t("for screen readers")}</span>
        </span>
      </label>
      {touchDevice && (
        <>
          <label class="config-row">
            {t("Keep the screen on")}
            <select class="awake" disabled={!canAwake} value={canAwake ? awakeMode.value : "off"} onChange={(e) => setAwake(e.currentTarget.value as AwakeMode)}>
              {AWAKE_MODES.map((m) => (
                <option key={m} value={m}>
                  {t(AWAKE_LABELS[m])}
                </option>
              ))}
            </select>
          </label>
          <span class="hint">
            {canAwake
              ? t("Only while audio plays. When the screen locks, the audio and the decoders may stop.")
              : isSecureContext
                ? t("This browser can't do it.")
                : t("Works only when the page is opened over HTTPS.")}
          </span>
        </>
      )}
    </div>
  );
}

/** The waterfall's: colours, time marks, the data saver. */
export function WaterfallConfig() {
  const p = palette.value;
  return (
    <div class="user-config">
      <label class="config-row">
        {t("Colours")}
        <span class="config-palette">
          <span class="swatch" style={{ backgroundImage: cssGradient(p) }} />
          <select class="palette" value={p} onChange={(e) => setPalette(e.currentTarget.value as Palette)}>
            {PALETTE_NAMES.map((n) => (
              <option key={n} value={n}>
                {t(PALETTE_LABELS[n])}
              </option>
            ))}
          </select>
        </span>
      </label>
      <label class="config-check">
        <input type="checkbox" class="times" checked={wfTimes.value} onChange={(e) => setWfTimes(e.currentTarget.checked)} />
        <span>
          {t("Time marks")}
          <span class="hint">{t("UTC down the waterfall's left edge")}</span>
        </span>
      </label>
      <label class="config-check" title={t("half the waterfall lines a second and a bin for every two pixels (about a quarter of its data)")}>
        <input type="checkbox" class="saver" checked={dataSaver.value} onChange={(e) => setDataSaver(e.currentTarget.checked)} />
        <span>
          {t("Data saver")}
          <span class="hint">{t("a coarser waterfall for a quarter of the data")}</span>
        </span>
      </label>
    </div>
  );
}

/** All of them. */
export function ConfigBody() {
  return (
    <>
      <GeneralConfig />
      <h4>{t("Waterfall")}</h4>
      <WaterfallConfig />
      <h4>{t("Labels")}</h4>
      <div class="user-config">
        <LabelOptions />
      </div>
    </>
  );
}

/** The header's button. */
export function ConfigCtl() {
  return (
    <div class="group">
      <button class={configOpen.value ? "on" : ""} aria-expanded={configOpen.value} aria-haspopup="dialog" onClick={() => (configOpen.value = !configOpen.value)} title={t("Your settings: language, name, sharing, data saver, waterfall colours, labels")}>
        {t("Config")}
      </button>
    </div>
  );
}

/** The settings in a box over the page; Escape or a click outside closes it. */
export function ConfigPanel() {
  const open = configOpen.value;
  const box = useDialog(open, () => (configOpen.value = false));
  if (!open) return null;
  return (
    <div ref={box} class="overlay keyhelp" role="dialog" aria-modal="true" aria-label={t("Configuration")} onClick={(e) => e.target === e.currentTarget && (configOpen.value = false)}>
      <div class="keyhelp-box info-box config-box">
        <button class="info-x" onClick={() => (configOpen.value = false)} title={t("Close (Escape)")} aria-label={t("Close (Escape)")}>
          ✕
        </button>
        <h3>{t("Configuration")}</h3>
        <ConfigBody />
        <p class="hint">{t("Kept in this browser.")}</p>
      </div>
    </div>
  );
}
