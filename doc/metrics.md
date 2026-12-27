# Metrics

`GET /metrics` serves the server's state in Prometheus' text format when
`[web] metrics = true`, to the clients `[web] metrics_allow` lists
(addresses or networks; empty, the default: nobody, 403). Both apply
live, without a restart. There's no login. Behind a proxy listed in
`trusted_proxies` the forwarded client is the one checked.

```toml
[web]
metrics = true
metrics_allow = ["192.168.1.0/24", "127.0.0.1"]
```
Each scrape reads the counters and gauges as
they are then; the history is the scraper's. A 15 s scrape interval is
plenty. Every name starts with `web888d_`. The code is
`crates/web/src/metrics.rs`.

```yaml
# prometheus.yml
scrape_configs:
  - job_name: web888d
    scrape_interval: 15s
    static_configs:
      - targets: ["web888.local:8073"]
```

A Grafana dashboard for these: [grafana/web888d.json](grafana/web888d.json)
(Dashboards → New → Import; pick the Prometheus data source). Rows:
overview, listeners and channels, the DSP pool (load, time and jobs by
kind, shedding, lost blocks), waterfalls, skimmers (spots, CPU and slots
not decoded in full per band, a table of the bands now), uploads and log
sinks, the system. Restarts are marked.

The rate panels take at least 2 min windows (their min interval), so
they also work with a 1 min scrape when the data source is left at
Grafana's default 15 s (`rate()` needs two samples in its window: with
a 1 min window it would be empty). With a slower scrape, set the data
source's **Scrape interval** to it (Connections → Data sources →
Prometheus); `$__rate_interval` then follows it.

## What there is

| Metric | Type | Labels | What |
|---|---|---|---|
| `build_info` | gauge (1) | `version`, `backend`, `variant` (hf, vhf), `rx` (ddc, bins), `signature` | the build and the radio |
| `start_time_seconds` | gauge | | when the server started (Unix time) |
| `adc_hz` | gauge | | the ADC's rate |
| `sessions` | gauge | `protocol` (web, kiwi) | listener sessions |
| `channels` | gauge | | RX channels |
| `channels_in_use` | gauge | `class` (web, protocol, skimmer, admin) | channels leased (Kiwi listeners are web, HPSDR receivers protocol) |
| `lease_queue` | gauge | `class` | lease requests waiting |
| `audio_frames_dropped_total`, `wf_frames_dropped_total` | counter | `protocol` | frames dropped: the client didn't keep up |
| `adc_overloads_total` | counter | | blocks with an ADC overload |
| `adc_overflow_clocks_total` | counter | | ADC clocks with the overflow pin high |
| `adc_pll_unlocks_total` | counter | | times the ADC clock's PLL lost its lock since power-on (the FPGA's own count, up to 65535; open bitstream) |
| `adc_peak_dbfs` | gauge | | the largest ADC sample over the last 0.14 s (dBFS; absent where the gateware doesn't measure it) |
| `rx_frames_total` | counter | | RX frames from the hardware |
| `rx_lost_frames_total` | counter | | RX frames lost to ring overruns (a gap in every listener's audio) |
| `clock_ppm` | gauge | | the ADC clock's error as corrected: by the GPS PPS, else by the time-code stations with `[timecode] correct_clock` (0: not corrected) |
| `clock_source` | gauge | | what set `clock_ppm`: 0 nothing, 1 the GPS PPS, 2 the time-code stations |
| `hw_rate_ok` | gauge | | the hardware keeps up with the RX rate |
| `pool_busy_seconds_total` | counter | `worker` | DSP worker busy time |
| `pool_jobs` | gauge | `worker`, `kind` | jobs on a worker: `audio` (a listener's), `waterfall` (a view from the WF FFT), `bins` (a view from the channelizer's bins), `skimmer` (a band's audio), `other` |
| `pool_job_seconds_total` | counter | `worker`, `kind` | worker time by kind of job, estimated from every 8th round |
| `pool_shed_level` | gauge | `worker` | load shedding level (0: none) |
| `opus_relieved_sessions` | gauge | | web sessions on mu-law instead of Opus now: the workers were behind |
| `opus_reliefs_total` | counter | | times a session's Opus gave way to mu-law |
| `pool_backlog_blocks` | gauge | `worker` | most RX blocks waiting in the last second |
| `pool_rx_dropped_total`, `pool_wf_dropped_total` | counter | `worker` | blocks a worker lost |
| `wf_views_open` | gauge | | waterfall views |
| `wf_views`, `wf_view_sessions`, `wf_view_fps` | gauge | `decim` | views, sessions watching them and lines per second, by span (the ADC rate over the span's) |
| `skim_slots_total`, `skim_spots_total` | counter | `mode`, `dial` (Hz), `band` | slots decoded and spots per skimmer band |
| `skim_slots_dropped_total`, `skim_slots_cut_total`, `skim_slots_shed_total`, `skim_slots_failed_total` | counter | same | slots dropped (decoders behind), cut short by the deadline, not decoded (band shed), lost to a failure of the decoder |
| `skim_shed`, `skim_granted` | gauge | same | the band is shed now; it has an RX channel |
| `skim_cpu_seconds_total` | counter | same | decoder CPU time |
| `pskreporter_enabled`, `_pending`, `_last_sent_seconds` | gauge | | PSKReporter uploading |
| `pskreporter_reports_total`, `_datagrams_total` | counter | | spots and datagrams sent |
| `pskreporter_skipped_total` | counter | `reason` (not_live, recent, unconfirmed) | spots not sent |
| `wsprnet_enabled`, `_pending`, `_error`, `_last_sent_seconds` | gauge | | WSPRnet uploading; the last upload failed |
| `wsprnet_spots_total`, `_failed_total`, `_skipped_total` | counter | | spots sent, given up on, not sent (not live) |
| `gps_open`, `gps_fix_mode`, `gps_satellites_used`, `gps_satellites_tracked`, `gps_antenna_ok` | gauge | | the board's GPS receiver (`[gps]`): its port open, the fix (0 none reported, 1 none, 2 2D, 3 3D), satellites used and tracked (with a C/N0), the antenna as it reports it (absent until it does); no position |
| `gps_sentences_total`, `gps_bad_lines_total` | counter | | NMEA sentences read, and lines that weren't (the wrong speed, noise) |
| `gps_pps_edges_total`, `gps_pps_steady_seconds`, `gps_pps_offset_seconds` | counter, gauge, gauge | | the kernel's PPS edges read, the seconds in a row they paired with the receiver's reports (samples go to chrony from 3), the system clock's error at the last (UTC minus system) |
| `gps_chrony_samples_total`, `gps_chrony_send_errors_total` | counter | | PPS samples sent to chrony, and those its socket didn't take |
| `gps_chrony_noselect` | gauge | | 1 while web888d keeps the GPS out of chrony's choice (`[gps] chrony_refid`: its samples stopped) |
| `gps_check_warning`, `gps_check_warnings_total`, `gps_check_value` | gauge, counter, gauge | `check` (position, height, speed, time, oscillator, signals, strengths) | the GPS checks (`doc/admin.md`): 1 while one warns, its warnings since the start, its latest figure (m, m, m/s, s, ppb in 5 minutes, dB under the usual, dB spread). Position, height and speed with `[gps] static_location` only |
| `pps_periods_total`, `pps_rejected_total`, `pps_last_period_clocks` | counter, counter, gauge | | the FPGA's PPS periods (ADC clocks between edges), those the ADC clock loop rejected, the last one (absent before the first) |
| `timebase_source` | gauge | | where the RX frames' times come from: 0 none, 1 the host clock (NTP), 2 holdover, 3 GPS |
| `timebase_uncertainty_seconds` | gauge | | one standard uncertainty of an RX frame's UTC |
| `timebase_read_late_seconds` | gauge | `stream` (rx, bins) | with GPS stamps: how much later the system clock saw the stream's last 20 s of frames than GPS dates them (s). The time-code stations measure the system clock through it; with that clock right it is the reads' own delay |
| `timebase_adc_ppm` | gauge | | the RX stream's rate against its time source, ppm from nominal: the ADC clock as it runs, near 0 once disciplined (absent until the fit spans a minute) |
| `clock_oscillator_ppb` | gauge | | the board oscillator's error (ppb, + fast) from the PPS periods, held without GPS (zynqsdr; absent before the first estimate) |
| `adc_trim_ppb`, `adc_residual_ppb` | gauge | | the ADC clock's PLL trim (`[gps] discipline_adc`; ppb the clock runs below the oscillator's rate) and what the clock is still off by (ppb, + fast: the PLL's finest step, up to 16 ppb next to the integer ratio); absent when not trimmed here (an external reference, a PLLA not on the board's plan) |
| `adc_disciplined` | gauge | | the trim: 0 not updated (off, or no estimate yet), 1 by GPS now, 2 held (no GPS now) |
| `adc_steps_total` | counter | | steps of the trim beyond 5 ppb (the first after a start; more mean the oscillator jumped or the loop is unsteady): each restarts the timebases' GPS lines |
| `ext_clk_correction_ppb`, `ext_clk_corrected` | gauge | | the EXT CLK clock out's correction (ppb) and its state (0 none, 1 GPS, 2 held); while the out is on |
| `clock_chip_error` | gauge | | 1 while talking to the clock chip fails |
| `pps_stamps_total`, `pps_stamps_skipped_total` | counter | | PPS stamps (the FPGA's latch of the streams' positions at an edge) that timed the RX frames, and those not used (no second named: no steady GPS; out of step with the frames read; refused by the timebase) |
| `dxspots_enabled`, `dxspots_connected`, `dxspots_held` | gauge | | live DX spots: following, the stream open, spots held |
| `freedv_reporter_connected`, `freedv_reporter_stations` | gauge | | the FreeDV Reporter: followed now (only while a FreeDV panel is open), stations on it |
| `freedv_reporter_errors_total` | counter | | failed connections to it |
| `dxspots_received_total`, `dxspots_errors_total` | counter | | spots taken in; failed connections |
| `log_sink_configured`, `log_sink_connected` | gauge | `sink` (mqtt, syslog) | a server is set; connected |
| `log_sink_messages_total`, `_dropped_total`, `_errors_total` | counter | `sink` | messages sent and dropped; failed connects and sends |
| `timecode_carrier_dbfs`, `timecode_snr_db_hz`, `timecode_keying_db` | gauge | `station` | time-code stations watched (`[timecode]`), the last minute: the carrier (dBFS in ~1 Hz; over the noise floor, dB in 1 Hz), the keying's depth |
| `timecode_decoded`, `timecode_late_seconds` | gauge | `station` | the last minute decoded and confirmed by earlier ones (1/0; the checks alone pass some wrong times, DCF77's hours above all); the last confirmed minute's start, late by the receiver's clock (s: the path, the receiver's delays, the decoder's own offset, the clock's error) |
| `timecode_adc_ppm` | gauge | `station` | the ADC clock's error from the carrier's frequency over the last minute (ppm, + fast) |
| `timecode_minutes_total` | counter | `station`, `result` (ok, unconfirmed, failed) | minutes confirmed, decoded but not confirmed (a first minute, or a wrong time), or not decoded |
| `timecode_floor_dbfs_hz` | gauge | `q` (median, p90), `bin_khz` (the bin's centre; with 64 receivers a station has a channel of its own: its carrier) | the bin's noise floor over the last minute's seconds (dBFS/Hz); p90 rises with local bursts |
| `timecode_system_clock_ppm` | gauge | `clock` (raw, realtime) | the system's clocks over the last minute against the ADC clock (ppm, + fast; add `timecode_adc_ppm` for the error against UTC): `raw` is the PS crystal as it runs (`CLOCK_MONOTONIC_RAW`, what the clock would do without NTP but for the kernel's correction), `realtime` the clock NTP steers |
| `timecode_offset_seconds`, `timecode_offset_sigma_seconds` | gauge | `station` | the system clock's error by the station's last confirmed minute (s, true minus system: the lateness less the path and the decoder's calibrated delay); the scatter of its last 15 minutes (s) |
| `timecode_shed` | gauge | `station` | the station is shed for now (1: its RX channel or CPU given to the listeners while chrony has GPS or NTP, or the monitor short of CPU with the skimmers' bands all shed) |
| `timecode_cpu_percent` | gauge | | the time-code monitor's CPU over the last minute (% of a core) |
| `timesync_source_offset_seconds`, `timesync_source_sigma_seconds` | gauge | `source` | a time source's last offset of the system clock (s, true minus system, `[timesync] trim_ms` applied) and standard error, as combined for chrony (`[timesync]`) |
| `timesync_source_minutes_total` | counter | `source`, `result` (used, rejected) | minutes a source was in the combined sample, or left out (an outlier, or a large offset no other source agreed with) |
| `timesync_offset_seconds`, `timesync_sigma_seconds`, `timesync_sources` | gauge | | the last combined sample sent toward chrony: offset (s), standard error (s), sources in it |
| `timesync_samples_total` | counter | `result` (sent, error, rejected, stale, dropped) | combined samples sent to chrony's socket; sends failed (no chrony); minutes with samples but none usable; minutes whose samples were too old to send |
| `timesync_pooled_minutes` | gauge | | minutes waiting to be pooled into a sure enough sample (`[timesync] max_sigma_ms`) |
| `kernel_clock_freq_ppm` | gauge | | the kernel's frequency correction of the system clock (set by the NTP daemon, ppm) |
| `system_cpu_seconds_total` | counter | `mode` (busy, idle) | all CPUs |
| `temperature_celsius` | gauge | | the SoC's |
| `load_average` | gauge | `period` (1m, 5m, 15m) | |
| `memory_bytes` | gauge | `kind` (total, available) | the system's memory |
| `process_resident_bytes` | gauge | | the server's |
| `filesystem_size_bytes`, `filesystem_avail_bytes` | gauge | `path` (/, /tmp, /data) | (/tmp is in RAM on the Web-888) |
| `thread_cpu_seconds_total` | counter | `thread` | CPU time per thread name (`dsp0`, `skim0`, `hpsdr`, ...) |

Not here: who is connected (addresses, frequencies). That's the admin
API's (`/api/admin/sessions`, `/api/admin/leases`).

## Queries

```promql
# CPU busy, %
100 * rate(web888d_system_cpu_seconds_total{mode="busy"}[5m])
  / ignoring(mode) sum without(mode) (rate(web888d_system_cpu_seconds_total[5m]))

# each DSP worker's load (1 = a core), and what it goes to
rate(web888d_pool_busy_seconds_total[1m])
sum by (worker, kind) (rate(web888d_pool_job_seconds_total[1m]))

# audio lost: blocks a worker dropped, frames dropped to clients
rate(web888d_pool_rx_dropped_total[5m])
rate(web888d_audio_frames_dropped_total[5m])

# skimmers: slots not decoded in full, per band, as a share of slots
(rate(web888d_skim_slots_cut_total[1h]) + rate(web888d_skim_slots_shed_total[1h]))
  / rate(web888d_skim_slots_total[1h])

# spots per hour by band and mode
3600 * sum by (band, mode) (rate(web888d_skim_spots_total[1h]))

# listeners by protocol, HPSDR receivers
web888d_sessions
web888d_channels_in_use{class="protocol"}

# time-code stations: decoded share per hour, and the ADC clock by carrier vs NTP
sum by (station) (increase(web888d_timecode_minutes_total{result="ok"}[1h])) / 60
web888d_timecode_adc_ppm

# uptime
time() - web888d_start_time_seconds
```
