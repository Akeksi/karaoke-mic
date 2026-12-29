//! WASAPI: the microphone in, the shared output of the TV out. Music from other programs
//! keeps playing on the same output because it is never opened exclusively.

use crate::dsp::{soft_limit, Reader, Ring};
use crate::latency::Test;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{w, Error, Interface, Result, GUID, HSTRING, PCWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, E_FAIL, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{AvSetMmThreadCharacteristicsW, CreateEventW, WaitForSingleObject};

const FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);

#[derive(Clone, Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

unsafe fn device_id(d: &IMMDevice) -> Result<String> {
    let p = d.GetId()?;
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const _));
    Ok(s)
}

pub fn devices(capture: bool) -> Result<Vec<Device>> {
    let flow = if capture { eCapture } else { eRender };
    unsafe {
        let en = enumerator()?;
        let default = en.GetDefaultAudioEndpoint(flow, eConsole).and_then(|d| device_id(&d)).unwrap_or_default();
        let all = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        let mut list = vec![];
        for i in 0..all.GetCount()? {
            let d = all.Item(i)?;
            let id = device_id(&d)?;
            let name = d
                .OpenPropertyStore(STGM_READ)
                .and_then(|s| s.GetValue(&PKEY_Device_FriendlyName))
                .map(|v| v.to_string())
                .unwrap_or_else(|_| "Unknown device".into());
            list.push(Device { is_default: id == default, id, name });
        }
        list.sort_by_key(|d| !d.is_default);
        Ok(list)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MicMode {
    /// Other programs can use the microphone at the same time.
    Shared,
    /// Exclusive only when the driver's shared mode is slow.
    Fastest,
    Exclusive,
}

/// Everything the window and the two audio threads share.
pub struct Shared {
    stop: AtomicBool,
    ring: Ring,
    in_rate: AtomicU32, // 0 while the microphone is not running
    generation: AtomicU32,
    out_rate: AtomicU32,
    in_period_us: AtomicU32,
    pc_delay_us: AtomicU32,
    exclusive_now: AtomicBool,
    pub gain: AtomicU32,
    pub muted: AtomicBool,
    peak: AtomicU32,
    dropouts: AtomicU32,
    blocks: AtomicU64,
    test: Mutex<Option<Box<Test>>>,
    errors: Mutex<[Option<String>; 2]>,
}

pub struct Status {
    pub error: Option<String>,
    pub running: bool,
    pub pc_delay_ms: f64,
    pub mic_period_ms: f64,
    pub exclusive: bool,
    pub dropouts: u32,
    pub blocks: u64,
}

pub struct Engine {
    pub shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Engine {
    pub fn start(mic: String, out: String, mode: MicMode, gain: f32, muted: bool) -> Self {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            ring: Ring::new(1 << 16),
            in_rate: AtomicU32::new(0),
            generation: AtomicU32::new(0),
            out_rate: AtomicU32::new(0),
            in_period_us: AtomicU32::new(0),
            pc_delay_us: AtomicU32::new(0),
            exclusive_now: AtomicBool::new(false),
            gain: AtomicU32::new(gain.to_bits()),
            muted: AtomicBool::new(muted),
            peak: AtomicU32::new(0),
            dropouts: AtomicU32::new(0),
            blocks: AtomicU64::new(0),
            test: Mutex::new(None),
            errors: Mutex::new([None, None]),
        });
        let (a, b) = (shared.clone(), shared.clone());
        let mut mode = mode;
        let threads = vec![
            std::thread::spawn(move || {
                supervise(&a, 0, "Microphone", || {
                    let r = capture(&a, &mic, mode);
                    a.in_rate.store(0, Release);
                    if r.is_err() && a.exclusive_now.swap(false, Relaxed) {
                        mode = MicMode::Shared; // it opened but did not deliver: use the normal mode
                    }
                    r
                })
            }),
            std::thread::spawn(move || {
                supervise(&b, 1, "Output", || {
                    let r = render(&b, &out);
                    b.out_rate.store(0, Release);
                    r
                })
            }),
        ];
        Self { shared, threads }
    }

    pub fn status(&self) -> Status {
        let s = &self.shared;
        let e = s.errors.lock().unwrap();
        Status {
            error: e[0].clone().or_else(|| e[1].clone()),
            running: s.in_rate.load(Acquire) > 0 && s.out_rate.load(Acquire) > 0,
            pc_delay_ms: f64::from(s.pc_delay_us.load(Relaxed)) / 1000.0,
            mic_period_ms: f64::from(s.in_period_us.load(Relaxed)) / 1000.0,
            exclusive: s.exclusive_now.load(Relaxed),
            dropouts: s.dropouts.load(Relaxed),
            blocks: s.blocks.load(Relaxed),
        }
    }

    /// Highest microphone level since the last call, 0..1.
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.shared.peak.swap(0, Relaxed))
    }

    pub fn start_test(&self) -> bool {
        let rate = self.shared.out_rate.load(Acquire);
        if rate == 0 || self.shared.in_rate.load(Acquire) == 0 {
            return false;
        }
        *self.shared.test.lock().unwrap() = Some(Box::new(Test::new(rate)));
        true
    }

    pub fn finished_test(&self) -> Option<Box<Test>> {
        let mut t = self.shared.test.lock().unwrap();
        if t.as_ref().is_some_and(|t| t.done()) {
            t.take()
        } else {
            None
        }
    }

    pub fn cancel_test(&self) {
        *self.shared.test.lock().unwrap() = None;
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.stop.store(true, Release);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Runs one stream and reopens it after an error, such as the TV being switched off.
fn supervise(s: &Shared, slot: usize, what: &str, mut run: impl FnMut() -> Result<()>) {
    com_init();
    unsafe {
        let mut task = 0;
        let _ = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task);
    }
    while !s.stop.load(Acquire) {
        if let Err(e) = run() {
            let text = if e.code() == E_ACCESSDENIED {
                "Windows blocks the microphone. Allow it in Settings > Privacy & security > Microphone \
                 (\"Let desktop apps access your microphone\")."
                    .to_string()
            } else if e.code() == AUDCLNT_E_DEVICE_IN_USE {
                format!("{what}: another program has reserved this device.")
            } else if e.code() == AUDCLNT_E_DEVICE_INVALIDATED {
                format!("{what}: the device was disconnected or changed. Trying again...")
            } else {
                format!("{what}: {} (0x{:08X}). Trying again...", e.message(), e.code().0)
            };
            s.errors.lock().unwrap()[slot] = Some(text);
            for _ in 0..10 {
                if s.stop.load(Acquire) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

struct Event(HANDLE);

impl Event {
    fn new() -> Result<Self> {
        unsafe { CreateEventW(None, false, false, PCWSTR::null()).map(Self) }
    }
    fn wait(&self, ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.0, ms) == WAIT_OBJECT_0 }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sample {
    F32,
    I16,
    I24,
    I32,
}

impl Sample {
    fn bytes(self) -> usize {
        match self {
            Sample::I16 => 2,
            Sample::I24 => 3,
            _ => 4,
        }
    }
    unsafe fn get(self, p: *const u8) -> f32 {
        match self {
            Sample::F32 => (p as *const f32).read_unaligned(),
            Sample::I16 => f32::from((p as *const i16).read_unaligned()) / 32768.0,
            Sample::I24 => {
                let v = i32::from_le_bytes([0, *p, *p.add(1), *p.add(2)]);
                v as f32 / 2147483648.0
            }
            Sample::I32 => (p as *const i32).read_unaligned() as f32 / 2147483648.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Format {
    rate: u32,
    channels: usize,
    sample: Sample,
}

/// Owns the format block Windows allocated.
struct MixFormat(*mut WAVEFORMATEX);

impl Drop for MixFormat {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0 as *const _)) }
    }
}

unsafe fn parse(p: *const WAVEFORMATEX) -> Option<Format> {
    let f = p.read_unaligned();
    let (tag, bits, rate, channels, extra) =
        (f.wFormatTag, f.wBitsPerSample, f.nSamplesPerSec, f.nChannels as usize, f.cbSize);
    let float = match tag {
        3 => true,
        1 => false,
        0xFFFE if extra >= 22 => {
            let sub = (p as *const WAVEFORMATEXTENSIBLE).read_unaligned().SubFormat;
            if sub == FLOAT {
                true
            } else if sub == PCM {
                false
            } else {
                return None;
            }
        }
        _ => return None,
    };
    let sample = match (float, bits) {
        (true, 32) => Sample::F32,
        (false, 16) => Sample::I16,
        (false, 24) => Sample::I24,
        (false, 32) => Sample::I32,
        _ => return None,
    };
    Some(Format { rate, channels, sample })
}

fn extensible(f: Format, valid_bits: u16) -> WAVEFORMATEXTENSIBLE {
    let align = (f.channels * f.sample.bytes()) as u16;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: 0xFFFE,
            nChannels: f.channels as u16,
            nSamplesPerSec: f.rate,
            nAvgBytesPerSec: f.rate * u32::from(align),
            nBlockAlign: align,
            wBitsPerSample: (f.sample.bytes() * 8) as u16,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: valid_bits },
        dwChannelMask: match f.channels {
            1 => 4,
            2 => 3,
            _ => 0,
        },
        SubFormat: if f.sample == Sample::F32 { FLOAT } else { PCM },
    }
}

fn err(text: &str) -> Error {
    Error::new(E_FAIL, text)
}

struct Stream {
    client: IAudioClient,
    format: Format,
    period: usize, // frames
    buffer: usize, // frames
    event: Event,
}

impl Stream {
    unsafe fn finish(client: IAudioClient, format: Format, period: usize) -> Result<Self> {
        let event = Event::new()?;
        client.SetEventHandle(event.0)?;
        let buffer = client.GetBufferSize()? as usize;
        Ok(Self { client, format, period, buffer, event })
    }
}

unsafe fn open_device(id: &str) -> Result<IMMDevice> {
    enumerator()?.GetDevice(&HSTRING::from(id))
}

/// Shared mode with the shortest period the driver offers (Windows 10+), else the usual 10 ms.
/// "Raw" streams skip the sound enhancements of the driver, which add delay.
unsafe fn open_shared(dev: &IMMDevice) -> Result<Stream> {
    let mut last = err("no usable format");
    for raw in [true, false] {
        for low in [true, false] {
            match try_shared(dev, raw, low) {
                Ok(s) => return Ok(s),
                Err(e) => last = e,
            }
        }
    }
    Err(last)
}

unsafe fn try_shared(dev: &IMMDevice, raw: bool, low: bool) -> Result<Stream> {
    let client: IAudioClient3 = dev.Activate(CLSCTX_ALL, None)?;
    if raw {
        client.SetClientProperties(&AudioClientProperties {
            cbSize: size_of::<AudioClientProperties>() as u32,
            bIsOffload: false.into(),
            eCategory: AudioCategory_Other,
            Options: AUDCLNT_STREAMOPTIONS_RAW,
        })?;
    }
    let mix = MixFormat(client.GetMixFormat()?);
    let format = parse(mix.0).ok_or_else(|| err("unknown sound format"))?;
    let period;
    if low {
        let (mut def, mut step, mut min, mut max) = (0, 0, 0, 0);
        client.GetSharedModeEnginePeriod(mix.0, &mut def, &mut step, &mut min, &mut max)?;
        client.InitializeSharedAudioStream(AUDCLNT_STREAMFLAGS_EVENTCALLBACK, min, mix.0, None)?;
        period = min as usize;
    } else {
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, 0, 0, mix.0, None)?;
        let mut def = 0;
        client.GetDevicePeriod(Some(&mut def), None)?;
        period = (def as f64 * f64::from(format.rate) / 1e7).round() as usize;
    }
    Stream::finish(client.cast()?, format, period)
}

/// Exclusive mode reaches about 3 ms on microphones whose shared mode only does 10 ms.
unsafe fn open_exclusive(dev: &IMMDevice) -> Result<Stream> {
    let probe: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
    let mix = MixFormat(probe.GetMixFormat()?);
    let m = parse(mix.0).ok_or_else(|| err("unknown sound format"))?;
    let mut min = 0;
    probe.GetDevicePeriod(None, Some(&mut min))?;
    let mut rates = vec![48000, m.rate, 44100];
    rates.dedup();
    for rate in rates {
        for channels in [m.channels, 1, 2] {
            for (sample, valid) in
                [(Sample::I16, 16), (Sample::I24, 24), (Sample::I32, 24), (Sample::I32, 32), (Sample::F32, 32)]
            {
                let format = Format { rate, channels, sample };
                let wave = extensible(format, valid);
                let p = &wave as *const _ as *const WAVEFORMATEX;
                if probe.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, p, None).is_err() {
                    continue;
                }
                let mut hns = min.max(30_000);
                for _ in 0..2 {
                    let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
                    match client.Initialize(
                        AUDCLNT_SHAREMODE_EXCLUSIVE,
                        AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                        hns,
                        hns,
                        p,
                        None,
                    ) {
                        Ok(()) => {
                            let frames = client.GetBufferSize()? as usize;
                            return Stream::finish(client, format, frames);
                        }
                        Err(e) if e.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {
                            let frames = client.GetBufferSize()?;
                            hns = (f64::from(frames) * 1e7 / f64::from(rate)).round() as i64;
                        }
                        Err(_) => break,
                    }
                }
            }
        }
    }
    Err(err("exclusive mode is not available"))
}

fn capture(s: &Shared, id: &str, mode: MicMode) -> Result<()> {
    unsafe {
        let dev = open_device(id)?;
        let mut shared = if mode == MicMode::Exclusive { None } else { open_shared(&dev).ok() };
        let slow = shared.as_ref().is_none_or(|x| x.period as f64 / f64::from(x.format.rate) > 0.004);
        let mut opened = None;
        if mode != MicMode::Shared && slow {
            shared = None; // the device must be free
            opened = open_exclusive(&dev).ok();
        }
        let exclusive = opened.is_some();
        s.exclusive_now.store(exclusive, Relaxed);
        let st = match opened.or(shared) {
            Some(x) => x,
            None => open_shared(&dev)?,
        };
        let reader: IAudioCaptureClient = st.client.GetService()?;
        let f = st.format;
        s.in_period_us.store((st.period as f64 / f64::from(f.rate) * 1e6) as u32, Relaxed);
        st.client.Start()?;
        let mut heard = Instant::now();
        let mut announced = false;
        while !s.stop.load(Acquire) {
            let woke = st.event.wait(100);
            if exclusive && !woke && heard.elapsed() < Duration::from_secs(2) {
                continue;
            }
            loop {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                reader.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                if frames == 0 {
                    break;
                }
                heard = Instant::now();
                if !announced {
                    announced = true;
                    s.generation.fetch_add(1, Release);
                    s.in_rate.store(f.rate, Release);
                    s.errors.lock().unwrap()[0] = None;
                }
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let mut peak = 0.0f32;
                for i in 0..frames as usize {
                    let mut x = 0.0;
                    if !silent {
                        for c in 0..f.channels {
                            x += f.sample.get(data.add((i * f.channels + c) * f.sample.bytes()));
                        }
                        x /= f.channels as f32;
                    }
                    peak = peak.max(x.abs());
                    s.ring.push(x);
                }
                reader.ReleaseBuffer(frames)?;
                if peak > f32::from_bits(s.peak.load(Relaxed)) {
                    s.peak.store(peak.to_bits(), Relaxed);
                }
                if exclusive {
                    break; // one buffer per event; some drivers return the same one again
                }
            }
            if heard.elapsed() > Duration::from_secs(2) {
                return Err(err("the microphone sends no sound data"));
            }
        }
        let _ = st.client.Stop();
        Ok(())
    }
}

fn render(s: &Shared, id: &str) -> Result<()> {
    unsafe {
        let st = open_shared(&open_device(id)?)?;
        let f = st.format;
        if f.sample != Sample::F32 {
            return Err(err("unexpected output format"));
        }
        let writer: IAudioRenderClient = st.client.GetService()?;
        let rate = f64::from(f.rate);
        let period_s = st.period as f64 / rate;
        // One period waiting is enough when the thread wakes on time. Late wake-ups raise it to two.
        let mut queue = st.period.min(st.buffer);
        writer.GetBuffer(queue as u32)?;
        writer.ReleaseBuffer(queue as u32, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        st.client.Start()?;
        s.out_rate.store(f.rate, Release);
        s.errors.lock().unwrap()[1] = None;

        let mut reader: Option<Reader> = None;
        let mut generation = 0;
        let mut mono = vec![0.0f32; st.buffer];
        let mut gain = 0.0f32;
        let (mut last, mut late, mut lost) = (Instant::now(), 0u32, 0u32);
        while !s.stop.load(Acquire) {
            if !st.event.wait(100) {
                if last.elapsed() > Duration::from_secs(2) {
                    return Err(err("the output stopped"));
                }
                st.client.GetCurrentPadding()?; // reports a removed device
                continue;
            }
            let gap = last.elapsed().as_secs_f64();
            last = Instant::now();
            let blocks = s.blocks.fetch_add(1, Relaxed);
            let waiting = st.client.GetCurrentPadding()? as usize;
            if blocks > 50 && waiting == 0 && gap > 1.7 * period_s {
                late += 1;
                if late >= 3 {
                    queue = (2 * st.period).min(st.buffer);
                }
            }
            let n = queue.saturating_sub(waiting);
            if n == 0 {
                continue;
            }

            let in_rate = s.in_rate.load(Acquire);
            let g = s.generation.load(Acquire);
            if in_rate == 0 {
                reader = None;
            } else if reader.is_none() || g != generation {
                lost += reader.as_ref().map_or(0, |r| r.dropouts);
                reader = Some(Reader::new(in_rate, f.rate));
                generation = g;
            }
            let mono = &mut mono[..n];
            match reader.as_mut() {
                Some(r) => {
                    r.read(&s.ring, mono);
                    let us = (r.waiting_s() + queue as f64 / rate + period_s) * 1e6;
                    s.pc_delay_us.store(us as u32 + s.in_period_us.load(Relaxed), Relaxed);
                    s.dropouts.store(lost + late + r.dropouts, Relaxed);
                }
                None => mono.fill(0.0),
            }

            // During a delay test the microphone is recorded, not played: no echo loop.
            let mut testing = false;
            if let Ok(mut slot) = s.test.try_lock() {
                if let Some(t) = slot.as_mut().filter(|t| !t.done()) {
                    testing = true;
                    for x in mono.iter_mut() {
                        let i = t.heard.len();
                        if i < t.play.len() {
                            t.heard.push(*x);
                            *x = t.play[i];
                        } else {
                            *x = 0.0;
                        }
                    }
                    gain = 0.0;
                }
            }

            let want = if s.muted.load(Relaxed) { 0.0 } else { f32::from_bits(s.gain.load(Relaxed)) };
            let p = writer.GetBuffer(n as u32)? as *mut f32;
            for (i, x) in mono.iter().enumerate() {
                let y = if testing {
                    *x
                } else {
                    gain += (want - gain) * 0.005;
                    soft_limit(x * gain)
                };
                for c in 0..f.channels {
                    *p.add(i * f.channels + c) = if c < 2 { y } else { 0.0 };
                }
            }
            writer.ReleaseBuffer(n as u32, 0)?;
        }
        let _ = st.client.Stop();
        Ok(())
    }
}
