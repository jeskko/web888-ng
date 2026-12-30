// SPDX-License-Identifier: GPL-3.0-or-later
// Who is on packet radio, from this receiver's audio in this browser: beside
// the waterfall, the stations heard, the latest first, with where they are
// (APRS) and whom they call. What they send isn't decoded.

import { N_, t } from "../i18n.ts";
import { bearing, distanceKm, gridToLatLon } from "../geo.ts";
import { formatKhz } from "../fmt.ts";
import { PACKET_CHANNELS, type PacketStation } from "../packet.ts";
import { clearPacket, mapInfo, packetError, packetOn, packetSide, packetStations, pickPacket, setPacket, st } from "../state.ts";

// i18n: what a packet radio station sent last: a beacon to everybody, a call to one station, data within a link
const KINDS: Record<PacketStation["kind"], string> = {
  beacon: N_("beacon"),
  call: N_("call"),
  link: N_("in a link"),
};

const hhmmss = (utc: number) => new Date(utc * 1000).toISOString().slice(11, 19);

function Row({ s, locator }: { s: PacketStation; locator: string }) {
  const rx = locator ? gridToLatLon(locator) : null;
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
        <span class="dim num" title={t("SNR in 2500 Hz")}>
          {" "}
          · {s.snr.toFixed(0)} dB
        </span>
      </div>
      <div class="hfdl-item">
        <strong>{s.call}</strong> → {s.to}
        {s.via && <span title={t("The digipeater that repeated it")}> · {t("via {call}", { call: s.via })}</span>}
        {rx && s.pos && (
          <span class="dim num">
            {" "}
            · {Math.round(distanceKm(rx, s.pos))} km {Math.round(bearing(rx, s.pos))}°
          </span>
        )}
      </div>
    </div>
  );
}

export function PacketPanel() {
  if (!packetOn.value) return null;
  const list = packetStations.value;
  const s = st.value;
  const locator = mapInfo.value?.locator ?? "";
  return (
    <aside class="spots packet">
      <div class="spots-bar">
        <strong>{t("Packet")}</strong>
        <select value="" onChange={(e) => pickPacket(1000 * Number((e.target as HTMLSelectElement).value))} title={t("Packet radio channels (300 Bd): the middle of the tones, kHz")}>
          <option value="" disabled>
            {t("Channel…")}
          </option>
          {PACKET_CHANNELS.map((c) => (
            <option value={String(c.khz)}>
              {c.khz} {c.name}
            </option>
          ))}
        </select>
        <span class="dim num" title={t("Stations heard")}>
          {list.length}
        </span>
        <button onClick={clearPacket} title={t("Clear the list")}>
          {t("Clear")}
        </button>
        <button class="close" onClick={() => setPacket(false)} title={t("Stop decoding")} aria-label={t("Stop decoding")}>
          ✕
        </button>
      </div>
      <div class="spots-list">
        {packetError.value && <p class="warn" role="alert">{packetError.value}</p>}
        {s && packetSide(s.mode) === null && <p class="dim">{t("Packet is decoded in USB and LSB (300 Bd) and in FM (1200 Bd).")}</p>}
        {list.length === 0 ? (
          <p class="dim">{t("Nothing yet. Stations are found anywhere in the passband; most send once in many minutes. Only who is heard and where is shown, never what they send.")}</p>
        ) : (
          list.map((x) => <Row key={x.key} s={x} locator={locator} />)
        )}
      </div>
    </aside>
  );
}
