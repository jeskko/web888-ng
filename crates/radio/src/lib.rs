// SPDX-License-Identifier: GPL-3.0-or-later
//! Hardware abstraction for the Web-888.
//!
//! The [`Radio`] trait is the only way the rest of web888d touches hardware.
//! Backends: `Sim` (crate `web888-sim`), later `ZynqsdrIoctl` (stock driver)
//! and the open driver. The data formats and channel math here follow the
//! FPGA contract in web888-ng-hw (`fpga/doc/register-map.md`,
//! `docs/stock-driver.md`).

use std::fmt;

pub mod bins;
pub mod block;
pub mod chan;
pub mod clock;
pub mod timebase;

pub use block::*;
pub use chan::*;

/// One RX sample of one channel, exactly as in the DMA ring
/// (little endian, I at the lower address). Full scale: see [`RX_DC_FULL_SCALE`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Iq32 {
    pub i: i32,
    pub q: i32,
}

impl From<Iq32> for (i32, i32) {
    fn from(s: Iq32) -> Self {
        (s.i, s.q)
    }
}

/// One waterfall sample, as in the WF ring (I in bits 15:0, Q in 31:16).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Iq16 {
    pub i: i16,
    pub q: i16,
}

/// Which bitstream / ADC clock family is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    /// 122.88 MHz ADC clock, 0..61 MHz (stock: 12 RX channels).
    Hf,
    /// 61.44..110.592 MHz ADC clock (narrowband / airband; stock: 13 RX).
    Vhf,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Caps {
    pub variant: Variant,
    pub rx_channels: usize,
    pub wf_channels: usize,
    /// Nominal ADC sample rate in Hz (uncorrected).
    pub adc_hz: f64,
    /// Accepted stage-2 RX decimation range (total decimation = 256 * r2).
    pub rx_r2: std::ops::RangeInclusive<u16>,
    /// Smallest and largest WF decimation (powers of two).
    pub wf_decim_min: u16,
    pub wf_decim_max: u16,
    /// WF block length in one-shot mode.
    pub wf_block: usize,
    /// Open FPGA: 64-bit sample counter available.
    pub sample_counter: bool,
    /// Frequencies (Hz) the RX and WF channels can be tuned to with a
    /// useful signal: the ADC's first Nyquist zone on hardware, the input
    /// band on the iq backend.
    pub rf_range: std::ops::RangeInclusive<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WfMode {
    /// Capture one block of `Caps::wf_block` samples after the start, then stop.
    OneShot,
    /// Stream continuously.
    Continuous,
}

/// Analogue front end and GPIO state.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrontEnd {
    /// RF attenuator, 0..=31.5 dB in 0.5 dB steps.
    pub atten_db: f32,
    pub pga: bool,
    pub dither: bool,
    /// Antenna switch outputs (6 bits).
    pub antenna: u8,
    /// HF/VHF RF path switch (true = VHF/airband path).
    pub vhf_path: bool,
    /// External reference clock select.
    pub ext_ref: bool,
    pub led: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// Backend name, e.g. "sim", "zynqsdr".
    pub backend: &'static str,
    /// FPGA signature word (STS 0x00).
    pub signature: u32,
    /// 57-bit device DNA, if the backend has one.
    pub dna: Option<u64>,
    /// Open FPGA build id (yyyymmdd as hex digits).
    pub build_id: Option<u32>,
    /// Signals are received now (an antenna), not replayed or simulated.
    /// Only live signals may be reported to spot networks.
    pub live: bool,
}

/// Health counters of the open driver (and, with the open bitstream, the
/// FPGA). Running totals: compare successive values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HwStats {
    /// Open bitstream: ADC clocks with the overflow pin high (wraps).
    pub adc_overflows: u32,
    /// Open bitstream: the largest |sample| over the last 2^24 ADC clocks
    /// (full scale 32768).
    pub adc_peak: u32,
    /// Open bitstream: times the ADC clock's PLL lost its lock since
    /// power-on (up to 65535): each restarts the FPGA's datapath.
    pub pll_unlocks: u32,
    /// Open bitstream: RX frames lost in the FPGA FIFO since RX start.
    pub rx_frames_dropped: u32,
    /// Driver: times the reader was lapped and the driver skipped ahead.
    pub rx_overruns: u32,
    pub rx_overrun_bytes: u64,
}

/// A raw ADC capture (`Radio::capture_arm`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureStatus {
    /// Triggered and finished: the fields below hold.
    pub done: bool,
    /// Samples are missing in it.
    pub broken: bool,
    /// The ring's length and its oldest sample's place (samples); fewer
    /// than the ring's are there when it hadn't filled (then from 0).
    pub ring: usize,
    pub start: usize,
    pub len: usize,
    /// Samples from the trigger to the last one.
    pub after: usize,
    /// The last sample's number (`Radio::sample_counter`'s count).
    pub end_sample: u64,
}

/// Where the streams were at a GPS PPS edge (open driver and bitstream:
/// the FPGA latches them; hw `fpga/doc/register-map.md`, "PPS stamp").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PpsStamp {
    /// Edges since PPS start (a new stamp when it moves).
    pub seq: u32,
    /// The ADC sample counter at the edge.
    pub sample: u64,
    /// The RX frames read (when the FPGA makes them): `(frames, phase)`,
    /// the edge `phase` ADC clocks after frame `frames - 1` (counted
    /// from 0 at RX start, low 32 bits) left the chain.
    pub rx: Option<(u32, u32)>,
    /// The channelizer's bins: `(next, phase)`, the edge `phase` ADC
    /// clocks after the header of frame `next - 1` (header numbers, low
    /// 32 bits) left the channelizer.
    pub bins: Option<(u32, u32)>,
}

#[derive(Debug)]
pub enum Error {
    InvalidChannel(usize),
    InvalidParam(&'static str),
    /// Buffer length is not a whole number of RX frames.
    BadBuffer,
    Unsupported(&'static str),
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidChannel(c) => write!(f, "invalid channel {c}"),
            Error::InvalidParam(p) => write!(f, "invalid parameter: {p}"),
            Error::BadBuffer => write!(f, "buffer is not a whole number of RX frames"),
            Error::Unsupported(w) => write!(f, "unsupported: {w}"),
            Error::Io(e) => write!(f, "I/O: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Hardware backend. Owned by the hw thread; all calls are non-blocking.
pub trait Radio: Send {
    fn caps(&self) -> Caps;

    /// ADC sample rate currently used for NCO words (nominal or PPS-corrected).
    fn adc_hz(&self) -> f64;
    /// Set the PPS-corrected ADC rate; NCO words are recomputed on the next tune.
    fn set_adc_hz(&mut self, hz: f64);

    /// Set the stage-2 RX decimation (all channels share one output rate);
    /// restarts the RX stream.
    fn set_rx_rate(&mut self, r2: u16) -> Result<()>;
    fn rx_r2(&self) -> u16;
    /// Start the RX stream over at its rate, from frame 0 (the channels
    /// stay tuned).
    fn restart_rx(&mut self) -> Result<()> {
        self.set_rx_rate(self.rx_r2())
    }
    /// ADC clocks an RX frame's samples are late by when the RX stream's
    /// frame counter moves past it (where the PPS stamp places an edge),
    /// and what that may be off by (ADC clocks). Default: the DDC's CIC
    /// chain ([`rx_delay_clocks`]), exact.
    fn rx_delay(&self) -> (f64, f64) {
        (rx_delay_clocks(self.rx_r2()), 0.0)
    }
    fn tune_rx(&mut self, ch: usize, f_hz: f64) -> Result<()>;
    /// Nobody needs channel `ch`'s output until it is tuned again. The
    /// FPGA runs every channel anyway; a backend that computes channels
    /// in software stops it (it reads zeros).
    fn idle_rx(&mut self, _ch: usize) -> Result<()> {
        Ok(())
    }

    /// Read whole RX frames (`caps().rx_channels` samples each, channel 0
    /// first) into `buf`. Returns the number of frames; 0 if none are ready.
    fn read_rx(&mut self, buf: &mut [Iq32]) -> Result<usize>;
    /// The same as a vector of its own, at most `frames`: from a radio
    /// whose samples lie in memory already, copied once. None: not such a
    /// one (nor later; use `read_rx`).
    fn read_rx_owned(&mut self, _frames: usize) -> Result<Option<Vec<Iq32>>> {
        Ok(None)
    }

    fn start_wf(&mut self, slot: usize, f_hz: f64, decim: u16, mode: WfMode) -> Result<()>;
    /// Read WF samples; returns the count (0 if none ready, or one-shot done).
    fn read_wf(&mut self, slot: usize, buf: &mut [Iq16]) -> Result<usize>;
    /// Discontinuities in a continuous WF stream since `start_wf` (block
    /// restarts on the stock driver, overruns). A gap counted by the time a
    /// `read_wf` returns lies before the samples of the next read.
    fn wf_gaps(&self, _slot: usize) -> u64 {
        0
    }

    fn front_end(&mut self, fe: FrontEnd) -> Result<()>;

    /// Next PPS period in ADC clocks, if a new one arrived.
    fn pps(&mut self) -> Result<Option<u32>>;
    /// Health counters, if the backend has them (open driver).
    fn hw_stats(&mut self) -> Result<Option<HwStats>> {
        Ok(None)
    }
    /// Open FPGA only: ADC samples since reset.
    fn sample_counter(&mut self) -> Option<u64>;
    /// The last PPS edge's stamp (open driver and bitstream), if any.
    fn pps_stamp(&mut self) -> Result<Option<PpsStamp>> {
        Ok(None)
    }
    /// The edge of `stamp` was at UTC `utc` (s): streams other than RX
    /// that keep their own timebase (the channelizer's bins) anchor it.
    fn pps_anchor(&mut self, _stamp: &PpsStamp, _utc: f64) {}
    /// The ADC clock's frequency stepped (`HwStatus::adc_steps`): streams
    /// that keep their own timebase restart its GPS line.
    fn clock_stepped(&mut self) {}

    /// Keep the ADC's own samples in a ring until the ADC overflows, then
    /// `post` samples more (a capture running is dropped). The channelizer
    /// bitstream's raw ADC capture; unsupported elsewhere.
    fn capture_arm(&mut self, _post: usize) -> Result<()> {
        Err(Error::Unsupported("no raw ADC capture"))
    }
    fn capture_off(&mut self) -> Result<()> {
        Ok(())
    }
    fn capture_status(&mut self) -> Result<CaptureStatus> {
        Err(Error::Unsupported("no raw ADC capture"))
    }
    /// Samples of the finished capture from place `at` of its ring; returns
    /// the count (short at the ring's end).
    fn capture_read(&mut self, _at: usize, _buf: &mut [i16]) -> Result<usize> {
        Err(Error::Unsupported("no raw ADC capture"))
    }

    fn identity(&self) -> Identity;
}
