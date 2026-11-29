//! Reproduces "a slow neighbouring keyboard hook breaks Glyphkey" with injected test keys only.
//! The test traffic never reaches the foreground app, but while the slow hook is busy with it,
//! real keys typed at the same moment wait behind it too (up to about a second).
//!
//!   cargo build --release && cargo run --release --example hookbench -- <glyphkey.exe> [delay_ms] [slow_on_top] [taps] [gap_ms]
//!
//! What it does:
//! 1. Installs an *observer* hook first, so it sits at the bottom of the hook chain. It records
//!    every test key and every Glyphkey output that reaches it, and swallows them, so nothing
//!    reaches the foreground app.
//! 2. Starts the given glyphkey.exe with APPDATA pointed at a temp folder holding a test config
//!    (F13 → types "—", F14 → remapped to F15). The real config and any installed copy are not
//!    touched, but an already running Glyphkey must be stopped first (single-instance mutex).
//! 3. Starts a second copy of itself as the *slow hook*: a WH_KEYBOARD_LL hook that sleeps
//!    `delay_ms` on every injected key (hardware keys are not delayed). With `slow_on_top=1` it
//!    starts after Glyphkey and re-hooks every 2 s, so it stays above Glyphkey in the chain (an
//!    overlay that keeps re-hooking); with 0 it hooks once before Glyphkey, so it sits below it,
//!    which is where Glyphkey's per-minute re-hook puts any older hook anyway.
//! 4. Phase A (slow hook running), then phase B (slow hook killed): taps F13 followed at once by
//!    Shift+F16, and F14 (remap), tagged so they're recognisable, and reports per tap:
//!      .  Glyphkey swallowed F13 and typed "—"     L  F13 leaked through instead (hook bypassed)
//!      M  neither arrived (lost)
//!    plus how often Shift+F16 overtook the "—" or arrived without its Shift, and remapped F15
//!    presses never released.
//!    Outcomes are matched to taps by order, so a lost key shifts the ones after it.

use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Glyphkey's tag on the events it injects (src/main.rs).
const MARKER: usize = 0x4B46_5821;
/// Our tag on the test keys we inject.
const TEST: usize = 0x7E57_0001;

static DELAY_MS: AtomicU32 = AtomicU32::new(0);
static STARTED: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Clone, Copy, Debug)]
struct Ev {
    t: Duration,
    vk: u32,
    scan: u32,
    tag: usize,
    down: bool,
}

static EVENTS: Mutex<Vec<Ev>> = Mutex::new(Vec::new());

fn now() -> Duration {
    STARTED.lock().unwrap().get_or_insert_with(Instant::now).elapsed()
}

unsafe extern "system" fn observer(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let tag = k.dwExtraInfo;
        if tag == TEST || tag == MARKER {
            let down = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            EVENTS.lock().unwrap().push(Ev { t: now(), vk: k.vkCode, scan: k.scanCode, tag, down });
            return 1; // never let test traffic reach the foreground app
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn slow(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        if k.flags & LLKHF_INJECTED != 0 {
            std::thread::sleep(Duration::from_millis(DELAY_MS.load(Relaxed) as u64));
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

fn hook(proc_: HOOKPROC) -> HHOOK {
    unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, proc_, GetModuleHandleW(null()), 0) }
}

fn pump_until(deadline: Instant, mut on_timer: impl FnMut()) {
    unsafe {
        let timer = SetTimer(null_mut(), 0, 50, None);
        let mut msg: MSG = std::mem::zeroed();
        while Instant::now() < deadline && GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.message == WM_TIMER {
                on_timer();
            }
            DispatchMessageW(&msg);
        }
        KillTimer(null_mut(), timer);
    }
}

/// `hookbench --slow <delay_ms> <reinstall_ms>`: the deliberately slow neighbour.
fn run_slow(delay: u32, reinstall_ms: u64) {
    DELAY_MS.store(delay, Relaxed);
    let mut h = hook(Some(slow));
    let mut last = Instant::now();
    pump_until(Instant::now() + Duration::from_secs(300), || {
        if reinstall_ms > 0 && last.elapsed() >= Duration::from_millis(reinstall_ms) {
            let new = hook(Some(slow));
            unsafe { UnhookWindowsHookEx(h) };
            h = new;
            last = Instant::now();
        }
    });
}

fn key(vk: u16, up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: TEST,
            },
        },
    }
}

fn send(inputs: &[INPUT]) {
    unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
}

struct Tap {
    sent: Duration,
}

static STOP: AtomicBool = AtomicBool::new(false);

const EM_DASH: u32 = 0x2014;

/// Matches what reached the observer to the taps, in order: the n-th outcome (a "—" from
/// Glyphkey, or the raw F13 leaking through) belongs to the n-th F13 tap, and likewise the n-th
/// F16. Taps `range` of all taps are reported (one phase).
fn report(name: &str, taps: &[Tap], range: std::ops::Range<usize>, events: &[Ev]) {
    let outcomes: Vec<&Ev> = events
        .iter()
        .filter(|e| e.down && ((e.tag == MARKER && e.vk == VK_PACKET as u32 && e.scan == EM_DASH) || (e.tag == TEST && e.vk == VK_F13 as u32)))
        .collect();
    // F16 may come straight from us (TEST) or be re-sent by Glyphkey to keep it in order (MARKER).
    let f16: Vec<&Ev> = events.iter().filter(|e| e.down && e.vk == VK_F16 as u32).collect();
    // Was Shift down when each F16 arrived? (The last Shift event before it, from either source.)
    let shift_held = |f: &Ev| {
        events.iter().filter(|e| e.vk == VK_LSHIFT as u32 && e.t <= f.t).last().is_some_and(|e| e.down)
    };
    let mut line = String::new();
    let (mut ok, mut leak, mut miss, mut overtaken, mut no_shift) = (0, 0, 0, 0, 0);
    let mut latencies = Vec::new();
    for i in range.clone() {
        if f16.get(i).is_some_and(|f| !shift_held(f)) {
            no_shift += 1;
        }
        match outcomes.get(i) {
            Some(o) if o.tag == MARKER => {
                ok += 1;
                line.push('.');
                latencies.push((o.t - taps[i].sent).as_millis() as u64);
                if f16.get(i).is_some_and(|f| f.t < o.t) {
                    overtaken += 1;
                }
            }
            Some(_) => { leak += 1; line.push('L'); }
            None => { miss += 1; line.push('M'); }
        }
    }
    latencies.sort();
    let med = latencies.get(latencies.len() / 2).copied().unwrap_or(0);
    let max = latencies.last().copied().unwrap_or(0);
    println!("{name}: {line}");
    println!(
        "  {} taps: typed \"—\" {ok}, raw F13 leaked {leak}, nothing {miss}; Shift+F16 overtook \"—\" {overtaken}x, lost its Shift {no_shift}x; \"—\" arrived after median {med} ms, max {max} ms",
        range.len()
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--slow") {
        run_slow(args[2].parse().unwrap(), args[3].parse().unwrap());
        return;
    }
    let Some(glyphkey) = args.get(1) else {
        eprintln!("usage: hookbench <glyphkey.exe> [delay_ms=200] [slow_on_top=0|1] [taps=30] [gap_ms=1000]");
        return;
    };
    let delay: u32 = args.get(2).map_or(200, |s| s.parse().unwrap());
    let on_top = args.get(3).is_some_and(|s| s == "1");
    let taps_per_phase: usize = args.get(4).map_or(30, |s| s.parse().unwrap());
    let gap: u64 = args.get(5).map_or(1000, |s| s.parse().unwrap());
    now();

    // 1. Observer at the bottom of the chain.
    let obs = hook(Some(observer));

    // 2. Glyphkey with a throwaway config.
    let appdata = std::env::temp_dir().join("glyphkey-hookbench");
    std::fs::create_dir_all(appdata.join("glyphkey")).unwrap();
    std::fs::write(
        appdata.join("glyphkey").join("config.toml"),
        "[[bind]]\nkeys = \"F13\"\ntext = \"\u{2014}\"\n[[bind]]\nkeys = \"F14\"\nkey = \"F15\"\n",
    )
    .unwrap();
    // 3. The slow neighbour: started after Glyphkey it sits above it, before Glyphkey below it.
    let me = std::env::current_exe().unwrap();
    let reinstall = if on_top { "2000" } else { "0" };
    let start_slow = || std::process::Command::new(&me).args(["--slow", &delay.to_string(), reinstall]).spawn().unwrap();
    let mut slowp = None;
    if !on_top {
        slowp = Some(start_slow());
        pump_until(Instant::now() + Duration::from_millis(500), || {});
    }
    let mut gk = std::process::Command::new(glyphkey).env("APPDATA", &appdata).spawn().expect("start glyphkey");
    pump_until(Instant::now() + Duration::from_millis(1500), || {});
    if on_top {
        slowp = Some(start_slow());
        pump_until(Instant::now() + Duration::from_millis(500), || {});
    }
    let mut slowp = slowp.unwrap();
    println!(
        "slow hook: {delay} ms per injected key, {}; {taps_per_phase} taps per phase, {gap} ms apart",
        if on_top { "above Glyphkey (re-hooks every 2 s)" } else { "below Glyphkey (hooked first, never re-hooks)" }
    );

    // 4. Driver thread; the main thread pumps messages so the observer hook runs.
    let main_tid = unsafe { GetCurrentThreadId() };
    let phase_split = std::sync::Arc::new(Mutex::new((Vec::<Tap>::new(), Vec::<Tap>::new())));
    let split = phase_split.clone();
    let slow_pid = slowp.id();
    let driver = std::thread::spawn(move || {
        let mut slow_killed = false;
        for i in 0..taps_per_phase * 2 {
            if i == taps_per_phase && !slow_killed {
                let _ = std::process::Command::new("taskkill").args(["/F", "/PID", &slow_pid.to_string()]).output();
                slow_killed = true;
                std::thread::sleep(Duration::from_millis(1000));
            }
            let sent = now();
            send(&[key(VK_F13, false), key(VK_F13, true)]);
            send(&[key(VK_LSHIFT, false), key(VK_F16, false), key(VK_F16, true), key(VK_LSHIFT, true)]);
            std::thread::sleep(Duration::from_millis(gap / 2));
            send(&[key(VK_F14, false), key(VK_F14, true)]);
            std::thread::sleep(Duration::from_millis(gap / 2));
            let mut s = split.lock().unwrap();
            if i < taps_per_phase { s.0.push(Tap { sent }) } else { s.1.push(Tap { sent }) }
        }
        std::thread::sleep(Duration::from_secs(4));
        STOP.store(true, Relaxed);
        unsafe { PostThreadMessageW(main_tid, WM_NULL, 0, 0) };
    });
    pump_until(Instant::now() + Duration::from_secs(600), || {
        if STOP.load(Relaxed) {
            unsafe { PostQuitMessage(0) };
        }
    });
    driver.join().unwrap();
    let _ = slowp.kill();

    // Stop Glyphkey the way the installer does (WM_CLOSE), so it releases anything it holds.
    // Keep pumping meanwhile: a hook whose thread doesn't pump lags every key, real ones included.
    let _ = std::process::Command::new(glyphkey).arg("--stop").env("APPDATA", &appdata).spawn();
    pump_until(Instant::now() + Duration::from_millis(800), || {});
    unsafe { UnhookWindowsHookEx(obs) };
    let _ = gk.kill();

    let events = EVENTS.lock().unwrap().clone();
    let (a, b) = &*phase_split.lock().unwrap();
    let all: Vec<Tap> = a.iter().chain(b).map(|t| Tap { sent: t.sent }).collect();
    report("A (slow hook on)", &all, 0..a.len(), &events);
    report("B (slow hook off)", &all, a.len()..all.len(), &events);
    let extra = events.iter().filter(|e| e.down && e.tag == MARKER && e.vk == VK_PACKET as u32).count() as isize
        + events.iter().filter(|e| e.down && e.tag == TEST && e.vk == VK_F13 as u32).count() as isize
        - all.len() as isize;
    if extra > 0 {
        println!("  ({extra} more outcomes than taps: some taps got both \"—\" and the raw key)");
    }
    let f15_down = events.iter().filter(|e| e.vk == VK_F15 as u32 && e.tag == MARKER && e.down).count();
    let f15_up = events.iter().filter(|e| e.vk == VK_F15 as u32 && e.tag == MARKER && !e.down).count();
    let f14_raw = events.iter().filter(|e| e.vk == VK_F14 as u32 && e.tag == TEST && e.down).count();
    println!("remap F14→F15: {f15_down} F15 downs, {f15_up} F15 ups, {f14_raw} raw F14 leaked");
}
