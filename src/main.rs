#![windows_subsystem = "windows"]
//! The window: choose microphone and output, start, set the volume, measure the delay.

use karaoke_mic::audio::{com_init, devices, output_volume, set_output_volume, Device, Engine, MicMode};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

const MIC: i32 = 101;
const OUT: i32 = 102;
const REFRESH: i32 = 103;
const START: i32 = 104;
const MUTE: i32 = 105;
const VOLUME: i32 = 106;
const MEASURE: i32 = 107;
const METER: i32 = 108;
const STATUS: i32 = 109;
const EXCLUSIVE: i32 = 110;
const VOLUME_TEXT: i32 = 111;
const MUSIC: i32 = 112;
const TOTAL: i32 = 113;
const TOTAL_TEXT: i32 = 114;
const BASS: i32 = 115;
const BASS_TEXT: i32 = 116;
const TREBLE: i32 = 117;
const TREBLE_TEXT: i32 = 118;

const VOL_MIN: i32 = -40; // the lowest position is silence
const VOL_MAX: i32 = 20;
const TONE_MIN: i32 = -12;
const BASS_MAX: i32 = 18;
const TREBLE_MAX: i32 = 12;
// Small speakers are thin and sharp, so this is a better start than none at all.
const BASS_START: i32 = 6;
const TREBLE_START: i32 = -4;

#[derive(Default)]
struct App {
    mics: Vec<Device>,
    outs: Vec<Device>,
    engine: Option<Engine>,
    muted: bool,
    test_until: Option<Instant>,
    measured: String,
    hint: String,
    ticks: u32,
}

thread_local!(static APP: RefCell<App> = RefCell::default());

fn item(h: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(Some(h), id).unwrap_or_default() }
}

fn send(h: HWND, id: i32, msg: u32, w: usize, l: isize) -> isize {
    unsafe { SendMessageW(item(h, id), msg, Some(WPARAM(w)), Some(LPARAM(l))).0 }
}

/// Sets a control's text only when it differs, so it does not flicker.
fn set_text(h: HWND, id: i32, text: &str) {
    let mut old = [0u16; 1024];
    unsafe {
        let n = GetWindowTextW(item(h, id), &mut old) as usize;
        if String::from_utf16_lossy(&old[..n]) != text {
            let _ = SetWindowTextW(item(h, id), &HSTRING::from(text));
        }
    }
}

fn enable(h: HWND, id: i32, on: bool) {
    unsafe {
        let _ = EnableWindow(item(h, id), on);
    }
}

fn settings_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("karaoke-mic").join("settings.txt"))
}

/// Lines: microphone id, output id, volume in dB, exclusive (0/1), music source id or empty,
/// bass and treble in dB.
fn load_settings() -> Vec<String> {
    settings_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| s.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

fn save_settings(h: HWND) {
    let (Some(path), Some((mic, out))) = (settings_path(), APP.with_borrow(|a| selected(h, a))) else { return };
    let music = APP.with_borrow(|a| music_source(h, a)).map(|d| d.id).unwrap_or_default();
    let text = format!("{mic}\n{out}\n{}\n{}\n{music}\n{}\n{}\n", volume_db(h), u8::from(exclusive(h)), slider(h, BASS), slider(h, TREBLE));
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, text);
}

fn selected(h: HWND, a: &App) -> Option<(String, String)> {
    let pick = |id, list: &[Device]| list.get(send(h, id, CB_GETCURSEL, 0, 0) as usize).map(|d| d.id.clone());
    Some((pick(MIC, &a.mics)?, pick(OUT, &a.outs)?))
}

/// The output to pick music up from, or None in the normal mode, which is the first choice.
fn music_source(h: HWND, a: &App) -> Option<Device> {
    let i = send(h, MUSIC, CB_GETCURSEL, 0, 0);
    a.outs.get(usize::try_from(i - 1).ok()?).cloned()
}

fn slider(h: HWND, id: i32) -> i32 {
    send(h, id, WM_USER, 0, 0) as i32 // TBM_GETPOS
}

fn volume_db(h: HWND) -> i32 {
    slider(h, VOLUME)
}

/// Passes the sliders on to the running sound.
fn apply(h: HWND, e: &Engine) {
    e.shared.gain.store(gain(h).to_bits(), Relaxed);
    e.shared.bass.store(slider(h, BASS), Relaxed);
    e.shared.treble.store(slider(h, TREBLE), Relaxed);
}

fn chosen_output(h: HWND) -> Option<String> {
    APP.with_borrow(|a| Some(a.outs.get(send(h, OUT, CB_GETCURSEL, 0, 0) as usize)?.id.clone()))
}

/// Shows the volume Windows has for the chosen output. It can also be changed elsewhere.
fn show_total(h: HWND) {
    let slider = item(h, TOTAL);
    if unsafe { GetCapture() } == slider {
        return; // do not fight the mouse
    }
    let volume = chosen_output(h).and_then(|id| output_volume(&id).ok());
    enable(h, TOTAL, volume.is_some());
    let percent = volume.map(|v| (v * 100.0).round() as i32);
    if let Some(p) = percent {
        send(h, TOTAL, WM_USER + 5, 1, p as isize); // TBM_SETPOS
    }
    set_text(h, TOTAL_TEXT, &percent.map_or("-".into(), |p| format!("{p} %")));
}

fn set_total(h: HWND) {
    let percent = slider(h, TOTAL);
    if let Some(id) = chosen_output(h) {
        let _ = set_output_volume(&id, percent as f32 / 100.0);
    }
    set_text(h, TOTAL_TEXT, &format!("{percent} %"));
}

fn gain(h: HWND) -> f32 {
    let db = volume_db(h);
    if db <= VOL_MIN {
        0.0
    } else {
        10f32.powf(db as f32 / 20.0)
    }
}

fn exclusive(h: HWND) -> bool {
    send(h, EXCLUSIVE, BM_GETCHECK, 0, 0) == 1
}

fn fill(h: HWND, id: i32, list: &[Device], want: &str) {
    send(h, id, CB_RESETCONTENT, 0, 0);
    for d in list {
        let text = HSTRING::from(if d.is_default { format!("{}  (Windows default)", d.name) } else { d.name.clone() });
        send(h, id, CB_ADDSTRING, 0, text.as_ptr() as isize);
    }
    let i = list.iter().position(|d| d.id == want).unwrap_or(0);
    send(h, id, CB_SETCURSEL, i, 0);
}

fn fill_music(h: HWND, outs: &[Device], want: &str) {
    send(h, MUSIC, CB_RESETCONTENT, 0, 0);
    send(h, MUSIC, CB_ADDSTRING, 0, w!("The same output (normal mode)").as_ptr() as isize);
    for d in outs {
        let text = HSTRING::from(format!("Fast mode, from {}", d.name));
        send(h, MUSIC, CB_ADDSTRING, 0, text.as_ptr() as isize);
    }
    let i = outs.iter().position(|d| d.id == want).map_or(0, |i| i + 1);
    send(h, MUSIC, CB_SETCURSEL, i, 0);
}

fn refresh(h: HWND, want: Option<(String, String)>, music: Option<String>) {
    let music = music.or_else(|| APP.with_borrow(|a| music_source(h, a)).map(|d| d.id)).unwrap_or_default();
    let want = want.or_else(|| APP.with_borrow(|a| selected(h, a))).unwrap_or_default();
    let (mics, outs) = (devices(true).unwrap_or_default(), devices(false).unwrap_or_default());
    fill(h, MIC, &mics, &want.0);
    fill(h, OUT, &outs, &want.1);
    fill_music(h, &outs, &music);
    APP.with_borrow_mut(|a| {
        a.mics = mics;
        a.outs = outs;
    });
}

fn start_stop(h: HWND) {
    save_settings(h);
    // Dropped outside the borrow: stopping waits for the audio threads.
    let old = APP.with_borrow_mut(|a| {
        a.test_until = None;
        a.measured.clear();
        a.hint.clear();
        a.engine.take()
    });
    if old.is_none() {
        let mode = if exclusive(h) { MicMode::Fastest } else { MicMode::Shared };
        let g = gain(h);
        APP.with_borrow_mut(|a| {
            if let Some((mic, out)) = selected(h, a) {
                let music = music_source(h, a);
                if music.as_ref().is_some_and(|m| m.id == out) {
                    a.hint = "In fast mode, music must come from a different output than the one you listen to.".into();
                    return;
                }
                // Devices may have changed places since the list was made, so ask Windows again.
                if let Some(m) = &music {
                    let now = devices(false).unwrap_or_default();
                    if !now.iter().any(|d| d.is_default && d.id == m.id) {
                        a.hint = format!("To hear music, set Windows' sound output to {}.", m.name);
                    }
                }
                let e = Engine::start(mic, out, music.map(|m| m.id), mode, g, a.muted);
                apply(h, &e);
                a.engine = Some(e);
            }
        });
    }
    drop(old);
    update(h);
}

fn toggle_mute(h: HWND) {
    APP.with_borrow_mut(|a| {
        a.muted = !a.muted;
        if let Some(e) = &a.engine {
            e.shared.muted.store(a.muted, Relaxed);
        }
    });
    update(h);
}

fn verdict(ms: f64) -> &'static str {
    match ms {
        m if m < 30.0 => "Very good for karaoke.",
        m if m < 50.0 => "Usable, a slight echo.",
        m if m < 80.0 => "Clearly late. Try the TV and soundbar settings in the guide.",
        _ => "Too late to sing comfortably. The TV or soundbar needs changing, see the guide.",
    }
}

fn update(h: HWND) {
    APP.with_borrow_mut(|a| {
        let on = a.engine.is_some();
        let mut running = false;
        let text = match &a.engine {
            None if a.mics.is_empty() => "No microphone found. Plug one in and press Refresh.".to_string(),
            None if a.outs.is_empty() => "No sound output found. Turn the TV on and press Refresh.".to_string(),
            None if !a.hint.is_empty() => a.hint.clone(),
            None => "Choose the microphone and the TV, then press Start.\n\
                     Start with a low volume and keep the microphone away from the soundbar."
                .to_string(),
            Some(e) => {
                let s = e.status();
                running = s.running && s.error.is_none();
                let peak = e.take_peak().max(1e-6);
                send(h, METER, PBM_SETPOS, ((20.0 * peak.log10() + 60.0) / 60.0 * 100.0).max(0.0) as usize, 0);
                if let Some(t) = e.finished_test() {
                    a.test_until = None;
                    a.measured = match t.result() {
                        Some(ms) => format!(
                            "Total delay of your voice: {ms:.0} ms. {}\n\
                             The PC's part is about {:.0} ms, the TV and soundbar about {:.0} ms.",
                            verdict(ms),
                            s.pc_delay_ms.min(ms),
                            (ms - s.pc_delay_ms).max(0.0)
                        ),
                        None => "The test sound was not heard clearly. Turn the soundbar up, hold the microphone \
                                 near it, stay quiet and measure again."
                            .into(),
                    };
                } else if a.test_until.is_some_and(|t| Instant::now() > t) {
                    e.cancel_test();
                    a.test_until = None;
                    a.measured = "The measurement was interrupted. Try again.".into();
                }
                if let Some(err) = s.error {
                    err
                } else if !s.running {
                    "Opening the devices...".into()
                } else if a.test_until.is_some() {
                    "Measuring: seven chirps. Hold the microphone near the soundbar and stay quiet...".into()
                } else {
                    let first = format!(
                        "{}  PC delay about {:.0} ms. Blocks: microphone {:.1} ms{}, output {:.1} ms{}. Dropouts: {}.",
                        if a.muted { "MUTED." } else { "Microphone is live." },
                        s.pc_delay_ms,
                        s.mic_period_ms,
                        if s.exclusive { " (exclusive)" } else { "" },
                        s.out_period_ms,
                        if s.out_exclusive { " (exclusive)" } else { "" },
                        s.dropouts
                    );
                    if a.measured.is_empty() && !a.hint.is_empty() {
                        format!("{first}\n{}", a.hint)
                    } else if a.measured.is_empty() {
                        first + "\nMeasure delay shows the real total, with the TV and soundbar."
                    } else {
                        format!("{first}\n{}", a.measured)
                    }
                }
            }
        };
        if !on {
            send(h, METER, PBM_SETPOS, 0, 0);
        }
        set_text(h, STATUS, &text);
        set_text(h, START, if on { "Stop" } else { "Start" });
        set_text(h, MUTE, if a.muted { "Unmute" } else { "Mute" });
        let db = volume_db(h);
        set_text(h, VOLUME_TEXT, &if db <= VOL_MIN { "off".into() } else { format!("{db:+} dB") });
        for (id, text) in [(BASS, BASS_TEXT), (TREBLE, TREBLE_TEXT)] {
            set_text(h, text, &format!("{:+} dB", slider(h, id)));
        }
        for id in [MIC, OUT, MUSIC, REFRESH, EXCLUSIVE] {
            enable(h, id, !on);
        }
        enable(h, START, on || (!a.mics.is_empty() && !a.outs.is_empty()));
        enable(h, MEASURE, running && a.test_until.is_none());
    });
}

unsafe fn build(h: HWND) {
    let dpi = GetDpiForSystem() as i32;
    let px = |v: i32| v * dpi / 96;
    let font = CreateFontW(
        -px(15), 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY, 0, w!("Segoe UI"),
    );
    let add = |class: PCWSTR, text: PCWSTR, style: u32, id: i32, r: [i32; 4]| {
        let c = CreateWindowExW(
            WINDOW_EX_STYLE(0), class, text, WINDOW_STYLE(style) | WS_CHILD | WS_VISIBLE,
            px(r[0]), px(r[1]), px(r[2]), px(r[3]), Some(h), Some(HMENU(id as isize as *mut _)), None, None,
        )
        .unwrap_or_default();
        SendMessageW(c, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
    };
    let tab = WS_TABSTOP.0;
    let list = tab | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32;
    add(w!("STATIC"), w!("Microphone"), 0, 0, [16, 20, 90, 22]);
    add(w!("COMBOBOX"), w!(""), list, MIC, [110, 16, 394, 300]);
    add(w!("STATIC"), w!("TV / speakers"), 0, 0, [16, 56, 90, 22]);
    add(w!("COMBOBOX"), w!(""), list, OUT, [110, 52, 394, 300]);
    add(w!("STATIC"), w!("Music from"), 0, 0, [16, 92, 90, 22]);
    add(w!("COMBOBOX"), w!(""), list, MUSIC, [110, 88, 394, 300]);
    add(w!("BUTTON"), w!("Fastest microphone mode (may reserve the microphone)"),
        tab | BS_AUTOCHECKBOX as u32, EXCLUSIVE, [110, 122, 394, 24]);
    add(w!("STATIC"), w!("Mic volume"), 0, 0, [16, 162, 90, 22]);
    add(w!("msctls_trackbar32"), w!("Mic volume"), tab | TBS_NOTICKS, VOLUME, [104, 156, 340, 30]);
    add(w!("STATIC"), w!(""), SS_RIGHT_STYLE, VOLUME_TEXT, [448, 162, 56, 22]);
    add(w!("STATIC"), w!("Total volume"), 0, 0, [16, 198, 90, 22]);
    add(w!("msctls_trackbar32"), w!("Total volume"), tab | TBS_NOTICKS, TOTAL, [104, 192, 340, 30]);
    add(w!("STATIC"), w!(""), SS_RIGHT_STYLE, TOTAL_TEXT, [448, 198, 56, 22]);
    add(w!("STATIC"), w!("Bass"), 0, 0, [16, 234, 40, 22]);
    add(w!("msctls_trackbar32"), w!("Bass"), tab | TBS_NOTICKS, BASS, [104, 228, 100, 30]);
    add(w!("STATIC"), w!(""), SS_RIGHT_STYLE, BASS_TEXT, [204, 234, 50, 22]);
    add(w!("STATIC"), w!("Treble"), 0, 0, [284, 234, 50, 22]);
    add(w!("msctls_trackbar32"), w!("Treble"), tab | TBS_NOTICKS, TREBLE, [344, 228, 100, 30]);
    add(w!("STATIC"), w!(""), SS_RIGHT_STYLE, TREBLE_TEXT, [448, 234, 56, 22]);
    add(w!("STATIC"), w!("Mic level"), 0, 0, [16, 270, 90, 22]);
    add(w!("msctls_progress32"), w!(""), PBS_SMOOTH, METER, [110, 272, 394, 14]);
    add(w!("BUTTON"), w!("Start"), tab | BS_DEFPUSHBUTTON as u32, START, [16, 306, 130, 36]);
    add(w!("BUTTON"), w!("Mute"), tab, MUTE, [156, 306, 100, 36]);
    add(w!("BUTTON"), w!("Measure delay"), tab, MEASURE, [266, 306, 130, 36]);
    add(w!("BUTTON"), w!("Refresh"), tab, REFRESH, [406, 306, 98, 36]);
    add(w!("STATIC"), w!(""), 0, STATUS, [16, 358, 488, 110]);

    let saved = load_settings();
    let get = |i: usize| saved.get(i).cloned().unwrap_or_default();
    send(h, VOLUME, WM_USER + 6, 1, ((VOL_MAX << 16) | (VOL_MIN & 0xFFFF)) as isize); // TBM_SETRANGE
    let db = get(2).parse().unwrap_or(-12).clamp(VOL_MIN, 0); // never start louder than 0 dB
    send(h, VOLUME, WM_USER + 5, 1, db as isize); // TBM_SETPOS
    send(h, EXCLUSIVE, BM_SETCHECK, usize::from(get(3) != "0"), 0);
    refresh(h, Some((get(0), get(1))), Some(get(4)));
    for (id, line, start, max) in [(BASS, 5, BASS_START, BASS_MAX), (TREBLE, 6, TREBLE_START, TREBLE_MAX)] {
        send(h, id, WM_USER + 6, 1, ((max << 16) | (TONE_MIN & 0xFFFF)) as isize); // TBM_SETRANGE
        send(h, id, WM_USER + 21, 0, 2); // TBM_SETPAGESIZE
        let db: i32 = get(line).parse().unwrap_or(start);
        send(h, id, WM_USER + 5, 1, db.clamp(TONE_MIN, max) as isize);
    }
    send(h, TOTAL, WM_USER + 6, 1, 100 << 16); // TBM_SETRANGE
    send(h, TOTAL, WM_USER + 21, 0, 5); // TBM_SETPAGESIZE: a click beside the knob is a small step
    show_total(h);
    SetTimer(Some(h), 1, 100, None);
    update(h);
}

const SS_RIGHT_STYLE: u32 = 2;

extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => build(h),
            WM_TIMER => {
                update(h);
                let ticks = APP.with_borrow_mut(|a| {
                    a.ticks = a.ticks.wrapping_add(1);
                    a.ticks
                });
                if ticks % 5 == 0 {
                    show_total(h);
                }
            }
            WM_HSCROLL if lp.0 == item(h, TOTAL).0 as isize => set_total(h),
            WM_HSCROLL => {
                APP.with_borrow(|a| {
                    if let Some(e) = &a.engine {
                        apply(h, e);
                    }
                });
                update(h);
            }
            WM_COMMAND if (wp.0 >> 16) as u32 == BN_CLICKED => match (wp.0 & 0xFFFF) as i32 {
                START => start_stop(h),
                MUTE => toggle_mute(h),
                REFRESH => {
                    refresh(h, None, None);
                    update(h);
                }
                MEASURE => {
                    APP.with_borrow_mut(|a| {
                        if a.engine.as_ref().is_some_and(|e| e.start_test()) {
                            a.test_until = Some(Instant::now() + Duration::from_secs(10));
                        }
                    });
                    update(h);
                }
                _ => {}
            },
            WM_CTLCOLORSTATIC => return LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize),
            WM_DESTROY => {
                save_settings(h);
                let engine = APP.with_borrow_mut(|a| a.engine.take());
                drop(engine);
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
        LRESULT(0)
    }
}

fn main() -> windows::core::Result<()> {
    com_init();
    unsafe {
        // Keep full speed when the karaoke video covers this window.
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const _,
            size_of_val(&state) as u32,
        );
        let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);

        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES | ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES,
        })
        .ok()?;
        let instance = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: w!("KaraokeMic"),
            ..Default::default()
        });
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let dpi = GetDpiForSystem();
        let mut r = RECT { left: 0, top: 0, right: 520 * dpi as i32 / 96, bottom: 480 * dpi as i32 / 96 };
        AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), dpi)?;
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("KaraokeMic"), w!("Karaoke Mic"), style, CW_USEDEFAULT, CW_USEDEFAULT,
            r.right - r.left, r.bottom - r.top, None, None, Some(instance), None,
        )?;
        let _ = ShowWindow(h, SW_SHOWNORMAL);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            if !IsDialogMessageW(h, &m).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }
    Ok(())
}
