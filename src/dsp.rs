//! Lock-free ring buffer and the adaptive reader that keeps it as empty as is safe.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// Single-producer single-consumer queue of mono samples.
pub struct Ring {
    data: Box<[AtomicU32]>,
    write: AtomicUsize,
    read: AtomicUsize,
}

impl Ring {
    pub fn new(min_len: usize) -> Self {
        let len = min_len.next_power_of_two();
        Self {
            data: (0..len).map(|_| AtomicU32::new(0)).collect(),
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
        }
    }

    pub fn len(&self) -> usize {
        self.write.load(Ordering::Acquire).wrapping_sub(self.read.load(Ordering::Acquire))
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Producer only. The sample is dropped when the queue is full.
    pub fn push(&self, x: f32) {
        let w = self.write.load(Ordering::Relaxed);
        if w.wrapping_sub(self.read.load(Ordering::Acquire)) < self.data.len() {
            self.data[w & (self.data.len() - 1)].store(x.to_bits(), Ordering::Relaxed);
            self.write.store(w.wrapping_add(1), Ordering::Release);
        }
    }

    /// Consumer only.
    pub fn pop(&self) -> Option<f32> {
        let r = self.read.load(Ordering::Relaxed);
        if r == self.write.load(Ordering::Acquire) {
            return None;
        }
        let x = f32::from_bits(self.data[r & (self.data.len() - 1)].load(Ordering::Relaxed));
        self.read.store(r.wrapping_add(1), Ordering::Release);
        Some(x)
    }

    /// Consumer only.
    pub fn skip(&self, n: usize) {
        let r = self.read.load(Ordering::Relaxed);
        self.read.store(r.wrapping_add(n.min(self.len())), Ordering::Release);
    }
}

const MAX_ADJUST: f64 = 0.003; // 0.3 %, about 5 cents: not audible on a voice
const START_MARGIN_S: f64 = 0.001;
const MAX_MARGIN_S: f64 = 0.015;

/// Reads the ring at the output's rate.
///
/// The microphone and the TV run on different clocks. The reader watches the lowest fill
/// level of each half second and resamples very slightly to hold it at a small margin. Every
/// dropout raises the margin by 1 ms, so the delay settles at the least this PC can sustain.
pub struct Reader {
    in_rate: f64,
    base: f64,
    adjust: f64,
    pos: f64,
    hist: [f32; 4],
    margin: f64,
    lowest: usize,
    since: usize,
    window: usize,
    running: bool,
    fade: f32,
    fade_step: f32,
    pub dropouts: u32,
    pub mean_fill: f64,
}

impl Reader {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        let in_rate = f64::from(in_rate);
        Self {
            in_rate,
            base: in_rate / f64::from(out_rate),
            adjust: 0.0,
            pos: 0.0,
            hist: [0.0; 4],
            margin: START_MARGIN_S * in_rate,
            lowest: usize::MAX,
            since: 0,
            window: out_rate as usize / 2,
            running: false,
            fade: 0.0,
            fade_step: 1.0 / (0.002 * out_rate as f32),
            dropouts: 0,
            mean_fill: 0.0,
        }
    }

    /// Seconds of microphone sound left waiting after a read, on average.
    pub fn waiting_s(&self) -> f64 {
        self.mean_fill / self.in_rate
    }

    pub fn read(&mut self, ring: &Ring, out: &mut [f32]) {
        let ratio = self.base * (1.0 + self.adjust);
        let need = (out.len() as f64 * ratio).ceil() as usize + 1;
        let margin = self.margin as usize;
        let have = ring.len();
        if !self.running {
            if have < need + margin {
                out.fill(0.0);
                return;
            }
            ring.skip(have - need - margin);
            self.running = true;
            self.restart_window();
            self.fade = 0.0;
        }
        let mut dry = false;
        for y in out.iter_mut() {
            while self.pos >= 1.0 {
                let x = ring.pop().unwrap_or_else(|| {
                    dry = true;
                    self.hist[3] * 0.97 // let the wave die away instead of clicking
                });
                self.hist = [self.hist[1], self.hist[2], self.hist[3], x];
                self.pos -= 1.0;
            }
            self.fade = (self.fade + self.fade_step).min(1.0);
            *y = hermite(&self.hist, self.pos as f32) * self.fade;
            self.pos += ratio;
        }
        if dry {
            self.dropouts += 1;
            self.margin = (self.margin + 0.001 * self.in_rate).min(MAX_MARGIN_S * self.in_rate);
            self.running = false;
            return;
        }
        let left = ring.len();
        self.mean_fill += 0.02 * (left as f64 - self.mean_fill);
        self.lowest = self.lowest.min(left);
        self.since += out.len();
        if self.since >= self.window {
            let excess = self.lowest as f64 - self.margin;
            if excess > 0.020 * self.in_rate {
                ring.skip(excess as usize); // after a stall: catch up at once
                self.fade = 0.0;
                self.adjust = 0.0;
            } else {
                self.adjust = (excess / (2.0 * self.in_rate)).clamp(-MAX_ADJUST, MAX_ADJUST);
            }
            self.restart_window();
        }
    }

    fn restart_window(&mut self) {
        self.lowest = usize::MAX;
        self.since = 0;
    }
}

fn hermite(h: &[f32; 4], t: f32) -> f32 {
    let c1 = 0.5 * (h[2] - h[0]);
    let c2 = h[0] - 2.5 * h[1] + 2.0 * h[2] - 0.5 * h[3];
    let c3 = 0.5 * (h[3] - h[0]) + 1.5 * (h[1] - h[2]);
    ((c3 * t + c2) * t + c1) * t + h[1]
}

/// Transparent below 0.8, then rounds off smoothly and never passes 1.0. Adds no delay.
pub fn soft_limit(x: f32) -> f32 {
    let a = x.abs();
    if a <= 0.8 {
        x
    } else {
        (0.8 + 0.2 * ((a - 0.8) / 0.2).tanh()).copysign(x)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs capture and playback blocks on their own clocks; returns (reader, output, fill trace).
    fn run(in_rate: u32, ppm: f64, cap: usize, ren: usize, secs: f64) -> (Reader, Vec<f32>, Vec<usize>) {
        let ring = Ring::new(1 << 15);
        let mut r = Reader::new(in_rate, 48000);
        let real_in = f64::from(in_rate) * (1.0 + ppm * 1e-6);
        let (mut n, mut out, mut fills) = (0u64, vec![], vec![]);
        let mut next_cap = cap as f64 / real_in;
        let mut t = 0.0;
        while t < secs {
            while next_cap <= t {
                for _ in 0..cap {
                    ring.push((n as f64 * 440.0 * std::f64::consts::TAU / f64::from(in_rate)).sin() as f32 * 0.5);
                    n += 1;
                }
                next_cap += cap as f64 / real_in;
            }
            let mut block = vec![0.0; ren];
            r.read(&ring, &mut block);
            fills.push(ring.len());
            out.extend(block);
            t += ren as f64 / 48000.0;
        }
        (r, out, fills)
    }

    #[test]
    fn stays_low_and_steady_with_drifting_clocks() {
        for ppm in [-200.0, 0.0, 200.0] {
            for (rate, cap, ren) in [(48000, 144, 480), (48000, 480, 480), (44100, 441, 480), (48000, 480, 128)] {
                let (r, _, fills) = run(rate, ppm, cap, ren, 120.0);
                let late = &fills[fills.len() / 2..];
                let max_ms = *late.iter().max().unwrap() as f64 / f64::from(rate) * 1000.0;
                assert!(r.dropouts <= 12, "{ppm} {rate} {cap} {ren}: {} dropouts", r.dropouts);
                assert!(max_ms < 27.0, "{ppm} {rate} {cap} {ren}: {max_ms} ms");
            }
        }
    }

    #[test]
    fn output_is_a_clean_sine() {
        let (_, out, _) = run(44100, 50.0, 132, 480, 20.0);
        let tail = &out[out.len() - 48000..];
        let step = tail.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        let peak = tail.iter().fold(0.0f32, |a, x| a.max(x.abs()));
        assert!(step < 0.032 && (0.48..0.52).contains(&peak), "step {step} peak {peak}");
    }

    #[test]
    fn recovers_after_a_stall() {
        let ring = Ring::new(1 << 15);
        let mut r = Reader::new(48000, 48000);
        for _ in 0..9600 {
            ring.push(0.1);
        }
        let mut b = [0.0; 480];
        r.read(&ring, &mut b);
        for _ in 0..9600 {
            ring.push(0.1); // 200 ms arrive in one go
        }
        for _ in 0..200 {
            for _ in 0..480 {
                ring.push(0.1);
            }
            r.read(&ring, &mut b);
        }
        assert!(ring.len() < 1000, "{}", ring.len());
    }

    #[test]
    fn limiter_is_transparent_then_bounded() {
        assert_eq!(soft_limit(0.5), 0.5);
        assert!(soft_limit(9.0) <= 1.0 && soft_limit(-9.0) >= -1.0);
    }
}
