//! Acoustic delay test: chirps go out through the speakers and come back through the microphone.
//! Both sides are counted in the playback thread, so the lag is exactly the delay a voice gets.

pub const SPACING_S: f64 = 0.7; // longest delay that can be told apart
const LEAD_S: f64 = 0.3;
const CHIRPS: usize = 7; // the first only wakes the soundbar up
const CHIRP_S: f64 = 0.04;

pub struct Test {
    pub rate: u32,
    pub play: Vec<f32>,
    pub heard: Vec<f32>,
}

fn chirp(rate: f64) -> Vec<f32> {
    let n = (CHIRP_S * rate) as usize;
    (0..n)
        .map(|i| {
            let (t, u) = (i as f64 / rate, i as f64 / n as f64);
            let phase = std::f64::consts::TAU * (1000.0 * t + 0.5 * (5000.0 / CHIRP_S) * t * t);
            (phase.sin() * (std::f64::consts::PI * u).sin().powi(2)) as f32
        })
        .collect()
}

impl Test {
    pub fn new(rate: u32) -> Self {
        let r = f64::from(rate);
        let c = chirp(r);
        let mut play = vec![0.0; ((LEAD_S + CHIRPS as f64 * SPACING_S) * r) as usize];
        for k in 0..CHIRPS {
            let at = ((LEAD_S + k as f64 * SPACING_S) * r) as usize;
            for (i, x) in c.iter().enumerate() {
                play[at + i] = 0.25 * x;
            }
        }
        let heard = Vec::with_capacity(play.len());
        Self { rate, play, heard }
    }

    pub fn done(&self) -> bool {
        self.heard.len() >= self.play.len()
    }

    /// Delay in milliseconds, or None when the chirps were not heard clearly.
    pub fn result(&self) -> Option<f64> {
        let r = f64::from(self.rate);
        let c = chirp(r);
        let span = (SPACING_S * r) as usize - c.len();
        let mut lags = vec![];
        for k in 1..CHIRPS {
            let at = ((LEAD_S + k as f64 * SPACING_S) * r) as usize;
            let Some(seg) = self.heard.get(at..at + span + c.len()) else { break };
            let corr: Vec<f32> = (0..span)
                .map(|lag| c.iter().zip(&seg[lag..]).map(|(a, b)| a * b).sum::<f32>().abs())
                .collect();
            let peak = corr.iter().fold(0.0f32, |a, &x| a.max(x));
            let rms = (corr.iter().map(|x| x * x).sum::<f32>() / span as f32).sqrt();
            if peak < 1e-5 || peak < 6.0 * rms {
                continue;
            }
            // the direct sound may be weaker than a reflection: take the first strong arrival
            let first = corr.iter().position(|&x| x > 0.5 * peak)?;
            let end = (first + (0.001 * r) as usize).min(span);
            let best = (first..end).max_by(|&a, &b| corr[a].total_cmp(&corr[b]))?;
            lags.push(best as f64 / r * 1000.0);
        }
        lags.sort_by(f64::total_cmp);
        let mid = *lags.get(lags.len() / 2)?;
        (lags.iter().filter(|l| (*l - mid).abs() < 8.0).count() >= 4).then_some(mid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(delay_ms: f64, gain: f32, noise: f32) -> Test {
        let mut t = Test::new(48000);
        let d = (delay_ms * 48.0) as usize;
        let mut s = 1u32;
        t.heard = (0..t.play.len())
            .map(|i| {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                let n = (s >> 8) as f32 / 8388608.0 - 1.0;
                let at = |lag: usize| if i >= lag { t.play[i - lag] } else { 0.0 };
                gain * (at(d) + 0.8 * at(d + 700)) + noise * n
            })
            .collect();
        t
    }

    #[test]
    fn finds_the_delay_through_noise_and_reflections() {
        for ms in [12.0, 47.0, 180.0, 420.0] {
            let got = heard(ms, 0.05, 0.004).result().unwrap();
            assert!((got - ms).abs() < 0.5, "{ms} -> {got}");
        }
    }

    #[test]
    fn silence_and_noise_give_no_answer() {
        assert!(heard(50.0, 0.0, 0.0).result().is_none());
        assert!(heard(50.0, 0.0, 0.05).result().is_none());
    }
}
