# Slow keyboard hooks from other apps (RDR2 / Social Club)

## Symptom

While Red Dead Redemption 2 runs (especially minimised), typing lags everywhere. With Glyphkey
running too, Glyphkey stopped working, even in-game, and stayed broken until it was restarted.
Rockstar's Social Club overlay is the likely source of the slow keyboard hook. The tests below
use a deliberately slow hook in its place.

## Cause

Glyphkey used to call `SendInput` from inside its `WH_KEYBOARD_LL` callback. `SendInput` returns
only after every hook in the chain has handled the injected events. Meanwhile Windows keeps
calling our hook, nested inside that `SendInput`, for the keys queued behind them, and those
nested calls inject more.

With a 250–300 ms hook next to ours, single callbacks ran for 1.2–14 s. Three things went wrong:

- Keys were reordered: Shift+F16 typed after a shortcut overtook its "—" in 10 of 12 taps.
- Remapped keys were left pressed.
- In one run the backlog never drained: Glyphkey was still losing shortcuts after the slow hook
  had exited.

## Fix

- **The hook only decides and queues.** It appends the events to inject to `App::outbox`, posts
  `WM_FLUSH` to the tray window and returns, in about 0.1–0.2 ms. The message loop calls
  `SendInput`. The 1-second timer also flushes, in case a post is ever lost.
- **Order is kept.** While a batch is waiting to be sent (or being sent), every other key,
  modifiers included, is swallowed and re-sent behind it, tagged with `MARKER`. So "RAlt+-, then
  Shift+A" still reaches the app as "—A". While a batch is pending:
  - modifier state is taken from what the hook has seen, not from `GetAsyncKeyState` (Windows
    hasn't seen the queued keys yet);
  - keys pass straight through again if more than 128 are queued.
- **Missed key-ups recover on their own.** Glyphkey also listens to Raw Input (`RIDEV_INPUTSINK`).
  A key swallowed by a low-level hook produces no `WM_INPUT`; a key passed on does (checked: 0/10
  vs 10/10). Our hook swallows the key-ups of the keys it handles, so if Raw Input reports one, the
  hook missed it. Glyphkey then:
  - releases a remap's target, which used to stay stuck down;
  - stops treating that key as held, which used to swallow it for good;
  - stops counting a modifier it released on purpose as held.

  A Raw Input key-up older than the hook's latest press of that key is ignored.
- The per-minute hook reinstall stays as before.
- **Trade-off:** keys held back to keep the order are re-sent with `SendInput`, so apps receive
  them as injected input (no device). A game that ignores injected input can miss keys typed in
  that window: normally milliseconds, but up to a few seconds while a slow hook delays the batch.
  Keys injected by other apps keep their own `dwExtraInfo` tag when re-sent.

## Reproducing it

`examples/hookbench.rs` runs the benchmark. It only slows down *injected* keys and swallows all
test traffic, so the foreground app doesn't receive it. Stop any running Glyphkey first, because of
the single-instance mutex.

```powershell
cargo build --release
cargo build --release --example hookbench
# args: <glyphkey.exe> <delay_ms> <slow hook above Glyphkey: 0|1> <taps per phase> <gap_ms>
target\release\examples\hookbench.exe target\release\glyphkey.exe 250 1 12 3000
```

There are two phases: phase A with a hook that sleeps `delay_ms` per injected key, and phase B
after that hook is killed. In each phase it taps:

- F13, bound in a throwaway config to type "—";
- Shift+F16, right after F13;
- F14, remapped to F15.

To trace hook timing, set `GLYPHKEY_TRACE=1` before starting Glyphkey. It appends every hook call,
`SendInput`, hook reinstall and Raw Input key-up to `%TEMP%\glyphkey-trace.log`. The hook only
writes to a preallocated buffer; the 1-second timer writes the file. The log records every key typed,
passwords included, and keeps growing: turn tracing off and delete the file when done.

Caveats:

- While the slow hook is busy with test keys, real keys typed at the same moment also wait behind
  it, up to about 1 s.
- On this PC Windows gives up waiting on a hook after about 300 ms. Above that, the slow hook gets
  timed out and the hooks after it miss events, so the counts become unreliable. Hence 250 ms below.

## Results (2026-11-29, Windows 11 26H2, RDR2 running in the background)

A 250 ms slow hook, 12 taps per phase, 3 s apart. "Callback" is time spent inside our own hook
callback, not counting `CallNextHookEx`.

| build | slow hook | phase A | phase B (slow hook gone) | longest callback |
|---|---|---|---|---|
| before | above Glyphkey | 12/12 "—"; **Shift+F16 overtook "—" 10×** | 12/12 | **2 003 ms** |
| after | above Glyphkey | 12/12, in order | 12/12 | 0.21 ms |
| before | below Glyphkey | 12/12, in order | 12/12 | **1 753 ms** |
| after | below Glyphkey | 12/12, in order | 12/12 | 0.09 ms |
| before / after | none (0 ms), 2 runs each | 15/15 | 15/15 | — / 0.12 ms |

Earlier runs at 300 ms, at the edge of the timeout:

- **Before:** one run had a 13.9 s callback, lost 4 of 15 shortcuts *after* the slow hook was gone,
  and left 2 remapped presses unreleased.
- **After:** every run was 15/15 in both phases, with callbacks under 0.25 ms.

The "—" arrives about one or two of the slow hook's delays late: 500 ms with the slow hook below
Glyphkey, about 1.75 s above it under this load. That is the slow hook's own cost and Glyphkey
can't avoid it. When the slow hook gets more keys than it can handle, the new build keeps every key
in order, but late.

## Not verified yet

- **Physical keys.** The benchmark only injects keys. Raw Input ignores injected keys (they have no
  device), so its missed-key-up recovery is covered by unit tests and the premise check above, not
  by a live run. To check by hand, start the new build with `GLYPHKEY_TRACE=1` and press RAlt+-.
  The log should show a `raw key-up vk=0xa5` for Right Alt and none for `-` (0xbd), which Glyphkey
  swallowed.
- **Rockstar's own hook.** How slow it actually is wasn't measured on its own.
