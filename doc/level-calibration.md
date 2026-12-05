# Signal level calibration

web888d measures levels in **dBFS**, relative to the ADC's full scale.
This procedure turns dBFS into **dBm at the antenna input**: one offset
for the configuration, and the measurements that show how far that one
number holds. It needs a Web-888 on the bench and a signal generator.
Plan on about two hours.

## What the result is used for

* `[kiwi] smeter_offset_db` (admin page, Config, Kiwi): dBm = dBFS + this.
  Kiwi clients get it in their S-meter and waterfall levels. The default
  is 0. Some installations carry a provisional −12, which nobody has
  measured; this procedure replaces it.
* The web page, the API and the metrics stay in dBFS. A native dBm or
  S-unit meter, and per-frequency corrections, would be built from the
  tables below. They don't exist yet.
* The levels are **not** corrected for the RF attenuator, the ADC's PGA
  or its dither. Their real effect is measured in steps 5 and 6.

## Equipment

* A signal generator covering 100 kHz to 30 MHz (and 100 to 147 MHz for
  the VHF part, step 8). Its output level should be accurate to ±1 dB
  or better. Note its model, and when it was last calibrated if known.
* A coax cable and adapters to the board's HF input, and its VHF input
  for step 8. Measure the cable's loss at 10, 30 and 125 MHz, or take it
  from its datasheet. Loss in the adapters is usually small enough to
  ignore.
* Optional: a power meter or spectrum analyser, to check the
  generator's level at the end of the cable, and a 50 Ω termination.
* A computer on the unit's network, with Python 3 and the reference
  client `tools/web888-client/web888_client.py` from this repository
  (no other packages needed). The client's `level` command does every
  reading below.

## Safety

* Never feed more than **−10 dBm**. The procedure needs nothing above
  −20 dBm, and the ADC reaches full scale well below what would damage
  the input. Start every new setup at −60 dBm.
* No DC on the input: generators with a DC offset setting must have it
  at 0.
* Turn the generator's output off while connecting or disconnecting.
* Use a unit nobody else is listening on: every listener hears the
  generator, and the attenuator and PGA settings change every channel.

## Before you start

1. Write down the unit's serial, its OS and web888d versions (the admin
   page's Status tab), and the bitstream in use (`[radio] bitstream`;
   the OS default `auto` means the channelizer).
2. Set, in the admin page's Config, Radio section:
   * `atten_db = 0`
   * `adc_pga = false`
   * `adc_dither = false`
   * `band = "hf"`

   Restore the old values at the end.
3. Let the unit warm up for 15 minutes with the case closed, as it
   normally runs.
4. Check that the client reaches the unit:

   ```sh
   python3 web888_client.py info https://UNIT:8073
   ```

   A unit with TLS on and a self-signed certificate needs
   `SSL_CERT_FILE` pointing at its certificate, or use `http://` where
   TLS is off.

## Readings

Each reading takes a 500 Hz wide IQ passband centred on the carrier,
skips 2 s, then takes the median of 10 s of channel power:

```sh
python3 web888_client.py level https://UNIT:8073 --hz 10000000 --dbm -60.3 --json
```

* `--hz` is the generator's frequency.
* `--dbm` is the generator's setting **minus the cable loss**, i.e. the
  level at the board's input.
* The output gives `median_dbfs`, its 10th and 90th percentiles, frames
  with ADC overload, and `offset_db` = dBm − dBFS.
* p10 and p90 should be within ±0.2 dB of the median for a steady
  carrier well above the noise. A wider spread means the generator is
  drifting or something else is in the passband: move a few kHz.
* Keep each JSON line. Together they are the record of the session.

## Steps

**1. Noise floor (input terminated).** With a 50 Ω termination, or the
generator connected with its output off, read 1, 7, 14 and 28 MHz. These
are noise power in 500 Hz. Subtract 27 dB (10·log10(500)) for dBFS/Hz.
They give the sensitivity later, and they show whether step 2's level is
far enough above the noise.

**2. The offset.** Generator at 10 MHz, −60 dBm at the input. Take three
readings, disconnecting and reconnecting the cable between them. The
mean `offset_db` is **the result**. The three should agree within
0.3 dB.

**3. Linearity.** At 10 MHz, from −110 to −20 dBm in 10 dB steps, and
1 dB steps from −30 dBm up to the first reading with overload frames.
The dBFS should rise 1 dB per dB until close to the noise, at the low
end, and until the overload, at the top.

**4. Frequency response.** −60 dBm at 0.1, 0.2, 0.5, 1, 1.8, 3.5, 5, 7,
10, 14, 18, 21, 24.9, 28 and 30 MHz, and if the generator reaches,
40, 50 and 60 MHz (the HF path tunes to 61.44 MHz). The offsets relative
to 10 MHz are a correction table.

**5. Attenuator.** 10 MHz, −40 dBm. `atten_db` 0, 0.5, 1, 2, 4, 8, 16,
31.5, set in the admin page, one reading each. Each step's real size is
the difference from the 0 dB reading. The setting applies at once, so
no restart is needed. Back to 0.

**6. PGA and dither.** 10 MHz, −40 dBm. `adc_pga = true`: about +3.5 dB
is expected. Then `adc_dither = true` with the PGA off: no level change
is expected. Repeat step 1 at 14 MHz with dither on, to see what it does
to the noise floor. Back to off.

**7. The other bitstream.** The channelizer and the standard DDC scale
their outputs separately. Set `[radio] bitstream = "standard"`, which
needs a web888d restart (the admin page asks for one), and repeat step 2
and the 1, 14 and 28 MHz points of step 4. Then set it back.

**8. VHF (if the generator reaches).** `band = "vhf"`, which needs a
restart. The VHF path has its own input, the connector marked VHF,
behind its own band-pass filter: move the cable there. Then −60 dBm at
118, 125, 135 and 145 MHz, and a short linearity run at 125 MHz (−110 to
−30 dBm in 10 dB steps). The filter shapes the response, so also take
100, 110, 140 and 147 MHz: they show its skirts. Back to `hf` and the
HF connector.

**9. A second unit.** Step 2 on another board, if one is at hand, shows
how far one offset fits every Web-888.

## Checking the result

Set `[kiwi] smeter_offset_db` to step 2's offset. It applies to the next
Kiwi connection. A Kiwi client, for example kiwirecorder's S-meter
output, then reads the generator's level within about 1 dB at 10 MHz.

## Recording

Put the JSON lines and a short summary in a file named
`level-cal-YYYY-MM-DD-SERIAL.md`. Do not commit it to this repository:
the serial and the site belong to the unit's owner. Send it to the
maintainers. The summary should hold:

* unit, versions, bitstream, generator and its accuracy, cable loss;
* step 2's offset and the spread of its three readings;
* the overload level in dBm (step 3), and the lowest level still
  linear;
* the step 4 table, as offset relative to 10 MHz per frequency;
* the attenuator's real steps, the PGA's gain, and dither's effect on
  the floor;
* the other bitstream's difference from step 2;
* the VHF results, the band-pass filter's skirts included.

From these the maintainers set the default offset, which is 0 today,
and decide whether web888d should correct for frequency, attenuator and
PGA.
