//! Console check: `probe` lists devices, `probe MIC OUT SECONDS [shared|exclusive]` runs the path muted.
use karaoke_mic::audio::{com_init, devices, Engine, MicMode};

fn main() {
    com_init();
    let (mics, outs) = (devices(true).unwrap(), devices(false).unwrap());
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 3 {
        mics.iter().for_each(|d| println!("mic  {}{}", d.name, if d.is_default { " *" } else { "" }));
        outs.iter().for_each(|d| println!("out  {}{}", d.name, if d.is_default { " *" } else { "" }));
        return;
    }
    let find = |l: &[karaoke_mic::audio::Device], n: &str| l.iter().find(|d| d.name.contains(n)).unwrap().id.clone();
    let mode = match a.get(3).map(String::as_str) {
        Some("shared") => MicMode::Shared,
        Some("exclusive") => MicMode::Exclusive,
        _ => MicMode::Fastest,
    };
    let e = Engine::start(find(&mics, &a[0]), find(&outs, &a[1]), mode, 0.0, true);
    for _ in 0..a[2].parse::<u32>().unwrap() {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let s = e.status();
        println!(
            "running={} exclusive={} mic_period={:.1}ms pc_delay={:.1}ms dropouts={} blocks={} peak={:.4} err={:?}",
            s.running, s.exclusive, s.mic_period_ms, s.pc_delay_ms, s.dropouts, s.blocks, e.take_peak(), s.error
        );
    }
}
