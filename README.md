# ColdSteel

<p align="center">
  <img src="assets/social/coldsteel-readme-banner.png" alt="ColdSteel: native Linux control and PipeWire mixer for SteelSeries Arctis headsets" width="100%">
</p>

<p align="center">
  <a href="https://github.com/distantsoil/ColdSteel/releases/latest/download/coldsteel-windows-x86_64-setup.exe"><img src="assets/buttons/download-windows.svg" alt="Download the signed ColdSteel installer for Windows" height="56"></a>
  <a href="#install-on-linux"><img src="assets/buttons/install-linux.svg" alt="Install ColdSteel on CachyOS, Arch and other Linux systems" height="56"></a>
  <a href="#install-on-macos"><img src="assets/buttons/install-macos.svg" alt="Install ColdSteel on macOS (unsigned)" height="56"></a>
</p>

<p align="center">
  <a href="https://github.com/sponsors/distantsoil"><img src="assets/buttons/github-sponsors.svg" alt="Sponsor on GitHub" height="30"></a>
  <a href="https://ko-fi.com/distantsoil"><img src="assets/buttons/ko-fi.svg" alt="Support me on Ko-fi" height="30"></a>
  <a href="https://donate.stripe.com/00wfZg3Hhgk3bV5eFw3Je00"><img src="assets/buttons/stripe.svg" alt="Donate with Stripe" height="30"></a>
</p>

<p align="center">
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/built_with-Rust-b7410e?logo=rust" alt="Built with Rust"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="License: MIT"></a>
  <a href="#platform-status"><img src="https://img.shields.io/badge/platform-Linux_first-333?logo=linux&logoColor=white" alt="Linux first"></a>
  <a href="https://github.com/distantsoil/ColdSteel"><img src="https://img.shields.io/badge/source-GitHub-181717?logo=github" alt="ColdSteel on GitHub"></a>
</p>

ColdSteel controls SteelSeries Arctis headsets and mixes game, chat, media, and
microphone audio through PipeWire. The desktop app, command line, and mixer
daemon ship as one native Rust binary.

Linux is the primary platform. Windows and macOS builds are in testing, with
per-app volume in place of the PipeWire mixer.
ColdSteel keeps settings in local JSON files, requires no account, and sends no
telemetry. It is an independent project, not affiliated with or endorsed by
SteelSeries.

[Hardware](#supported-hardware) | [Features](#features) | [Install](#install-on-linux) | [Commands](#command-line) | [Platforms](#platform-status) | [Limits](#limits-and-known-issues)

## Supported hardware

| Device | What works |
| --- | --- |
| Arctis Nova Pro Wireless base station (USB `1038:12e0`, `1038:12e5`, `1038:225d`) | Headset settings, batteries, dial, OLED and the mixer |
| Arctis Nova 1 (3.5 mm or USB DAC) | Mixer only |
| Any other headset with a PipeWire output | Mixer only |

Headset controls talk to the Nova Pro Wireless base station over USB HID. The
mixer works with any PipeWire output, so it does not need an Arctis headset.
Run `coldsteel devices` to list the SteelSeries devices it finds and their
support level.

## Features

![ColdSteel Home page with battery status, noise control, mixer levels, active setup and instant replay](assets/screenshots/home.png)

### PipeWire mixer

ColdSteel creates Game, Chat, Media, and Aux outputs in PipeWire and mixes
them into a chosen headset or speakers. Each channel has its own volume, and
app routing persists between sessions.

![Audio page with Master, Game, Chat, Media, Aux and Mic faders, app routing, and the ChatMix slider](assets/screenshots/audio.png)

The base-station dial balances Game against Chat or controls the selected
output volume. Volume mode suits a 3.5 mm line-out feeding monitors.

- Game, Media, and Aux support spatial audio through PipeWire's SOFA HRTF
  renderer, falling back to stereo EQ without a SOFA file.
- Microphone noise suppression uses RNNoise when the optional
  `noise-suppression-for-voice` plugin is installed.

### Headset controls and OLED

The Engine page changes settings on the Nova Pro Wireless base station:
ten-band EQ, volume, gain, sidetone, microphone level, noise control, and auto
power-off. It also reports the headset battery and the spare battery in the
base station.

![Engine page with the ten-band equalizer, volume, gain, sidetone and microphone controls](assets/screenshots/engine.png)

You can draw uppercase text or a PBM image on the base-station OLED, restore
the SteelSeries screen, and show GameSense-style game events there.

### Channel presets

Profiles (called `preset` on the command line) are per-channel sound presets.
Start from a built-in preset, adjust the EQ, and save your own. The preset
library imports and exports as JSON.

![Profiles page with the Game channel presets and a parametric equalizer curve](assets/screenshots/profiles.png)

### Game-triggered setups

A setup (called `profile` on the command line) saves the mixer and optionally
the headset settings. Link it to a process name; ColdSteel applies it when that
process starts and restores the previous mixer state when the process exits.
Headset settings are not restored automatically.

![Setups page with a saved setup that is active because Firefox is open](assets/screenshots/setups.png)

### Instant replay

Instant replay keeps a rolling recording through `gpu-screen-recorder` with
configurable pre-roll and post-roll. Clips can be browsed and played in the app
using `ffmpeg` and `ffplay`.

![Replay page with buffer length, frame rate and folder settings, saved clips and the built-in player](assets/screenshots/replay.png)

The buffer is manual (there is no game detection): Alt+F10 saves a clip while
the ColdSteel window is focused, or bind `coldsteel replay save` as a global
shortcut in your desktop's keyboard settings. On Wayland, the first start asks
for screen-capture permission.

### Web panel

The web panel puts the headset, mixer and setup controls in a browser, with
large controls for touchscreens. It is off by default. Turn it on in
**Settings > Desktop > Web panel**, or run `coldsteel serve --open` without the
desktop app. By default only the same computer can open it.

Phones and tablets show it as tabs. **Live** holds only the battery levels and
the mixer, with a mute button for the output, each channel and the microphone.

To use it from a phone or tablet, also turn on **Allow paired phones and
tablets on this network**, choose **Pair a device**, then open the address shown
and enter the code. Each code pairs one device and expires after 5 minutes.
Devices stay paired until you remove them, one at a time or all at once, in the
same place. The connection is plain HTTP, so use this only on a network you
trust, and allow ColdSteel through the computer's firewall if a device cannot
connect. `coldsteel serve` never accepts other devices.

## Install on Linux

You need a PipeWire session with `pipewire-pulse` and WirePlumber.

### CachyOS and Arch Linux

Download the package for x86-64 and install it:

```bash
curl -fLO https://github.com/distantsoil/ColdSteel/releases/latest/download/coldsteel-linux-x86_64.pkg.tar.zst
sudo pacman -U coldsteel-linux-x86_64.pkg.tar.zst
systemctl --user enable --now coldsteel-mixer.service
```

This installs the binary, a desktop entry, a udev rule for base-station access
and a systemd user service for the mixer. Install `gpu-screen-recorder` for
instant replay and `noise-suppression-for-voice` for microphone noise
suppression.

To upgrade, run the first two commands again. The in-app updater does not
replace package-managed binaries. ColdSteel is not in the AUR yet.

To build the package yourself, or on ARM:

```bash
sudo pacman -S --needed base-devel git
git clone https://github.com/distantsoil/ColdSteel.git
cd ColdSteel/packaging/arch
makepkg -si
```

### Build from source

Use Rust 1.89 or newer. On Debian or Ubuntu, install the build dependencies:

```bash
sudo apt install pkg-config libfontconfig1-dev libwayland-dev \
  libxkbcommon-dev libx11-dev libxcursor-dev libxi-dev libxrandr-dev \
  libmysofa-dev
```

Build and install the binary and udev rule:

```bash
git clone https://github.com/distantsoil/ColdSteel.git
cd ColdSteel
cargo build --release --locked
install -Dm755 target/release/coldsteel ~/.local/bin/coldsteel
sudo install -m644 packaging/udev/70-coldsteel.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=hidraw
```

Then enable the mixer daemon for your user:

```bash
mkdir -p ~/.config/systemd/user
cp packaging/systemd/coldsteel-mixer.user.service \
  ~/.config/systemd/user/coldsteel-mixer.service
systemctl --user daemon-reload
systemctl --user enable --now coldsteel-mixer.service
```

The service expects `~/.local/bin/coldsteel`. Edit `ExecStart` if you installed
the binary elsewhere.

### Verify a release

Release binaries and `SHA256SUMS` are signed with
[Minisign](https://jedisct1.github.io/minisign/). The public key is
`packaging/coldsteel-minisign.pub` (key ID `83EEC7B77353D0F0`).
`coldsteel update install` downloads the matching `.minisig` file and verifies it
against the public key embedded in the binary before replacing anything.

To check a downloaded binary manually (install `minisign` first if needed):

```bash
minisign -Vm coldsteel-linux-x86_64 -p packaging/coldsteel-minisign.pub
```

## Command line

Open the app with `coldsteel gui`, or start it in the tray with
`coldsteel gui --tray`. Everyday controls are also available as commands:

```bash
# Headset
coldsteel status
coldsteel anc transparency              # off | transparency | anc
coldsteel sidetone 1                    # 0..3
coldsteel mic-gain 5                    # 1..10
coldsteel auto-off 30                   # minutes, or never
coldsteel eq custom -2 0 1 2 0 -1 1 3 2 0
coldsteel display text "COLDSTEEL"
coldsteel display restore

# Mixer
coldsteel mix status
coldsteel mix default game              # default output for new audio
coldsteel mix volume media 60           # 0..100
coldsteel mix balance -30               # -100 = all game, 100 = all chat
coldsteel mix sinks
coldsteel mix target auto               # or a sink name from `mix sinks`
coldsteel mix dial volume               # chatmix | volume
coldsteel mix spatial game on
coldsteel mix mic-noise on

# Presets and setups
coldsteel preset save game "My Game"
coldsteel preset apply game "My Game"
coldsteel profile save "CS2" --match cs2
coldsteel profile apply cs2

# Replay
coldsteel replay config --seconds 60 --post-seconds 5 --fps 60
coldsteel replay on
coldsteel replay save
```

Use `coldsteel --help` or `coldsteel <command> --help` for the rest. If you do
not use the systemd service, run the mixer in the foreground with
`coldsteel mix run`.

Settings, presets and setups are stored in `~/.config/coldsteel/`. Replay clips
go to `~/Videos/ColdSteel` by default.

## Platform status

| | Linux | Windows | macOS |
| --- | --- | --- | --- |
| Status | Primary platform | In testing | In testing |
| Desktop app and tray | Yes | Yes | Yes |
| Headset settings and OLED | Yes | Yes | Yes |
| Game, Chat, Media and Aux volume, ChatMix dial | Yes | Yes | macOS 14.4 or newer |
| Game-triggered setups | Yes | Yes | Yes |
| VU meters | Yes | Yes | Apps ColdSteel is turning down |
| Channel EQ, spatial audio, microphone effects | Yes | No | No |
| Instant replay | Yes | No | No |

Windows and macOS have no virtual outputs. Instead you assign each app to a
channel on the Audio page, and ColdSteel sets that app's volume. The mixer runs
while the app is open, including in the tray, so there is no service to set up.
Apps you have not assigned are left alone. Closing ColdSteel restores the
volumes it changed.

These builds compile and pass their tests on both systems in CI. Per-app volume
still needs testing on real hardware, so please report what you find.

### Install on Windows

Download and run the installer. It installs for your user only and
needs no administrator rights.

<a href="https://github.com/distantsoil/ColdSteel/releases/latest/download/coldsteel-windows-x86_64-setup.exe"><img src="assets/buttons/download-windows.svg" alt="Download the signed ColdSteel installer for Windows" height="56"></a>

The app and installer are code signed. SmartScreen may still warn you about a
new release until enough people have downloaded it; the warning should name a
verified publisher, not "Unknown publisher".

### Install on macOS

Download the DMG for your Mac, open it and drag ColdSteel to Applications:

- [Apple silicon](https://github.com/distantsoil/ColdSteel/releases/latest/download/coldsteel-macos-aarch64.dmg) (M1 or newer)
- [Intel](https://github.com/distantsoil/ColdSteel/releases/latest/download/coldsteel-macos-x86_64.dmg)

**The macOS app is unsigned:** it has no Apple developer certificate and is not
notarized. macOS blocks the first launch, so open it once, then choose **Open
Anyway** under System Settings > Privacy & Security.

The first time you turn an app down, macOS asks for
permission to record system audio. ColdSteel needs it to change one app's
volume, and does not save or send the audio. The change can take up to 40
seconds to apply after you allow it.

### Build on Windows or macOS

Install the MSVC Rust toolchain on Windows or the Rust
toolchain and Xcode command line tools on macOS:

```bash
cargo build --release --locked --bin coldsteel
```

## Limits and known issues

**Does it replace SteelSeries GG?** Only for the features listed here;
ColdSteel cannot update headset firmware.

**Will my other Arctis headset get EQ, ANC or battery controls?** Not yet:
those controls need the Nova Pro Wireless base station. Other headsets can use
the mixer.

**Is every headset command verified?** No: some settings come from community
reverse engineering and have not all been rechecked on real hardware.
ColdSteel clamps values before sending them.

**Does it use the network?** ColdSteel contacts GitHub only when you use the
update controls or run `coldsteel update check` or `install`. Downloads are checked against the
release's SHA-256 file and its Minisign signature using the embedded public
key; a release without a valid signature is not installed.

**The base station is connected but not found.** Reload the udev rules as shown
above and reconnect it. If your system exposes several HID nodes, choose one
with `COLDSTEEL_HIDRAW=/dev/hidrawN`.

**OLED text appears in capitals.** The built-in font is uppercase only. Images
must be PBM and are clipped to 128x64, not scaled.

## Contributing and support

Report bugs and hardware results in
[GitHub issues](https://github.com/distantsoil/ColdSteel/issues). Include your
distribution, headset model and the output of `coldsteel devices`. Before
sending a code change, run:

```bash
cargo test --locked
```

Sponsorship and donations are handled through
[GitHub Sponsors](https://github.com/sponsors/distantsoil),
[Ko-fi](https://ko-fi.com/distantsoil), or
[Stripe](https://donate.stripe.com/00wfZg3Hhgk3bV5eFw3Je00).

## Credits

The protocol and PipeWire work was informed by
[arctis-control](https://github.com/actstorms/arctis-control),
[nova-chatmix-linux](https://github.com/Dymstro/nova-chatmix-linux),
[ggoled](https://github.com/JerwuQu/ggoled),
[Arctis-on-Linux](https://github.com/dfanara/Arctis-on-Linux), and
[Arctis-Sound-Manager](https://github.com/loteran/Arctis-Sound-Manager);
no code was copied from GPL-3 sources.

## License

ColdSteel was created by Mark Crowle-Groves (2026), is available under the
[MIT License](LICENSE), and lives at
[github.com/distantsoil/ColdSteel](https://github.com/distantsoil/ColdSteel).

SteelSeries, Arctis and GameSense are names used by SteelSeries. They appear
here only to describe compatibility.
