// SPDX-License-Identifier: GPL-3.0-or-later
// 2G ALE decoded in this browser from this receiver's audio (USB): beside
// the waterfall, each transmission, newest first: who calls whom, who
// sounds, and the messages and commands between.

import { N_, t } from "../i18n.ts";
import { ALE_CHANNELS, aleGroup, type AleMsg } from "../ale.ts";
import { formatKhz } from "../fmt.ts";
import { aleError, aleMsgs, aleOn, clearAle, pickAle, setAle, st } from "../state.ts";

// i18n: ALE = automatic link establishment (HF radios calling each other); sounding = a station's periodic transmission of only its own address, for others to judge the channel by; part = only part of a transmission was heard
const KINDS: Record<AleMsg["kind"], string> = {
  call: N_("call"),
  sound: N_("sounding"),
  part: N_("part"),
};

const hhmmss = (utc: number) => new Date(utc * 1000).toISOString().slice(11, 19);

function To({ a }: { a: string }) {
  const g = aleGroup(a);
  if (!g) return <strong>{a}</strong>;
  const text =
    g.who === "all"
      ? g.ending
        ? // i18n: an ALE call to every station whose address ends with a letter
          t("all ending with {x}", { x: g.ending })
        : t("all stations")
      : g.ending
        ? // i18n: an ALE call any station may answer whose address ends with these letters
          t("any ending with {x}", { x: g.ending })
        : t("any station");
  return <strong title={a}>{text}</strong>;
}

function Row({ m }: { m: AleMsg }) {
  return (
    <div class={`hfdl-msg${m.done ? "" : " on"}`}>
      <div class="rtty-head">
        <span class="num">{hhmmss(m.utc)}</span> <span class="num">{formatKhz(m.rf).slice(0, -1)}</span> <span class="hfdl-kind">{t(KINDS[m.kind])}</span>
        {m.times > 1 && (
          <span class="dim num" title={t("Soundings heard")}>
            {" "}
            ×{m.times}
          </span>
        )}
        <span class="dim num" title={t("SNR in 2500 Hz, and words read of those sent")}>
          {" "}
          · {m.snr.toFixed(0)} dB · {m.words - m.lost}/{m.words}
        </span>
      </div>
      <div class="hfdl-item">
        <strong>{m.from ?? (m.kind === "part" || m.done ? "?" : "…")}</strong>
        {m.to.map((a, i) => (
          <>
            {i === 0 ? " → " : ", "}
            <To a={a} />
          </>
        ))}
        {m.open === false && m.kind === "call" && (
          <span class="dim" title={t("The call ends without waiting for an answer (TWAS)")}>
            {" "}
            · {t("ends the link")}
          </span>
        )}
        {m.cmd.length > 0 && <span class="dim"> · {m.cmd.join(", ")}</span>}
      </div>
      {m.msg.map((x) => (
        <div class="hfdl-item hfdl-text">{x}</div>
      ))}
    </div>
  );
}

export function AlePanel() {
  if (!aleOn.value) return null;
  const msgs = aleMsgs.value;
  const s = st.value;
  return (
    <aside class="spots ale">
      <div class="spots-bar">
        <strong>ALE</strong>
        <select value="" onChange={(e) => pickAle(1000 * Number((e.target as HTMLSelectElement).value))} title={t("Amateur ALE channels (USB); others use their own")}>
          <option value="" disabled>
            {t("Channel…")}
          </option>
          {ALE_CHANNELS.map((k) => (
            <option value={String(k)}>{k.toFixed(1)}</option>
          ))}
        </select>
        <span class="dim num">{msgs.length}</span>
        <button onClick={clearAle} title={t("Clear the list")}>
          {t("Clear")}
        </button>
        <button class="close" onClick={() => setAle(false)} title={t("Stop decoding")} aria-label={t("Stop decoding")}>
          ✕
        </button>
      </div>
      <div class="spots-list">
        {aleError.value && <p class="warn" role="alert">{aleError.value}</p>}
        {s && s.mode !== "usb" && <p class="dim">{t("ALE is decoded in USB.")}</p>}
        {msgs.length === 0 ? (
          <p class="dim">
            {/* i18n: soundings = an ALE station's periodic transmissions of its own address */}
            {t("Nothing yet. Tune to an ALE channel in USB: stations call and sound for some seconds at a time, soundings often once an hour. The dial may be up to 400 Hz off.")}
          </p>
        ) : (
          msgs.map((m) => <Row key={m.key} m={m} />)
        )}
      </div>
    </aside>
  );
}
