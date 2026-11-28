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

use std::cell::RefCell;
use std::collections::HashMap;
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
use windows_sys::Win32::System::Threading::CreateMutexW;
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
    active: HashMap<u16, Held>,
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
    fn release_modifiers_then(&mut self, content: Vec<INPUT>) -> Vec<INPUT> {
        let down: Vec<usize> = (0..MOD_VKS.len()).filter(|&i| (self.key_down)(MOD_VKS[i])).collect();
        let mut out = Vec::new();
        // An Alt or Win released right after its own key-down would open a menu / Start.
        if down.iter().any(|&i| matches!(MOD_VKS[i], VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN)) {
            tap(VK_MASK, &mut out);
        }
        for &i in &down {
            out.push(key_event(MOD_VKS[i], false));
            self.released[i] = true;
        }
        out.extend(content);
        out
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
        self.active
            .drain()
            .filter_map(|(_, h)| match h {
                Held::Remap(to) => Some(key_event(to, false)),
                Held::Swallow => None,
            })
            .collect()
    }

    /// Decides what happens to one key event: (swallow it?, events to send instead).
    fn on_key(&mut self, k: &KBDLLHOOKSTRUCT, down: bool) -> (bool, Vec<INPUT>) {
        if k.dwExtraInfo == MARKER {
            return (false, Vec::new());
        }
        let vk = k.vkCode as u16;

        if let Some(i) = mod_index(vk) {
            // AltGr layouts send a fake Left Ctrl with Right Alt; it isn't a real Ctrl press.
            let altgr_fake_ctrl = vk == VK_LCONTROL && k.scanCode & 0x200 != 0;
            if !altgr_fake_ctrl {
                self.held[i] = down;
                self.released[i] = false;
            }
            return (false, Vec::new());
        }

        if !down {
            return match self.active.remove(&vk) {
                Some(Held::Swallow) => (true, Vec::new()),
                Some(Held::Remap(to)) => {
                    self.set_remapped_modifier(to, false);
                    (true, vec![key_event(to, false)])
                }
                None => (false, Vec::new()),
            };
        }

        // Key-down (or auto-repeat).
        if let Some(Held::Remap(to)) = self.active.get(&vk) {
            return (true, vec![key_event(*to, true)]);
        }
        // Key-ups on the lock screen / UAC desktop never reach the hook (e.g. Win after Win+L).
        // Forget any modifier Windows itself says is up, or every exact-match bind would stop working
        // (except the ones we released on purpose, which are still physically held).
        for (i, &m) in MOD_VKS.iter().enumerate() {
            if self.held[i] && !self.released[i] && !(self.key_down)(m) {
                self.held[i] = false;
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
            return (self.active.contains_key(&vk), Vec::new());
        };
        match &bind.action {
            Action::Key(to) => {
                let to = *to;
                self.active.insert(vk, Held::Remap(to));
                self.set_remapped_modifier(to, true);
                (true, vec![key_event(to, true)])
            }
            Action::Text { text, cursor } => {
                let content = text_inputs(text, *cursor);
                let inputs = self.release_modifiers_then(content);
                self.active.insert(vk, Held::Swallow);
                (true, inputs)
            }
            Action::Combo(mods, key) => {
                let content = combo_inputs(mods, *key);
                let inputs = self.release_modifiers_then(content);
                self.active.insert(vk, Held::Swallow);
                (true, inputs)
            }
        }
    }
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let down = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        if let Some((swallow, inputs)) = with_app(|app| app.on_key(k, down)) {
            if !inputs.is_empty() {
                unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
            }
            if swallow {
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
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
            reload(hwnd, true, true);
            0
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
    if let Some(inputs) = with_app(|a| a.reset_keys()) {
        send(&inputs);
    }
}

static HOOK: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Installs the keyboard hook, replacing the previous one. Windows silently removes a low-level
/// hook that misses its timeout too often (a stalled PC), and never says so, so the timer calls
/// this every minute: the new hook goes in before the old one comes out, so no key is missed.
fn install_hook() -> bool {
    let new = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), GetModuleHandleW(null()), 0) };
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
            active: HashMap::new(),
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
            active: HashMap::new(),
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
        app.on_key(&k, down)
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
}
