//! Opt-in diagnostics for hook timing: set GLYPHKEY_TRACE=1 before starting Glyphkey and it
//! appends one line per hook call (and per hook reinstall / SendInput) to
//! %TEMP%\glyphkey-trace.log, flushed once a second from the message loop.
//!
//! The hook only copies a fixed-size record into a preallocated ring, so tracing doesn't add
//! allocation or file I/O to the hook path; off, it's a single bool check.
//!
//! The log records the virtual key of every key typed (passwords included) and grows until deleted,
//! so turn tracing off and delete the file when done.

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::sync::OnceLock;
use std::time::Instant;

#[derive(Clone, Copy, Default)]
pub struct Rec {
    pub what: u8,     // b'k' hook call, b'i' hook (re)installed, b's' SendInput, b'r' Raw Input key-up
    pub at_us: u64,   // since start
    pub vk: u32,
    pub flags: u32,
    pub ours: bool,   // carried our MARKER
    pub down: bool,
    pub swallow: bool,
    pub n: u32,       // inputs queued / sent
    pub late_ms: u32, // how long after the event's timestamp the hook got it
    pub cb_us: u32,   // time in our own decision code
    pub next_us: u32, // time in CallNextHookEx (the hooks after ours)
}

const CAP: usize = 4096;

thread_local! {
    static RING: RefCell<Vec<Rec>> = RefCell::new(if enabled() { Vec::with_capacity(CAP) } else { Vec::new() });
    static DROPPED: Cell<u32> = const { Cell::new(0) };
}

static START: OnceLock<Instant> = OnceLock::new();

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("GLYPHKEY_TRACE").is_some_and(|v| v != "0"))
}

pub fn now_us() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}

pub fn push(r: Rec) {
    if !enabled() {
        return;
    }
    RING.with(|ring| {
        let Ok(mut ring) = ring.try_borrow_mut() else { return };
        if ring.len() < CAP {
            ring.push(r);
        } else {
            DROPPED.with(|d| d.set(d.get() + 1));
        }
    });
}

/// Writes out what was recorded since the last flush. Called from the message loop, not the hook.
pub fn flush() {
    if !enabled() {
        return;
    }
    let recs: Vec<Rec> = RING.with(|ring| ring.try_borrow_mut().map(|mut r| r.drain(..).collect()).unwrap_or_default());
    let dropped = DROPPED.with(|d| d.replace(0));
    if recs.is_empty() && dropped == 0 {
        return;
    }
    let path = std::env::temp_dir().join("glyphkey-trace.log");
    let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) else { return };
    let mut out = String::new();
    for r in recs {
        let t = r.at_us as f64 / 1000.0;
        match r.what {
            b'k' => out.push_str(&format!(
                "{t:10.1} key vk={:#04x} {} flags={:#x}{} {} n={} late={}ms cb={}us next={}us\n",
                r.vk,
                if r.down { "down" } else { "up  " },
                r.flags,
                if r.ours { " ours" } else { "" },
                if r.swallow { "SWALLOW" } else { "pass" },
                r.n,
                r.late_ms,
                r.cb_us,
                r.next_us
            )),
            b'i' if r.vk == 1 => out.push_str(&format!("{t:10.1} raw input registered ok={}\n", r.n)),
            b'i' => out.push_str(&format!("{t:10.1} hook installed ok={}\n", r.n)),
            b's' => out.push_str(&format!("{t:10.1} SendInput sent {} of {} inputs, took {}us\n", r.vk, r.n, r.cb_us)),
            b'r' => out.push_str(&format!("{t:10.1} raw key-up vk={:#04x}\n", r.vk)),
            _ => {}
        }
    }
    if dropped > 0 {
        out.push_str(&format!("(ring full, {dropped} records dropped)\n"));
    }
    let _ = f.write_all(out.as_bytes());
}
