// SPDX-License-Identifier: GPL-3.0-or-later
// Who is on VARA HF, from this receiver's audio in this browser (USB):
// beside the waterfall, the stations heard, the latest first, with where
// they are and whom they call. What they send each other is shown only with
// "Show data" (framedata.tsx).

import { N_, t } from "../i18n.ts";
import { bearing, distanceKm, gridToLatLon } from "../geo.ts";
import { formatKhz } from "../fmt.ts";
import { DataBox, DataFrames } from "./framedata.tsx";
import { VARA_CHANNELS, type VaraStation } from "../vara.ts";
import { clearVara, mapInfo, pickVara, setVara, showVaraData, st, varaError, varaFrames, varaHeard, varaOn, varaShow } from "../state.ts";

// i18n: what a VARA (HF data modem) station sent last: CQ and beacon to everybody, a call to one station, the opening of a link
const KINDS: Record<VaraStation["kind"], string> = {
  beacon: N_("beacon"),
  cq: "CQ",
  to: N_("call"),
  open: N_("opens a link"),
};

const hhmmss = (utc: number) => new Date(utc * 1000).toISOString().slice(11, 19);

function Row({ s, locator }: { s: VaraStation; locator: string }) {
  const rx = locator ? gridToLatLon(locator) : null;
  const at = s.pos ?? (s.grid ? gridToLatLon(s.grid) : null);
  return (
    <div class="hfdl-msg">
      <div class="rtty-head">
        <span class="num">{hhmmss(s.utc)}</span> <span class="num">{formatKhz(s.rf).slice(0, -1)}</span> <span class="hfdl-kind">{t(KINDS[s.kind])}</span>
        {s.times > 1 && (
          <span class="dim num" title={t("Times heard")}>
            {" "}
            ×{s.times}
          </span>
        )}
        <span class="dim num" title={t("SNR in 2500 Hz, and the link's bandwidth")}>
          {" "}
          · {s.snr.toFixed(0)} dB · {s.bw} Hz
        </span>
      </div>
      <div class="hfdl-item">
        <strong>{s.call}</strong>
        {s.to && ` → ${s.to}`}
        <span class="dim num">
          {s.grid && ` · ${s.grid}`}
          {rx && at && ` · ${Math.round(distanceKm(rx, at))} km ${Math.round(bearing(rx, at))}°`}
        </span>
      </div>
    </div>
  );
}

export function VaraPanel() {
  if (!varaOn.value) return null;
  const { stations, traffic, last } = varaHeard.value;
  const s = st.value;
  const locator = mapInfo.value?.locator ?? "";
  return (
    <aside class="spots vara">
      <div class="spots-bar">
        <strong>VARA</strong>
        <select value="" onChange={(e) => pickVara(1000 * Number((e.target as HTMLSelectElement).value))} title={t("Where chat programs (VarAC) call and send beacons (USB)")}>
          <option value="" disabled>
            {t("Channel…")}
          </option>
          {VARA_CHANNELS.map((k) => (
            <option value={String(k)}>{k}</option>
          ))}
        </select>
        <span class="dim num" title={t("Stations heard")}>
          {stations.length}
        </span>
        {traffic > 0 && (
          // i18n: VARA data blocks between stations, of which only the number is shown; {what}: "2300 Hz L4, 88 B"
          <span class="dim num" title={t("Data blocks between stations. The last: {what}", { what: last })}>
            +{traffic}
          </span>
        )}
        <DataBox on={varaShow.value} set={showVaraData} />
        <button onClick={clearVara} title={t("Clear the list")}>
          {t("Clear")}
        </button>
        <button class="close" onClick={() => setVara(false)} title={t("Stop decoding")} aria-label={t("Stop decoding")}>
          ✕
        </button>
      </div>
      <div class="spots-list">
        <DataFrames on={varaShow.value} list={varaFrames.value} />
        {varaError.value && <p class="warn" role="alert">{varaError.value}</p>}
        {s && s.mode !== "usb" && <p class="dim">{t("VARA is decoded in USB.")}</p>}
        {stations.length === 0 ? (
          <p class="dim">
            {t("Nothing yet. Beacons and calls come minutes apart. The dial must be within 60 Hz of the stations' own.")}
          </p>
        ) : (
          stations.map((x) => <Row key={x.key} s={x} locator={locator} />)
        )}
      </div>
    </aside>
  );
}
