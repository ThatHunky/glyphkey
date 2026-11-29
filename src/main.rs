//! glyphkey: configurable keyboard shortcuts from a tray icon.
//!
//! A low-level keyboard hook watches every key press (any keyboard, any layout). When a press
//! matches a [[bind]] in %APPDATA%\glyphkey\config.toml, it is swallowed and replaced with the
//! bind's action: typed text, a different key, or a shortcut.
//!
//!   glyphkey          start (or, if already running, say so)
//!   glyphkey --stop   stop the running instance

#![windows_subsystem = "windows"]

mod config;
mod i18n;
mod trace;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering::Relaxed};
use std::time::SystemTime;

use config::{mod_index, Action, Bind, Mods, MOD_VKS};
use i18n::tr;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Input::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const APP_NAME: &str = "glyphkey";
const CLASS_NAME: &str = "glyphkey-tray-window";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Tag on every event we inject, so our own hook lets them through untouched.
const MARKER: usize = 0x4B46_5821;
/// Unassigned virtual key. Tapped around Alt/Win releases so they don't open a menu or Start.
const VK_MASK: u16 = 0xE8;

/// Resource ids from glyphkey.rc.
const ICON_RUNNING: u16 = 1;
const ICON_PAUSED: u16 = 2;

const WM_TRAY: u32 = WM_APP + 1;
const WM_ALREADY_RUNNING: u32 = WM_APP + 2;
/// Posted by the hook when it has queued events to inject (see `flush_outbox`).
const WM_FLUSH: u32 = WM_APP + 3;
const TIMER_RELOAD: usize = 1;
const TIMER_HOOK: usize = 2;

const CMD_PAUSE: usize = 1;
const CMD_EDIT: usize = 2;
const CMD_FOLDER: usize = 3;
const CMD_RELOAD: usize = 4;
const CMD_AUTOSTART: usize = 5;
const CMD_QUIT: usize = 6;
const CMD_GUIDE: usize = 7;
/// "System default" in the language menu; the languages follow it as CMD_LANG_FIRST + index.
const CMD_LANG_SYSTEM: usize = 100;
const CMD_LANG_FIRST: usize = 101;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// What we did with a key that is still held down, so its key-up is handled the same way.
enum Held {
    Swallow,
    Remap(u16),
}

struct App {
    hwnd: HWND,
    binds: Vec<Bind>,
    /// Physical state of the modifiers, indexed like `MOD_VKS`.
    held: [bool; 8],
    /// Modifiers we released inside Windows while they're still physically held.
    released: [bool; 8],
    /// When the hook last saw each modifier go up or down (event time), see `on_physical_key_up`.
    mod_seen: [u32; 8],
    active: HashMap<u16, Held>,
    /// When each `active` key went down (the hook's event time), see `on_physical_key_up`.
    active_since: HashMap<u16, u32>,
    /// Events the hook decided to inject. The hook never calls SendInput itself: SendInput only
    /// returns once every hook in the chain has handled the injected events, so with a slow hook
    /// next to ours (Rockstar's Social Club overlay) our hook would sit in SendInput past its
    /// timeout, nest further hook calls inside it, and lose keys. The message loop sends these.
    outbox: Vec<INPUT>,
    /// The message loop is inside SendInput for an earlier batch.
    flushing: bool,
    /// Other apps' injected keys we re-sent with their own tag (vk, down), oldest first, so the
    /// hook recognises them coming back instead of handling them twice.
    replayed: VecDeque<(u32, bool)>,
    /// Keys whose key-down is held back in `outbox` (bit per vk): their key-up must be held back
    /// too, or the app would see it first and the key would stay down.
    queued_down: [u64; 4],
    paused: bool,
    config_path: PathBuf,
    config_mtime: Option<SystemTime>,
    icons: [HICON; 2], // [running, paused]
    /// Whether Windows currently has a key down (GetAsyncKeyState). Swappable for tests.
    key_down: fn(u16) -> bool,
}

fn system_key_down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

// The hook, the window and the timer all run on the main thread.
thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` on the app state. Returns None if it's busy (re-entered from a nested message loop).
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

// ---------------------------------------------------------------- input

fn input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: MARKER },
        },
    }
}

fn is_extended(vk: u16) -> bool {
    matches!(
        vk,
        VK_RCONTROL | VK_RMENU | VK_INSERT | VK_DELETE | VK_HOME | VK_END | VK_PRIOR | VK_NEXT
            | VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_NUMLOCK | VK_DIVIDE | VK_LWIN | VK_RWIN
            | VK_APPS | VK_SNAPSHOT
    )
}

fn key_event(vk: u16, down: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = if down { 0 } else { KEYEVENTF_KEYUP };
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    input(vk, scan, flags)
}

fn tap(vk: u16, out: &mut Vec<INPUT>) {
    out.push(key_event(vk, true));
    out.push(key_event(vk, false));
}

fn text_inputs(text: &str, cursor: i32) -> Vec<INPUT> {
    let mut out = Vec::new();
    for ch in text.chars() {
        match ch {
            '\n' => tap(VK_RETURN, &mut out),
            '\t' => tap(VK_TAB, &mut out),
            '\r' => {}
            _ => {
                let mut buf = [0u16; 2];
                for &u in ch.encode_utf16(&mut buf).iter() {
                    out.push(input(0, u, KEYEVENTF_UNICODE));
                    out.push(input(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
                }
            }
        }
    }
    let arrow = if cursor < 0 { VK_LEFT } else { VK_RIGHT };
    for _ in 0..cursor.unsigned_abs() {
        tap(arrow, &mut out);
    }
    out
}

fn combo_inputs(mods: &Mods, vk: u16) -> Vec<INPUT> {
    let mods = mods.vks();
    let mut out: Vec<INPUT> = mods.iter().map(|&m| key_event(m, true)).collect();
    tap(vk, &mut out);
    out.extend(mods.iter().rev().map(|&m| key_event(m, false)));
    out
}

impl App {
    /// Releases every modifier Windows has down, then appends `content`, so RAlt+— doesn't reach
    /// the app as Alt+—.
    ///
    /// The modifiers are deliberately NOT pressed again afterwards. Re-pressing them injects
    /// key-downs that nothing may ever release: with AltGr layouts (e.g. Ukrainian Enhanced) the
    /// re-pressed Left Ctrl stayed stuck and every key typed became a Ctrl shortcut. Leaving them
    /// up is always safe: the user's real key-ups later are no-ops. `released` remembers which
    /// ones are physically held but up in Windows, so the same shortcut still matches if pressed
    /// again while the modifiers stay held.
    fn release_modifiers_then(&mut self, content: Vec<INPUT>) {
        // While a batch is pending, a modifier press may still be sitting in it, not yet in
        // Windows; count what we've seen pressed too. An extra key-up is harmless.
        let pending = self.pending();
        let down: Vec<usize> = (0..MOD_VKS.len())
            .filter(|&i| (self.key_down)(MOD_VKS[i]) || (pending && self.held[i] && !self.released[i]))
            .collect();
        // An Alt or Win released right after its own key-down would open a menu / Start.
        if down.iter().any(|&i| matches!(MOD_VKS[i], VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN)) {
            tap(VK_MASK, &mut self.outbox);
        }
        for &i in &down {
            self.outbox.push(key_event(MOD_VKS[i], false));
            self.released[i] = true;
        }
        self.outbox.extend(content);
    }

    /// A key remapped to a modifier (CapsLock → LCtrl) counts as that modifier for other binds.
    /// Its injected events carry MARKER, so the hook wouldn't track them otherwise.
    fn set_remapped_modifier(&mut self, vk: u16, down: bool) {
        if let Some(i) = mod_index(vk) {
            self.held[i] = down;
            self.released[i] = false;
        }
    }

    /// Forgets all key state and returns key-ups for every key a remap is still holding down.
    /// Used when key-ups may have gone missing (session lock: they happen on the secure desktop,
    /// which the hook never sees) and on exit, so nothing is left stuck either way.
    fn reset_keys(&mut self) -> Vec<INPUT> {
        self.held = [false; 8];
        self.released = [false; 8];
        self.active_since.clear();
        self.replayed.clear();
        self.queued_down = [0; 4];
        self.active
            .drain()
            .filter_map(|(_, h)| match h {
                Held::Remap(to) => Some(key_event(to, false)),
                Held::Swallow => None,
            })
            .collect()
    }

    /// Decides what happens to one key event. Returns whether to swallow it; anything to send
    /// instead is appended to `outbox`.
    fn on_key(&mut self, k: &KBDLLHOOKSTRUCT, down: bool) -> bool {
        if k.dwExtraInfo == MARKER {
            return false;
        }
        let vk = k.vkCode as u16;

        if let Some(i) = mod_index(vk) {
            // AltGr layouts send a fake Left Ctrl with Right Alt; it isn't a real Ctrl press.
            let altgr_fake_ctrl = vk == VK_LCONTROL && k.scanCode & 0x200 != 0;
            if !altgr_fake_ctrl {
                self.held[i] = down;
                self.released[i] = false;
                self.mod_seen[i] = k.time;
            }
            return false;
        }

        if !down {
            self.active_since.remove(&vk);
            return match self.active.remove(&vk) {
                Some(Held::Swallow) => true,
                Some(Held::Remap(to)) => {
                    self.set_remapped_modifier(to, false);
                    self.outbox.push(key_event(to, false));
                    true
                }
                None => false,
            };
        }

        // Key-down (or auto-repeat).
        if let Some(Held::Remap(to)) = self.active.get(&vk) {
            self.outbox.push(key_event(*to, true));
            return true;
        }
        // Key-ups on the lock screen / UAC desktop never reach the hook (e.g. Win after Win+L).
        // Forget any modifier Windows itself says is up, or every exact-match bind would stop working
        // (except the ones we released on purpose, which are still physically held). Not while a
        // batch is pending: a modifier press queued behind it isn't in Windows yet.
        if !self.pending() {
            for (i, &m) in MOD_VKS.iter().enumerate() {
                if self.held[i] && !self.released[i] && !(self.key_down)(m) {
                    self.held[i] = false;
                }
            }
        }
        let held = self.held;
        let bind = if self.paused {
            None
        } else {
            // Exact modifier matches win over modifier-agnostic remaps, regardless of file order.
            let candidates = || self.binds.iter().filter(|b| b.vk == vk);
            candidates().find(|b| b.mods.matches(&held)).or_else(|| candidates().find(|b| b.matches(&held)))
        };
        let Some(bind) = bind else {
            // Keep swallowing a repeating key whose key-down we already swallowed.
            return self.active.contains_key(&vk);
        };
        match &bind.action {
            Action::Key(to) => {
                let to = *to;
                self.active.insert(vk, Held::Remap(to));
                self.active_since.insert(vk, k.time);
                self.set_remapped_modifier(to, true);
                self.outbox.push(key_event(to, true));
            }
            Action::Text { text, cursor } => {
                let content = text_inputs(text, *cursor);
                self.release_modifiers_then(content);
                self.active.insert(vk, Held::Swallow);
                self.active_since.insert(vk, k.time);
            }
            Action::Combo(mods, key) => {
                let content = combo_inputs(mods, *key);
                self.release_modifiers_then(content);
                self.active.insert(vk, Held::Swallow);
                self.active_since.insert(vk, k.time);
            }
        }
        true
    }

    /// Events are queued or being sent, so Windows' key state lags behind what the hook has seen.
    fn pending(&self) -> bool {
        !self.outbox.is_empty() || self.flushing
    }

    /// The hook's entry point: `on_key`, plus keeping keys in order while injected events wait
    /// to be sent. Returns (swallow?, post WM_FLUSH?).
    ///
    /// A key typed right after a shortcut must not reach the app before the shortcut's text, and
    /// with a slow hook in the chain it easily would: keys queue up behind it while our batch
    /// waits for the message loop. So while a batch is pending, keys that would pass through are
    /// swallowed and queued behind it instead (re-sent as they were, tagged so we skip them).
    /// Modifiers too, or Shift+A typed right after would reach the app as Shift down, Shift up,
    /// A. (On AltGr layouts the fake Left Ctrl is replayed as well; if Windows adds its own again
    /// for the replayed Right Alt, the extra press and release just pair up.) If the queue ever
    /// backs up (the message loop stuck), keys pass through again rather than pile up.
    fn hook_event(&mut self, k: &KBDLLHOOKSTRUCT, down: bool) -> (bool, bool) {
        const MAX_HELD_BACK: usize = 128;
        let foreign_injected = k.flags & LLKHF_INJECTED != 0 && k.dwExtraInfo != 0 && k.dwExtraInfo != MARKER;
        if foreign_injected && self.replayed.front() == Some(&(k.vkCode, down)) {
            self.replayed.pop_front(); // our re-send of another app's key, already handled
            return (false, false);
        }
        let was_pending = self.pending();
        let mut swallow = self.on_key(k, down);
        let (word, bit) = ((k.vkCode as usize & 0xFF) / 64, 1u64 << (k.vkCode % 64));
        let down_queued = self.queued_down[word] & bit != 0;
        if !down {
            self.queued_down[word] &= !bit;
        }
        let room = self.outbox.len() < MAX_HELD_BACK || (!down && down_queued);
        if !swallow && was_pending && room && k.dwExtraInfo != MARKER {
            if down {
                self.queued_down[word] |= bit;
            }
            // Another app's injected key keeps its own tag (apps recognise their keys by it).
            let tag = if foreign_injected && self.replayed.len() < MAX_HELD_BACK {
                self.replayed.push_back((k.vkCode, down));
                k.dwExtraInfo
            } else {
                MARKER
            };
            self.outbox.push(replay(k, down, tag));
            swallow = true;
        }
        let post = !was_pending && !self.outbox.is_empty();
        (swallow, post)
    }

    /// A key-up seen by Raw Input: physically released, and not swallowed by our hook.
    ///
    /// Our hook swallows the key-ups of the keys it handles, so if one still shows up here, the
    /// hook never saw it: Windows timed it out or removed it while another app's hook was slow.
    /// Without this the key would stay "active" (a remap's target stuck down, or the key
    /// swallowed for good) until restart. Likewise a modifier we released on purpose is up in
    /// Windows already, so GetAsyncKeyState can't tell when it's physically released; this can.
    ///
    /// `time` is when the key-up happened (the WM_INPUT message time). It can arrive late, after
    /// the hook has already seen the key pressed again; an entry newer than it is left alone.
    fn on_physical_key_up(&mut self, vk: u16, time: u32) {
        if let Some(&since) = self.active_since.get(&vk) {
            if (since.wrapping_sub(time) as i32) > 0 {
                return;
            }
        }
        if let Some(i) = mod_index(vk) {
            // Older than the last event the hook saw for this modifier: the hook handled it.
            let stale = (self.mod_seen[i].wrapping_sub(time) as i32) > 0;
            if self.released[i] && !stale {
                self.held[i] = false;
                self.released[i] = false;
            }
        }
        self.active_since.remove(&vk);
        match self.active.remove(&vk) {
            Some(Held::Remap(to)) => {
                self.set_remapped_modifier(to, false);
                self.outbox.push(key_event(to, false));
            }
            Some(Held::Swallow) | None => {}
        }
        trace::push(trace::Rec { what: b'r', at_us: trace::now_us(), vk: vk as u32, ..Default::default() });
    }
}

/// The same key event again, with `tag` as its dwExtraInfo (used to keep order behind a
/// pending batch).
fn replay(k: &KBDLLHOOKSTRUCT, down: bool, tag: usize) -> INPUT {
    let vk = k.vkCode as u16;
    let mut event = if vk == VK_PACKET {
        let flags = if down { KEYEVENTF_UNICODE } else { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP };
        input(0, k.scanCode as u16, flags)
    } else {
        let mut flags = if down { 0 } else { KEYEVENTF_KEYUP };
        if k.flags & LLKHF_EXTENDED != 0 {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        input(vk, (k.scanCode & 0xFF) as u16, flags)
    };
    event.Anonymous.ki.dwExtraInfo = tag;
    event
}

/// Kept minimal: decide, queue, return. No SendInput, I/O or waiting here (see `App::outbox`).
unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let t0 = trace::now_us();
        let k = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let down = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let mut rec = trace::Rec {
            what: b'k', at_us: t0, vk: k.vkCode, flags: k.flags, ours: k.dwExtraInfo == MARKER, down,
            late_ms: unsafe { GetTickCount() }.wrapping_sub(k.time), ..Default::default()
        };
        if let Some((swallow, post, hwnd, queued)) = with_app(|app| {
            let (swallow, post) = app.hook_event(k, down);
            (swallow, post, app.hwnd, app.outbox.len())
        }) {
            rec.n = queued as u32;
            if post {
                unsafe { PostMessageW(hwnd, WM_FLUSH, 0, 0) };
            }
            if swallow {
                rec.swallow = true;
                rec.cb_us = (trace::now_us() - t0) as u32;
                trace::push(rec);
                return 1;
            }
        }
        let t1 = trace::now_us();
        let r = unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) };
        rec.cb_us = (t1 - t0) as u32;
        rec.next_us = (trace::now_us() - t1) as u32;
        trace::push(rec);
        return r;
    }
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

/// Sends what the hook queued, from the message loop. SendInput can take as long as the slowest
/// hook in the chain; meanwhile our hook keeps running (nested inside it) and may queue more,
/// which the loop sends before it clears `flushing`.
fn flush_outbox() {
    loop {
        let Some(batch) = with_app(|a| {
            let batch = std::mem::take(&mut a.outbox);
            a.flushing = !batch.is_empty();
            batch
        }) else {
            return;
        };
        if batch.is_empty() {
            return;
        }
        let t0 = trace::now_us();
        let sent = unsafe { SendInput(batch.len() as u32, batch.as_ptr(), size_of::<INPUT>() as i32) };
        trace::push(trace::Rec {
            what: b's', at_us: t0, vk: sent, n: batch.len() as u32,
            cb_us: (trace::now_us() - t0) as u32, ..Default::default()
        });
        // Hand the (emptied) buffer back so the hook doesn't reallocate next time.
        let mut batch = batch;
        batch.clear();
        with_app(|a| {
            if a.outbox.is_empty() && a.outbox.capacity() < batch.capacity() {
                std::mem::swap(&mut a.outbox, &mut batch);
            }
        });
    }
}

// ---------------------------------------------------------------- tray

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn copy_wide(dst: &mut [u16], s: &str) {
    let mut n = 0;
    for u in s.encode_utf16().take(dst.len() - 1) {
        dst[n] = u;
        n += 1;
    }
    dst[n] = 0;
}

fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    d.hWnd = hwnd;
    d.uID = 1;
    d
}

fn notify(hwnd: HWND, title: &str, text: &str, error: bool) {
    let mut d = tray_data(hwnd);
    d.uFlags = NIF_INFO;
    copy_wide(&mut d.szInfoTitle, title);
    copy_wide(&mut d.szInfo, text);
    d.dwInfoFlags = if error { NIIF_ERROR } else { NIIF_INFO };
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) };
}

/// Loads an icon embedded by build.rs (see glyphkey.rc) at the small-icon size the tray uses.
fn load_icon(id: u16) -> HICON {
    unsafe {
        LoadImageW(
            GetModuleHandleW(null()),
            id as usize as *const u16, // MAKEINTRESOURCE
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR,
        )
    }
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

// Shell_NotifyIconW talks to Explorer and lets our hook run while it waits. The hook needs the
// App borrow, so these calls are always made with the borrow released.

impl App {
    fn icon_data(&self) -> NOTIFYICONDATAW {
        let mut d = tray_data(self.hwnd);
        d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        d.uCallbackMessage = WM_TRAY;
        d.hIcon = self.icons[self.paused as usize];
        let tip = if self.paused {
            tr().tip_paused.clone()
        } else {
            tr().tip_count.replace("{n}", &self.binds.len().to_string())
        };
        copy_wide(&mut d.szTip, &tip);
        d
    }

    /// Reads the config. On success replaces the shortcuts and returns how many there are.
    fn load_config(&mut self) -> Result<usize, String> {
        self.config_mtime = mtime(&self.config_path);
        let binds = std::fs::read_to_string(&self.config_path)
            .map_err(|e| e.to_string())
            .and_then(|s| config::parse(&s))?;
        self.binds = binds;
        Ok(self.binds.len())
    }
}

fn update_tray(msg: NOTIFY_ICON_MESSAGE) {
    if let Some(d) = with_app(|a| a.icon_data()) {
        unsafe { Shell_NotifyIconW(msg, &d) };
    }
}

/// Reloads the config (if `only_if_changed`, only when the file was saved since the last load).
fn reload(hwnd: HWND, announce: bool, only_if_changed: bool) {
    let result = with_app(|a| {
        (!only_if_changed || mtime(&a.config_path) != a.config_mtime).then(|| a.load_config())
    });
    match result.flatten() {
        None => {}
        Some(Ok(n)) => {
            update_tray(NIM_MODIFY);
            if announce {
                notify(hwnd, &tr().reloaded_title, &tr().reloaded_body.replace("{n}", &n.to_string()), false);
            }
        }
        Some(Err(e)) => notify(hwnd, &tr().config_error_title, &e, true),
    }
}

fn config_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join(APP_NAME).join("config.toml")
}

/// Creates the default config if there is none. Returns true on first run (it was just created).
fn ensure_config(path: &Path) -> std::io::Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, config::DEFAULT_CONFIG)?;
    Ok(true)
}

fn open(hwnd: HWND, path: &Path) {
    let file = wide(&path.to_string_lossy());
    let verb = wide("open");
    let ok = unsafe { ShellExecuteW(hwnd, verb.as_ptr(), file.as_ptr(), null(), null(), SW_SHOWNORMAL) } as isize > 32;
    if !ok {
        // No app is associated with .toml: fall back to Notepad.
        let notepad = wide("notepad.exe");
        let arg = wide(&format!("\"{}\"", path.display()));
        unsafe { ShellExecuteW(hwnd, verb.as_ptr(), notepad.as_ptr(), arg.as_ptr(), null(), SW_SHOWNORMAL) };
    }
}

/// The guide is installed next to the exe; in a dev build it's in the repo's docs folder.
fn guide_path() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    [exe_dir.join("tutorial.html"), exe_dir.join(r"..\..\docs\tutorial.html")]
        .into_iter()
        .find(|p| p.exists())
}

/// Opens the guide in the app's current language.
///
/// The language goes in as `?lang=`, but Windows drops the query when it opens a file path, so we
/// open a tiny page in %TEMP% that redirects the browser to the guide's file URL with the query.
fn open_guide(hwnd: HWND) {
    let Some(path) = guide_path() else {
        notify(hwnd, &tr().guide_missing_title, &tr().guide_missing_body, true);
        return;
    };
    let url = format!("{}?lang={}", file_url(&path), i18n::current().code);
    let stub = std::env::temp_dir().join("glyphkey-guide.html");
    let page = format!(
        "<!doctype html><meta charset=\"utf-8\"><meta http-equiv=\"refresh\" content=\"0; url={url}\">\
         <a href=\"{url}\">Glyphkey</a>"
    );
    match std::fs::write(&stub, page) {
        Ok(()) => open(hwnd, &stub),
        Err(_) => open(hwnd, &path), // the guide still opens, just in the browser's language
    }
}

/// C:\Program Files\Glyphkey\tutorial.html → file:///C:/Program%20Files/Glyphkey/tutorial.html
fn file_url(path: &Path) -> String {
    let mut url = String::from("file:///");
    for b in path.to_string_lossy().replace('\\', "/").bytes() {
        if b.is_ascii_alphanumeric() || b"/:-._~".contains(&b) {
            url.push(b as char);
        } else {
            url.push_str(&format!("%{b:02X}"));
        }
    }
    url
}

const SETTINGS_KEY: &str = r"Software\Glyphkey";
const LANGUAGE_VALUE: &str = "Language";

/// The language picked in the menu (a locale code), or None to follow Windows.
fn saved_language() -> Option<String> {
    let (key, value) = (wide(SETTINGS_KEY), wide(LANGUAGE_VALUE));
    let mut buf = [0u16; 32];
    let mut size = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ,
            null_mut(), buf.as_mut_ptr().cast(), &mut size,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn save_language(code: Option<&str>) {
    let (key, value) = (wide(SETTINGS_KEY), wide(LANGUAGE_VALUE));
    unsafe {
        match code {
            Some(code) => {
                let data = wide(code);
                RegSetKeyValueW(
                    HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), REG_SZ,
                    data.as_ptr().cast(), (data.len() * 2) as u32,
                );
            }
            None => {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr());
            }
        }
    }
}

fn autostart_enabled() -> bool {
    let (key, value) = (wide(RUN_KEY), wide(APP_NAME));
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), null_mut())
            == ERROR_SUCCESS
    }
}

fn set_autostart(on: bool) -> Result<(), String> {
    let (key, value) = (wide(RUN_KEY), wide(APP_NAME));
    let status = if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let data = wide(&format!("\"{}\"", exe.display()));
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), REG_SZ,
                data.as_ptr().cast(), (data.len() * 2) as u32,
            )
        }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) }
    };
    if status == ERROR_SUCCESS { Ok(()) } else { Err(format!("registry error {status}")) }
}

fn show_menu(hwnd: HWND) {
    let Some(paused) = with_app(|a| a.paused) else { return };
    let autostart = autostart_enabled();
    let check = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
    let locales = i18n::locales();
    let cmd = unsafe {
        let add = |menu: HMENU, flags: MENU_ITEM_FLAGS, id: usize, text: &str| {
            let text = wide(text);
            AppendMenuW(menu, flags, id, text.as_ptr());
        };
        let t = tr();

        // Language ▸ System default (English) / English / Українська / …
        let languages = CreatePopupMenu();
        let system_name = &locales[i18n::system_index()].strings.name;
        add(languages, MF_STRING, CMD_LANG_SYSTEM, &format!("{} ({system_name})", t.system_default));
        add(languages, MF_SEPARATOR, 0, "");
        for (i, l) in locales.iter().enumerate() {
            add(languages, MF_STRING, CMD_LANG_FIRST + i, &l.strings.name);
        }
        let picked = i18n::preference().map_or(CMD_LANG_SYSTEM, |i| CMD_LANG_FIRST + i);
        CheckMenuRadioItem(
            languages, CMD_LANG_SYSTEM as u32, (CMD_LANG_FIRST + locales.len() - 1) as u32,
            picked as u32, MF_BYCOMMAND,
        );

        let menu = CreatePopupMenu();
        add(menu, MF_STRING | check(paused), CMD_PAUSE, &t.pause);
        add(menu, MF_STRING, CMD_EDIT, &t.edit);
        add(menu, MF_STRING, CMD_FOLDER, &t.folder);
        add(menu, MF_STRING, CMD_RELOAD, &t.reload);
        add(menu, MF_SEPARATOR, 0, "");
        add(menu, MF_STRING, CMD_GUIDE, &t.guide);
        add(menu, MF_POPUP, languages as usize, &t.language); // the menu now owns `languages`
        add(menu, MF_STRING | check(autostart), CMD_AUTOSTART, &t.autostart);
        add(menu, MF_SEPARATOR, 0, "");
        add(menu, MF_STRING, CMD_QUIT, &t.quit);

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd); // so the menu closes when you click elsewhere
        let cmd = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, 0, hwnd, null());
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        cmd as usize
    };

    match cmd {
        CMD_PAUSE => {
            with_app(|a| a.paused = !a.paused);
            update_tray(NIM_MODIFY);
        }
        CMD_EDIT | CMD_FOLDER => {
            if let Some(path) = with_app(|a| a.config_path.clone()) {
                let target = if cmd == CMD_EDIT { path.as_path() } else { path.parent().unwrap_or(&path) };
                open(hwnd, target);
            }
        }
        CMD_RELOAD => reload(hwnd, true, false),
        CMD_GUIDE => open_guide(hwnd),
        CMD_AUTOSTART => {
            if let Err(e) = set_autostart(!autostart) {
                notify(hwnd, &tr().autostart_error, &e, true);
            }
        }
        CMD_QUIT => unsafe {
            DestroyWindow(hwnd);
        },
        CMD_LANG_SYSTEM => {
            i18n::set_preference(None);
            save_language(None);
            update_tray(NIM_MODIFY); // the tooltip is translated too
        }
        id if (CMD_LANG_FIRST..CMD_LANG_FIRST + locales.len()).contains(&id) => {
            let code = locales[id - CMD_LANG_FIRST].code;
            i18n::set_preference(Some(code));
            save_language(Some(code));
            update_tray(NIM_MODIFY);
        }
        _ => {}
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            if matches!((lparam as u32) & 0xFFFF, WM_LBUTTONUP | WM_RBUTTONUP) {
                show_menu(hwnd);
            }
            0
        }
        WM_TIMER if wparam == TIMER_RELOAD => {
            flush_outbox(); // safety net, in case a WM_FLUSH was ever lost
            trace::flush();
            reload(hwnd, true, true);
            0
        }
        WM_FLUSH => {
            flush_outbox();
            0
        }
        WM_INPUT => {
            if let Some(vk) = raw_key_up(lparam as HRAWINPUT) {
                let time = unsafe { GetMessageTime() } as u32;
                with_app(|a| a.on_physical_key_up(vk, time));
                flush_outbox();
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ALREADY_RUNNING => {
            notify(hwnd, &tr().running_title, &tr().running_body, false);
            0
        }
        WM_TIMER if wparam == TIMER_HOOK => {
            install_hook();
            0
        }
        // Key-ups made on the lock screen never reach the hook, so start clean on both sides of it.
        WM_WTSSESSION_CHANGE if matches!(wparam as u32, WTS_SESSION_LOCK | WTS_SESSION_UNLOCK) => {
            reset_keys();
            0
        }
        WM_DESTROY => {
            // Never leave a remapped key (e.g. CapsLock → LCtrl) held down after we're gone.
            reset_keys();
            unsafe { WTSUnRegisterSessionNotification(hwnd) };
            update_tray(NIM_DELETE);
            unsafe { PostQuitMessage(0) };
            0
        }
        // Explorer restarted: the tray icon is gone, add it back.
        m if m != 0 && m == TASKBAR_CREATED.load(Relaxed) => {
            update_tray(NIM_ADD);
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn send(inputs: &[INPUT]) {
    if !inputs.is_empty() {
        unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    }
}

fn reset_keys() {
    flush_outbox();
    if let Some(inputs) = with_app(|a| a.reset_keys()) {
        send(&inputs);
    }
}

/// Also watch the keyboard through Raw Input (even while in the background), as a second opinion
/// on key-ups the hook may have missed; see `App::on_physical_key_up`.
fn register_raw_input(hwnd: HWND) {
    let device = RAWINPUTDEVICE {
        usUsagePage: 0x01, // generic desktop
        usUsage: 0x06,     // keyboard
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: hwnd,
    };
    let ok = unsafe { RegisterRawInputDevices(&device, 1, size_of::<RAWINPUTDEVICE>() as u32) };
    trace::push(trace::Rec { what: b'i', at_us: trace::now_us(), vk: 1, n: ok as u32, ..Default::default() });
}

/// The left/right-specific virtual key of a physical key-up, or None for key-downs, injected
/// events (they have no device) and anything that isn't a keyboard.
fn raw_key_up(handle: HRAWINPUT) -> Option<u16> {
    let mut raw: RAWINPUT = unsafe { std::mem::zeroed() };
    let mut size = size_of::<RAWINPUT>() as u32;
    let got = unsafe {
        GetRawInputData(handle, RID_INPUT, (&mut raw as *mut RAWINPUT).cast(), &mut size, size_of::<RAWINPUTHEADER>() as u32)
    };
    if got == u32::MAX || raw.header.dwType != RIM_TYPEKEYBOARD || raw.header.hDevice.is_null() {
        return None;
    }
    let kb = unsafe { raw.data.keyboard };
    if kb.Flags as u32 & RI_KEY_BREAK == 0 {
        return None;
    }
    let right = kb.Flags as u32 & RI_KEY_E0 != 0;
    Some(match kb.VKey {
        VK_SHIFT => if kb.MakeCode == 0x36 { VK_RSHIFT } else { VK_LSHIFT },
        VK_CONTROL => if right { VK_RCONTROL } else { VK_LCONTROL },
        VK_MENU => if right { VK_RMENU } else { VK_LMENU },
        vk => vk,
    })
}

static HOOK: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Installs the keyboard hook, replacing the previous one. Windows silently removes a low-level
/// hook that misses its timeout too often (a stalled PC), and never says so, so the timer calls
/// this every minute: the new hook goes in before the old one comes out, so no key is missed.
fn install_hook() -> bool {
    let new = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), GetModuleHandleW(null()), 0) };
    trace::push(trace::Rec { what: b'i', at_us: trace::now_us(), n: !new.is_null() as u32, ..Default::default() });
    if new.is_null() {
        return false;
    }
    let old = HOOK.swap(new, Relaxed);
    if !old.is_null() {
        unsafe { UnhookWindowsHookEx(old) };
    }
    true
}

// ---------------------------------------------------------------- main

fn message_box(text: &str) {
    let (text, title) = (wide(text), wide(APP_NAME));
    unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONINFORMATION) };
}

fn run() {
    let config_path = config_path();
    let first_run = match ensure_config(&config_path) {
        Ok(created) => created,
        Err(e) => {
            message_box(&format!("Couldn't create {}:\n{e}", config_path.display()));
            return;
        }
    };
    unsafe {
        let taskbar_created = wide("TaskbarCreated");
        TASKBAR_CREATED.store(RegisterWindowMessageW(taskbar_created.as_ptr()), Relaxed);

        let instance = GetModuleHandleW(null());
        let class = wide(CLASS_NAME);
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        // A hidden (never shown) top-level window: owns the tray icon and its menu.
        let title = wide(APP_NAME);
        let hwnd = CreateWindowExW(
            0, class.as_ptr(), title.as_ptr(), WS_OVERLAPPED, 0, 0, 0, 0,
            null_mut(), null_mut(), instance, null(),
        );
        if hwnd.is_null() {
            message_box("Couldn't create the tray window.");
            return;
        }

        let app = App {
            hwnd,
            binds: Vec::new(),
            held: [false; 8],
            released: [false; 8],
            mod_seen: [0; 8],
            active: HashMap::new(),
            active_since: HashMap::new(),
            outbox: Vec::with_capacity(256),
            flushing: false,
            replayed: VecDeque::new(),
            queued_down: [0; 4],
            paused: false,
            config_path,
            config_mtime: None,
            icons: [load_icon(ICON_RUNNING), load_icon(ICON_PAUSED)],
            key_down: system_key_down,
        };
        APP.with(|cell| *cell.borrow_mut() = Some(app));
        i18n::set_preference(saved_language().as_deref());
        update_tray(NIM_ADD);
        reload(hwnd, false, false);
        if first_run {
            notify(hwnd, &tr().running_title, &tr().welcome_body, false);
            open_guide(hwnd);
        }
        SetTimer(hwnd, TIMER_RELOAD, 1000, None);
        SetTimer(hwnd, TIMER_HOOK, 60_000, None);
        WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
        register_raw_input(hwnd);

        if !install_hook() {
            message_box("Couldn't install the keyboard hook.");
            DestroyWindow(hwnd);
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let hook = HOOK.swap(null_mut(), Relaxed);
        if !hook.is_null() {
            UnhookWindowsHookEx(hook);
        }
    }
}

fn main() {
    let class = wide(CLASS_NAME);
    let running = unsafe { FindWindowW(class.as_ptr(), null()) };
    match std::env::args().nth(1).as_deref() {
        None => {
            // The window appears only once startup is done, so a mutex is the real guard against
            // two copies (each would type every shortcut). It's held until the process exits.
            let name = wide(r"Local\glyphkey-single-instance");
            let mutex = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
            let already = !mutex.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            if !already {
                run();
            } else if !running.is_null() {
                unsafe { PostMessageW(running, WM_ALREADY_RUNNING, 0, 0) };
            }
        }
        Some("--stop") => {
            if !running.is_null() {
                unsafe { PostMessageW(running, WM_CLOSE, 0, 0) };
            }
        }
        // Used by the MSI on a real uninstall (not an upgrade); quiet, since nobody is looking.
        Some("--remove-autostart") => {
            let _ = set_autostart(false);
            save_language(None);
        }
        Some(_) => message_box("Usage: glyphkey [--stop]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    // What Windows "thinks" is down, for App::key_down.
    thread_local! {
        static SYSTEM: Cell<[bool; 256]> = const { Cell::new([false; 256]) };
    }

    fn system(down: &[u16]) {
        let mut state = [false; 256];
        for &vk in down {
            state[vk as usize] = true;
        }
        SYSTEM.with(|s| s.set(state));
    }

    fn app(config: &str) -> App {
        App {
            hwnd: null_mut(),
            binds: config::parse(config).unwrap(),
            held: [false; 8],
            released: [false; 8],
            mod_seen: [0; 8],
            active: HashMap::new(),
            active_since: HashMap::new(),
            outbox: Vec::with_capacity(256),
            flushing: false,
            replayed: VecDeque::new(),
            queued_down: [0; 4],
            paused: false,
            config_path: PathBuf::new(),
            config_mtime: None,
            icons: [null_mut(); 2],
            key_down: |vk| SYSTEM.with(|s| s.get()[vk as usize]),
        }
    }

    fn key(app: &mut App, vk: u16, down: bool) -> (bool, Vec<INPUT>) {
        key_scan(app, vk, 0, down)
    }

    fn key_scan(app: &mut App, vk: u16, scan: u32, down: bool) -> (bool, Vec<INPUT>) {
        let k = KBDLLHOOKSTRUCT { vkCode: vk as u32, scanCode: scan, flags: 0, time: 0, dwExtraInfo: 0 };
        let swallow = app.on_key(&k, down);
        (swallow, std::mem::take(&mut app.outbox))
    }

    fn typed(inputs: &[INPUT]) -> String {
        let units: Vec<u16> = inputs
            .iter()
            .map(|i| unsafe { i.Anonymous.ki })
            .filter(|k| k.dwFlags == KEYEVENTF_UNICODE)
            .map(|k| k.wScan)
            .collect();
        String::from_utf16(&units).unwrap()
    }

    fn presses_a_modifier(inputs: &[INPUT]) -> bool {
        inputs.iter().map(|i| unsafe { i.Anonymous.ki }).any(|k| mod_index(k.wVk).is_some() && k.dwFlags & KEYEVENTF_KEYUP == 0)
    }

    const DASHES: &str = "[[bind]]\nkeys = \"RAlt+-\"\ntext = \"—\"\n[[bind]]\nkeys = \"RAlt+Shift+-\"\ntext = \"–\"\n";
    const ALTGR_FAKE_CTRL_SCAN: u32 = 0x21D;

    /// The v0.1.0 bug: with an AltGr layout, re-pressing modifiers left Left Ctrl stuck.
    #[test]
    fn altgr_shortcut_never_presses_a_modifier() {
        let mut app = app(DASHES);
        // Ukrainian (Enhanced): Right Alt arrives with a fake Left Ctrl.
        key_scan(&mut app, VK_LCONTROL, ALTGR_FAKE_CTRL_SCAN, true);
        key(&mut app, VK_RMENU, true);
        key(&mut app, VK_LSHIFT, true);
        system(&[VK_LCONTROL, VK_RMENU, VK_LSHIFT]);

        let (swallowed, inputs) = key(&mut app, VK_OEM_MINUS, true);
        assert!(swallowed);
        assert_eq!(typed(&inputs), "–");
        assert!(!presses_a_modifier(&inputs), "must only release modifiers, never press them");
        for vk in [VK_LCONTROL, VK_RMENU, VK_LSHIFT] {
            assert!(inputs.iter().map(|i| unsafe { i.Anonymous.ki }).any(|k| k.wVk == vk && k.dwFlags & KEYEVENTF_KEYUP != 0));
        }
        system(&[]); // what Windows sees after our key-ups
        assert!(key(&mut app, VK_OEM_MINUS, false).0);

        // Still holding RAlt+Shift: the same shortcut fires again.
        let (swallowed, inputs) = key(&mut app, VK_OEM_MINUS, true);
        assert!(swallowed);
        assert_eq!(typed(&inputs), "–");
        assert!(!presses_a_modifier(&inputs));
        key(&mut app, VK_OEM_MINUS, false);

        // Everything released: a plain '-' is just '-'.
        key(&mut app, VK_LSHIFT, false);
        key(&mut app, VK_RMENU, false);
        key_scan(&mut app, VK_LCONTROL, ALTGR_FAKE_CTRL_SCAN, false);
        let (swallowed, inputs) = key(&mut app, VK_OEM_MINUS, true);
        assert!(!swallowed && inputs.is_empty());
    }

    /// Key-ups made on the lock screen never reach the hook; the lock reset must forget them.
    #[test]
    fn lock_reset_forgets_lost_key_ups() {
        let mut app = app(DASHES);
        key(&mut app, VK_RMENU, true);
        system(&[VK_RMENU]);
        assert_eq!(typed(&key(&mut app, VK_OEM_MINUS, true).1), "—");
        system(&[]);
        key(&mut app, VK_OEM_MINUS, false);
        // Win+L now; Right Alt is released on the lock screen, so its key-up is lost.
        assert!(app.reset_keys().is_empty()); // the WTS lock handler; no remaps to release here
        assert!(!key(&mut app, VK_OEM_MINUS, true).0, "plain '-' must not type —");
    }

    #[test]
    fn reset_releases_remapped_keys() {
        let mut app = app("[[bind]]\nkeys = \"CapsLock\"\nkey = \"LCtrl\"\n");
        let (swallowed, inputs) = key(&mut app, VK_CAPITAL, true);
        assert!(swallowed && presses_a_modifier(&inputs));
        let ups = app.reset_keys();
        let k = unsafe { ups[0].Anonymous.ki };
        assert_eq!((ups.len(), k.wVk, k.dwFlags & KEYEVENTF_KEYUP != 0), (1, VK_LCONTROL, true));
        assert!(app.active.is_empty() && !app.held.contains(&true));
    }

    fn ki(inputs: &[INPUT]) -> Vec<(u16, bool)> {
        inputs.iter().map(|i| unsafe { i.Anonymous.ki }).map(|k| (k.wVk, k.dwFlags & KEYEVENTF_KEYUP == 0)).collect()
    }

    fn hook(app: &mut App, vk: u16, down: bool) -> (bool, bool) {
        let k = KBDLLHOOKSTRUCT { vkCode: vk as u32, scanCode: 0, flags: 0, time: 0, dwExtraInfo: 0 };
        app.hook_event(&k, down)
    }

    /// The hook only queues; the first queued event asks the message loop to flush, once.
    #[test]
    fn hook_queues_instead_of_sending() {
        let mut app = app("[[bind]]\nkeys = \"CapsLock\"\nkey = \"LCtrl\"\n");
        assert_eq!(hook(&mut app, VK_CAPITAL, true), (true, true));
        assert_eq!(hook(&mut app, VK_CAPITAL, true), (true, false), "already pending: no second post");
        assert_eq!(ki(&app.outbox), [(VK_LCONTROL, true), (VK_LCONTROL, true)]);
        // Our own injected events pass through untouched, even while a batch is pending.
        let ours = KBDLLHOOKSTRUCT { vkCode: VK_LCONTROL as u32, scanCode: 0, flags: 0, time: 0, dwExtraInfo: MARKER };
        assert_eq!(app.hook_event(&ours, true), (false, false));
    }

    /// A plain key typed while a shortcut's text is still queued goes in behind it, not ahead.
    #[test]
    fn keys_typed_while_pending_keep_their_order() {
        let mut app = app(DASHES);
        key(&mut app, VK_RMENU, true);
        system(&[VK_RMENU]);
        assert_eq!(hook(&mut app, VK_OEM_MINUS, true), (true, true));
        system(&[]);
        assert!(hook(&mut app, VK_OEM_MINUS, false).0);
        // Space while "—" hasn't been sent yet: swallowed and queued after it.
        assert_eq!(hook(&mut app, VK_SPACE, true), (true, false));
        assert_eq!(typed(&app.outbox), "—");
        assert_eq!(ki(&app.outbox).last(), Some(&(VK_SPACE, true)));
        assert_eq!(unsafe { app.outbox.last().unwrap().Anonymous.ki.dwExtraInfo }, MARKER);
        // Modifiers too, so Shift+A after it stays Shift+A.
        assert_eq!(hook(&mut app, VK_LSHIFT, true), (true, false));
        assert_eq!(ki(&app.outbox).last(), Some(&(VK_LSHIFT, true)));
        // Once sent, keys pass straight through again.
        app.outbox.clear();
        assert_eq!(hook(&mut app, VK_SPACE, false), (false, false));
        assert!(app.outbox.is_empty());
    }

    /// A shortcut fired while an earlier batch is still queued: a modifier pressed in between is
    /// queued too (not in Windows yet), so it must still count as held and be released.
    #[test]
    fn shortcut_right_after_a_shortcut_sees_queued_modifiers() {
        let mut app = app(DASHES);
        hook(&mut app, VK_RMENU, true);
        system(&[VK_RMENU]);
        hook(&mut app, VK_OEM_MINUS, true); // "—" queued, RAlt released in the batch
        hook(&mut app, VK_OEM_MINUS, false);
        hook(&mut app, VK_RMENU, false); // queued behind
        system(&[]);
        hook(&mut app, VK_RMENU, true); // pressed again; queued, so Windows still says up
        let before = app.outbox.len();
        assert!(hook(&mut app, VK_OEM_MINUS, true).0, "RAlt+- must still match");
        let added = &app.outbox[before..];
        assert_eq!(typed(added), "—");
        assert!(ki(added).contains(&(VK_RMENU, false)), "the queued RAlt must be released first");
    }

    /// A late Raw Input key-up of a modifier, from before the hook saw it pressed again, must not
    /// clear the new press.
    #[test]
    fn late_physical_modifier_up_does_not_clear_a_new_press() {
        let mut app = app(DASHES);
        let ev = |vk: u16, time: u32| KBDLLHOOKSTRUCT { vkCode: vk as u32, scanCode: 0, flags: 0, time, dwExtraInfo: 0 };
        app.on_key(&ev(VK_RMENU, 1000), true);
        system(&[VK_RMENU]);
        app.on_key(&ev(VK_OEM_MINUS, 1010), true); // "—", RAlt released in Windows
        system(&[]);
        app.on_key(&ev(VK_OEM_MINUS, 1020), false);
        app.on_key(&ev(VK_RMENU, 1100), false); // released...
        app.on_key(&ev(VK_RMENU, 1200), true); // ...and pressed again
        system(&[VK_RMENU]);
        app.on_key(&ev(VK_OEM_MINUS, 1210), true);
        system(&[]);
        app.on_key(&ev(VK_OEM_MINUS, 1220), false);
        app.outbox.clear();
        app.on_physical_key_up(VK_RMENU, 1100); // WM_INPUT for the first release, handled late
        app.on_key(&ev(VK_OEM_MINUS, 1300), true);
        assert_eq!(typed(&app.outbox), "—", "RAlt is still held");
    }

    /// Another app's injected key, held back behind a batch, keeps its own tag and isn't
    /// handled a second time when it comes back.
    #[test]
    fn held_back_foreign_keys_keep_their_tag() {
        let mut app = app(DASHES);
        hook(&mut app, VK_RMENU, true);
        system(&[VK_RMENU]);
        hook(&mut app, VK_OEM_MINUS, true);
        system(&[]);
        let theirs = KBDLLHOOKSTRUCT { vkCode: VK_SPACE as u32, scanCode: 0x39, flags: LLKHF_INJECTED, time: 0, dwExtraInfo: 0xA11 };
        assert_eq!(app.hook_event(&theirs, true), (true, false));
        assert_eq!(unsafe { app.outbox.last().unwrap().Anonymous.ki.dwExtraInfo }, 0xA11);
        app.outbox.clear();
        // The re-sent copy comes back through the hook: passed on untouched.
        assert_eq!(app.hook_event(&theirs, true), (false, false));
        assert!(app.replayed.is_empty());
    }

    /// With the queue full, a key whose key-down is still queued keeps its key-up queued too.
    #[test]
    fn full_queue_never_splits_a_key_press() {
        let mut app = app(DASHES);
        hook(&mut app, VK_RMENU, true);
        system(&[VK_RMENU]);
        hook(&mut app, VK_OEM_MINUS, true);
        system(&[]);
        assert!(hook(&mut app, VK_W, true).0, "W down held back");
        while app.outbox.len() < 200 {
            app.outbox.push(key_event(VK_F24, true));
        }
        assert!(hook(&mut app, VK_A, true) == (false, false), "full: new keys pass through");
        assert!(hook(&mut app, VK_W, false).0, "W up must follow its queued down");
        assert_eq!(ki(&app.outbox).last(), Some(&(VK_W, false)));
    }

    /// Raw Input's copy of an earlier key-up arrives after the key was pressed again: ignore it.
    #[test]
    fn late_physical_key_up_does_not_release_a_new_press() {
        let mut app = app("[[bind]]\nkeys = \"CapsLock\"\nkey = \"LCtrl\"\n");
        let k = KBDLLHOOKSTRUCT { vkCode: VK_CAPITAL as u32, scanCode: 0, flags: 0, time: 5000, dwExtraInfo: 0 };
        app.on_key(&k, true);
        app.outbox.clear();
        app.on_physical_key_up(VK_CAPITAL, 4990); // an up from before this press
        assert!(app.outbox.is_empty() && app.active.contains_key(&VK_CAPITAL));
        app.on_physical_key_up(VK_CAPITAL, 5200); // this press's own (missed) up
        assert_eq!(ki(&app.outbox), [(VK_LCONTROL, false)]);
    }

    /// The hook missed a remapped key's key-up (timed out by Windows): Raw Input still sees it,
    /// and the target key must be released rather than stay stuck down.
    #[test]
    fn missed_key_up_of_a_remap_is_recovered() {
        let mut app = app("[[bind]]\nkeys = \"CapsLock\"\nkey = \"LCtrl\"\n");
        key(&mut app, VK_CAPITAL, true);
        // (CapsLock's key-up never reaches the hook.)
        app.on_physical_key_up(VK_CAPITAL, 0);
        assert_eq!(ki(&std::mem::take(&mut app.outbox)), [(VK_LCONTROL, false)]);
        assert!(app.active.is_empty() && !app.held.contains(&true));
        // CapsLock works normally again.
        let (swallowed, inputs) = key(&mut app, VK_CAPITAL, true);
        assert!(swallowed && ki(&inputs) == [(VK_LCONTROL, true)]);
    }

    /// A text shortcut's key-up got lost: the next plain press of that key must not be eaten.
    #[test]
    fn missed_key_up_of_a_text_shortcut_is_recovered() {
        let mut app = app(DASHES);
        key(&mut app, VK_RMENU, true);
        system(&[VK_RMENU]);
        key(&mut app, VK_OEM_MINUS, true);
        system(&[]);
        key(&mut app, VK_RMENU, false);
        // Without recovery, '-' stays "active" and every later plain '-' is swallowed.
        app.on_physical_key_up(VK_OEM_MINUS, 0);
        let (swallowed, inputs) = key(&mut app, VK_OEM_MINUS, true);
        assert!(!swallowed && inputs.is_empty());
    }

    /// A modifier we released inside Windows lost its real key-up: it must stop counting as held,
    /// or "RAlt+-" keeps firing on a plain '-' until restart.
    #[test]
    fn missed_key_up_of_a_released_modifier_is_recovered() {
        let mut app = app(DASHES);
        key(&mut app, VK_RMENU, true);
        system(&[VK_RMENU]);
        assert_eq!(typed(&key(&mut app, VK_OEM_MINUS, true).1), "—");
        system(&[]); // we released RAlt in Windows
        key(&mut app, VK_OEM_MINUS, false);
        // (RAlt's key-up never reaches the hook.)
        app.on_physical_key_up(VK_RMENU, 0);
        let (swallowed, inputs) = key(&mut app, VK_OEM_MINUS, true);
        assert!(!swallowed && inputs.is_empty(), "plain '-' must not type —");
    }

    /// Raw Input also reports key-ups the hook did see (and passed on); those change nothing.
    #[test]
    fn physical_key_up_the_hook_saw_is_harmless() {
        let mut app = app(DASHES);
        key(&mut app, VK_RMENU, true);
        system(&[VK_RMENU]);
        key(&mut app, VK_OEM_MINUS, true);
        system(&[]);
        key(&mut app, VK_OEM_MINUS, false);
        // RAlt still physically held (released only in Windows); a different key's raw up:
        app.on_physical_key_up(VK_SPACE, 0);
        assert_eq!(typed(&key(&mut app, VK_OEM_MINUS, true).1), "—", "still held: fires again");
        key(&mut app, VK_OEM_MINUS, false);
        key(&mut app, VK_RMENU, false);
        app.on_physical_key_up(VK_RMENU, 0); // the raw copy of the up the hook already handled
        assert!(app.outbox.is_empty() && !app.held.contains(&true));
    }
}
