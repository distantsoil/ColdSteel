# ColdSteel

<p align="center">
  <img src="assets/social/coldsteel-readme-banner.png" alt="ColdSteel: native Linux control and PipeWire mixer for SteelSeries Arctis headsets" width="100%">
</p>

<p align="center">
  <a href="https://github.com/distantsoil/ColdSteel/releases/latest/download/coldsteel-windows-x86_64-setup.exe"><img src="assets/buttons/download-windows.svg" alt="Download the signed ColdSteel installer for Windows" height="56"></a>
  <a href="#install-on-linux"><img src="assets/buttons/install-linux.svg" alt="Install ColdSteel on CachyOS, Arch and other Linux systems" height="56"></a>
  <a href="#install-on-macos"><img src="assets/buttons/install-macos.svg" alt="Install the signed and notarized ColdSteel app on macOS" height="56"></a>
</p>

<p align="center">
  <a href="https://github.com/sponsors/distantsoil"><img src="assets/buttons/github-sponsors.svg" alt="Sponsor on GitHub" height="30"></a>
  <a href="https://ko-fi.com/distantsoil"><img src="assets/buttons/ko-fi.svg" alt="Support me on Ko-fi" height="30"></a>
  <a href="https://donate.stripe.com/00wfZg3Hhgk3bV5eFw3Je00"><img src="assets/buttons/stripe.svg" alt="Donate with Stripe" height="30"></a>
</p>

<p align="center">
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/built_with-Rust-b7410e?logo=rust" alt="Built with Rust"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-blue" alt="License: AGPL-3.0"></a>
  <a href="#platform-status"><img src="https://img.shields.io/badge/platform-Linux_first-333?logo=linux&logoColor=white" alt="Linux first"></a>
  <a href="https://github.com/distantsoil/ColdSteel"><img src="https://img.shields.io/badge/source-GitHub-181717?logo=github" alt="ColdSteel on GitHub"></a>
</p>

ColdSteel controls SteelSeries Arctis headsets and mixes game, chat, media and
microphone audio. It is one native Rust binary with a desktop app and a command
line. Linux is the primary platform; Windows and macOS are in testing.

No account and no telemetry. ColdSteel is independent, not affiliated with or
endorsed by SteelSeries.

[Hardware](#supported-hardware) | [Features](#features) | Install: [Linux](#install-on-linux), [Windows](#install-on-windows), [macOS](#install-on-macos) | [Commands](#command-line) | [Platforms](#platform-status) | [Limits](#limits-and-known-issues)

## Supported hardware

| Device | What works |
| --- | --- |
| Arctis Nova Pro Wireless base station (USB `1038:12e0`, `1038:12e5`, `1038:225d`) | Headset settings, batteries, dial, OLED and the mixer |
| Arctis Nova 1 (3.5 mm or USB DAC) | Mixer only |
| Any other headset with a PipeWire output | Mixer only |

`coldsteel devices` lists the SteelSeries devices it finds and what each supports.

## Features

![ColdSteel Home page with battery status, noise control, mixer levels, active setup and instant replay](assets/screenshots/home.png)

### PipeWire mixer

ColdSteel adds Game, Chat, Media and Aux outputs to PipeWire and mixes them into
your headset or speakers. Each has its own volume, and app routing is remembered.

![Audio page with Master, Game, Chat, Media, Aux and Mic faders, app routing, and the ChatMix slider](assets/screenshots/audio.png)

- The base-station dial balances Game against Chat, or sets the output volume.
- Mute leaves the fader where you set it. Unmuting at 0% stays silent.
  Setups remember channel mutes. Master and Mic use the system's mute
  controls where available, independently of the headset's own mic button.
- Game, Media and Aux support spatial audio with a SOFA file, and stereo EQ
  without one.
- Microphone noise suppression needs the optional `noise-suppression-for-voice`
  plugin.

### Headset controls and OLED

The Engine page sets the ten-band EQ, volume, gain, sidetone, microphone level,
noise control and auto power-off on the Nova Pro Wireless. It also shows the
charge of the headset battery and the spare.

![Engine page with the ten-band equalizer, volume, gain, sidetone and microphone controls](assets/screenshots/engine.png)

The base-station OLED can show your own text or image, or GameSense-style game
events.

### Channel presets

Profiles (`preset` on the command line) are sound presets for one channel. Start
from a built-in one, adjust the EQ and save your own. They import and export as
JSON.

![Profiles page with the Game channel presets and a parametric equalizer curve](assets/screenshots/profiles.png)

### Game-triggered setups

A setup (`profile` on the command line) saves the mixer and, optionally, the
headset settings. Link it to a program and it applies when the program starts.
The previous mixer state returns on exit; headset settings do not.

![Setups page with a saved setup that is active because Firefox is open](assets/screenshots/setups.png)

### Instant replay

Instant replay keeps a rolling recording through `gpu-screen-recorder`. Browse
and play clips in the app with `ffmpeg` and `ffplay`.

![Replay page with buffer length, frame rate and folder settings, saved clips and the built-in player](assets/screenshots/replay.png)

Start the buffer yourself; ColdSteel does not detect games. Alt+F10 saves a clip
while its window is focused. For a global shortcut, bind `coldsteel replay save`
in your desktop settings. Wayland asks for screen-capture permission the first
time.

### Web panel

Control the headset, mixer and setups from a browser, with large controls for
touchscreens. Phones and tablets get tabs; **Live** has just the batteries, mixer
and mute buttons.

The panel is off by default. Turn it on in **Settings > Desktop > Web panel**.
At first only the same computer can open it. To add a phone or tablet:

1. Turn on **Allow paired phones and tablets on this network**.
2. Choose **Pair a device**, open the address shown and enter the code within
   5 minutes.

Devices stay paired until you remove them there. The connection is plain HTTP, so
use it only on a network you trust. If a device cannot connect, allow ColdSteel
through the computer's firewall.

`coldsteel serve --open` runs the panel without the desktop app, for the same
computer only.

## Install on Linux

You need a PipeWire session with `pipewire-pulse` and WirePlumber.

### CachyOS and Arch Linux

On x86-64:

```bash
curl -fLO https://github.com/distantsoil/ColdSteel/releases/latest/download/coldsteel-linux-x86_64.pkg.tar.zst
sudo pacman -U coldsteel-linux-x86_64.pkg.tar.zst
systemctl --user enable --now coldsteel-mixer.service
```

To upgrade, run the first two commands again. Install `gpu-screen-recorder` for
instant replay and `noise-suppression-for-voice` for microphone noise
suppression. ColdSteel is not in the AUR yet.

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
  libxkbcommon-dev libxkbcommon-x11-dev libx11-dev libx11-xcb-dev \
  libxcursor-dev libxi-dev libxrandr-dev libmysofa-dev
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

If you installed the binary elsewhere, edit `ExecStart` in that file.

### Verify a release

Release files are signed with [Minisign](https://jedisct1.github.io/minisign/),
key ID `83EEC7B77353D0F0`. `coldsteel update install` checks the signature for
you. To check a download yourself:

```bash
minisign -Vm coldsteel-linux-x86_64 -p packaging/coldsteel-minisign.pub
```

## Command line

`coldsteel gui` opens the app; add `--tray` to start it in the tray.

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
coldsteel mix target auto               # or a sink name from `mix sinks`; auto applies while it is unplugged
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

`coldsteel --help` lists the rest. Without the systemd service, run the mixer with
`coldsteel mix run`.

Settings are stored in `~/.config/coldsteel/`. Replay clips go to
`~/Videos/ColdSteel` by default.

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

On Windows and macOS, you assign each app to a channel on the Audio page and
ColdSteel sets that app's volume while it is open or in the tray. It leaves other
apps alone and restores the volumes it changed when you quit.

Both versions pass their automated tests, but per-app volume still needs testing
on real hardware. Please report what you find.

### Install on Windows

<a href="https://github.com/distantsoil/ColdSteel/releases/latest/download/coldsteel-windows-x86_64-setup.exe"><img src="assets/buttons/download-windows.svg" alt="Download the signed ColdSteel installer for Windows" height="56"></a>

The installer is code signed and needs no administrator rights. SmartScreen may
still warn about a new release; check that it names a verified publisher.

While SteelSeries GG, Engine or Sonar is running, ColdSteel's mixer leaves
the base station dial and Sonar icon to GG. Quit GG from the Windows tray
to let ColdSteel take over the dial. You can still use the app faders.

### Install on macOS

**ColdSteel for macOS is signed and notarized.** Starting with v0.3.1, both
the app and the DMG are signed with a Developer ID and notarized by Apple
for Apple silicon and Intel Macs.

Download the DMG for your Mac, open it and drag ColdSteel to Applications:

- [Apple silicon](https://github.com/distantsoil/ColdSteel/releases/latest/download/coldsteel-macos-aarch64.dmg) (M1 or newer)
- [Intel](https://github.com/distantsoil/ColdSteel/releases/latest/download/coldsteel-macos-x86_64.dmg)

**Upgrading from v0.3.0 or earlier?** Quit ColdSteel and replace it using the
DMG above instead of the old in-app updater. You only need to do this once.
From v0.3.1 onward, in-app updates replace the whole app to preserve its
signature. The standalone command-line tool still updates as a single file.

The first time you turn an app down, macOS asks for permission to record system
audio. ColdSteel needs it to change that app's volume, and does not save or send
the audio. The change can take up to 40 seconds to apply after you allow it.

### Build on Windows or macOS

You need the Rust toolchain (MSVC on Windows), plus the Xcode command line tools
on macOS.

```bash
cargo build --release --locked --bin coldsteel
```

## Limits and known issues

**Does it replace SteelSeries GG?** Only for the features listed here. It cannot
update headset firmware.

**Will my other Arctis headset get EQ, ANC or battery controls?** Not yet. Those
need the Nova Pro Wireless base station.

**Is every headset command verified?** No. Some come from community reverse
engineering and have not all been rechecked on real hardware. ColdSteel limits
values to a set range before sending them.

**Does it use the network?** Only to contact GitHub for updates: once a day while
the app is running, and when you use the update controls or commands. A
notification tells you about a new version, and clicking it installs the update.
To stop the daily check, clear **Check daily and notify me about new versions**
in **Settings > About**. ColdSteel will not install a release without a valid
signature.

**The base station is connected but not found.** On Linux, reload the udev rules
and reconnect it:

```bash
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=hidraw
```

If your system shows several HID nodes, choose one with
`COLDSTEEL_HIDRAW=/dev/hidrawN`.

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

## Credits

The protocol and PipeWire work was informed by
[arctis-control](https://github.com/actstorms/arctis-control),
[nova-chatmix-linux](https://github.com/Dymstro/nova-chatmix-linux),
[ggoled](https://github.com/JerwuQu/ggoled),
[Arctis-on-Linux](https://github.com/dfanara/Arctis-on-Linux), and
[Arctis-Sound-Manager](https://github.com/loteran/Arctis-Sound-Manager);
no code was copied from GPL-3 sources.

## License

Copyright (C) 2026 Mark Crowle-Groves. Licensed under the
[GNU Affero General Public License, version 3 only](LICENSE). Versions up to
0.3.3 were released under the MIT license.

SteelSeries, Arctis and GameSense are names used by SteelSeries. They appear
here only to describe compatibility.
