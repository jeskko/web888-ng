// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline CW decoding with an explicit-duration (segmental) hidden
//! Markov model over the Morse code tree, for labelling recordings with
//! calibrated per-character confidences. Workstation-scale: it costs far
//! more CPU than [`crate::decode`], and is not meant for the receiver or
//! the browser.
//!
//! # Method
//!
//! The input is one signal's channel (complex baseband at [`ENV_FS`], the
//! carrier within about ±15 Hz of 0), seconds to hours long.
//!
//! 1. **Overs.** The channel is cut at silent gaps (≥ 2.5 s with no keyed
//!    energy within ±`span` Hz, [`decode::transmissions`]); each over gets
//!    its own carrier frequency ([`decode::fine_freq`], ±`span` Hz), speed,
//!    timing and levels. The carrier is mixed to 0 Hz.
//! 2. **Frames.** For a unit (dot) length `u` the over is low-passed
//!    (Hamming-windowed sinc, cut-off `fc_units / u`, roughly matched to a
//!    dot; wider when flutter spreads the carrier, measured as the width
//!    holding 80 % of the carrier peak's power) and sampled every `u / 4`
//!    (a frame). Each frame's complex value `z` gives the power `P = |z|²`.
//! 3. **Soft evidence.** Per frame, the log-likelihood ratio of mark
//!    against space: space is complex Gaussian noise of power `N(t)` plus
//!    a small leakage of the mark level (the filter's smear, which caps
//!    the evidence of a strong signal); a mark is a Rician signal (a steady
//!    part of power `S(t)` and a scattered part, so that fading fits too)
//!    plus that noise: `ln N/V − (P+S)/V + P/N + ln I0(2√(SP)/V)`, `V` the
//!    scattered plus noise power; while they still stand clear of the
//!    noise, weaker mark levels (a fade the level tracker missed) are mixed
//!    in. Noise and mark levels are tracked over time (QSB) from the
//!    previous pass's labels: the noise over ~3 s of spaces, the mark
//!    level over ~0.3 s (or 3 units) of marks, the steady share from the
//!    spread of the marks' power. The ratios are scaled by the effective
//!    number of independent frames (the low-pass makes neighbouring
//!    frames' noise correlated) times `gamma`, and clamped (impulses).
//! 4. **Segmental Viterbi over the code tree.** A path is a sequence of
//!    segments: marks of 1 or 3 units, gaps of 1 (inside a character), 3
//!    (between characters) or 7 units (between words), and idle frames
//!    after a word gap (silence of any length). A mark segment scores the
//!    sum of its frames' ratios; every segment scores its log-normal
//!    duration probability. The state after a mark is the node of the
//!    Morse code tree (`morse::MORSE`) reached, so only valid code
//!    sequences are characters; ending a character on a node that is no
//!    character is allowed but costs ln 0.01 and reads `*`. The unit is a
//!    state too: a grid of lengths 7 % apart (11 points, ±40 %, while the
//!    speed is estimated; 7 in the final passes) around the over's
//!    estimate, which may step by one point at each character boundary, so
//!    the speed drifts slowly as hand keying does. The best path over each
//!    window (30 s, 4 s margins) is the transcript. The lattice is laid
//!    out so that the recursion over the tree's nodes is a vector
//!    operation.
//! 5. **Speed and timing.** Five grid centres from 8 to 50 WPM are each
//!    decoded (the over's first 30 s) on frames matched to them. Their
//!    paths are compared on common data, the raw samples: each mark's
//!    Rician log-likelihood ratio from coherent sums over 20 ms chunks
//!    (with flutter, a steady and a fading carrier half each), its edges
//!    refined to the sample, plus the path's own duration prior. A
//!    hypothesis whose dots are under a quarter or over three quarters of
//!    its elements is penalised: at a third or three times the speed every
//!    element reads as a T or an E, and the code itself (not any language)
//!    has about as many dots as dashes. Then, twice (over the first 60 s),
//!    the decoded path re-estimates the levels, the over's unit and every
//!    segment class's mean and spread (dash/dot ratio, gaps; the character
//!    and word gaps by a two-cluster split of the long gaps, so Farnsworth
//!    spacing is learnt), kept if it rates better the same way.
//! 6. **Confidence.** Forward–backward over the same lattice (linear
//!    domain, rescaled per frame), with the ratios at the temperature
//!    `gamma_post`, gives the posterior probability that a character with
//!    this label ends within ±0.75 unit of where the best path ends it.
//!    Nothing but the signal and the code table decides a character: there
//!    is no language model, dictionary or callsign list, and every
//!    character and gap prior is flat.
//!
//! `gamma` (2.5) and `gamma_post` (1.0) were set on synthetic signals
//! (`examples/hmmbench.rs`): the first for the character error rate, the
//! second so that the confidences are calibrated.

// index loops: the recursions read as their equations
#![allow(clippy::needless_range_loop)]

use crate::decode::{self, ENV_FS};
use crate::dsp;
use crate::morse;
use num_complex::Complex32;

/// Options for [`decode`].
#[derive(Clone, Debug)]
pub struct HmmOpts {
    /// The carrier is searched within ±span Hz of 0.
    pub span: f64,
    /// Speed range (WPM) of the initial search.
    pub min_wpm: f64,
    pub max_wpm: f64,
    /// Decoding window and its margins (s).
    pub window: f64,
    pub margin: f64,
    /// Time of x[0] (s).
    pub t0: f64,
    /// Scale of the per-frame log-likelihood ratios in decoding.
    pub gamma: f64,
    /// Their scale in the posterior (the confidences' temperature).
    pub gamma_post: f64,
    /// Frame low-pass cut-off in 1/unit.
    pub fc_units: f64,
    /// Silent gap (s) that splits overs.
    pub split_gap: f64,
    /// A known speed (WPM): no search (re-estimation still refines it).
    pub wpm: Option<f64>,
}

impl Default for HmmOpts {
    fn default() -> Self {
        HmmOpts {
            span: 20.0,
            min_wpm: 8.0,
            max_wpm: 50.0,
            window: 30.0,
            margin: 4.0,
            t0: 0.0,
            gamma: 2.5,
            gamma_post: 1.0,
            fc_units: 0.8,
            split_gap: 2.5,
            wpm: None,
        }
    }
}

/// A decoded character (or a word space, `" "`).
#[derive(Clone, Debug, PartialEq)]
pub struct HmmChar {
    pub ch: String,
    /// Start of the first mark and end of the last (s); a space spans its
    /// gap.
    pub t0: f64,
    pub t1: f64,
    /// Posterior probability that this character is right (spaces: 1).
    pub conf: f64,
}

/// One over: what was estimated for it.
#[derive(Clone, Debug)]
pub struct Over {
    pub t0: f64,
    pub t1: f64,
    pub wpm: f64,
    /// Carrier offset (Hz).
    pub freq: f64,
    /// Mark power over noise in 2500 Hz (dB).
    pub snr: f64,
    /// Character and word gaps (units).
    pub char_gap: f64,
    pub word_gap: f64,
}

#[derive(Clone, Debug, Default)]
pub struct HmmResult {
    /// Characters and word spaces in time order.
    pub chars: Vec<HmmChar>,
    pub overs: Vec<Over>,
}

/// A word: its characters and their confidences.
#[derive(Clone, Debug)]
pub struct Word {
    pub text: String,
    pub t0: f64,
    pub t1: f64,
    pub cc: Vec<f64>,
}

impl HmmResult {
    /// The text, words separated by single spaces.
    pub fn text(&self) -> String {
        self.text_min(0.0)
    }

    /// The text of the characters with confidence ≥ `min` (others `_`).
    pub fn text_min(&self, min: f64) -> String {
        let mut s = String::new();
        for c in &self.chars {
            if c.ch == " " {
                if !s.is_empty() && !s.ends_with(' ') {
                    s.push(' ');
                }
            } else if c.conf >= min {
                s.push_str(&c.ch);
            } else {
                s.push('_');
            }
        }
        s.trim_end().to_string()
    }

    /// Words (characters between spaces).
    pub fn words(&self) -> Vec<Word> {
        let mut out = Vec::new();
        let mut cur: Option<Word> = None;
        for c in &self.chars {
            if c.ch == " " {
                if let Some(w) = cur.take() {
                    out.push(w);
                }
                continue;
            }
            let w = cur.get_or_insert_with(|| Word {
                text: String::new(),
                t0: c.t0,
                t1: c.t1,
                cc: Vec::new(),
            });
            w.text.push_str(&c.ch);
            w.t1 = c.t1;
            w.cc.push(c.conf);
        }
        if let Some(w) = cur {
            out.push(w);
        }
        out
    }
}

// ---------------------------------------------------------------- the tree

const NONE: u16 = u16::MAX;

/// The Morse code tree: node 0 is the root (no element yet); child 0 is a
/// dot, child 1 a dash.
struct Trie {
    child: Vec<[u16; 2]>,
    parent: Vec<u16>,
    label: Vec<Option<&'static str>>,
    /// Nodes with children (inner[0] is the root).
    inner: Vec<u16>,
    /// node -> index in `inner`, or NONE.
    eidx: Vec<u16>,
}

impl Trie {
    fn new() -> Trie {
        let mut child = vec![[NONE; 2]];
        let mut parent = vec![NONE];
        let mut label: Vec<Option<&'static str>> = vec![None];
        for (_, code) in morse::MORSE {
            let mut n = 0usize;
            for e in code.chars() {
                let k = usize::from(e == '-');
                if child[n][k] == NONE {
                    child[n][k] = child.len() as u16;
                    child.push([NONE; 2]);
                    parent.push(n as u16);
                    label.push(None);
                }
                n = child[n][k] as usize;
            }
            label[n] = Some(morse::decode(code));
        }
        let inner: Vec<u16> = (0..child.len())
            .filter(|&n| child[n] != [NONE; 2])
            .map(|n| n as u16)
            .collect();
        let mut eidx = vec![NONE; child.len()];
        for (i, &n) in inner.iter().enumerate() {
            eidx[n as usize] = i as u16;
        }
        Trie {
            child,
            parent,
            label,
            inner,
            eidx,
        }
    }

    fn len(&self) -> usize {
        self.child.len()
    }

    /// Element kind (0 dot, 1 dash) of the edge into node n.
    fn kind(&self, n: usize) -> usize {
        let p = self.parent[n] as usize;
        usize::from(self.child[p][1] == n as u16)
    }
}

// ---------------------------------------------------------------- the model

const DOT: usize = 0;
const DASH: usize = 1;
const IG: usize = 2;
const CG: usize = 3;
const WG: usize = 4;
/// Grid of unit lengths around the over's estimate: points while the
/// speed is searched and estimated, and in the final passes.
const UMAX: usize = 11;
const U_FINAL: usize = 7;
const _: () = assert!(U_FINAL <= UMAX);
const GRID_STEP: f64 = 1.07;
/// Frames per unit at the grid centre.
const FPU: f64 = 4.0;
const LN_EPS: f32 = -8.0;
/// Word gaps' share of character ends.
const P_WORD: f32 = 0.3;
/// Leakage of the mark level into spaces (filter smear, key clicks,
/// echoes): caps the evidence of a clean, strong signal.
const LEAK: f32 = 0.02;
/// The mark's level as a mixture: shares of the tracked signal power and
/// their weights (a weaker level only while it stands `MIXGATE` × the
/// noise).
const MIX_A: [f32; 3] = [1.0, 0.25, 0.06];
const MIX_W: [f32; 3] = [0.8, 0.12, 0.08];
/// Floors of the segment classes' log s.d.
const SIG_MIN: [f64; 5] = [0.1, 0.1, 0.1, 0.1, 0.1];
/// Penalty (nats per element) on a speed hypothesis whose dots are
/// fewer than a quarter or more than three quarters of its elements: a
/// property of the code itself (a third or three times the speed reads
/// every element as a T or an E), not of any language.
const DOT_PEN: f64 = 60.0;
/// Share of word gaps that go on into idle.
const P_IDLE: f32 = 0.1;
/// Exit rate (per s) from idle.
const IDLE_RATE: f64 = 0.2;

/// Segment classes' duration (units): mean ratio and log s.d.
#[derive(Clone, Debug)]
struct Timing {
    r: [f64; 5],
    sig: [f64; 5],
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            r: [1.0, 3.0, 1.0, 3.0, 7.0],
            sig: [0.25, 0.2, 0.3, 0.3, 0.35],
        }
    }
}

/// A duration distribution over whole frames.
struct Tab {
    dmin: usize,
    lp: Vec<f32>,
    p: Vec<f32>,
}

impl Tab {
    fn new(mean: f64, sig: f64) -> Tab {
        let dmin = ((mean * (-3.0 * sig).exp()).floor() as usize).max(1);
        let dmax = ((mean * (3.0 * sig).exp()).ceil() as usize).max(dmin);
        let w: Vec<f64> = (dmin..=dmax)
            .map(|d| {
                let z = ((d as f64).ln() - mean.ln()) / sig;
                (-0.5 * z * z).exp() / d as f64
            })
            .collect();
        let s: f64 = w.iter().sum();
        Tab {
            dmin,
            lp: w.iter().map(|v| (v / s).ln() as f32).collect(),
            p: w.iter().map(|v| (v / s) as f32).collect(),
        }
    }

    fn dmax(&self) -> usize {
        self.dmin + self.p.len() - 1
    }
}

/// The lattice: per (frame, unit) a block of `s` slots, laid out so that
/// the mark recursion is a vector operation:
///
/// - `M[k·ne + i]`, `0 ≤ i < ne`: a mark of kind k (0 dot, 1 dash) just
///   ended on the k child of inner node i (slots of absent children are
///   masked);
/// - `E[i]` at `2·ne + i`: ready for a mark at inner node i (`E[0]`: at
///   the root, a character may start);
/// - and, in arrays of their own per (frame, unit), `Q`: idle (silence
///   after a word gap), and `BE`: a character just ended (forward: the best
///   or total over `M` with its end probability; backward: the future
///   after a character end).
struct Model {
    /// Grid points of the unit.
    nu: usize,
    ugrid: Vec<f64>,
    /// [class * nu + u]
    tabs: Vec<Tab>,
    ne: usize,
    s: usize,
    /// Per M slot: the tree node (NONE: absent), 0/NEG mask, 1/0 mask, the
    /// character end probability, and the node's inner index (or NONE).
    node_of: Vec<u16>,
    lmask: Vec<f32>,
    mask: Vec<f32>,
    p_end: Vec<f32>,
    lp_end: Vec<f32>,
    inner_of: Vec<u16>,
    /// Per tree node: its M slot.
    mslot: Vec<u16>,
    /// Per inner node i ≥ 1: its M slot and the probability that another
    /// element follows.
    msi: Vec<usize>,
    p_intra: Vec<f32>,
    lp_intra: Vec<f32>,
    p_stay: f32,
    lp_stay: f32,
    p_exit: f32,
    lp_exit: f32,
    /// After a word gap: into idle, or on to the next character.
    p_idle: f32,
    lp_idle: f32,
    p_go: f32,
    lp_go: f32,
    /// u' − u = −1, 0, +1 at a character boundary.
    ptr: [f32; 3],
    lptr: [f32; 3],
    dmax: usize,
}

impl Model {
    fn new(tr: &Trie, ucentre: f64, tm: &Timing, frame_s: f64, nu: usize) -> Model {
        let ugrid: Vec<f64> = (0..nu)
            .map(|j| ucentre * GRID_STEP.powf(j as f64 - (nu - 1) as f64 / 2.0))
            .collect();
        let mut tabs = Vec::with_capacity(5 * nu);
        for k in 0..5 {
            for &u in &ugrid {
                tabs.push(Tab::new(tm.r[k] * u, tm.sig[k]));
            }
        }
        let dmax = tabs.iter().map(Tab::dmax).max().unwrap_or(1);
        let ne = tr.inner.len();
        // a node's (intra, end) probabilities: flat over what may follow
        let probs = |n: usize| -> (f32, f32) {
            let kids = tr.child[n] != [NONE; 2];
            match (kids, tr.label[n].is_some()) {
                (true, true) => (0.5, 0.5),
                (true, false) => (0.99, 0.01),
                _ => (0.0, 1.0),
            }
        };
        let mut node_of = vec![NONE; 2 * ne];
        let mut mslot = vec![NONE; tr.len()];
        for (i, &n) in tr.inner.iter().enumerate() {
            for k in 0..2 {
                let c = tr.child[n as usize][k];
                if c != NONE {
                    node_of[k * ne + i] = c;
                    mslot[c as usize] = (k * ne + i) as u16;
                }
            }
        }
        let ln = |v: f32| if v > 0.0 { v.ln() } else { NEG };
        let mask: Vec<f32> = node_of.iter().map(|&n| f32::from(n != NONE)).collect();
        let p_end: Vec<f32> = node_of
            .iter()
            .map(|&n| if n == NONE { 0.0 } else { probs(n as usize).1 })
            .collect();
        let inner_of: Vec<u16> = node_of
            .iter()
            .map(|&n| if n == NONE { NONE } else { tr.eidx[n as usize] })
            .collect();
        let msi: Vec<usize> = tr
            .inner
            .iter()
            .map(|&n| {
                if n == 0 {
                    0
                } else {
                    mslot[n as usize] as usize
                }
            })
            .collect();
        let p_intra: Vec<f32> = tr
            .inner
            .iter()
            .map(|&n| if n == 0 { 0.0 } else { probs(n as usize).0 })
            .collect();
        let p_exit = (IDLE_RATE * frame_s).min(0.5) as f32;
        let p_idle = P_IDLE as f64 as f32;
        let ptr = [0.1f32, 0.8, 0.1];
        Model {
            nu,
            ugrid,
            tabs,
            ne,
            s: 3 * ne,
            lmask: mask
                .iter()
                .map(|&v| if v > 0.0 { 0.0 } else { NEG })
                .collect(),
            mask,
            lp_end: p_end.iter().map(|&v| ln(v)).collect(),
            p_end,
            node_of,
            inner_of,
            mslot,
            msi,
            lp_intra: p_intra.iter().map(|&v| ln(v)).collect(),
            p_intra,
            p_stay: 1.0 - p_exit,
            lp_stay: (1.0 - p_exit).ln(),
            p_exit,
            lp_exit: p_exit.ln(),
            p_idle,
            lp_idle: p_idle.ln(),
            p_go: 1.0 - p_idle,
            lp_go: (1.0 - p_idle).ln(),
            ptr,
            lptr: ptr.map(f32::ln),
            dmax,
        }
    }

    fn tab(&self, k: usize, u: usize) -> &Tab {
        &self.tabs[k * self.nu + u]
    }
    fn e(&self, i: usize) -> usize {
        2 * self.ne + i
    }
}

const NEG: f32 = -1e30;

/// A segment of the best path (frames [a, b)).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Seg {
    /// A mark ending on tree node `node`.
    Mark {
        a: usize,
        b: usize,
        u: usize,
        node: usize,
    },
    /// A gap of class IG/CG/WG.
    Gap {
        a: usize,
        b: usize,
        u: usize,
        class: usize,
    },
    /// A character on `node` ends at frame `t` (the end of its last mark).
    End { t: usize, node: usize },
    /// The path starts inside a character.
    Partial,
}

/// The best path.
struct Path {
    /// Its score, and the part of it that is the marks' evidence.
    score: f32,
    evidence: f32,
    segs: Vec<Seg>,
}

/// The best path through `c` (cumulative frame ratios, T+1 values).
///
/// The inner loops are plain maxima (vectorised); the backtrace finds the
/// argmax again along the path, with the same arithmetic.
fn viterbi(m: &Model, c: &[f64]) -> Path {
    let nu = m.nu;
    let t_len = c.len() - 1;
    let ne = m.ne;
    let s = m.s;
    let blk = nu * s;
    let eo = m.e(0);
    let ln2 = std::f32::consts::LN_2;
    let mut dl = vec![NEG; (t_len + 1) * blk];
    // per (frame, unit): idle and a character end, and their backpointers
    // (idle and E[0]: 0 = an idle frame, else d << 3 | du << 1 | word)
    let mut qv = vec![NEG; (t_len + 1) * nu];
    let mut bev = vec![NEG; (t_len + 1) * nu];
    let mut bq = vec![0u32; (t_len + 1) * nu];
    let mut be0 = vec![0u32; (t_len + 1) * nu];
    let mut bbe = vec![0u16; (t_len + 1) * nu];
    let lnu = -(nu as f32).ln();
    for u in 0..nu {
        let o = u * s;
        qv[u] = lnu;
        dl[o + eo] = lnu;
        for i in 1..ne {
            dl[o + eo + i] = lnu + LN_EPS;
        }
        let (mut be, mut arg) = (NEG, 0);
        for j in 0..2 * ne {
            dl[o + j] = lnu + LN_EPS + m.lmask[j];
            let v = dl[o + j] + m.lp_end[j];
            if v > be {
                be = v;
                arg = j;
            }
        }
        bev[u] = be;
        bbe[u] = arg as u16;
    }
    let lp_cg = (1.0 - P_WORD).ln();
    let lp_wg = P_WORD.ln();
    let mut wbest = [(NEG, 0u32); UMAX];
    let mut cbest = [(NEG, 0u32); UMAX];
    for b in 1..=t_len {
        // word and character gaps ending here, per source unit
        for u2 in 0..nu {
            for (class, lpc, out) in [(WG, lp_wg, &mut wbest), (CG, lp_cg, &mut cbest)] {
                let tab = m.tab(class, u2);
                let mut bst = (NEG, 0u32);
                for (k, &lp) in tab.lp.iter().enumerate() {
                    let d = tab.dmin + k;
                    if d > b {
                        break;
                    }
                    let v = bev[(b - d) * nu + u2] + lp;
                    if v > bst.0 {
                        bst = (v, d as u32);
                    }
                }
                out[u2] = (bst.0 + lpc, bst.1);
            }
        }
        let (head, tail) = dl.split_at_mut(b * blk);
        let cur = &mut tail[..blk];
        for u in 0..nu {
            let o = u * s;
            let (cm, ce) = cur[o..o + s].split_at_mut(2 * ne);
            // marks: M[k·ne + i] from E[i]
            for kind in 0..2 {
                let tab = m.tab(kind, u);
                let dst = &mut cm[kind * ne..(kind + 1) * ne];
                let lm = &m.lmask[kind * ne..(kind + 1) * ne];
                for (k, &lp) in tab.lp.iter().enumerate() {
                    let d = tab.dmin + k;
                    if d > b {
                        break;
                    }
                    let add = lp + (c[b] - c[b - d]) as f32 - ln2;
                    let so = (b - d) * blk + o + eo;
                    let src = &head[so..so + ne];
                    for ((dv, &sv), &mv) in dst.iter_mut().zip(src).zip(lm) {
                        *dv = dv.max(sv + add + mv);
                    }
                }
            }
            // gaps inside a character: E[i] from M[msi[i]]
            let tab = m.tab(IG, u);
            for (k, &lp) in tab.lp.iter().enumerate() {
                let d = tab.dmin + k;
                if d > b {
                    break;
                }
                let so = (b - d) * blk + o;
                let src = &head[so..so + 2 * ne];
                for i in 1..ne {
                    ce[i] = ce[i].max(src[m.msi[i]] + lp + m.lp_intra[i]);
                }
            }
            // a word gap leads to the root or into idle; idle frames stay
            // or leave for the root; a character gap leads to the root
            let qprev = qv[(b - 1) * nu + u];
            let (mut q, mut qb) = (qprev + m.lp_stay, 0u32);
            let (mut er, mut eb) = (qprev + m.lp_exit, 0u32);
            for du in 0..3usize {
                let Some(u2) = (u + du).checked_sub(1).filter(|&v| v < nu) else {
                    continue;
                };
                let lt = m.lptr[du];
                let (w, wd) = wbest[u2];
                let code = (wd << 3) | ((du as u32) << 1) | 1;
                if w + lt + m.lp_idle > q {
                    q = w + lt + m.lp_idle;
                    qb = code;
                }
                if w + lt + m.lp_go > er {
                    er = w + lt + m.lp_go;
                    eb = code;
                }
                let (cv, cd) = cbest[u2];
                if cv + lt > er {
                    er = cv + lt;
                    eb = (cd << 3) | ((du as u32) << 1);
                }
            }
            qv[b * nu + u] = q;
            bq[b * nu + u] = qb;
            ce[0] = er;
            be0[b * nu + u] = eb;
            let (mut bb, mut arg) = (NEG, 0);
            for (j, (&v, &l)) in cm.iter().zip(&m.lp_end).enumerate() {
                if v + l > bb {
                    bb = v + l;
                    arg = j;
                }
            }
            bev[b * nu + u] = bb;
            bbe[b * nu + u] = arg as u16;
        }
    }
    // the end: idle, ready, a character end with its gap cut short, or a
    // character cut by the window's end
    const SQ: usize = usize::MAX;
    const SBE: usize = usize::MAX - 1;
    let at = |t: usize, u: usize, slot: usize| match slot {
        SQ => qv[t * nu + u],
        SBE => bev[t * nu + u],
        _ => dl[t * blk + u * s + slot],
    };
    let mut best = (NEG, 0usize, 0usize, 0usize);
    for u in 0..nu {
        for slot in [SQ, eo] {
            let v = at(t_len, u, slot);
            if v > best.0 {
                best = (v, t_len, u, slot);
            }
        }
        for d in 0..=m.tab(CG, u).dmax().min(t_len) {
            let v = at(t_len - d, u, SBE);
            if v > best.0 {
                best = (v, t_len - d, u, SBE);
            }
        }
        for d in 0..=m.tab(DASH, u).dmax().min(t_len) {
            for i in 1..ne {
                let v = at(t_len - d, u, eo + i) + LN_EPS;
                if v > best.0 {
                    best = (v, t_len - d, u, eo + i);
                }
            }
        }
    }
    // backtrace
    let mut segs = Vec::new();
    let mut evidence = 0f64;
    let (score, mut t, mut u, mut slot) = best;
    if t < t_len && slot == SBE {
        segs.push(Seg::Gap {
            a: t,
            b: t_len,
            u,
            class: CG,
        });
    }
    loop {
        if t == 0 {
            if slot != SQ && slot != eo {
                segs.push(Seg::Partial);
            }
            break;
        }
        if slot == SBE {
            let j = bbe[t * nu + u] as usize;
            segs.push(Seg::End {
                t,
                node: m.node_of[j] as usize,
            });
            slot = j;
        } else if slot < 2 * ne {
            // the mark's length: the argmax again
            let (kind, i) = (slot / ne, slot % ne);
            let tab = m.tab(kind, u);
            let mut bst = (NEG, 1usize);
            for (k, &lp) in tab.lp.iter().enumerate() {
                let d = tab.dmin + k;
                if d > t {
                    break;
                }
                let add = lp + (c[t] - c[t - d]) as f32 - ln2;
                let v = dl[(t - d) * blk + u * s + eo + i] + add + m.lmask[slot];
                if v > bst.0 {
                    bst = (v, d);
                }
            }
            let d = bst.1;
            segs.push(Seg::Mark {
                a: t - d,
                b: t,
                u,
                node: m.node_of[slot] as usize,
            });
            evidence += c[t] - c[t - d];
            slot = eo + i;
            t -= d;
        } else if slot == SQ || slot == eo {
            let p = if slot == SQ {
                bq[t * nu + u]
            } else {
                be0[t * nu + u]
            } as usize;
            if p == 0 {
                // an idle frame
                t -= 1;
                slot = SQ;
            } else {
                let d = p >> 3;
                let u2 = (u + ((p >> 1) & 3)) - 1;
                segs.push(Seg::Gap {
                    a: t - d,
                    b: t,
                    u: u2,
                    class: if p & 1 == 1 { WG } else { CG },
                });
                t -= d;
                u = u2;
                slot = SBE;
            }
        } else {
            let i = slot - eo;
            let tab = m.tab(IG, u);
            let mut bst = (NEG, 1usize);
            for (k, &lp) in tab.lp.iter().enumerate() {
                let d = tab.dmin + k;
                if d > t {
                    break;
                }
                let v = dl[(t - d) * blk + u * s + m.msi[i]] + lp + m.lp_intra[i];
                if v > bst.0 {
                    bst = (v, d);
                }
            }
            let d = bst.1;
            segs.push(Seg::Gap {
                a: t - d,
                b: t,
                u,
                class: IG,
            });
            slot = m.msi[i];
            t -= d;
        }
    }
    segs.reverse();
    Path {
        score,
        evidence: evidence as f32,
        segs,
    }
}

/// Forward and backward passes (linear domain, per-frame log scales):
/// the posterior that a character on tree node n ends at frame t is
/// `fwd[M] · p_end · bend · exp(sa + sb − lnZ)`.
struct Posterior {
    fwd: Vec<f32>,
    /// Backward: the future after a character end, per (frame, unit).
    bend: Vec<f32>,
    sa: Vec<f64>,
    sb: Vec<f64>,
    lnz: f64,
    #[cfg_attr(not(test), allow(dead_code))]
    lnz_b: f64,
}

/// Scale a frame's values to a maximum of 1 (tiny values to 0); the old
/// maximum.
fn flush(parts: &mut [&mut [f32]]) -> f32 {
    let mx = parts
        .iter()
        .flat_map(|p| p.iter())
        .copied()
        .fold(0f32, f32::max);
    if mx > 0.0 {
        let inv = 1.0 / mx;
        for p in parts.iter_mut() {
            for x in p.iter_mut() {
                *x *= inv;
                if *x < 1e-30 {
                    *x = 0.0;
                }
            }
        }
    }
    mx
}

fn forward_backward(m: &Model, c: &[f64]) -> Posterior {
    let nu = m.nu;
    let t_len = c.len() - 1;
    let ne = m.ne;
    let s = m.s;
    let blk = nu * s;
    let eo = m.e(0);
    let pc = 1.0 - P_WORD;
    let pw = P_WORD;
    let eps = LN_EPS.exp();
    let dm = m.dmax;
    let mut g = vec![0f32; dm + 1];
    let mut mk = vec![0f32; dm + 1];

    // ---- forward
    let mut al = vec![0f32; (t_len + 1) * blk];
    let mut aq = vec![0f32; (t_len + 1) * nu];
    let mut abe = vec![0f32; (t_len + 1) * nu];
    let mut sa = vec![0f64; t_len + 1];
    let iu = 1.0 / nu as f32;
    for u in 0..nu {
        let o = u * s;
        aq[u] = iu;
        al[o + eo] = iu;
        for i in 1..ne {
            al[o + eo + i] = iu * eps;
        }
        for j in 0..2 * ne {
            al[o + j] = iu * eps * m.mask[j];
        }
        abe[u] = (0..2 * ne).map(|j| al[o + j] * m.p_end[j]).sum();
    }
    sa[0] = flush(&mut [&mut al[..blk], &mut aq[..nu], &mut abe[..nu]]).ln() as f64;
    let mut wsum = [0f32; UMAX];
    let mut csum = [0f32; UMAX];
    for b in 1..=t_len {
        let dhi = dm.min(b);
        let mut sc = f64::NEG_INFINITY;
        for d in 1..=dhi {
            sc = sc.max(sa[b - d] + (c[b] - c[b - d]).max(0.0));
        }
        for d in 1..=dhi {
            g[d] = (sa[b - d] - sc).exp() as f32;
            mk[d] = (sa[b - d] - sc + c[b] - c[b - d]).exp() as f32;
        }
        for u2 in 0..nu {
            for (class, out) in [(WG, &mut wsum), (CG, &mut csum)] {
                let tab = m.tab(class, u2);
                let mut acc = 0f32;
                for (k, &p) in tab.p.iter().enumerate() {
                    let d = tab.dmin + k;
                    if d > b {
                        break;
                    }
                    acc += abe[(b - d) * nu + u2] * p * g[d];
                }
                out[u2] = acc;
            }
        }
        let (head, tail) = al.split_at_mut(b * blk);
        let cur = &mut tail[..blk];
        for u in 0..nu {
            let o = u * s;
            let (cm, ce) = cur[o..o + s].split_at_mut(2 * ne);
            for kind in 0..2 {
                let tab = m.tab(kind, u);
                let dst = &mut cm[kind * ne..(kind + 1) * ne];
                let msk = &m.mask[kind * ne..(kind + 1) * ne];
                for (k, &p) in tab.p.iter().enumerate() {
                    let d = tab.dmin + k;
                    if d > b {
                        break;
                    }
                    let w = 0.5 * p * mk[d];
                    if w == 0.0 {
                        continue;
                    }
                    let so = (b - d) * blk + o + eo;
                    let src = &head[so..so + ne];
                    for ((dv, &sv), &mv) in dst.iter_mut().zip(src).zip(msk) {
                        *dv += sv * w * mv;
                    }
                }
            }
            let tab = m.tab(IG, u);
            for (k, &p) in tab.p.iter().enumerate() {
                let d = tab.dmin + k;
                if d > b {
                    break;
                }
                let w = p * g[d];
                if w == 0.0 {
                    continue;
                }
                let so = (b - d) * blk + o;
                let src = &head[so..so + 2 * ne];
                for i in 1..ne {
                    ce[i] += src[m.msi[i]] * m.p_intra[i] * w;
                }
            }
            let qprev = aq[(b - 1) * nu + u] * g[1];
            let (mut ws, mut er) = (0f32, 0f32);
            for du in 0..3usize {
                let Some(u2) = (u + du).checked_sub(1).filter(|&v| v < nu) else {
                    continue;
                };
                ws += wsum[u2] * m.ptr[du] * pw;
                er += csum[u2] * m.ptr[du] * pc;
            }
            aq[b * nu + u] = qprev * m.p_stay + ws * m.p_idle;
            ce[0] = er + ws * m.p_go + qprev * m.p_exit;
            abe[b * nu + u] = cm.iter().zip(&m.p_end).map(|(a, b)| a * b).sum();
        }
        let r = b * nu..(b + 1) * nu;
        let mx = flush(&mut [cur, &mut aq[r.clone()], &mut abe[r]]);
        sa[b] = if mx > 0.0 { sc + mx.ln() as f64 } else { sc };
    }
    // total: the end conditions of the Viterbi pass
    let mut lz_terms: Vec<f64> = Vec::new();
    for u in 0..nu {
        let o = t_len * blk + u * s;
        lz_terms.push(((aq[t_len * nu + u] + al[o + eo]) as f64).ln() + sa[t_len]);
        for d in 0..=m.tab(CG, u).dmax().min(t_len) {
            lz_terms.push((abe[(t_len - d) * nu + u] as f64).ln() + sa[t_len - d]);
        }
        for d in 0..=m.tab(DASH, u).dmax().min(t_len) {
            let o = (t_len - d) * blk + u * s;
            let v: f32 = (1..ne).map(|i| al[o + eo + i]).sum();
            lz_terms.push((v as f64 * eps as f64).ln() + sa[t_len - d]);
        }
    }
    let lnz = logsumexp(&lz_terms);

    // ---- backward
    let mut be = vec![0f32; (t_len + 1) * blk];
    let mut bq = vec![0f32; (t_len + 1) * nu];
    let mut bend = vec![0f32; (t_len + 1) * nu];
    let mut sb = vec![0f64; t_len + 1];
    let cgmax: Vec<usize> = (0..nu).map(|u| m.tab(CG, u).dmax()).collect();
    let dashmax: Vec<usize> = (0..nu).map(|u| m.tab(DASH, u).dmax()).collect();
    let max_end = cgmax.iter().chain(&dashmax).copied().max().unwrap_or(0);
    let mut acc = vec![0f32; ne + 1];
    // per M slot: p_intra of its node (0 if none) and its inner index
    let pint: Vec<f32> = (0..2 * ne)
        .map(|j| {
            let i = m.inner_of[j];
            if i == NONE {
                0.0
            } else {
                m.p_intra[i as usize]
            }
        })
        .collect();
    let gidx: Vec<usize> = (0..2 * ne)
        .map(|j| {
            let i = m.inner_of[j];
            if i == NONE { ne } else { i as usize }
        })
        .collect();
    for a in (0..=t_len).rev() {
        let dhi = dm.min(t_len - a);
        let mut sc = f64::NEG_INFINITY;
        for d in 1..=dhi {
            sc = sc.max(sb[a + d] + (c[a + d] - c[a]).max(0.0));
        }
        if t_len - a <= max_end {
            sc = sc.max(0.0);
        }
        for d in 1..=dhi {
            g[d] = (sb[a + d] - sc).exp() as f32;
            mk[d] = (sb[a + d] - sc + c[a + d] - c[a]).exp() as f32;
        }
        let tw0 = (-sc).exp() as f32; // a termination's weight
        let (head, tail) = be.split_at_mut((a + 1) * blk);
        let cur = &mut head[a * blk..];
        for u in 0..nu {
            let o = u * s;
            let (cm, ce) = cur[o..o + s].split_at_mut(2 * ne);
            // 1. ready states: a mark next
            for kind in 0..2 {
                let tab = m.tab(kind, u);
                let msk = &m.mask[kind * ne..(kind + 1) * ne];
                for (k, &p) in tab.p.iter().enumerate() {
                    let d = tab.dmin + k;
                    if d > dhi {
                        break;
                    }
                    let w = 0.5 * p * mk[d];
                    if w == 0.0 {
                        continue;
                    }
                    let fo = (d - 1) * blk + o + kind * ne;
                    let fut = &tail[fo..fo + ne];
                    for ((cv, &fv), &mv) in ce.iter_mut().zip(fut).zip(msk) {
                        *cv += fv * w * mv;
                    }
                }
            }
            if a == t_len {
                ce[0] += tw0;
            }
            if t_len - a <= dashmax[u] {
                for v in ce.iter_mut().skip(1) {
                    *v += eps * tw0;
                }
            }
            // 2. after a character end
            let mut bnd = 0f32;
            for du in 0..3usize {
                let Some(u2) = (u + du).checked_sub(1).filter(|&v| v < nu) else {
                    continue;
                };
                let pt = m.ptr[du];
                let tw = m.tab(WG, u);
                for (k, &p) in tw.p.iter().enumerate() {
                    let d = tw.dmin + k;
                    if d > dhi {
                        break;
                    }
                    let f = (a + d) * nu + u2;
                    let fe = (d - 1) * blk + u2 * s + eo;
                    bnd += (bq[f] * m.p_idle + tail[fe] * m.p_go) * p * pt * pw * g[d];
                }
                let tc = m.tab(CG, u);
                for (k, &p) in tc.p.iter().enumerate() {
                    let d = tc.dmin + k;
                    if d > dhi {
                        break;
                    }
                    bnd += tail[(d - 1) * blk + u2 * s + eo] * p * pt * pc * g[d];
                }
            }
            if t_len - a <= cgmax[u] {
                bnd += tw0;
            }
            bend[a * nu + u] = bnd;
            // 3. mark ends: a gap inside the character, or its end
            let tab = m.tab(IG, u);
            acc.iter_mut().for_each(|v| *v = 0.0);
            for (k, &p) in tab.p.iter().enumerate() {
                let d = tab.dmin + k;
                if d > dhi {
                    break;
                }
                let w = p * g[d];
                let fo = (d - 1) * blk + o + eo;
                for (av, &fv) in acc[..ne].iter_mut().zip(&tail[fo..fo + ne]) {
                    *av += fv * w;
                }
            }
            for j in 0..2 * ne {
                cm[j] = (m.p_end[j] * bnd + pint[j] * acc[gidx[j]]) * m.mask[j];
            }
            // 4. idle: stay, or leave for the root after this frame
            bq[a * nu + u] = if a < t_len {
                (bq[(a + 1) * nu + u] * m.p_stay + tail[o + eo] * m.p_exit) * g[1]
            } else {
                tw0
            };
        }
        let r = a * nu..(a + 1) * nu;
        let (bq_a, bend_a) = (&mut bq[r.clone()], &mut bend[r]);
        let mx = flush(&mut [&mut cur[..blk], bq_a, bend_a]);
        sb[a] = if mx > 0.0 { sc + mx.ln() as f64 } else { sc };
    }
    let mut z_terms = Vec::new();
    for u in 0..nu {
        let o = u * s;
        let mut v = (bq[u] + be[o + eo]) as f64;
        let mid: f32 = (1..ne).map(|i| be[o + eo + i]).sum::<f32>()
            + (0..2 * ne).map(|j| be[o + j]).sum::<f32>();
        v += eps as f64 * mid as f64;
        z_terms.push((v / nu as f64).ln() + sb[0]);
    }
    let lnz_b = logsumexp(&z_terms);
    Posterior {
        fwd: al,
        bend,
        sa,
        sb,
        lnz,
        lnz_b,
    }
}

fn logsumexp(v: &[f64]) -> f64 {
    let m = v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !m.is_finite() {
        return m;
    }
    m + v.iter().map(|x| (x - m).exp()).sum::<f64>().ln()
}

impl Posterior {
    /// P(a character on tree node n ends at frame t).
    fn char_end(&self, m: &Model, n: usize, t: usize) -> f64 {
        let nu = m.nu;
        let j = m.mslot[n] as usize;
        let blk = nu * m.s;
        let mut acc = 0f64;
        for u in 0..nu {
            acc += self.fwd[t * blk + u * m.s + j] as f64 * self.bend[t * nu + u] as f64;
        }
        acc * m.p_end[j] as f64 * (self.sa[t] + self.sb[t] - self.lnz).exp()
    }
}

// ---------------------------------------------------------------- the signal

/// ln I0(x) (Abramowitz & Stegun 9.8.1-2).
fn ln_i0(x: f32) -> f32 {
    if x < 3.75 {
        let t = (x / 3.75) * (x / 3.75);
        (1.0 + t
            * (3.515_623
                + t * (3.089_942
                    + t * (1.206_749 + t * (0.265_973 + t * (0.036_077 + t * 0.004_581))))))
            .ln()
    } else {
        let t = 3.75 / x;
        x - 0.5 * x.ln()
            + (0.398_942_3
                + t * (0.013_285_92
                    + t * (0.002_253_19
                        + t * (-0.001_575_65
                            + t * (0.009_162_81
                                + t * (-0.020_577_06
                                    + t * (0.026_355_37
                                        + t * (-0.016_476_33 + t * 0.003_923_77))))))))
                .ln()
    }
}

/// An over's frames at one unit length.
struct Frames {
    /// Samples per frame.
    f: usize,
    p: Vec<f32>,
    /// Effective independent frames per frame (noise correlation).
    beta: f32,
    /// Noise-equivalent bandwidth of the frame filter (Hz).
    nbw: f64,
    /// Frames of filter spread either side (guard around marks).
    guard: usize,
    /// Σh² of the filter (unit DC gain): frame noise over sample noise.
    h2: f64,
}

impl Frames {
    /// Frames for a unit of `unit_samples`; `w80` the carrier's measured
    /// spread (Hz). Where flutter spreads it beyond the keying's own
    /// spectrum, the filter widens to pass it.
    fn new(y: &[Complex32], unit_samples: f64, fc_units: f64, w80: f64) -> Frames {
        let f = ((unit_samples / FPU).round() as usize).max(1);
        let flutter = w80 >= FLUTTER_HZ;
        let mut fc = fc_units * ENV_FS / unit_samples;
        if flutter {
            fc = fc.max(0.5 * w80);
        }
        let fc = fc.min(0.45 * ENV_FS);
        let len = (((2.5 * ENV_FS / fc) as usize) | 1).clamp(3, 2001);
        let h = dsp::firwin(len, fc, ENV_FS);
        let half = len / 2;
        let t_len = y.len() / f;
        let n = y.len() as isize;
        let h2all: f32 = h.iter().map(|v| v * v).sum();
        let p: Vec<f32> = (0..t_len)
            .map(|t| {
                let cidx = (t * f + f / 2) as isize;
                let mut acc = Complex32::new(0.0, 0.0);
                let mut h2 = 0f32;
                for (j, &hj) in h.iter().enumerate() {
                    let k = cidx + half as isize - j as isize;
                    if k >= 0 && k < n {
                        acc += y[k as usize] * hj;
                        h2 += hj * hj;
                    }
                }
                // a window cut by either end: the noise power it would have
                acc.norm_sqr() * if h2 > 0.0 { h2all / h2 } else { 1.0 }
            })
            .collect();
        let e: f64 = h.iter().map(|&v| (v as f64).powi(2)).sum();
        let s: f64 = h.iter().map(|&v| v as f64).sum();
        let nbw = ENV_FS * e / (s * s);
        // power correlation |r(kf)|² of complex Gaussian noise
        let r = |lag: usize| -> f64 {
            if lag >= len {
                return 0.0;
            }
            (0..len - lag)
                .map(|j| h[j] as f64 * h[j + lag] as f64)
                .sum::<f64>()
                / e
        };
        let mut sum = 1.0;
        let mut k = 1;
        while k * f < len {
            sum += 2.0 * r(k * f).powi(2);
            k += 1;
        }
        let guard = ((0.6 / fc * ENV_FS) / f as f64).ceil() as usize;
        Frames {
            f,
            p,
            beta: (1.0 / sum) as f32,
            nbw,
            guard,
            h2: e,
        }
    }
}

/// The carrier's spread (80 % of its peak's power, Hz) beyond which it
/// flutters (keying alone: ~6 Hz at any speed).
const FLUTTER_HZ: f64 = 12.0;
/// Coherent chunk (samples) of raw-sample rescoring: a residual frequency
/// error, QSB or flutter must not favour short marks.
const CHUNK: usize = 10;
/// Cut-off (Hz) of the prefilter for raw-sample rescoring.
const PRE_FC: f64 = 60.0;
/// The speed search's second look: a candidate at least FAR_SPEED times
/// faster than the best one wins if it rates better with the prior
/// weighted by FAR_PRIOR. A third of the true speed reads few characters,
/// whose prior costs less than the true reading's many, and at low SNR
/// that outweighed the data (examples/hmmbench.rs, -12..-6 dB: speed
/// right 87 -> 96 %, CER 45.8 -> 43.6 %; other sets unchanged). Nearer
/// candidates keep the full prior, which keeps pile-ups from too fast
/// readings (a lighter prior everywhere cost the strong and pile-up sets).
const FAR_SPEED: f64 = 2.0;
const FAR_PRIOR: f64 = 0.75;

/// Prefix sums of the over, low-passed to ±`PRE_FC` (neighbours further
/// out stopped), for coherent sums over any interval.
struct Prefix {
    cum: Vec<num_complex::Complex64>,
    /// The mark model: 0 steady carrier, 1 fading (flutter), 2 either
    /// (half each).
    model: u8,
}

impl Prefix {
    fn new(y: &[Complex32], fc: f64, model: u8) -> Prefix {
        let h = dsp::firwin(((2.5 * ENV_FS / fc) as usize) | 1, fc, ENV_FS);
        let z = dsp::convolve_same(y, &h);
        let mut cum = Vec::with_capacity(z.len() + 1);
        let mut acc = num_complex::Complex64::new(0.0, 0.0);
        cum.push(acc);
        for v in z {
            acc += num_complex::Complex64::new(v.re as f64, v.im as f64);
            cum.push(acc);
        }
        Prefix { cum, model }
    }

    /// Σ over marks of the Rician log-likelihood ratio of the mark's
    /// coherent sums `Z` over chunks of L samples, `ln I0(2√S|Z|/σ²) −
    /// L S/σ²` (S the carrier power, σ² the noise per sample, from `lv` on
    /// `fr`), each mark's edges moved to their best within a frame (so that
    /// coarse frames don't lose).
    fn score(&self, lab: &Labelled, fr: &Frames, lv: &Levels) -> f64 {
        let mut acc = 0f64;
        let last = fr.p.len().saturating_sub(1);
        let n_all = self.cum.len() - 1;
        let w = fr.f as isize;
        let mut prev_end = 0usize;
        for (mi, &(a, b)) in lab.marks.iter().enumerate() {
            let b = b.min(n_all);
            if b <= a {
                continue;
            }
            // the edges stay between the neighbouring marks
            let next_start = lab.marks.get(mi + 1).map_or(n_all, |m| m.0.min(n_all));
            let t = ((a + b) / 2 / fr.f).min(last);
            let n = lv.n[t] as f64;
            let sp = (lv.e[t] as f64 - n).max(0.0);
            // noise per sample, with the leakage floor of the frame model
            let sig2 = n / fr.h2 + LEAK as f64 * sp;
            let llr = |a: usize, b: usize| -> f64 {
                // coherent over chunks of ~CHUNK samples, not across them
                let m = (b - a).div_ceil(CHUNK);
                let mut v = 0f64;
                for k in 0..m {
                    let (ca, cb) = (a + (b - a) * k / m, a + (b - a) * (k + 1) / m);
                    let z2 = (self.cum[cb] - self.cum[ca]).norm_sqr();
                    let l = (cb - ca) as f64;
                    // steady carrier: Z ~ CN(L·A, Lσ²), |A|² = S
                    let steady =
                        ln_i0((2.0 * (sp * z2).sqrt() / sig2) as f32) as f64 - l * sp / sig2;
                    // fading (flutter): Z ~ CN(0, L²S + Lσ²)
                    let vn = l * sig2;
                    let vf = l * l * sp + vn;
                    let fading = (vn / vf).ln() + z2 / vn - z2 / vf;
                    v += match self.model {
                        0 => steady,
                        1 => fading,
                        _ => {
                            let mx = steady.max(fading);
                            mx + (0.5 * (steady - mx).exp() + 0.5 * (fading - mx).exp()).ln()
                        }
                    };
                }
                v
            };
            let (mut a, mut b) = (a, b);
            let mut best = llr(a, b);
            for _ in 0..2 {
                for da in -w..=w {
                    let a2 = a as isize + da;
                    if a2 < prev_end as isize || a2 as usize + 1 >= b {
                        continue;
                    }
                    let v = llr(a2 as usize, b);
                    if v > best {
                        best = v;
                        a = a2 as usize;
                    }
                }
                for db in -w..=w {
                    let b2 = b as isize + db;
                    if b2 as usize <= a + 1 || b2 as usize > next_start.max(b) {
                        continue;
                    }
                    let v = llr(a, b2 as usize);
                    if v > best {
                        best = v;
                        b = b2 as usize;
                    }
                }
            }
            acc += best;
            prev_end = b;
        }
        acc
    }
}

/// Noise and mark levels per frame, and the steady share of the mark.
#[derive(Clone)]
struct Levels {
    n: Vec<f32>,
    e: Vec<f32>,
    sfrac: f32,
}

fn ratio_smooth(num: &[f32], den: &[f32], w: usize) -> (Vec<f32>, Vec<f32>) {
    (dsp::smooth(num, w), dsp::smooth(den, w))
}

impl Levels {
    /// From percentiles: noise from the 20th (/0.223, exponential), the
    /// mark from the 80th.
    fn initial(p: &[f32], fps: f64, ufr: f64) -> Levels {
        let dec = ((ufr / 2.0) as usize).max(1);
        let d: Vec<f32> = p.iter().step_by(dec).copied().collect();
        let nlo = ((4.0 * fps / dec as f64) as usize).max(3);
        let nhi = ((14.0 * ufr / dec as f64) as usize).max(3);
        let lo = dsp::percentile_filter(&d, 20.0, nlo);
        let hi = dsp::percentile_filter(&d, 80.0, nhi);
        let n = dsp::interp_decimated(&lo, dec, p.len());
        let hi = dsp::interp_decimated(&hi, dec, p.len());
        let n: Vec<f32> = n.iter().map(|v| (v / 0.223).max(1e-30)).collect();
        let e = hi.iter().zip(&n).map(|(h, n)| h.max(2.5 * n)).collect();
        Levels { n, e, sfrac: 0.7 }
    }

    /// From labels (true: mark frame).
    fn from_labels(p: &[f32], mark: &[bool], guard: usize, fps: f64, ufr: f64) -> Levels {
        let t = p.len();
        // interior mark frames and clear space frames
        let mut mi = vec![0f32; t];
        let mut sp = vec![1f32; t];
        let mut i = 0;
        while i < t {
            if mark[i] {
                let a = i;
                while i < t && mark[i] {
                    i += 1;
                }
                let b = i;
                for v in mi.iter_mut().take(b.saturating_sub(1)).skip(a + 1) {
                    *v = 1.0;
                }
                if b - a <= 2 {
                    for v in mi.iter_mut().take(b).skip(a) {
                        *v = 1.0;
                    }
                }
                for v in sp
                    .iter_mut()
                    .take((b + guard).min(t))
                    .skip(a.saturating_sub(guard))
                {
                    *v = 0.0;
                }
            } else {
                i += 1;
            }
        }
        let pm: Vec<f32> = p.iter().zip(&mi).map(|(a, b)| a * b).collect();
        let ps: Vec<f32> = p.iter().zip(&sp).map(|(a, b)| a * b).collect();
        let nsp: f32 = sp.iter().sum();
        let nmk: f32 = mi.iter().sum();
        let gn = if nsp > 0.0 {
            ps.iter().sum::<f32>() / nsp
        } else {
            dsp::percentile(p, 20.0) / 0.223
        };
        let wn = ((3.0 * fps) as usize).max(3);
        let (a, b) = ratio_smooth(&ps, &sp, wn);
        let (a2, b2) = ratio_smooth(&ps, &sp, wn * 4);
        let n: Vec<f32> = (0..t)
            .map(|i| {
                if b[i] > 0.05 {
                    a[i] / b[i]
                } else if b2[i] > 0.02 {
                    a2[i] / b2[i]
                } else {
                    gn
                }
                .max(1e-30)
            })
            .collect();
        let ge = if nmk > 0.0 {
            pm.iter().sum::<f32>() / nmk
        } else {
            4.0 * gn
        };
        let we = ((0.3 * fps).max(3.0 * ufr) as usize).max(3);
        let (a, b) = ratio_smooth(&pm, &mi, we);
        let (a2, b2) = ratio_smooth(&pm, &mi, ((3.0 * fps) as usize).max(we * 4));
        let e: Vec<f32> = (0..t)
            .map(|i| {
                let v = if b[i] > 0.1 {
                    a[i] / b[i]
                } else if b2[i] > 0.02 {
                    a2[i] / b2[i]
                } else {
                    ge
                };
                v.max(1.3 * n[i])
            })
            .collect();
        // steady share: var(P/E) = 2V − V² for V = 1 − S/E
        let mut s1 = 0f64;
        let mut s2 = 0f64;
        let mut cnt = 0f64;
        for i in 0..t {
            if mi[i] > 0.0 {
                let r = (p[i] / e[i]) as f64;
                s1 += r;
                s2 += r * r;
                cnt += 1.0;
            }
        }
        let sfrac = if cnt > 20.0 {
            let m = s1 / cnt;
            let v = (s2 / cnt - m * m) / (m * m);
            let vv = 1.0 - (1.0 - v.min(1.0)).sqrt();
            (1.0 - vv).clamp(0.0, 0.97) as f32
        } else {
            0.7
        };
        Levels { n, e, sfrac }
    }

    /// Cumulative scaled mark/space log-likelihood ratios (T+1 values).
    fn cum_llr(&self, fr: &Frames, gamma: f32) -> Vec<f64> {
        let p = &fr.p;
        let scale = fr.beta * gamma;
        let mut c = Vec::with_capacity(p.len() + 1);
        let mut acc = 0f64;
        c.push(0.0);
        let gate = 3.0f32;
        let lw = MIX_W.map(f32::ln);
        for (i, &pi) in p.iter().enumerate() {
            // a space holds the noise and the low-pass's smear of the marks
            let n = self.n[i] + LEAK * self.e[i];
            let sp = (self.e[i] - n).max(0.05 * n);
            // a mark: at the tracked level, or weaker (a fade the levels
            // missed) while that would still stand clear of the noise
            let mut lj = [f32::NEG_INFINITY; 3];
            for (j, l) in lj.iter_mut().enumerate() {
                if j > 0 && MIX_A[j] * sp < gate * n {
                    break;
                }
                let s = self.sfrac * MIX_A[j] * sp;
                let v = (1.0 - self.sfrac) * MIX_A[j] * sp + n;
                *l =
                    lw[j] + (n / v).ln() - (pi + s) / v + pi / n + ln_i0(2.0 * (s * pi).sqrt() / v);
            }
            // weights renormalised over the levels taken
            let wsum: f32 = (0..3)
                .filter(|&j| lj[j] > f32::NEG_INFINITY)
                .map(|j| MIX_W[j])
                .sum();
            let mx = lj.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let l = mx + lj.iter().map(|v| (v - mx).exp()).sum::<f32>().ln() - wsum.ln();
            acc += (scale * l).clamp(-15.0, 15.0) as f64;
            c.push(acc);
        }
        c
    }
}

// ---------------------------------------------------------------- decoding

/// A path segment in over sample coordinates.
#[derive(Clone, Debug)]
struct Labelled {
    chars: Vec<HmmChar>,
    /// Mark intervals (samples, over-relative).
    marks: Vec<(usize, usize)>,
    /// (class, duration in units of the path's grid unit) per segment.
    durs: Vec<(usize, f64)>,
    /// ln(path unit / centre) per mark.
    ushift: Vec<f64>,
    score: f32,
    evidence: f32,
}

struct OverDec<'a> {
    tr: &'a Trie,
    y: Vec<Complex32>,
    o: &'a HmmOpts,
}

impl OverDec<'_> {
    /// Decode all windows of cumulative ratios `c` (frames of `f`
    /// samples, the grid centre `ufr` frames) with this timing; with
    /// `post` (the ratios at the posterior's temperature), confidences.
    #[allow(clippy::too_many_arguments)]
    fn pass(
        &self,
        c: &[f64],
        post: Option<&[f64]>,
        f: usize,
        ufr: f64,
        tm: &Timing,
        limit: Option<usize>,
        nu: usize,
    ) -> Labelled {
        let fps = ENV_FS / f as f64;
        let m = Model::new(self.tr, ufr, tm, 1.0 / fps, nu);
        let t_all = limit.unwrap_or(c.len() - 1).min(c.len() - 1);
        let wc = ((self.o.window * fps) as usize).max(1);
        let mg = (self.o.margin * fps) as usize;
        let mut out = Labelled {
            chars: Vec::new(),
            marks: Vec::new(),
            durs: Vec::new(),
            ushift: Vec::new(),
            score: 0.0,
            evidence: 0.0,
        };
        let mut w0 = 0;
        while w0 < t_all {
            let core = (w0, (w0 + wc).min(t_all));
            // the last window takes a short remainder
            let core = if t_all - core.1 < wc / 3 {
                (w0, t_all)
            } else {
                core
            };
            let s0 = core.0.saturating_sub(mg);
            let s1 = (core.1 + mg).min(t_all);
            let cw: Vec<f64> = c[s0..=s1].iter().map(|v| v - c[s0]).collect();
            let path = viterbi(&m, &cw);
            out.score += path.score;
            out.evidence += path.evidence;
            let post = post.map(|cp| {
                let cpw: Vec<f64> = cp[s0..=s1].iter().map(|v| v - cp[s0]).collect();
                forward_backward(&m, &cpw)
            });
            self.collect(&path.segs, &m, s0, core, f, ufr, post.as_ref(), &mut out);
            w0 = core.1;
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn collect(
        &self,
        segs: &[Seg],
        m: &Model,
        s0: usize,
        core: (usize, usize),
        f: usize,
        ufr: f64,
        post: Option<&Posterior>,
        out: &mut Labelled,
    ) {
        let tsec = |t: usize| ((s0 + t) * f) as f64 / ENV_FS;
        let in_core = |a: usize, b: usize| {
            let mid = s0 + (a + b) / 2;
            mid >= core.0 && mid < core.1
        };
        let mut first_mark: Option<usize> = None;
        let mut partial = segs.first() == Some(&Seg::Partial);
        for sg in segs {
            match *sg {
                Seg::Mark { a, b, u, node } => {
                    first_mark.get_or_insert(a);
                    if in_core(a, b) {
                        out.marks.push(((s0 + a) * f, (s0 + b) * f));
                        let k = self.tr.kind(node);
                        out.durs.push((k, (b - a) as f64 / m.ugrid[u]));
                        out.ushift.push((m.ugrid[u] / ufr).ln());
                    }
                }
                Seg::Gap { a, b, u, class } => {
                    if in_core(a, b) {
                        out.durs.push((class, (b - a) as f64 / m.ugrid[u]));
                        if class == WG {
                            out.chars.push(HmmChar {
                                ch: " ".into(),
                                t0: tsec(a),
                                t1: tsec(b),
                                conf: 1.0,
                            });
                        }
                    }
                }
                Seg::End { t, node } => {
                    let a = first_mark.take().unwrap_or(t);
                    if partial {
                        partial = false;
                        continue;
                    }
                    if !in_core(a, t) {
                        continue;
                    }
                    let conf = match post {
                        Some(p) => {
                            // the end's unit: from the last mark
                            let w = (0.75 * ufr).round() as usize;
                            let lo = t.saturating_sub(w);
                            let hi = (t + w).min(p.sa.len() - 1);
                            (lo..=hi)
                                .map(|tt| p.char_end(m, node, tt))
                                .sum::<f64>()
                                .min(1.0)
                        }
                        None => 0.0,
                    };
                    out.chars.push(HmmChar {
                        ch: self.tr.label[node].unwrap_or("*").to_string(),
                        t0: tsec(a),
                        t1: tsec(t),
                        conf,
                    });
                }
                Seg::Partial => {}
            }
        }
    }
}

fn mix(x: &[Complex32], f: f64) -> Vec<Complex32> {
    let w = -2.0 * std::f64::consts::PI * f / ENV_FS;
    x.iter()
        .enumerate()
        .map(|(i, v)| {
            let a = w * i as f64;
            v * Complex32::new(a.cos() as f32, a.sin() as f32)
        })
        .collect()
}

/// The carrier's spectral spread (Hz): the width around its peak (near
/// 0 Hz) holding `share` of the power above the noise floor in the
/// peak's own contiguous stretch within ±`span` Hz (an averaged
/// periodogram of 0.5 s segments, 2 Hz bins).
fn spread_hz(y: &[Complex32], share: f64, span: f64) -> f64 {
    let nf = 256usize;
    let fft = rustfft::FftPlanner::<f32>::new().plan_fft_forward(nf);
    let win: Vec<f32> = (0..nf)
        .map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / nf as f64).cos()) as f32)
        .collect();
    let mut p = vec![0f64; nf];
    let mut buf = vec![Complex32::new(0.0, 0.0); nf];
    let mut i = 0;
    while i + nf <= y.len() {
        for (k, b) in buf.iter_mut().enumerate() {
            *b = y[i + k] * win[k];
        }
        fft.process(&mut buf);
        for (pk, b) in p.iter_mut().zip(&buf) {
            *pk += b.norm_sqr() as f64;
        }
        i += nf / 2;
    }
    let df = ENV_FS / nf as f64;
    let mut all: Vec<f64> = p.clone();
    let floor = median(&mut all);
    // the carrier's own peak: contiguous from the strongest bin near 0 Hz
    // while above 5 % of its excess (a neighbour is a peak of its own)
    let idx = |f: isize| (f.rem_euclid(nf as isize)) as usize;
    let ex = |f: isize| (p[idx(f)] - floor).max(0.0);
    let near = (3.0 / df).ceil() as isize;
    let c0 = (-near..=near)
        .max_by(|&a, &b| ex(a).total_cmp(&ex(b)))
        .unwrap_or(0);
    let peak = ex(c0);
    if peak <= 0.0 {
        return 0.0;
    }
    let lim = (span / df) as isize;
    let (mut lo, mut hi) = (c0, c0);
    while lo > -lim && ex(lo - 1) >= 0.05 * peak {
        lo -= 1;
    }
    while hi < lim && ex(hi + 1) >= 0.05 * peak {
        hi += 1;
    }
    // the width around the peak holding `share` of the excess
    let total: f64 = (lo..=hi).map(ex).sum();
    let mut bins: Vec<(isize, f64)> = (lo..=hi).map(|f| ((f - c0).abs(), ex(f))).collect();
    bins.sort_by_key(|b| b.0);
    let mut acc = 0.0;
    for (d, v) in bins {
        acc += v;
        if acc >= share * total {
            return 2.0 * (d as f64 + 0.5) * df;
        }
    }
    (hi - lo + 1) as f64 * df
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    if v.is_empty() {
        return 0.0;
    }
    let k = v.len() / 2;
    if v.len() % 2 == 1 {
        v[k]
    } else {
        0.5 * (v[k - 1] + v[k])
    }
}

/// Re-estimated timing (in the path's units) and the unit's correction.
fn reestimate(lab: &Labelled, prior: &Timing) -> (Timing, f64) {
    let mut tm = prior.clone();
    let mut by: [Vec<f64>; 5] = Default::default();
    for &(k, r) in &lab.durs {
        by[k].push(r.ln());
    }
    // character and word gaps: a two-cluster split of the long gaps
    let mut long: Vec<f64> = by[CG].iter().chain(&by[WG]).copied().collect();
    long.sort_by(f64::total_cmp);
    if long.len() >= 6 {
        let (mut c1, mut c2) = (prior.r[CG].ln(), prior.r[WG].ln());
        for _ in 0..10 {
            let thr = 0.5 * (c1 + c2);
            let (a, b): (Vec<f64>, Vec<f64>) = long.iter().partition(|&&v| v < thr);
            if a.is_empty() || b.is_empty() {
                break;
            }
            c1 = a.iter().sum::<f64>() / a.len() as f64;
            c2 = b.iter().sum::<f64>() / b.len() as f64;
        }
        let thr = 0.5 * (c1 + c2);
        let (a, b): (Vec<f64>, Vec<f64>) = long.iter().partition(|&&v| v < thr);
        by[CG] = a;
        by[WG] = b;
    }
    let lim_r = [(0.6, 1.6), (2.2, 4.5), (0.5, 2.0), (2.0, 10.0), (4.5, 25.0)];
    for k in 0..5 {
        let n = by[k].len();
        if n < 4 {
            continue;
        }
        let med = median(&mut by[k]);
        let mut dev: Vec<f64> = by[k].iter().map(|v| (v - med).abs()).collect();
        let mad = 1.4826 * median(&mut dev);
        // shrink towards the prior (5 pseudo-observations)
        let w = n as f64 / (n as f64 + 5.0);
        let lr = w * med + (1.0 - w) * prior.r[k].ln();
        tm.r[k] = lr.exp().clamp(lim_r[k].0, lim_r[k].1);
        // the path's own spread understates it (the unit grid follows it)
        let sg = w * mad + (1.0 - w) * prior.sig[k];
        tm.sig[k] = sg.clamp(SIG_MIN[k], if k == WG { 0.5 } else { 0.45 });
    }
    if tm.r[WG] < 1.5 * tm.r[CG] {
        tm.r[WG] = 1.5 * tm.r[CG];
    }
    // the unit: dot and inner gap together are two units
    let knorm = (tm.r[DOT] * tm.r[IG]).sqrt();
    for k in 0..5 {
        tm.r[k] /= knorm;
    }
    let mut us = lab.ushift.clone();
    let shift = if us.is_empty() { 0.0 } else { median(&mut us) };
    (tm, shift.exp() * knorm)
}

fn marks_mask(marks: &[(usize, usize)], f: usize, t_len: usize) -> Vec<bool> {
    let mut m = vec![false; t_len];
    for &(a, b) in marks {
        // frames whose centre falls in [a, b)
        let ta = a / f;
        let tb = b.div_ceil(f);
        for (t, v) in m.iter_mut().enumerate().take(tb.min(t_len)).skip(ta) {
            let c = t * f + f / 2;
            if c >= a && c < b {
                *v = true;
            }
        }
    }
    m
}

fn decode_over(tr: &Trie, x: &[Complex32], o: &HmmOpts, t0: f64) -> Option<(Vec<HmmChar>, Over)> {
    if x.len() < (ENV_FS as usize) / 2 {
        return None;
    }
    let (f, prom) = decode::fine_freq(x, 0.0, o.span);
    let f = if prom >= 3.0 { f } else { 0.0 };
    let gamma = o.gamma as f32;
    let od = OverDec {
        tr,
        y: mix(x, f),
        o,
    };
    // a carrier spread by flutter needs a wider filter than the keying
    let w80 = spread_hz(&od.y, 0.8, 60.0);
    // raw-sample rescoring: a path's marks by their coherent sums (the
    // matched filter of any mark length) on the same data for every
    // hypothesis, plus the path's prior; levels from a reference stream
    // flutter: marks may fade within themselves
    let model = if w80 >= FLUTTER_HZ { 2 } else { 0 };
    let pre = Prefix::new(&od.y, PRE_FC, model);
    let raw_g = gamma as f64;
    let rate_parts = |fr: &Frames, lv: &Levels, lab: &Labelled| -> (f64, f64) {
        // a share of dots far from the code's own (~0.5) is a wrong speed
        let nd = lab.durs.iter().filter(|d| d.0 == DOT).count() as f64;
        let nm = nd + lab.durs.iter().filter(|d| d.0 == DASH).count() as f64;
        let fd = if nm > 0.0 { nd / nm } else { 0.5 };
        let odd = DOT_PEN * nm * ((fd - 0.75).max(0.0) + (0.25 - fd).max(0.0));
        (
            raw_g * pre.score(lab, fr, lv) - odd,
            (lab.score - lab.evidence) as f64,
        )
    };
    let rate = |fr: &Frames, lv: &Levels, lab: &Labelled| -> f64 {
        let (d, p) = rate_parts(fr, lv, lab);
        d + p
    };
    // a hypothesis on frames matched to it, levels from percentiles or
    // from marks found before, decoded over its first `lim` s
    let hyp = |us: f64, tm: &Timing, marks: Option<&[(usize, usize)]>, lim: f64| {
        let fr = Frames::new(&od.y, us, o.fc_units, w80);
        let fps = ENV_FS / fr.f as f64;
        let ufr = us / fr.f as f64;
        let lv = match marks {
            Some(mk) => {
                Levels::from_labels(&fr.p, &marks_mask(mk, fr.f, fr.p.len()), fr.guard, fps, ufr)
            }
            None => Levels::initial(&fr.p, fps, ufr),
        };
        let c = lv.cum_llr(&fr, gamma);
        let lab = od.pass(&c, None, fr.f, ufr, tm, Some((lim * fps) as usize), UMAX);
        (fr, lv, lab)
    };
    // 1. speed: six grid centres from min_wpm to max_wpm
    let ncand: i32 = 5;
    let ratio = (o.max_wpm / o.min_wpm).powf(1.0 / (ncand - 1) as f64);
    let ref_us = 1.2 / (o.min_wpm * o.max_wpm).sqrt() * ENV_FS;
    let ref_fr = Frames::new(&od.y, ref_us, o.fc_units, w80);
    let ref_lv = Levels::initial(
        &ref_fr.p,
        ENV_FS / ref_fr.f as f64,
        ref_us / ref_fr.f as f64,
    );
    let cand_s = 30.0;
    let re_s = 60.0;
    let cands: Vec<f64> = match o.wpm {
        Some(w) => vec![w],
        None => (0..ncand).map(|j| o.min_wpm * ratio.powi(j)).collect(),
    };
    let mut all: Vec<(f64, f64, f64, Frames, Labelled)> = Vec::new();
    for wpm in cands {
        let us = 1.2 / wpm * ENV_FS;
        let (fr, _, lab) = hyp(us, &Timing::default(), None, cand_s);
        let (d, p) = rate_parts(&ref_fr, &ref_lv, &lab);
        all.push((d, p, us, fr, lab));
    }
    let mut w =
        (0..all.len()).max_by(|&a, &b| (all[a].0 + all[a].1).total_cmp(&(all[b].0 + all[b].1)))?;
    // much faster candidates (by FAR_SPEED or more) are compared with less
    // weight on the prior: few characters cost less prior than many,
    // which at low SNR favours a third of the true speed
    let lean = |i: usize| all[i].0 + FAR_PRIOR * all[i].1;
    if let Some(f) = (0..all.len())
        .filter(|&i| all[i].2 * FAR_SPEED <= all[w].2 * 1.0001)
        .max_by(|&a, &b| lean(a).total_cmp(&lean(b)))
        && lean(f) > lean(w)
    {
        w = f;
    }
    let (_, _, mut us, mut fr, mut lab) = all.swap_remove(w);
    // 2. re-estimation (over the first re_s s): levels from the labels,
    // a new unit and timing kept if they rate better
    let mut tm = Timing::default();
    for _ in 0..2 {
        let (fr1, lv1, old) = hyp(us, &tm, Some(&lab.marks), re_s);
        let (tm2, k) = reestimate(&old, &tm);
        let us2 = (us * k).clamp(1.2 / 60.0 * ENV_FS, 1.2 / 5.0 * ENV_FS);
        let (fr2, _, new) = hyp(us2, &tm2, Some(&old.marks), re_s);
        let (so, sn) = (rate(&fr1, &lv1, &old), rate(&fr1, &lv1, &new));
        if sn > so {
            (us, tm, fr, lab) = (us2, tm2, fr2, new);
        } else {
            (fr, lab) = (fr1, old);
        }
    }
    // the whole over: levels from the labels (percentiles past them)
    let fps = ENV_FS / fr.f as f64;
    let ufr = us / fr.f as f64;
    let covered = (re_s * fps) as usize >= fr.p.len();
    if !covered {
        let lv = Levels::initial(&fr.p, fps, ufr);
        let c = lv.cum_llr(&fr, gamma);
        lab = od.pass(&c, None, fr.f, ufr, &tm, None, U_FINAL);
    }
    let lv = Levels::from_labels(
        &fr.p,
        &marks_mask(&lab.marks, fr.f, fr.p.len()),
        fr.guard,
        fps,
        ufr,
    );
    // 3. the final pass with posteriors
    let c = lv.cum_llr(&fr, gamma);
    let gp = o.gamma_post;
    let cp = lv.cum_llr(&fr, gp as f32);
    let lab = od.pass(&c, Some(&cp), fr.f, ufr, &tm, None, U_FINAL);
    // the speed the path keyed at: the centre and the grid's median step
    let mut us_path = lab.ushift.clone();
    let path_shift = if us_path.is_empty() {
        1.0
    } else {
        median(&mut us_path).exp()
    };
    let mut chars = lab.chars;
    for c in &mut chars {
        c.t0 += t0;
        c.t1 += t0;
    }
    let mut en: Vec<f64> = Vec::new();
    let mut nn: Vec<f64> = Vec::new();
    let mask = marks_mask(&lab.marks, fr.f, fr.p.len());
    for (i, &mk) in mask.iter().enumerate() {
        if mk {
            en.push(lv.e[i] as f64);
            nn.push(lv.n[i] as f64);
        }
    }
    let snr = if en.is_empty() {
        -99.0
    } else {
        let e = median(&mut en);
        let n = median(&mut nn);
        10.0 * ((e - n).max(1e-30) / (n / fr.nbw * 2500.0)).log10()
    };
    let over = Over {
        t0,
        t1: t0 + x.len() as f64 / ENV_FS,
        wpm: 1.2 * ENV_FS / (us * path_shift),
        freq: f,
        snr,
        char_gap: tm.r[CG],
        word_gap: tm.r[WG],
    };
    Some((chars, over))
}

/// Decode a channel (complex baseband at [`ENV_FS`], the carrier within
/// about ±`span` Hz of 0): characters with calibrated confidences, word
/// spaces, and the overs found.
pub fn decode(x: &[Complex32], o: &HmmOpts) -> HmmResult {
    let tr = Trie::new();
    let mut res = HmmResult::default();
    if x.len() < (ENV_FS as usize) / 2 {
        return res;
    }
    let segs = if x.len() as f64 > 2.0 * o.split_gap * ENV_FS {
        decode::transmissions(x, Some(0.0), o.span, o.split_gap, 2.0 * o.split_gap)
    } else {
        vec![(0, x.len())]
    };
    for (a, b) in segs {
        if let Some((chars, over)) = decode_over(&tr, &x[a..b], o, o.t0 + a as f64 / ENV_FS) {
            if !chars.is_empty()
                && res.chars.last().is_some_and(|c| c.ch != " ")
                && chars[0].ch != " "
            {
                res.chars.push(HmmChar {
                    ch: " ".into(),
                    t0: over.t0,
                    t1: over.t0,
                    conf: 1.0,
                });
            }
            res.chars.extend(chars);
            res.overs.push(over);
        }
    }
    // no leading, trailing or repeated spaces
    let mut out: Vec<HmmChar> = Vec::with_capacity(res.chars.len());
    for c in res.chars.drain(..) {
        if c.ch == " " && out.last().is_none_or(|l| l.ch == " ") {
            continue;
        }
        out.push(c);
    }
    while out.last().is_some_and(|l| l.ch == " ") {
        out.pop();
    }
    res.chars = out;
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::Rng;

    #[test]
    fn tree() {
        let tr = Trie::new();
        assert_eq!(tr.len(), 69);
        assert_eq!(tr.inner.len(), 45);
        let mut n = 0usize;
        for e in ".-".chars() {
            n = tr.child[n][usize::from(e == '-')] as usize;
        }
        assert_eq!(tr.label[n], Some("A"));
        assert_eq!(tr.kind(n), 1);
        assert_eq!(tr.label[tr.child[0][0] as usize], Some("E"));
    }

    #[test]
    fn duration_tables_normalised() {
        let t = Tab::new(12.0, 0.2);
        let s: f32 = t.p.iter().sum();
        assert!((s - 1.0).abs() < 1e-4);
        assert!(t.dmin >= 6 && t.dmax() <= 23, "{} {}", t.dmin, t.dmax());
    }

    #[test]
    fn ln_i0_matches_series() {
        for &x in &[0.0f32, 0.5, 2.0, 3.7, 3.8, 10.0, 40.0] {
            // series sum of (x/2)^2k / (k!)^2
            let mut s = 0f64;
            let mut term = 1f64;
            for k in 0..200 {
                s += term;
                term *= (x as f64 / 2.0).powi(2) / ((k + 1) as f64).powi(2);
            }
            let want = s.ln() as f32;
            assert!((ln_i0(x) - want).abs() < 1e-3 * want.max(1.0), "{x}");
        }
    }

    /// The forward and backward totals agree, and posteriors are
    /// probabilities.
    #[test]
    fn forward_backward_consistent() {
        let tr = Trie::new();
        let m = Model::new(&tr, 4.0, &Timing::default(), 0.015, UMAX);
        let mut rng = Rng::new(5);
        let mut c = vec![0f64];
        // "TE" keyed at 4 frames per unit, noisy ratios
        let key = [
            0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
            1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        for &k in &key {
            let l = if k == 1 { 2.0 } else { -2.0 } + rng.normal();
            c.push(c.last().unwrap() + l);
        }
        let p = forward_backward(&m, &c);
        assert!((p.lnz - p.lnz_b).abs() < 1e-3, "{} {}", p.lnz, p.lnz_b);
        let path = viterbi(&m, &c);
        let ends: Vec<(usize, usize)> = path
            .segs
            .iter()
            .filter_map(|s| match s {
                Seg::End { t, node } => Some((*t, *node)),
                _ => None,
            })
            .collect();
        let text: String = ends.iter().map(|e| tr.label[e.1].unwrap_or("*")).collect();
        assert_eq!(text, "TE");
        for &(t, n) in &ends {
            let pr: f64 = (t - 2..=t + 2).map(|tt| p.char_end(&m, n, tt)).sum();
            assert!(pr > 0.5 && pr < 1.0 + 1e-6, "{pr}");
        }
    }

    #[cfg(feature = "synth")]
    fn synth(text: &str, wpm: f64, snr: Option<f64>, seed: u64) -> Vec<Complex32> {
        use crate::synth::{self, Channel, Keying};
        let k = Keying {
            jitter: 0.05,
            lead: 1.0,
            tail: 1.0,
            ..Keying::new(wpm)
        };
        let ch = Channel {
            snr_db: snr,
            ..Channel::new(4.0)
        };
        synth::complex(text, &k, &ch, ENV_FS, &mut Rng::new(seed))
    }

    #[cfg(feature = "synth")]
    #[test]
    fn decodes_clean_and_confident() {
        for (wpm, seed) in [(14.0, 1), (25.0, 2), (40.0, 3)] {
            let msg = "CQ CQ DE N0CALL N0CALL K";
            let x = synth(msg, wpm, Some(15.0), seed);
            let r = decode(&x, &HmmOpts::default());
            assert_eq!(r.text(), msg, "{wpm} WPM");
            assert!(r.chars.iter().all(|c| c.conf > 0.9), "{:?}", r.chars);
            assert!((r.overs[0].wpm / wpm - 1.0).abs() < 0.15, "{:?}", r.overs);
        }
    }

    #[cfg(feature = "synth")]
    #[test]
    fn noise_alone_is_not_confident() {
        let mut rng = Rng::new(9);
        let x: Vec<Complex32> = (0..(60.0 * ENV_FS) as usize)
            .map(|_| Complex32::new(rng.normal() as f32, rng.normal() as f32))
            .collect();
        let r = decode(&x, &HmmOpts::default());
        let sure = r
            .chars
            .iter()
            .filter(|c| c.ch != " " && c.conf >= 0.9)
            .count();
        assert!(sure <= 2, "{} confident characters in noise", sure);
    }

    #[cfg(feature = "synth")]
    #[test]
    fn overs_at_different_speeds() {
        let a = synth("CQ TEST N0CALL", 15.0, Some(10.0), 4);
        let b = synth("N0CALL 5NN 14", 32.0, Some(10.0), 5);
        let mut x = a;
        let mut rng = Rng::new(6);
        // the same noise density: unit mark power 10 dB over noise in 2500 Hz
        let sd = (ENV_FS / 2500.0 / 10.0 / 2.0).sqrt() as f32;
        x.extend(
            (0..(3.0 * ENV_FS) as usize)
                .map(|_| Complex32::new(sd * rng.normal() as f32, sd * rng.normal() as f32)),
        );
        x.extend(b);
        let r = decode(&x, &HmmOpts::default());
        assert_eq!(r.text(), "CQ TEST N0CALL N0CALL 5NN 14");
        assert_eq!(r.overs.len(), 2);
    }
}
