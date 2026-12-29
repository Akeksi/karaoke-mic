#![windows_subsystem = "windows"]
//! The window: choose microphone and output, start, set the volume, measure the delay.

use karaoke_mic::audio::{com_init, devices, Device, Engine, MicMode};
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
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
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

const VOL_MIN: i32 = -40; // the lowest position is silence
const VOL_MAX: i32 = 20;

#[derive(Default)]
struct App {
    mics: Vec<Device>,
    outs: Vec<Device>,
    engine: Option<Engine>,
    muted: bool,
    test_until: Option<Instant>,
    measured: String,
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

/// Lines: microphone id, output id, volume in dB, exclusive (0/1).
fn load_settings() -> Vec<String> {
    settings_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| s.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

fn save_settings(h: HWND) {
    let (Some(path), Some((mic, out))) = (settings_path(), APP.with_borrow(|a| selected(h, a))) else { return };
    let text = format!("{mic}\n{out}\n{}\n{}\n", volume_db(h), u8::from(exclusive(h)));
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, text);
}

fn selected(h: HWND, a: &App) -> Option<(String, String)> {
    let pick = |id, list: &[Device]| list.get(send(h, id, CB_GETCURSEL, 0, 0) as usize).map(|d| d.id.clone());
    Some((pick(MIC, &a.mics)?, pick(OUT, &a.outs)?))
}

fn volume_db(h: HWND) -> i32 {
    send(h, VOLUME, WM_USER, 0, 0) as i32 // TBM_GETPOS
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

fn refresh(h: HWND, want: Option<(String, String)>) {
    let want = want.or_else(|| APP.with_borrow(|a| selected(h, a))).unwrap_or_default();
    let (mics, outs) = (devices(true).unwrap_or_default(), devices(false).unwrap_or_default());
    fill(h, MIC, &mics, &want.0);
    fill(h, OUT, &outs, &want.1);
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
        a.engine.take()
    });
    if old.is_none() {
        let mode = if exclusive(h) { MicMode::Fastest } else { MicMode::Shared };
        let g = gain(h);
        APP.with_borrow_mut(|a| {
            if let Some((mic, out)) = selected(h, a) {
                a.engine = Some(Engine::start(mic, out, mode, g, a.muted));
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
        m if m < 80.0 => "Clearly late. Try the TV and soundbar settings below.",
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
                            "Measured from soundbar to microphone and back out: {ms:.0} ms. {}\n\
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
                        "{}  PC delay about {:.0} ms. Microphone {:.1} ms blocks{}. Dropouts: {}.",
                        if a.muted { "MUTED." } else { "Microphone is live." },
                        s.pc_delay_ms,
                        s.mic_period_ms,
                        if s.exclusive { " (exclusive)" } else { "" },
                        s.dropouts
                    );
                    if a.measured.is_empty() {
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
        for id in [MIC, OUT, REFRESH, EXCLUSIVE] {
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
    add(w!("BUTTON"), w!("Fastest microphone mode (may block it in other programs)"),
        tab | BS_AUTOCHECKBOX as u32, EXCLUSIVE, [110, 86, 394, 24]);
    add(w!("STATIC"), w!("Volume"), 0, 0, [16, 126, 90, 22]);
    add(w!("msctls_trackbar32"), w!("Volume"), tab | TBS_NOTICKS, VOLUME, [104, 120, 340, 30]);
    add(w!("STATIC"), w!(""), SS_RIGHT_STYLE, VOLUME_TEXT, [448, 126, 56, 22]);
    add(w!("STATIC"), w!("Level"), 0, 0, [16, 162, 90, 22]);
    add(w!("msctls_progress32"), w!(""), PBS_SMOOTH, METER, [110, 164, 394, 14]);
    add(w!("BUTTON"), w!("Start"), tab | BS_DEFPUSHBUTTON as u32, START, [16, 198, 130, 36]);
    add(w!("BUTTON"), w!("Mute"), tab, MUTE, [156, 198, 100, 36]);
    add(w!("BUTTON"), w!("Measure delay"), tab, MEASURE, [266, 198, 130, 36]);
    add(w!("BUTTON"), w!("Refresh"), tab, REFRESH, [406, 198, 98, 36]);
    add(w!("STATIC"), w!(""), 0, STATUS, [16, 250, 488, 110]);

    let saved = load_settings();
    let get = |i: usize| saved.get(i).cloned().unwrap_or_default();
    send(h, VOLUME, WM_USER + 6, 1, ((VOL_MAX << 16) | (VOL_MIN & 0xFFFF)) as isize); // TBM_SETRANGE
    let db = get(2).parse().unwrap_or(-12).clamp(VOL_MIN, 0); // never start louder than 0 dB
    send(h, VOLUME, WM_USER + 5, 1, db as isize); // TBM_SETPOS
    send(h, EXCLUSIVE, BM_SETCHECK, usize::from(get(3) != "0"), 0);
    refresh(h, Some((get(0), get(1))));
    SetTimer(Some(h), 1, 100, None);
    update(h);
}

const SS_RIGHT_STYLE: u32 = 2;

extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => build(h),
            WM_TIMER => update(h),
            WM_HSCROLL => {
                let g = gain(h);
                APP.with_borrow(|a| {
                    if let Some(e) = &a.engine {
                        e.shared.gain.store(g.to_bits(), Relaxed);
                    }
                });
                update(h);
            }
            WM_COMMAND if (wp.0 >> 16) as u32 == BN_CLICKED => match (wp.0 & 0xFFFF) as i32 {
                START => start_stop(h),
                MUTE => toggle_mute(h),
                REFRESH => {
                    refresh(h, None);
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
        let mut r = RECT { left: 0, top: 0, right: 520 * dpi as i32 / 96, bottom: 372 * dpi as i32 / 96 };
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
