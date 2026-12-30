// SPDX-License-Identifier: GPL-3.0-or-later
// "Show data" of the VARA and packet panels (../framedata.ts): the box to tick,
// where the owner allows it, and the frames while it is ticked.

import { t } from "../i18n.ts";
import { formatKhz } from "../fmt.ts";
import { type DataFrame, readable } from "../framedata.ts";
import { RECEPTION_NOTICE } from "../privacy.ts";
import { dataAllowed } from "../state.ts";

const hhmmss = (utc: number) => new Date(utc * 1000).toISOString().slice(11, 19);

export function DataBox({ on, set }: { on: boolean; set: (on: boolean) => void }) {
  if (!dataAllowed.value) return null;
  return (
    <label title={t("What the stations send, from now on, for tests. It may be private. It stays in this page and is gone when you untick this.")}>
      <input type="checkbox" checked={on} onChange={(e) => set((e.target as HTMLInputElement).checked)} /> {t("Show data")}
    </label>
  );
}

function Frame({ f }: { f: DataFrame }) {
  const { text, hex } = readable(f.data);
  return (
    <div class="hfdl-msg">
      <div class="rtty-head">
        <span class="num">{hhmmss(f.utc)}</span> <span class="num">{formatKhz(f.rf).slice(0, -1)}</span>{" "}
        {f.from && (
          <>
            <strong>{f.from}</strong>
            {f.to && ` → ${f.to}`}{" "}
          </>
        )}
        <span class="dim num">
          {f.what} · {f.bytes} B{f.compressed && ` · ${f.expanded ? t("compressed") : t("compressed, not expanded")}`}
        </span>
      </div>
      <pre class={hex ? "rtty-text dim" : "rtty-text"}>{text}</pre>
    </div>
  );
}

export function DataFrames({ on, list }: { on: boolean; list: DataFrame[] }) {
  if (!on) return null;
  return (
    <section class="frame-data" aria-label={t("Data")}>
      <h4>{t("Data")}</h4>
      {list.length === 0 ? (
        <>
          <p class="dim">{t("Nothing since you ticked Show data.")}</p>
          <p class="dim">{t(RECEPTION_NOTICE)}</p>
        </>
      ) : (
        list.map((f) => <Frame key={f.key} f={f} />)
      )}
    </section>
  );
}
