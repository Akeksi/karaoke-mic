//! Lock-free ring buffer and the adaptive reader that keeps it as empty as is safe.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// Single-producer single-consumer queue of frames with `C` channels.
pub struct Ring<const C: usize> {
    data: Box<[[AtomicU32; C]]>,
    write: AtomicUsize,
    read: AtomicUsize,
}

impl<const C: usize> Ring<C> {
    pub fn new(min_len: usize) -> Self {
        let len = min_len.next_power_of_two();
        Self {
            data: (0..len).map(|_| std::array::from_fn(|_| AtomicU32::new(0))).collect(),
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

    /// Producer only. The frame is dropped when the queue is full.
    pub fn push(&self, x: [f32; C]) {
        let w = self.write.load(Ordering::Relaxed);
        if w.wrapping_sub(self.read.load(Ordering::Acquire)) < self.data.len() {
            for (slot, x) in self.data[w & (self.data.len() - 1)].iter().zip(x) {
                slot.store(x.to_bits(), Ordering::Relaxed);
            }
            self.write.store(w.wrapping_add(1), Ordering::Release);
        }
    }

    /// Consumer only.
    pub fn pop(&self) -> Option<[f32; C]> {
        let r = self.read.load(Ordering::Relaxed);
        if r == self.write.load(Ordering::Acquire) {
            return None;
        }
        let slot = &self.data[r & (self.data.len() - 1)];
        let x = std::array::from_fn(|c| f32::from_bits(slot[c].load(Ordering::Relaxed)));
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

/// How much sound a reader keeps waiting, in seconds: at the start and at most.
#[derive(Clone, Copy)]
pub struct Margin(pub f64, pub f64);

/// The voice: every millisecond is heard as delay.
pub const VOICE: Margin = Margin(0.001, 0.015);
/// The music: the singer follows it, so its delay does not matter but a gap does.
pub const MUSIC: Margin = Margin(0.010, 0.040);

/// Reads the ring at the output's rate.
///
/// The microphone and the TV run on different clocks. The reader watches the lowest fill
/// level of each half second and resamples very slightly to hold it at a small margin. Every
/// dropout raises the margin by 1 ms, so the delay settles at the least this PC can sustain.
pub struct Reader<const C: usize> {
    in_rate: f64,
    base: f64,
    adjust: f64,
    pos: f64,
    hist: [[f32; C]; 4],
    margin: f64,
    max_margin: f64,
    lowest: usize,
    since: usize,
    window: usize,
    running: bool,
    fade: f32,
    fade_step: f32,
    pub dropouts: u32,
    pub mean_fill: f64,
}

impl<const C: usize> Reader<C> {
    pub fn new(in_rate: u32, out_rate: u32, margin: Margin) -> Self {
        let in_rate = f64::from(in_rate);
        Self {
            in_rate,
            base: in_rate / f64::from(out_rate),
            adjust: 0.0,
            pos: 0.0,
            hist: [[0.0; C]; 4],
            margin: margin.0 * in_rate,
            max_margin: margin.1 * in_rate,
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

    /// Seconds of sound left waiting after a read, on average.
    pub fn waiting_s(&self) -> f64 {
        self.mean_fill / self.in_rate
    }

    pub fn read(&mut self, ring: &Ring<C>, out: &mut [[f32; C]]) {
        let ratio = self.base * (1.0 + self.adjust);
        let need = (out.len() as f64 * ratio).ceil() as usize + 1;
        let margin = self.margin as usize;
        let have = ring.len();
        if !self.running {
            if have < need + margin {
                out.fill([0.0; C]);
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
                    self.hist[3].map(|x| x * 0.97) // let the wave die away instead of clicking
                });
                self.hist = [self.hist[1], self.hist[2], self.hist[3], x];
                self.pos -= 1.0;
            }
            self.fade = (self.fade + self.fade_step).min(1.0);
            let h = &self.hist;
            *y = std::array::from_fn(|c| hermite([h[0][c], h[1][c], h[2][c], h[3][c]], self.pos as f32) * self.fade);
            self.pos += ratio;
        }
        if dry {
            self.dropouts += 1;
            self.margin = (self.margin + 0.001 * self.in_rate).min(self.max_margin);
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

fn hermite(h: [f32; 4], t: f32) -> f32 {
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

/// Second-order filter. It adds no noticeable delay.
#[derive(Clone, Copy)]
struct Biquad<const C: usize> {
    k: [f64; 5],
    z: [[f64; 2]; C],
}

impl<const C: usize> Biquad<C> {
    fn new() -> Self {
        Self { k: [1.0, 0.0, 0.0, 0.0, 0.0], z: [[0.0; 2]; C] }
    }

    fn set(&mut self, b: [f64; 3], a: [f64; 3]) {
        self.k = [b[0] / a[0], b[1] / a[0], b[2] / a[0], a[1] / a[0], a[2] / a[0]];
    }

    fn low_pass(&mut self, rate: f64, hz: f64) {
        let (s, c) = (std::f64::consts::TAU * hz / rate).sin_cos();
        let q = s / std::f64::consts::SQRT_2;
        self.set([(1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0], [1.0 + q, -2.0 * c, 1.0 - q]);
    }

    fn high_pass(&mut self, rate: f64, hz: f64) {
        let (s, c) = (std::f64::consts::TAU * hz / rate).sin_cos();
        let q = s / std::f64::consts::SQRT_2;
        self.set([(1.0 + c) / 2.0, -1.0 - c, (1.0 + c) / 2.0], [1.0 + q, -2.0 * c, 1.0 - q]);
    }

    /// Raises or lowers everything below (`side` = 1) or above (`side` = -1) the frequency.
    fn shelf(&mut self, rate: f64, hz: f64, db: f64, side: f64) {
        let (s, c) = (std::f64::consts::TAU * hz / rate).sin_cos();
        let g = 10f64.powf(db / 40.0);
        let q = 2.0 * g.sqrt() * s / std::f64::consts::SQRT_2;
        let (p, m, c) = (g + 1.0, g - 1.0, side * c);
        self.set(
            [g * (p - m * c + q), side * 2.0 * g * (m - p * c), g * (p - m * c - q)],
            [p + m * c + q, side * -2.0 * (m + p * c), p + m * c - q],
        );
    }

    fn run(&mut self, c: usize, x: f64) -> f64 {
        let ([b0, b1, b2, a1, a2], z) = (self.k, &mut self.z[c]);
        let y = b0 * x + z[0];
        z[0] = b1 * x - a1 * y + z[1];
        z[1] = b2 * x - a2 * y;
        y
    }
}

/// Bass and treble control.
pub struct Tone<const C: usize> {
    rate: f64,
    set: Option<(i32, i32)>,
    lowest_hz: f64,
    filters: [Biquad<C>; 3],
}

impl<const C: usize> Tone<C> {
    /// Sound below `lowest_hz` is removed when the bass is raised, or always with `always`: small
    /// speakers cannot play it and only distort.
    pub fn new(rate: u32, lowest_hz: f64, always: bool) -> Self {
        let mut filters = [Biquad::new(); 3];
        if always {
            filters[0].high_pass(f64::from(rate), lowest_hz);
        }
        Self { rate: f64::from(rate), set: None, lowest_hz: if always { 0.0 } else { lowest_hz }, filters }
    }

    pub fn set(&mut self, bass_db: i32, treble_db: i32) {
        if self.set == Some((bass_db, treble_db)) {
            return;
        }
        self.set = Some((bass_db, treble_db));
        if self.lowest_hz > 0.0 {
            if bass_db > 0 {
                self.filters[0].high_pass(self.rate, self.lowest_hz);
            } else {
                self.filters[0].k = [1.0, 0.0, 0.0, 0.0, 0.0];
            }
        }
        self.filters[1].shelf(self.rate, 180.0, f64::from(bass_db), 1.0);
        self.filters[2].shelf(self.rate, 3500.0, f64::from(treble_db), -1.0);
    }

    pub fn run(&mut self, frame: [f32; C]) -> [f32; C] {
        std::array::from_fn(|c| self.filters.iter_mut().fold(f64::from(frame[c]), |x, f| f.run(c, x)) as f32)
    }
}

/// Adds overtones of the deepest notes. A small speaker cannot play the notes themselves, but the
/// ear hears them in their overtones.
pub struct DeepBass {
    deep: [Biquad<1>; 2],
    overtones: [Biquad<1>; 3],
    bass_db: i32,
    amount: f64,
}

impl DeepBass {
    pub fn new(rate: u32) -> Self {
        let rate = f64::from(rate);
        let (mut deep, mut overtones) = ([Biquad::new(); 2], [Biquad::new(); 3]);
        deep[0].high_pass(rate, 35.0);
        deep[1].low_pass(rate, 110.0);
        overtones[0].high_pass(rate, 90.0);
        overtones[1].high_pass(rate, 90.0);
        overtones[2].low_pass(rate, 350.0);
        Self { deep, overtones, bass_db: 0, amount: 0.0 }
    }

    pub fn set(&mut self, bass_db: i32) {
        if self.bass_db != bass_db {
            self.bass_db = bass_db;
            self.amount = 0.8 * (10f64.powf(f64::from(bass_db.max(0)) / 20.0) - 1.0);
        }
    }

    /// What to add to both channels.
    pub fn run(&mut self, x: [f32; 2]) -> f32 {
        let deep = self.deep.iter_mut().fold(f64::from(x[0] + x[1]) / 2.0, |x, f| f.run(0, x));
        let over = self.overtones.iter_mut().fold(deep.abs(), |x, f| f.run(0, x));
        (over * self.amount) as f32
    }
}

/// Turns loud passages down smoothly before they arrive, instead of cutting the peaks off.
/// It delays the sound by 5 ms, so it is for the music only.
pub struct Limiter {
    ceiling: f32,
    line: Vec<[f32; 2]>,
    now: usize,
    /// Peaks still in the line: when they came in and the gain they need, lowest first.
    peaks: VecDeque<(usize, f32)>,
    gain: f32,
    step: f32,
    release: f32,
}

impl Limiter {
    pub fn new(rate: u32, ceiling: f32) -> Self {
        let n = rate as usize / 200;
        Self {
            ceiling,
            line: vec![[0.0; 2]; n],
            now: 0,
            peaks: VecDeque::with_capacity(n + 2),
            gain: 1.0,
            step: 0.0,
            release: 1.0 / (0.3 * rate as f32),
        }
    }

    pub fn run(&mut self, x: [f32; 2]) -> [f32; 2] {
        let n = self.line.len();
        let need = self.ceiling / x[0].abs().max(x[1].abs()).max(self.ceiling);
        if self.peaks.front().is_some_and(|p| self.now.wrapping_sub(p.0) > n) {
            self.peaks.pop_front();
        }
        if need < 1.0 {
            while self.peaks.back().is_some_and(|p| p.1 >= need) {
                self.peaks.pop_back();
            }
            self.peaks.push_back((self.now, need));
            self.step = self.step.max((self.gain - need) / n as f32); // there in time
        }
        let target = self.peaks.front().map_or(1.0, |p| p.1);
        if self.gain > target {
            self.gain = (self.gain - self.step).max(target);
        } else {
            self.step = 0.0;
            self.gain = (self.gain + self.release).min(target);
        }
        let at = self.now % n;
        self.now = self.now.wrapping_add(1);
        std::mem::replace(&mut self.line[at], x).map(|y| (y * self.gain).clamp(-self.ceiling, self.ceiling))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How much a tone of this frequency is raised, in dB.
    fn raised(tone: &mut Tone<2>, hz: f64) -> f64 {
        let (mut a, mut b) = (0.0, 0.0);
        for i in 0..48000 {
            let x = (f64::from(i) * hz * std::f64::consts::TAU / 48000.0).sin() as f32 * 0.1;
            let y = tone.run([x, 0.0]);
            assert_eq!(y[1], 0.0);
            if i >= 24000 {
                a += f64::from(x * x);
                b += f64::from(y[0] * y[0]);
            }
        }
        10.0 * (b / a).log10()
    }

    #[test]
    fn tone_changes_only_what_it_should() {
        let near = |got: f64, want: f64, what: &str| assert!((got - want).abs() < 0.8, "{what}: {got} dB, not {want}");
        let mut t = Tone::new(48000, 55.0, false);
        t.set(0, 0);
        for hz in [40.0, 100.0, 1000.0, 10000.0] {
            near(raised(&mut t, hz), 0.0, "flat");
        }
        t.set(6, -4);
        near(raised(&mut t, 100.0), 5.4, "bass");
        near(raised(&mut t, 900.0), 0.0, "middle");
        near(raised(&mut t, 10000.0), -4.0, "treble");
        assert!(raised(&mut t, 25.0) < -5.0, "rumble must go");
        t.set(-12, 12);
        near(raised(&mut t, 60.0), -12.0, "less bass");
        near(raised(&mut t, 12000.0), 12.0, "more treble");
    }

    #[test]
    fn deep_notes_get_overtones_and_the_rest_stays() {
        // strength of `hz` in what is added to a tone of `tone` Hz, compared with that tone
        let part = |tone: f64, hz: f64, db: i32| {
            let mut d = DeepBass::new(48000);
            d.set(db);
            let (mut re, mut im) = (0.0, 0.0);
            for i in 0..96000 {
                let t = f64::from(i) / 48000.0 * std::f64::consts::TAU;
                let x = (t * tone).sin() as f32 * 0.1;
                let y = f64::from(d.run([x, x]));
                if i >= 48000 {
                    re += y * (t * hz).cos();
                    im += y * (t * hz).sin();
                }
            }
            re.hypot(im) / 24000.0 / 0.1
        };
        assert_eq!(part(50.0, 100.0, 0), 0.0);
        assert_eq!(part(50.0, 100.0, -6), 0.0);
        assert!(part(50.0, 100.0, 18) > 1.0, "{}", part(50.0, 100.0, 18));
        assert!(part(50.0, 100.0, 18) > 3.0 * part(50.0, 100.0, 6));
        assert!(part(1000.0, 2000.0, 18) < 0.01, "voices must stay clean");
    }

    #[test]
    fn limiter_holds_peaks_smoothly_and_lets_quiet_music_through() {
        let mut l = Limiter::new(48000, 0.7);
        let wave = |i: usize, a: f32| [(i as f32 * 0.0287).sin() * a, (i as f32 * 0.0411).cos() * a * 0.5];
        for i in 0..48000 {
            let y = l.run(wave(i, 0.5));
            if i >= 240 {
                assert_eq!(y, wave(i - 240, 0.5));
            }
        }
        // sudden loud part: never above the ceiling, never cut off, and no jump in the gain
        let mut last = l.gain;
        for i in 48000..96000 {
            let before = l.line[l.now % l.line.len()];
            let y = l.run(wave(i, 1.6));
            assert!((y[0] - before[0] * l.gain).abs() < 1e-3, "peak cut off at {i}");
            assert!(y[0].abs() <= 0.7 && (l.gain - last).abs() < 0.01);
            last = l.gain;
        }
    }

    /// Runs capture and playback blocks on their own clocks; returns (reader, output, fill trace).
    fn run(in_rate: u32, ppm: f64, cap: usize, ren: usize, secs: f64) -> (Reader<1>, Vec<f32>, Vec<usize>) {
        let ring = Ring::new(1 << 15);
        let mut r = Reader::new(in_rate, 48000, VOICE);
        let real_in = f64::from(in_rate) * (1.0 + ppm * 1e-6);
        let (mut n, mut out, mut fills) = (0u64, vec![], vec![]);
        let mut next_cap = cap as f64 / real_in;
        let mut t = 0.0;
        while t < secs {
            while next_cap <= t {
                for _ in 0..cap {
                    ring.push([(n as f64 * 440.0 * std::f64::consts::TAU / f64::from(in_rate)).sin() as f32 * 0.5]);
                    n += 1;
                }
                next_cap += cap as f64 / real_in;
            }
            let mut block = vec![[0.0]; ren];
            r.read(&ring, &mut block);
            fills.push(ring.len());
            out.extend(block.into_iter().flatten());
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
        let mut r = Reader::new(48000, 48000, VOICE);
        for _ in 0..9600 {
            ring.push([0.1]);
        }
        let mut b = [[0.0]; 480];
        r.read(&ring, &mut b);
        for _ in 0..9600 {
            ring.push([0.1]); // 200 ms arrive in one go
        }
        for _ in 0..200 {
            for _ in 0..480 {
                ring.push([0.1]);
            }
            r.read(&ring, &mut b);
        }
        assert!(ring.len() < 1000, "{}", ring.len());
    }

    #[test]
    fn music_keeps_its_channels_apart_without_gaps() {
        let ring = Ring::new(1 << 15);
        let mut r = Reader::new(44100, 48000, MUSIC);
        let (mut n, mut out) = (0u32, vec![]);
        // 10 ms arrive at a time, 3 ms are played at a time
        for block in 0..4000u32 {
            while n < (block * 144 / 480 + 1) * 441 {
                ring.push([(f64::from(n) * 0.05).sin() as f32 * 0.5, -0.25]);
                n += 1;
            }
            let mut b = [[0.0; 2]; 144];
            r.read(&ring, &mut b);
            out.extend(b);
        }
        let tail = &out[out.len() / 2..];
        assert_eq!(r.dropouts, 0);
        assert!(tail.iter().all(|f| (f[1] + 0.25).abs() < 1e-4), "right channel changed");
        let peak = tail.iter().fold(0.0f32, |a, f| a.max(f[0].abs()));
        assert!((0.49..0.51).contains(&peak), "left peak {peak}");
    }

    #[test]
    fn limiter_is_transparent_then_bounded() {
        assert_eq!(soft_limit(0.5), 0.5);
        assert!(soft_limit(9.0) <= 1.0 && soft_limit(-9.0) >= -1.0);
    }
}
