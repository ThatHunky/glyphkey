# Glyphkey

English · [Українська](README.md)

A small Windows tray app that puts your own actions on key combinations: type characters and snippets, remap keys, or send shortcuts.

It started because I wanted Right Alt + `-` to type an em dash, and the HATOR keyboard software can't do that (the best it offers is an Alt+0151 macro).

It works with any keyboard, because it listens to Windows input rather than the keyboard itself, and in any layout, because it looks at physical keys.

## Install

Download `Glyphkey-<version>-x64.msi` and run it. There's one installer for every language, and it speaks your Windows display language. You can choose the install folder, and the last page has a "Launch Glyphkey" checkbox.

On first run the getting-started guide opens by itself. Later you can find it in the tray menu.

Seven languages are included: English, Ukrainian, Spanish, Portuguese, French, German and Polish. The app follows Windows by default; pick another under "Language" in the tray menu. The guide opens in the same language.

## Build

Just the exe:

```powershell
cargo build --release
.\target\release\glyphkey.exe
```

The installer, into `dist\`:

```powershell
.\installer\build.ps1
```

This needs PowerShell 7 and WiX 5 with the UI and Util extensions; the install commands are at the top of `installer\build.ps1`. The script builds the installer once per language, then folds them into one MSI as embedded language transforms.

There's no window, only a tray icon. On first run it creates its config here:

```
%APPDATA%\glyphkey\config.toml
```

To stop it, quit from the tray menu, or:

```powershell
glyphkey.exe --stop
```

## Config

Each `[[bind]]` is a key combination (`keys`) and one action. Save the file and it applies within a second, no restart needed.

```toml
[[bind]]
keys = "RAlt+-"
text = "—"

[[bind]]
keys = "RAlt+Shift+'"
text = "«»"
cursor = -1   # puts the cursor between the quotes

[[bind]]
keys = "CapsLock"
key = "Esc"

[[bind]]
keys = "F13"
combo = "Win+Shift+S"
```

There are three actions:

- `text` types any text, even a whole snippet; `\n` is Enter
- `key` turns one key into another, and holding it works too
- `combo` sends a shortcut

A combination fires only with exactly the modifiers it lists, so `RAlt+-` doesn't fire on RAlt+Shift+-; that needs its own bind. The full list of key names is in the comments of the config itself.

If the config has a mistake, a notification says what's wrong, and the previous shortcuts keep working.

## Tray menu

Pause, edit shortcuts, open the config folder, reload, getting started, language, start with Windows, and quit. While paused, the icon turns grey.

## HATOR tip

In HATOR Sync you can put F13–F24 on the Fn layer. Regular keyboards don't have those keys, so nothing else uses them. Then bind them to anything in Glyphkey: you get dedicated hardware buttons without reverse-engineering the keyboard's protocol.

## Limitations

It can't type into windows running as administrator unless Glyphkey runs as administrator too. That's a Windows rule and applies to every tool like this.

It doesn't work on the lock screen.

After a shortcut fires, modifiers you're still holding stop applying: after RAlt+Shift+- the next letter is lowercase until you press Shift again. That's on purpose: putting them back made Ctrl stick on AltGr layouts such as Ukrainian (Enhanced).

If you run the exe without the installer, move it somewhere permanent before turning on "Start with Windows", because autostart points at the exact file that's running.

## Translations

App text lives in `locales/`, one file per language; the guide's in `docs/tutorial.html`, the installer's in `installer/loc/`.

To add a language: copy `locales/en.toml` and translate it, add a line to `SOURCES` in `src/i18n.rs`, add a section to the guide and a `.wxl` for the installer. The tests fail if a language is missing a string or the guide's menu names don't match the app.

The translations weren't written by native speakers, so if something reads oddly, PRs are welcome.

## Icon

Drawn by a script with no dependencies:

```powershell
python tools/make_icon.py
```

It rewrites the icons and installer images in `assets/`, and `build.rs` embeds the icons in the exe.
