// SPDX-License-Identifier: GPL-3.0-or-later
// Who calls whom on PACTOR, from this receiver's audio in this browser:
// beside the waterfall, the latest call first. What stations send isn't
// decoded.

import { N_, t } from "../i18n.ts";
import { formatKhz } from "../fmt.ts";
import type { PactorCall } from "../pactor.ts";
import { clearPactor, pactorCalls, pactorError, pactorOn, pactorSide, setPactor, st } from "../state.ts";

// i18n: what a PACTOR station sent: a call to one station, the same in the robust mode, or that it is free to be called
const KINDS: Record<PactorCall["kind"], string> = {
  call: N_("call"),
  robust: N_("robust call"),
  free: N_("free"),
};

const hhmmss = (utc: number) => new Date(utc * 1000).toISOString().slice(11, 19);

function Row({ c }: { c: PactorCall }) {
  return (
    <div class="hfdl-msg">
      <div class="rtty-head">
        <span class="num">{hhmmss(c.utc)}</span> <span class="num">{formatKhz(c.rf).slice(0, -1)}</span> <span class="hfdl-kind">{t(KINDS[c.kind])}</span>
        {c.times > 1 && (
          <span class="dim num" title={t("Times heard")}>
            {" "}
            ×{c.times}
          </span>
        )}
        <span class="dim num" title={t("SNR in 2500 Hz")}>
          {" "}
          · {c.snr.toFixed(0)} dB
        </span>
      </div>
      <div class="hfdl-item">
        {c.from ? <strong>{c.from}</strong> : <span class="dim" title={t("The caller names itself only after an answer")}>?</span>}
        {c.to && <> → {c.to}</>}
      </div>
    </div>
  );
}

export function PactorPanel() {
  if (!pactorOn.value) return null;
  const list = pactorCalls.value;
  const s = st.value;
  return (
    <aside class="spots pactor">
      <div class="spots-bar">
        <strong>PACTOR</strong>
        <span class="dim num" title={t("Calls heard")}>
          {list.length}
        </span>
        <button onClick={clearPactor} title={t("Clear the list")}>
          {t("Clear")}
        </button>
        <button class="close" onClick={() => setPactor(false)} title={t("Stop decoding")} aria-label={t("Stop decoding")}>
          ✕
        </button>
      </div>
      <div class="spots-list">
        {pactorError.value && <p class="warn" role="alert">{pactorError.value}</p>}
        {s && pactorSide(s.mode) === null && <p class="dim">{t("PACTOR is decoded in USB and LSB.")}</p>}
        {list.length === 0 ? (
          <p class="dim">{t("Nothing yet. Calls are found anywhere in the passband. A call names the station called; its caller is known once it has been answered. Only who calls whom is shown, never what they send.")}</p>
        ) : (
          list.map((c) => <Row key={c.key} c={c} />)
        )}
      </div>
    </aside>
  );
}
