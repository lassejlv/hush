# Hush

Paste a screenshot and Hush finds the emails, phone numbers, card numbers, IBANs, CPR numbers,
IP addresses, passwords and API keys in it and hides them. Drag over anything else to hide it
too, pick Blur, Pixelate or Black, tune the strength, then copy or save the result.

Everything runs on this machine. Text is read by [ocrs](https://github.com/robertknight/ocrs), a
pure-Rust OCR engine, with its two models built into the binary (`models/`, from the ocrs
project). The UI is [Rune](https://github.com/anomalyco/rune) with rune-kit, pinned to `dev`
commit `fa69e1fa8449a97da6b56feffa7482f19ca32d8f` (2026-12-03).

```sh
cargo run --release
```

## Using it

| Do | How |
| --- | --- |
| Bring in an image | Ctrl+V (⌘V on macOS), drop a file on the window, or Open image (Ctrl+O) |
| Check what was found | The list on the left, masked; hover a row to outline its spot on the picture |
| Leave a finding visible | The eye on its row |
| Hide another area | Drag on the picture |
| Move or resize an area | Drag it, or drag its corner handle once selected |
| Remove an area | The × on its row, or select it and press Delete |
| Undo | Ctrl+Z |
| Copy the result | Copy, or Ctrl+C |
| Save the result | Save, or Ctrl+S (falls back to ~/Pictures when there's no file dialog) |
| Turn translucency off or on | Right-click anywhere, then Translucent window (remembered) |

The window is translucent: the desktop behind it shows through blurred (vibrancy on macOS,
Acrylic on Windows 11, compositor blur on Wayland). Where nothing can blur it (X11, or
reduce transparency turned on in the system settings) it stays solid.

Black is the only style that can never be undone by someone else. Low-strength blur and large
pixel blocks over short text can sometimes be reversed, so keep the strength up for anything
that matters.

## How detection works

1. **OCR.** The detection model takes a fixed 600×800 input, so a larger picture is read in
   overlapping full-resolution tiles whose text masks are merged, and blank tiles are skipped.
   A picture over 2000 px is tried at half size first and read again in full when its text
   turns out small (a 1x screenshot on a big display).
2. **Rows.** Pieces of one row that OCR split at a tile seam are joined back, so an email
   crossing a seam is hidden whole.
3. **Patterns** (`src/scan.rs`): emails, phone numbers (8–15 digits, not dates), card numbers
   (Luhn-checked), IBANs (mod-97-checked), Danish CPR numbers, US SSNs, IPv4 addresses, known key
   formats (OpenAI, Anthropic, Stripe, GitHub, GitLab, AWS, Slack, Google, Hugging Face, npm),
   JWTs, the value after `password:`/`token=`/`kodeord:` and similar, and long mixed-case
   tokens. Each match is covered from its characters' own boxes, padded a little.

`hush --scan shot.png` prints what it would hide without opening a window.

## Developing

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo run -- --list-scenes
cargo run -- --snap out/found.png --scene found --theme dark --scale 2
cargo run -- --script scripts/drop-and-mark.json --snap out/after.png --at mark:end --scale 2
cargo run --example fixture -- --snap assets/sample.png --scale 2 --theme light
```

Debug builds compile dependencies with optimisations so OCR stays quick while developing.

## macOS packages

`scripts/package/macos.sh` builds a universal (Apple silicon and Intel) `Hush.app`, a DMG and a
ZIP in `target/release/bundle`, signed ad hoc. With `APPLE_SIGN_IDENTITY` and `APPLE_TEAM_ID` set
it signs with Developer ID, and `APPLE_NOTARIZE=1` (plus `APPLE_NOTARY_KEY`,
`APPLE_NOTARY_KEY_ID`, `APPLE_NOTARY_ISSUER_ID`) notarizes and staples the app and the DMG.

The macOS workflow packages every push and pull request ad hoc. Publishing a GitHub release, or
running the workflow by hand with *sign* ticked, signs and notarizes with Developer ID; a release
also gets the DMG, ZIP and checksums attached. That uses the `APPLE_TEAM_ID` repository variable
and the `APPLE_CERTIFICATE_P12_BASE64`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_NOTARY_KEY_P8_BASE64`,
`APPLE_NOTARY_KEY_ID` and `APPLE_NOTARY_ISSUER_ID` secrets.
On Linux, building needs `libxkbcommon-dev` and `libwayland-dev`, and a window needs
`libxkbcommon-x11-0`, `libxcursor1` and a Vulkan driver.
