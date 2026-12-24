// SPDX-License-Identifier: GPL-3.0-or-later
//! [`Radio`] backend for the stock Web-888 kernel driver (`/dev/zynqsdr`).
//! Works with the stock and the open bitstream on unmodified firmware.
//! Written from web888-ng-hw `docs/stock-driver.md` and
//! `docs/server-fpga-interface.md` only (clean-room rule, design §12).
//!
//! Notes:
//! * The driver allows one opener: the stock server must not be running.
//! * RX_READ/WF_READ may return partial frames; whole frames are assembled here.
//! * Waterfall: one-shot is a plain `WF_START` (like the stock server);
//!   continuous adds `WF_READ_CONTINUES`. One-shot reads stop after one
//!   block. The stock driver ignores the flag (a bug: it always selects
//!   one-shot), so without the open driver continuous is emulated: the
//!   next block is started as soon as one is read, with a gap between
//!   blocks. A continuous stream that stalls anyway is restarted.
//! * The channelizer bitstream (signature 0x0E5D0010, open driver): no RX
//!   or WF channels; the bins and the power line through [`BinRadio`], and
//!   its zoom engine where the driver reports one (`PFB_ZOOM_INFO`). The
//!   results come on the power ring: once a job is submitted the power
//!   stream stays on, at its slowest line rate when no lines are wanted.
//!   Its signature's clock plan ([11:8]) says the ADC clock it is built
//!   for: 0 HF (122.88 MHz, the tuner decimating the 60 kS/s bins by 5),
//!   1 VHF (98.304 MHz, 48 kS/s bins by 4); either way the tuner gives 12
//!   kS/s.
//! * VHF by undersampling (`ZynqConfig::nyquist_zone`): with the RF switch
//!   on its VHF path and an ADC clock fs, the band from zone/2 · fs to
//!   (zone/2 + 1/2) · fs lands upright at 0..fs/2 (an even zone; an odd
//!   one would be mirrored). Frequencies in and out of this backend are
//!   RF; the NCO words and bins are the baseband's. As the stock airband
//!   mode: zone 2, 98.304..147.456 MHz at 98.304 MHz.

pub mod abi;
pub mod bitstream;
pub mod dev;
pub mod pfb;
pub mod si5351;

use abi::*;
use dev::Device;
use std::sync::Arc;
use std::time::{Duration, Instant};
use web888_radio::bins::{BinCaps, BinFrames, BinRadio, ZoomCaps, ZoomJob, ZoomResult, selection};
use web888_radio::*;

/// Static facts the driver can't tell us.
#[derive(Clone, Debug)]
pub struct ZynqConfig {
    pub variant: Variant,
    /// Nominal ADC clock as programmed (Si5351 / FSBL).
    pub adc_hz: f64,
    /// The Nyquist zone the antenna's band is in, even (upright): 0 for
    /// HF, 2 for the VHF path's fs..1.5 fs (undersampling).
    pub nyquist_zone: u8,
    /// The HF/VHF RF switch on its VHF path.
    pub vhf_path: bool,
    /// The clock chip's reference from the EXT CLK connector (`CLK_SET
    /// 0`), not the board's oscillator.
    pub ext_ref: bool,
}

impl Default for ZynqConfig {
    fn default() -> Self {
        ZynqConfig {
            variant: Variant::Hf,
            adc_hz: ADC_HZ_HF,
            nyquist_zone: 0,
            vhf_path: false,
            ext_ref: false,
        }
    }
}

impl ZynqConfig {
    /// The stock airband profile 0 for the channelizer: the VHF path,
    /// 98.304 MHz, 98.304..147.456 MHz in the third Nyquist zone.
    pub fn vhf() -> Self {
        ZynqConfig {
            variant: Variant::Vhf,
            adc_hz: ADC_HZ_VHF,
            nyquist_zone: 2,
            vhf_path: true,
            ext_ref: false,
        }
    }

    /// The RF frequency at baseband 0 (the zone's lower edge) at ADC
    /// rate `fs`.
    pub fn rf_base(&self, fs: f64) -> f64 {
        (self.nyquist_zone / 2) as f64 * fs
    }
}

/// The VHF channelizer's ADC clock (the stock airband profile 0): 48 kS/s
/// bins, 12 kS/s from the tuner.
pub const ADC_HZ_VHF: f64 = 98_304_000.0;

struct WfState {
    decim: u16,
    mode: WfMode,
    word: u64,
    produced: u64,
    last_data: Instant,
    active: bool,
    stage: Vec<u8>,
    /// Continuous-mode restarts since `start_wf` (`Radio::wf_gaps`).
    gaps: u64,
}

pub struct ZynqsdrRadio<D: Device> {
    dev: D,
    cfg: ZynqConfig,
    signature: u32,
    dna: u64,
    rx_ch: usize,
    wf_ch: usize,
    adc_assumed: f64,
    r2: u16,
    words: Vec<u64>,
    /// Bytes read but not yet whole frames taken: `rx_stage[..rx_have]`
    /// (the buffer only grows, so it is zeroed once, not per read).
    rx_stage: Vec<u8>,
    rx_have: usize,
    /// Of the mapped RX ring: bytes taken, to be given back with the next
    /// read.
    rx_taken: usize,
    wf: Vec<WfState>,
    gpio: u32,
    /// From GET_STATS at open (open driver + open bitstream).
    build_id: Option<u32>,
    /// Open driver: GET_STATS works, and `WF_READ_CONTINUES` is honoured.
    has_stats: bool,
    /// The channelizer bitstream.
    pfb: Option<Pfb>,
    /// The bins tuner's rate as a stage-2 decimation (12 kS/s at its
    /// clock).
    tuner_r2: u16,
}

/// The channelizer's state (`BinRadio`).
struct Pfb {
    generation: u8,
    streams: u32,
    /// Frames a power line wanted (0: no lines).
    power_frames: u16,
    bins: pfb::BinsParser,
    power: pfb::PowerParser,
    buf: Vec<u8>,
    /// The zoom engine, if the driver reports one.
    zoom: Option<ZoomCaps>,
    /// Jobs submitted: the power stream (their results' ring) stays on.
    zoom_on: bool,
}

impl Pfb {
    fn power_on(&self) -> bool {
        self.power_frames > 0 || self.zoom_on
    }

    /// Waits until the FPGA uses the last selection. It switches the mask's
    /// banks at a frame's start (every 16.7 us), and a mask written before
    /// that goes partly into the bank in use: a selection that is neither,
    /// whose frames can't be read, until the next one.
    ///
    /// Without a switch (the ADC's clock is gone, or a driver without the
    /// status) it goes on after 1 ms, 60 frames.
    fn selection_in_use(&self, dev: &mut impl Device) {
        let end = Instant::now() + Duration::from_millis(1);
        while let Ok(s) = dev.pfb_status()
            && s.generation != self.generation as u32
            && Instant::now() < end
        {
            std::hint::spin_loop();
        }
    }

    /// `PFB_START`'s line length for `streams`: the lines wanted, the
    /// fewest lines when only the engine needs the ring.
    fn start_frames(&self, streams: u32) -> u32 {
        match self.power_frames {
            0 if streams & PFB_POWER != 0 => u16::MAX as u32,
            f => f.max(1) as u32,
        }
    }

    /// (Re)start the streams in `streams`; a power ring started anew
    /// starts its parser anew.
    fn start<D: Device>(&mut self, dev: &mut D, streams: u32) -> Result<()> {
        dev.pfb_start(streams, self.start_frames(streams))
            .map_err(io)?;
        if streams & PFB_POWER == 0 || self.streams & PFB_POWER == 0 {
            self.power.restart();
        }
        self.streams = streams;
        Ok(())
    }

    /// The power ring's bytes to the parser; lines nobody wants dropped.
    fn pump_power<D: Device>(&mut self, dev: &mut D) -> Result<()> {
        if self.streams & PFB_POWER == 0 {
            return Ok(());
        }
        let mut done = 0;
        while let Some(data) = dev.ring_next(PFB_POWER, done).map_err(io)? {
            if data.is_empty() {
                return Ok(());
            }
            self.power.push(data);
            done = data.len();
        }
        loop {
            let got = dev.pfb_read(PFB_POWER, &mut self.buf).map_err(io)?;
            self.power.push(&self.buf[..got]);
            if got < self.buf.len() {
                break;
            }
        }
        if self.power_frames == 0 {
            while self.power.pop().is_some() {}
        }
        Ok(())
    }
}

/// The signature's channelizer field ([7:4] = 1, open bitstream).
pub fn is_channelizer(signature: u32) -> bool {
    signature >> 16 == 0x0e5d && (signature >> 4) & 0xf == 1
}

/// The channelizer bitstream's bins tuner: its users, the RX channels
/// there ([3:0], [7:4] in [15:12]; 0: none).
pub fn tuner_users(signature: u32) -> usize {
    if is_channelizer(signature) {
        ((signature & 0xf) | (signature >> 8) & 0xf0) as usize
    } else {
        0
    }
}

/// The tuner's rate as a stage-2 decimation at the HF clock: 12 kS/s.
/// Also what `RX_START` takes for the tuner at any clock (the driver
/// accepts only this in the channelizer build).
pub const TUNER_R2: u16 = 40;

/// The ADC clock a channelizer bitstream is built for (its signature's
/// clock plan, [11:8]); none for another bitstream or an unknown plan.
pub fn channelizer_clock(signature: u32) -> Option<f64> {
    if !is_channelizer(signature) {
        return None;
    }
    match (signature >> 8) & 0xf {
        0 => Some(ADC_HZ_HF),
        1 => Some(ADC_HZ_VHF),
        _ => None,
    }
}

/// The bins tuner's rate as a stage-2 decimation (total decimation 256 ·
/// r2): the frame rate (fs / 2048) over its decimation, 5 at the HF clock
/// and 4 at the VHF one: 12 kS/s either way.
pub fn tuner_r2(signature: u32) -> u16 {
    match (signature >> 8) & 0xf {
        1 => 32,
        _ => TUNER_R2,
    }
}

/// RX ring words `{Q, I}` as samples.
fn words(bytes: &[u8]) -> impl ExactSizeIterator<Item = Iq32> {
    bytes.as_chunks::<8>().0.iter().map(|c| {
        let w = u64::from_le_bytes(*c);
        Iq32 {
            i: w as i32,
            q: (w >> 32) as i32,
        }
    })
}

fn samples(bytes: &[u8], out: &mut [Iq32]) {
    for (w, s) in words(bytes).zip(out) {
        *s = w;
    }
}

fn io(e: std::io::Error) -> Error {
    Error::Io(e)
}

impl<D: Device> ZynqsdrRadio<D> {
    /// New RX frames (`frames` at most) where they lie in the tuner's ring,
    /// if the driver maps it (a whole number of frames, so a frame never
    /// lies over the end); given back at the next call.
    fn rx_mapped(&mut self, frames: usize) -> Result<Option<&[u8]>> {
        let frame_bytes = 8 * self.rx_ch;
        if self.pfb.is_none() || !RX_RING_BYTES.is_multiple_of(frame_bytes) {
            return Ok(None);
        }
        let done = std::mem::take(&mut self.rx_taken);
        let Some(data) = self.dev.ring_next(RING_RX, done).map_err(io)? else {
            return Ok(None);
        };
        self.rx_taken = (data.len() / frame_bytes).min(frames) * frame_bytes;
        Ok(Some(&data[..self.rx_taken]))
    }

    /// Identify the bitstream, enable PPS and start RX at 24 kS/s.
    pub fn new(mut dev: D, cfg: ZynqConfig) -> Result<Self> {
        let signature = dev.get_u32(GET_SIGNATURE).map_err(io)?;
        let (mut rx_ch, mut wf_ch) = signature_counts(signature);
        let channelizer = is_channelizer(signature);
        if channelizer {
            // [11:8] is the clock plan there: no WF channels
            rx_ch = tuner_users(signature);
            wf_ch = 0;
        }
        if !channelizer && (rx_ch == 0 || rx_ch > 15 || wf_ch == 0) {
            return Err(Error::Unsupported(
                "FPGA signature reports no channels (bitstream loaded?)",
            ));
        }
        if !cfg.nyquist_zone.is_multiple_of(2) {
            return Err(Error::InvalidParam(
                "Nyquist zone: an even one (an odd one is mirrored)",
            ));
        }
        if channelizer {
            match channelizer_clock(signature) {
                Some(f) if ((cfg.adc_hz - f) / f).abs() < 1e-3 => {}
                Some(_) if f_is_vhf(signature) => {
                    return Err(Error::Unsupported(
                        "the VHF channelizer bitstream needs the 98.304 MHz ADC clock ([radio] band = \"vhf\")",
                    ));
                }
                Some(_) => {
                    return Err(Error::Unsupported(
                        "the HF channelizer bitstream needs the 122.88 MHz ADC clock (for VHF, websdr_pfb_vhf.bit)",
                    ));
                }
                None => {
                    return Err(Error::Unsupported(
                        "a channelizer bitstream for an unknown ADC clock (signature [11:8])",
                    ));
                }
            }
        }
        let dna = dev.get_dna().map_err(io)?;
        let gpio = dev.get_u32(GET_GPIO_MASK).map_err(io)?;
        let stats = dev.stats().map_err(io)?;
        // a driver before the engine doesn't know the ioctl: no engine
        let zoom = channelizer
            .then(|| dev.pfb_zoom_info().ok())
            .flatten()
            .filter(|z| z.queue > 0)
            .map(|z| ZoomCaps {
                queue: z.queue as usize,
                ..ZoomCaps::ENGINE
            });
        dev.set(PPS_START, 1).map_err(io)?;
        let adc = cfg.adc_hz;
        let mut r = ZynqsdrRadio {
            dev,
            cfg,
            signature,
            dna,
            rx_ch,
            wf_ch,
            adc_assumed: adc,
            r2: 20,
            words: vec![0; rx_ch],
            rx_stage: Vec::new(),
            rx_have: 0,
            rx_taken: 0,
            wf: (0..wf_ch)
                .map(|_| WfState {
                    decim: 1,
                    mode: WfMode::OneShot,
                    word: 0,
                    produced: 0,
                    last_data: Instant::now(),
                    active: false,
                    stage: Vec::new(),
                    gaps: 0,
                })
                .collect(),
            gpio,
            build_id: stats.filter(|s| s.ext != 0).map(|s| s.build_id),
            has_stats: stats.is_some(),
            tuner_r2: tuner_r2(signature),
            pfb: channelizer.then(|| Pfb {
                generation: 0,
                streams: 0,
                power_frames: 0,
                bins: pfb::BinsParser::default(),
                power: pfb::PowerParser::new(1),
                buf: vec![0; 256 * 1024],
                zoom,
                zoom_on: false,
            }),
        };
        if channelizer {
            if rx_ch > 0 {
                r.set_rx_rate(r.tuner_r2)?;
            }
            return Ok(r);
        }
        r.set_rx_rate(20)?;
        Ok(r)
    }

    pub fn device(&mut self) -> &mut D {
        &mut self.dev
    }

    fn wf_restart(&mut self, slot: usize) -> Result<()> {
        let s = &mut self.wf[slot];
        self.dev
            .wf_param(slot as u16, s.decim, s.word)
            .map_err(io)?;
        let flag = match s.mode {
            WfMode::Continuous => WF_READ_CONTINUES,
            WfMode::OneShot => 0,
        };
        self.dev.set(WF_START, slot as u32 | flag).map_err(io)?;
        s.produced = 0;
        s.stage.clear();
        s.last_data = Instant::now();
        s.active = true;
        Ok(())
    }

    /// The RF frequency at baseband 0 with the ADC rate now assumed.
    fn rf_base(&self) -> f64 {
        self.cfg.rf_base(self.adc_assumed)
    }

    /// Stall time after which a continuous waterfall is restarted.
    fn wf_stall_limit(&self, slot: usize) -> Duration {
        let block = WF_BLOCK as f64 * self.wf[slot].decim as f64 / self.adc_assumed;
        Duration::from_secs_f64((3.0 * block).max(0.05))
    }
}

impl<D: Device> Radio for ZynqsdrRadio<D> {
    fn caps(&self) -> Caps {
        Caps {
            variant: self.cfg.variant,
            rx_channels: self.rx_ch,
            wf_channels: self.wf_ch,
            adc_hz: self.cfg.adc_hz,
            // the channelizer's tuner: 12 kS/s only
            rx_r2: if self.pfb.is_some() {
                self.tuner_r2..=self.tuner_r2
            } else {
                5..=40
            },
            wf_decim_min: 1,
            wf_decim_max: 8192,
            wf_block: WF_BLOCK,
            sample_counter: false,
            // the Nyquist zone the antenna's band is in
            rf_range: {
                let base = self.cfg.rf_base(self.cfg.adc_hz);
                base..=base + self.cfg.adc_hz / 2.0
            },
        }
    }

    fn adc_hz(&self) -> f64 {
        self.adc_assumed
    }

    fn set_adc_hz(&mut self, hz: f64) {
        self.adc_assumed = hz;
    }

    fn set_rx_rate(&mut self, r2: u16) -> Result<()> {
        if self.pfb.is_some() && self.rx_ch == 0 {
            return Err(Error::Unsupported(
                "the channelizer bitstream has no RX channels (no tuner)",
            ));
        }
        if self.pfb.is_some() && r2 != self.tuner_r2 {
            return Err(Error::Unsupported("the bins tuner runs at 12 kS/s only"));
        }
        if self.pfb.is_some() && r2 == self.r2 {
            // running at its one rate already
            return Ok(());
        }
        if !(5..=40).contains(&r2) {
            return Err(Error::InvalidParam("r2 out of range"));
        }
        self.r2 = r2;
        self.restart_rx()
    }

    fn restart_rx(&mut self) -> Result<()> {
        // the channelizer: the driver takes TUNER_R2 as the tuner's one
        // rate whatever the clock (R2 feeds nothing in that build)
        let arg = if self.pfb.is_some() {
            TUNER_R2
        } else {
            self.r2
        };
        self.dev.set(RX_START, arg as u32).map_err(io)?;
        // the ring restarts at offset 0 with frame 0 (the tuner writes only
        // whole frames begun since)
        self.rx_have = 0;
        self.rx_taken = 0;
        Ok(())
    }

    fn rx_r2(&self) -> u16 {
        self.r2
    }

    fn rx_delay(&self) -> (f64, f64) {
        if self.pfb.is_some() {
            // the bins tuner's receivers, not the DDCs
            (
                web888_radio::tuner_delay_clocks(self.rx_ch),
                web888_radio::PFB_DELAY_ALLOWANCE_CLOCKS,
            )
        } else {
            (web888_radio::rx_delay_clocks(self.r2), 0.0)
        }
    }

    fn tune_rx(&mut self, ch: usize, f_hz: f64) -> Result<()> {
        if ch >= self.rx_ch {
            return Err(Error::InvalidChannel(ch));
        }
        let w = nco_word(f_hz - self.rf_base(), self.adc_assumed);
        self.dev.rx_param(ch as u32, w).map_err(io)?;
        self.words[ch] = w;
        Ok(())
    }

    fn read_rx(&mut self, buf: &mut [Iq32]) -> Result<usize> {
        let n = self.rx_ch;
        if n == 0 {
            return Err(Error::Unsupported(
                "the channelizer bitstream has no RX channels (no tuner)",
            ));
        }
        if !buf.len().is_multiple_of(n) {
            return Err(Error::BadBuffer);
        }
        let frame_bytes = 8 * n;
        if let Some(data) = self.rx_mapped(buf.len() / n)? {
            samples(data, buf);
            return Ok(data.len() / frame_bytes);
        }
        let want = buf.len() * 8;
        if self.rx_stage.len() < want {
            self.rx_stage.resize(want, 0);
        }
        let have = self.rx_have;
        if have < want {
            let got = self
                .dev
                .rx_read(&mut self.rx_stage[have..want])
                .map_err(io)?;
            self.rx_have = have + got.min(want - have);
        }
        let frames = (self.rx_have / frame_bytes).min(buf.len() / n);
        let bytes = frames * frame_bytes;
        samples(&self.rx_stage[..bytes], buf);
        self.rx_stage.copy_within(bytes..self.rx_have, 0);
        self.rx_have -= bytes;
        Ok(frames)
    }

    fn read_rx_owned(&mut self, frames: usize) -> Result<Option<Vec<Iq32>>> {
        if self.rx_ch == 0 {
            return Ok(None);
        }
        Ok(self.rx_mapped(frames)?.map(|data| words(data).collect()))
    }

    fn start_wf(&mut self, slot: usize, f_hz: f64, decim: u16, mode: WfMode) -> Result<()> {
        if slot >= self.wf_ch {
            return Err(Error::InvalidChannel(slot));
        }
        if decim == 0 || decim > 8192 || !decim.is_power_of_two() {
            return Err(Error::InvalidParam(
                "WF decimation must be a power of two 1..=8192",
            ));
        }
        let word = nco_word(f_hz - self.rf_base(), self.adc_assumed);
        let s = &mut self.wf[slot];
        s.decim = decim;
        s.mode = mode;
        s.word = word;
        s.gaps = 0;
        self.wf_restart(slot)
    }

    fn wf_gaps(&self, slot: usize) -> u64 {
        self.wf.get(slot).map_or(0, |s| s.gaps)
    }

    fn read_wf(&mut self, slot: usize, buf: &mut [Iq16]) -> Result<usize> {
        if slot >= self.wf_ch {
            return Err(Error::InvalidChannel(slot));
        }
        if !self.wf[slot].active {
            return Ok(0);
        }
        let mut want = buf.len();
        if self.wf[slot].mode == WfMode::OneShot {
            want = want.min(WF_BLOCK - self.wf[slot].produced as usize);
        }
        let s = &mut self.wf[slot];
        let have = s.stage.len();
        if have < want * 4 {
            s.stage.resize(want * 4, 0);
            let got = self
                .dev
                .wf_read(slot as u16, &mut s.stage[have..])
                .map_err(io)?;
            s.stage.truncate(have + got);
            if got > 0 {
                s.last_data = Instant::now();
            }
        }
        let n = (s.stage.len() / 4).min(want);
        for (k, c) in s.stage[..n * 4].as_chunks::<4>().0.iter().enumerate() {
            buf[k] = Iq16 {
                i: i16::from_le_bytes([c[0], c[1]]),
                q: i16::from_le_bytes([c[2], c[3]]),
            };
        }
        s.stage.drain(..n * 4);
        s.produced += n as u64;
        let block_done = s.produced >= WF_BLOCK as u64;
        if s.mode == WfMode::OneShot && block_done {
            s.active = false;
        }
        if self.wf[slot].mode == WfMode::Continuous
            && ((!self.has_stats && block_done && self.wf[slot].stage.is_empty())
                || (n == 0 && self.wf[slot].last_data.elapsed() > self.wf_stall_limit(slot)))
        {
            // stock driver: one-shot only, start the next block now
            self.wf_restart(slot)?;
            self.wf[slot].gaps += 1;
        }
        Ok(n)
    }

    fn front_end(&mut self, fe: FrontEnd) -> Result<()> {
        if !(0.0..=31.5).contains(&fe.atten_db) {
            return Err(Error::InvalidParam("attenuation 0..31.5 dB"));
        }
        if fe.antenna > 0x3f {
            return Err(Error::InvalidParam("antenna is 6 bits"));
        }
        self.dev
            .set(AD8370_SET, atten_code(fe.atten_db))
            .map_err(io)?;
        // the configured path whatever `fe` says (the hw thread knows
        // nothing of bands)
        self.dev
            .set(MODE_SET, (fe.vhf_path || self.cfg.vhf_path) as u32)
            .map_err(io)?;
        // the configured reference whatever `fe` says (as the RF path)
        self.dev
            .set(CLK_SET, (!(fe.ext_ref || self.cfg.ext_ref)) as u32)
            .map_err(io)?;
        let mut g = self.gpio & !(GPIO_ANTENNA_MASK | GPIO_DITHER | GPIO_PGA | GPIO_LED);
        g |= fe.antenna as u32 & GPIO_ANTENNA_MASK;
        if fe.dither {
            g |= GPIO_DITHER;
        }
        if fe.pga {
            g |= GPIO_PGA;
        }
        if fe.led {
            g |= GPIO_LED;
        }
        self.dev.set(SET_GPIO_MASK, g).map_err(io)?;
        self.gpio = g;
        Ok(())
    }

    fn pps(&mut self) -> Result<Option<u32>> {
        self.dev.pps_read().map_err(io)
    }

    fn hw_stats(&mut self) -> Result<Option<HwStats>> {
        if !self.has_stats {
            return Ok(None);
        }
        Ok(self.dev.stats().map_err(io)?.map(|s| HwStats {
            adc_overflows: s.adc_overflows,
            adc_peak: s.adc_peak,
            pll_unlocks: s.flags >> 16,
            rx_frames_dropped: s.rx_frames_dropped,
            rx_overruns: s.rx_overruns,
            rx_overrun_bytes: s.rx_overrun_bytes,
        }))
    }

    fn sample_counter(&mut self) -> Option<u64> {
        None
    }

    fn capture_arm(&mut self, post: usize) -> Result<()> {
        self.dev
            .capture(&mut Capture {
                op: CAPTURE_ARM,
                triggers: CAPTURE_ON_OVERFLOW,
                post: post as u32,
                ..Default::default()
            })
            .map_err(io)
    }

    fn capture_off(&mut self) -> Result<()> {
        self.dev
            .capture(&mut Capture {
                op: CAPTURE_OFF,
                ..Default::default()
            })
            .map_err(io)
    }

    fn capture_status(&mut self) -> Result<web888_radio::CaptureStatus> {
        let mut c = Capture {
            op: CAPTURE_STATUS,
            ..Default::default()
        };
        self.dev.capture(&mut c).map_err(io)?;
        let full = c.flags & CAPTURE_FULL != 0;
        let (ring, next) = (c.ring_bytes as usize / 2, c.next as usize / 2);
        Ok(web888_radio::CaptureStatus {
            done: c.state == CAPTURE_DONE,
            broken: c.flags & CAPTURE_BROKEN != 0,
            ring,
            start: if full { next } else { 0 },
            len: if full { ring } else { next },
            after: c.after as usize,
            end_sample: c.end_sample,
        })
    }

    fn capture_read(&mut self, at: usize, buf: &mut [i16]) -> Result<usize> {
        let mut c = Capture {
            op: CAPTURE_STATUS,
            ..Default::default()
        };
        self.dev.capture(&mut c).map_err(io)?;
        let ring = self.dev.capture_ring(c.ring_bytes as usize).map_err(io)?;
        let from = ring.get(2 * at..).unwrap_or_default();
        let n = buf.len().min(from.len() / 2);
        for (d, s) in buf[..n].iter_mut().zip(from.as_chunks::<2>().0) {
            *d = i16::from_le_bytes(*s);
        }
        Ok(n)
    }

    fn pps_stamp(&mut self) -> Result<Option<web888_radio::PpsStamp>> {
        if !self.has_stats {
            return Ok(None);
        }
        Ok(self
            .dev
            .pps_stamp()
            .map_err(io)?
            .filter(|s| s.seq != 0)
            .map(|s| web888_radio::PpsStamp {
                seq: s.seq,
                sample: s.sample,
                rx: (self.rx_ch > 0).then_some((s.frames[0], s.phase[0])),
                bins: self.pfb.is_some().then_some((s.frames[1], s.phase[1])),
            }))
    }

    fn identity(&self) -> Identity {
        Identity {
            backend: "zynqsdr",
            signature: self.signature,
            dna: Some(self.dna),
            build_id: self.build_id,
            live: true,
        }
    }
}

/// The channelizer bitstream; with any other every call fails.
impl<D: Device> BinRadio for ZynqsdrRadio<D> {
    fn bin_caps(&self) -> BinCaps {
        let on = self.pfb.is_some();
        BinCaps {
            bin_hz: self.adc_assumed / 4096.0,
            frame_rate: self.adc_assumed / 2048.0,
            // bin 2047's slot carries the next frame's header
            bins: if on { pfb::POWER_BINS - 1 } else { 0 },
            first_hz: self.rf_base(),
            wraps: false,
            max_selected: if on { 64 } else { 0 },
        }
    }

    fn set_bins(&mut self, bins: &[usize]) -> Result<u8> {
        let caps = self.bin_caps();
        let p = pfb_mut(&mut self.pfb)?;
        let sel = selection(bins, caps.bins, caps.max_selected);
        let mut mask = [0u32; 64];
        for &b in &sel {
            mask[b / 32] |= 1 << (b % 32);
        }
        p.selection_in_use(&mut self.dev);
        // 1..=15, never the one in use: a new one switches the banks
        let generation = p.generation % 15 + 1;
        self.dev
            .pfb_set_mask(generation as u32, &mask)
            .map_err(io)?;
        p.bins.set_selection(generation, Arc::from(sel));
        p.generation = generation;
        if p.streams & PFB_BINS == 0 {
            p.start(&mut self.dev, p.streams | PFB_BINS)?;
        }
        Ok(generation)
    }

    fn read_bins(&mut self, out: &mut Vec<BinFrames>) -> Result<usize> {
        let p = pfb_mut(&mut self.pfb)?;
        if p.streams & PFB_BINS == 0 {
            return Ok(0);
        }
        let mut n = 0;
        let mut done = 0;
        while let Some(data) = self.dev.ring_next(PFB_BINS, done).map_err(io)? {
            if data.is_empty() {
                return Ok(n);
            }
            n += p.bins.push(data, out);
            done = data.len();
        }
        loop {
            let got = self.dev.pfb_read(PFB_BINS, &mut p.buf).map_err(io)?;
            n += p.bins.push(&p.buf[..got], out);
            if got < p.buf.len() {
                return Ok(n);
            }
        }
    }

    fn set_power(&mut self, frames: u16) -> Result<()> {
        let p = pfb_mut(&mut self.pfb)?;
        // what the ring holds is of the length before
        p.pump_power(&mut self.dev)?;
        let running = p.streams & PFB_POWER != 0;
        let old = p.power_frames;
        p.power_frames = frames;
        let streams = if p.power_on() {
            p.streams | PFB_POWER
        } else {
            p.streams & !PFB_POWER
        };
        if let Err(e) = p.start(&mut self.dev, streams) {
            p.power_frames = old;
            return Err(e);
        }
        // the zoom jobs in flight stay registered
        if frames != old {
            p.power.set_frames(frames, running);
        }
        Ok(())
    }

    fn read_power(&mut self, line: &mut Vec<f32>) -> Result<Option<u32>> {
        let p = pfb_mut(&mut self.pfb)?;
        p.pump_power(&mut self.dev)?;
        Ok(p.power.pop().map(|(n, l)| {
            *line = l;
            n
        }))
    }

    fn zoom_caps(&self) -> Option<ZoomCaps> {
        self.pfb.as_ref().and_then(|p| p.zoom)
    }

    fn submit_zoom(&mut self, jobs: &[ZoomJob]) -> Result<usize> {
        let p = pfb_mut(&mut self.pfb)?;
        if p.zoom.is_none() {
            return Err(Error::Unsupported("no zoom engine"));
        }
        if !p.zoom_on {
            // the results come on the power ring: it runs from now on
            p.zoom_on = true;
            if p.streams & PFB_POWER == 0
                && let Err(e) = p.start(&mut self.dev, p.streams | PFB_POWER)
            {
                p.zoom_on = false;
                return Err(e);
            }
        }
        let mut n = 0;
        for part in jobs.chunks(PFB_ZOOM_MAX) {
            let mut words = [0u32; PFB_ZOOM_MAX];
            for (w, j) in words.iter_mut().zip(part) {
                *w = j.word();
            }
            let k = self
                .dev
                .pfb_zoom(&words[..part.len()])
                .map_err(io)?
                .min(part.len());
            // registered before the ring is read again
            for j in &part[..k] {
                p.power.expect_zoom(j.tag, j.points());
            }
            n += k;
            if k < part.len() {
                break;
            }
        }
        Ok(n)
    }

    fn read_zoom(&mut self, out: &mut Vec<ZoomResult>) -> Result<usize> {
        let Some(p) = self.pfb.as_mut().filter(|p| p.zoom_on) else {
            return Ok(0);
        };
        p.pump_power(&mut self.dev)?;
        let before = out.len();
        out.extend(std::iter::from_fn(|| p.power.pop_zoom()));
        Ok(out.len() - before)
    }
}

fn f_is_vhf(signature: u32) -> bool {
    channelizer_clock(signature) == Some(ADC_HZ_VHF)
}

fn pfb_mut(p: &mut Option<Pfb>) -> Result<&mut Pfb> {
    p.as_mut()
        .ok_or(Error::Unsupported("not the channelizer bitstream"))
}
