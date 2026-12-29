use std::io::Write;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

use coldsteel::app::App;
use coldsteel::config::{mixer_state_path, CHANNELS};
use coldsteel::device::ArctisNovaPro;
use coldsteel::mixer::{self, balance_from_levels, dial_mode_name, CheckState};
use coldsteel::profiles::{self, ProfileDevice};
use coldsteel::protocol::{
    parse_event, AUTO_OFF_LABELS, Event, NOISE_MODES,
};
use coldsteel::web;

#[derive(Parser)]
#[command(
    name = "coldsteel",
    version,
    about = "Control and mixer for SteelSeries Arctis headsets",
    // Double-clicking the app on Windows or macOS passes no arguments.
    arg_required_else_help = cfg!(target_os = "linux")
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Read base-station status
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Print HID events (does not change dial reporting unless --chatmix is given)
    Monitor {
        #[arg(long)]
        raw: bool,
        /// Explicitly set ChatMix reporting before listening: on or off
        #[arg(long)]
        chatmix: Option<String>,
    },
    /// Set noise control: off, transparency, anc
    Anc { mode: String },
    /// Set LED brightness (1..10)
    Brightness { level: u8 },
    /// Set automatic power-off: never, 1, 5, 10, 15, 30, 60
    AutoOff { value: String },
    /// Set sidetone (0..3)
    Sidetone { level: u8 },
    /// Set microphone gain (1..10)
    MicGain { level: u8 },
    /// Set hardware volume attenuation (0 = max, 56 = mute)
    Volume { attenuation: u8 },
    /// Enable/disable ChatMix dial reporting
    Chatmix { state: String },
    /// Set base-station icon/presence state
    #[command(name = "base-icon", alias = "sonar-icon")]
    BaseIcon { state: String },
    /// Set the equalizer
    Eq {
        #[command(subcommand)]
        command: EqCommand,
    },
    /// Control the base-station OLED
    Display {
        #[command(subcommand)]
        command: DisplayCommand,
    },
    /// PipeWire Game/Chat/Media/Aux mixer
    Mix {
        #[command(subcommand)]
        command: MixCommand,
    },
    /// Create, save, import/export and apply audio profiles
    Profile {
        #[command(subcommand)]
        command: ProfileCommand,
    },
    /// Manage per-channel audio presets
    Preset {
        #[command(subcommand)]
        command: PresetCommand,
    },
    /// Open the native desktop window
    Gui {
        /// Start hidden in the system tray
        #[arg(long)]
        tray: bool,
    },
    /// Serve GameSense-style game events on the base-station OLED
    Gamesense {
        #[arg(long, default_value_t = 27301)]
        port: u16,
    },
    /// List detected SteelSeries devices and support level
    Devices,
    /// Check or install a GitHub release
    Update {
        #[command(subcommand)]
        command: UpdateCommand,
    },
    /// Manual instant replay buffer
    Replay {
        #[command(subcommand)]
        command: ReplayCommand,
    },
    /// Run the local web control panel
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8787)]
        port: u16,
        #[arg(long)]
        open: bool,
    },
}

#[derive(Subcommand)]
enum EqCommand {
    /// Select preset 0..18 (preset 4 is custom)
    Preset { preset: u8 },
    /// Set ten custom bands in dB (-10..+10)
    #[command(alias = "set")]
    Custom {
        #[arg(num_args = 10, allow_hyphen_values = true, value_name = "DB")]
        bands: Vec<f64>,
    },
}

#[derive(Subcommand)]
enum DisplayCommand {
    /// Draw text on the 128x64 screen
    Text {
        text: String,
        #[arg(long)]
        x: Option<i32>,
        #[arg(long)]
        y: Option<i32>,
        #[arg(long, default_value_t = 1)]
        scale: u32,
        #[arg(long)]
        invert: bool,
    },
    /// Draw a PBM image (P1 or P4, clipped to 128x64)
    Image { path: PathBuf },
    /// Set OLED brightness (1..10)
    Brightness { level: u8 },
    /// Return the OLED to SteelSeries' UI
    Restore,
}

#[derive(Subcommand)]
enum MixCommand {
    /// Run the mixer, dial and profile-watch daemon in the foreground
    Run {
        #[arg(long)]
        target: Option<String>,
    },
    /// Show mixer state and sink status
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Set one channel volume (0..100)
    Volume { channel: String, percent: i32 },
    /// Set Game/Chat balance (-100..100)
    Balance {
        #[arg(allow_hyphen_values = true)]
        balance: i32,
    },
    /// List output sinks and mark the current target
    Sinks,
    /// Choose the output sink, or 'auto' for Arctis if present, otherwise the current default
    Target { sink: String },
    /// Make a ColdSteel channel the default sink
    Default { channel: String },
    /// Print the generated PipeWire config
    Config,
    /// Choose what the base-station dial controls: chatmix or volume
    Dial { mode: String },
    /// Turn HRTF spatial audio on or off for game, media, or aux
    Spatial {
        channel: String,
        /// on or off
        enabled: String,
        #[arg(long)]
        distance: Option<f32>,
        #[arg(long)]
        immersion: Option<f32>,
    },
    /// Turn microphone noise suppression on or off
    MicNoise { enabled: String },
}

#[derive(Subcommand)]
enum ProfileCommand {
    /// List saved profiles
    List,
    /// Show one profile
    Show {
        name: String,
        #[arg(long)]
        json: bool,
    },
    /// Snapshot current mixer settings (and optional device settings) as a profile
    Save {
        name: String,
        #[arg(long)]
        description: Option<String>,
        /// Process name/glob to auto-activate this profile (repeatable)
        #[arg(long = "match", value_name = "PROCESS")]
        matches: Vec<String>,
        /// Include/override ANC mode: off, transparency, anc
        #[arg(long)]
        anc: Option<String>,
        /// Include sidetone level (0..3)
        #[arg(long)]
        sidetone: Option<u8>,
        /// Include microphone gain (1..10)
        #[arg(long)]
        mic_gain: Option<u8>,
        /// Include EQ preset (0..18)
        #[arg(long)]
        eq_preset: Option<u8>,
        /// Include ten EQ bands in dB (-10..+10); selects Custom (preset 4)
        #[arg(long, num_args = 10, allow_hyphen_values = true, value_name = "DB")]
        eq_bands: Option<Vec<f64>>,
        /// Overwrite an existing profile with the same name
        #[arg(long)]
        force: bool,
        /// Save mixer settings only; do not read or store headset hardware settings
        #[arg(long)]
        no_device: bool,
    },
    /// Apply a profile (mixer live; device settings when base station is connected)
    Apply { name: String },
    /// Delete a saved profile
    Delete { name: String },
    /// Export a profile as JSON to stdout or a file
    Export {
        name: String,
        path: Option<PathBuf>,
    },
    /// Import a profile JSON file
    Import {
        path: PathBuf,
        /// Rename the imported profile
        #[arg(long)]
        name: Option<String>,
        /// Overwrite an existing profile
        #[arg(long)]
        force: bool,
    },
    /// Add process names/globs that auto-activate this profile
    Assign {
        name: String,
        patterns: Vec<String>,
    },
    /// Remove process names/globs from a profile
    Unassign {
        name: String,
        patterns: Vec<String>,
    },
    /// Auto-apply profiles when a matching process is running (prefer `mix run`, which already watches)
    Watch,
}

#[derive(Subcommand)]
enum PresetCommand {
    /// List built-in and saved presets for one channel or all channels
    List { channel: Option<String> },
    /// Save the current mixer channel settings as a named preset
    Save {
        channel: String,
        name: String,
        /// Overwrite an existing preset with the same name
        #[arg(long)]
        overwrite: bool,
    },
    /// Apply a built-in or saved preset to a mixer channel
    Apply { channel: String, name: String },
    /// Delete a saved preset
    Delete { channel: String, name: String },
    /// Export the saved preset library as JSON
    Export { path: PathBuf },
    /// Import presets from a JSON library file
    Import {
        path: PathBuf,
        /// Overwrite existing presets with the same name
        #[arg(long)]
        overwrite: bool,
    },
}

#[derive(Subcommand)]
enum UpdateCommand {
    /// Print the current version and the latest GitHub release
    Check,
    /// Download and install the latest GitHub release
    Install,
}

#[derive(Subcommand)]
enum ReplayCommand {
    /// Start the replay buffer
    On,
    /// Stop the replay buffer
    Off,
    /// Start or stop the replay buffer
    Toggle,
    /// Save the current replay buffer
    Save,
    /// List saved replay clips
    List,
    /// Show replay buffer status
    Status,
    /// Change replay buffer settings (empty --dir restores the default location)
    Config {
        #[arg(long)]
        seconds: Option<u32>,
        #[arg(long)]
        post_seconds: Option<u32>,
        #[arg(long)]
        fps: Option<u32>,
        /// on or off
        #[arg(long)]
        audio: Option<String>,
        #[arg(long)]
        dir: Option<String>,
    },
}

fn bool_state(text: &str) -> Result<bool, String> {
    match text.to_ascii_lowercase().as_str() {
        "on" | "1" | "true" | "yes" => Ok(true),
        "off" | "0" | "false" | "no" => Ok(false),
        _ => Err(format!("expected on or off, got '{text}'")),
    }
}

fn auto_off_index(value: &str) -> Result<u8, String> {
    match value {
        "never" => Ok(0),
        "1" => Ok(1),
        "5" => Ok(2),
        "10" => Ok(3),
        "15" => Ok(4),
        "30" => Ok(5),
        "60" => Ok(6),
        _ => Err("auto-off must be one of: never, 1, 5, 10, 15, 30, 60".into()),
    }
}

fn print_status(status: &coldsteel::protocol::DeviceStatus) {
    let headset_state = if status.headset.charging {
        "charging"
    } else if status.headset.online {
        "online"
    } else {
        "offline"
    };
    let spare_state = if status.spare.charging {
        "charging"
    } else {
        "idle"
    };
    println!(
        "Headset:       {:3}% ({}/8), {}",
        status.headset.percent, status.headset.raw, headset_state
    );
    println!(
        "Spare battery: {:3}% ({}/8), {}, {}",
        status.spare.percent,
        status.spare.raw,
        if status.spare.present { "present" } else { "empty" },
        spare_state
    );
    println!(
        "Noise control: {}",
        NOISE_MODES[status.noise_control as usize].to_uppercase()
    );
    println!("Brightness:    {}/10", status.brightness);
    println!(
        "Auto-off:      {}",
        AUTO_OFF_LABELS[status.auto_off as usize]
    );
}

fn format_event(event: Event) -> String {
    match event {
        Event::ChatMix { game, chat } => format!(
            "chatmix game={game} chat={chat} balance={}",
            balance_from_levels(game, chat)
        ),
        Event::Volume { raw } => format!(
            "volume raw={raw} output={}%",
            mixer::volume_percent_from_attenuation(raw)
        ),
        Event::Battery {
            headset,
            spare,
            charging,
            online,
        } => format!(
            "battery headset={headset}/8 spare={spare}/8 power={}",
            if charging {
                "charging"
            } else if online {
                "online"
            } else {
                "offline"
            }
        ),
        Event::Connection {
            wireless,
            bluetooth,
        } => format!("connection wireless={wireless} bluetooth={bluetooth}"),
        Event::Changed { command } => format!("device event command=0x{command:02x}"),
    }
}

fn print_replay_status(status: &coldsteel::replay::ReplayStatus) {
    println!(
        "replay: {}  buffer: {}s (+{}s after)  backend: {}  dir: {}",
        if status.running { "running" } else { "off" },
        status.seconds,
        status.post_seconds,
        status.backend,
        status.dir.display()
    );
    if let Some(error) = &status.error {
        println!("{error}");
    }
}

fn format_clip_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes / 1024)
    }
}

fn print_mixer_summary(info: &CheckState) {
    println!("Mixer running:  {}", if info.running { "yes" } else { "no" });
    println!(
        "Output target:  {}",
        info.target.as_deref().unwrap_or("(not found)")
    );
    println!(
        "Default sink:   {}",
        info.default_sink.as_deref().unwrap_or("(unknown)")
    );
    println!(
        "Output volume:  {}{}",
        info.target_volume
            .map(|v| format!("{v}%"))
            .unwrap_or_else(|| "(unknown)".into()),
        if info.target_muted == Some(true) { " (muted)" } else { "" }
    );
    for channel in CHANNELS {
        let level = info.state.channels.get(channel).unwrap_or_default();
        let running = info.sinks.get(channel).copied().unwrap_or(false);
        println!(
            "  {channel:5} {level:3}%  {} ({}){}",
            mixer::sink_name(channel),
            if running { "running" } else { "absent" },
            if info.state.muted_channels.contains(channel) { " (muted)" } else { "" }
        );
    }
    println!(
        "Dial mode:      {}",
        dial_mode_name(info.state.dial_mode)
    );
    println!("State file:     {}", info.config_file);
}

fn check_preset_channel(channel: &str) -> Result<(), String> {
    if coldsteel::sonar::SONAR_CHANNELS.contains(&channel) {
        Ok(())
    } else {
        Err(format!(
            "unknown channel '{channel}'; expected one of: {}",
            coldsteel::sonar::SONAR_CHANNELS.join(", ")
        ))
    }
}

fn run_profile(command: ProfileCommand) -> Result<(), String> {
    let dir = profiles::profiles_dir();
    let state_path = mixer_state_path();
    let mut app = App::new();
    match command {
        ProfileCommand::List => {
            let profiles = profiles::list_profiles(&dir);
            if profiles.is_empty() {
                println!("No profiles in {}", dir.display());
                return Ok(());
            }
            for (slug, profile) in profiles {
                let matches = if profile.match_processes.is_empty() {
                    "-".to_string()
                } else {
                    profile.match_processes.join(",")
                };
                println!(
                    "{slug:20} {:24} match={matches} game={} chat={} media={} aux={}",
                    profile.name,
                    profile.mixer.channels.game,
                    profile.mixer.channels.chat,
                    profile.mixer.channels.media,
                    profile.mixer.channels.aux
                );
            }
        }
        ProfileCommand::Show { name, json } => {
            let (_, profile) = profiles::load_profile(&dir, &name)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&profile).map_err(|e| e.to_string())?
                );
            } else {
                println!("Name:        {}", profile.name);
                println!("Description: {}", profile.description);
                println!(
                    "Channels:    game={}% chat={}% media={}% aux={}%",
                    profile.mixer.channels.game,
                    profile.mixer.channels.chat,
                    profile.mixer.channels.media,
                    profile.mixer.channels.aux
                );
                println!(
                    "Target:      {}",
                    profile.mixer.target.as_deref().unwrap_or("auto")
                );
                println!("Dial mode:   {}", dial_mode_name(profile.mixer.dial_mode));
                println!(
                    "Match:       {}",
                    if profile.match_processes.is_empty() {
                        "(none)".to_string()
                    } else {
                        profile.match_processes.join(", ")
                    }
                );
                if !profile.device.is_empty() {
                    println!(
                        "Device:      {}",
                        serde_json::to_string(&profile.device).map_err(|e| e.to_string())?
                    );
                }
            }
        }
        ProfileCommand::Save {
            name,
            description,
            matches,
            anc,
            sidetone,
            mic_gain,
            eq_preset,
            eq_bands,
            force,
            no_device,
        } => {
            let overrides = ProfileDevice {
                noise_control: anc,
                sidetone,
                mic_gain,
                eq_preset,
                eq_bands,
            };
            let slug = app
                .save_profile(
                    &name,
                    description.as_deref().unwrap_or(""),
                    &matches,
                    &overrides,
                    force,
                    !no_device,
                )
                .map_err(|e| e.to_string())?;
            let has_device = profiles::load_profile(&dir, &slug)
                .map(|(_, profile)| !profile.device.is_empty())
                .unwrap_or(false);
            println!(
                "Saved profile '{slug}' in {} (mixer{})",
                dir.display(),
                if has_device { " + device settings" } else { "" }
            );
        }
        ProfileCommand::Apply { name } => {
            let result = app.apply_profile(&name).map_err(|e| e.to_string())?;
            println!(
                "Applied profile '{name}' (mixer state saved; running mixer picks it up within ~50 ms)"
            );
            if let Some(warning) = result.warning {
                eprintln!("coldsteel: warning: {warning}");
            }
        }
        ProfileCommand::Delete { name } => {
            app.delete_profile(&name).map_err(|e| e.to_string())?;
            println!("Deleted profile '{name}'");
        }
        ProfileCommand::Export { name, path } => {
            let body = app.export_profile(&name).map_err(|e| e.to_string())?;
            if let Some(path) = path {
                std::fs::write(&path, body).map_err(|e| format!("write {}: {e}", path.display()))?;
                println!("Exported profile to {}", path.display());
            } else {
                print!("{body}");
            }
        }
        ProfileCommand::Import { path, name, force } => {
            let slug = app
                .import_profile(&path, name.as_deref(), force)
                .map_err(|e| e.to_string())?;
            println!("Imported profile '{slug}'");
        }
        ProfileCommand::Assign { name, patterns } => {
            let profile = app
                .assign_match(&name, &patterns)
                .map_err(|e| e.to_string())?;
            println!(
                "Profile '{}' match: {}",
                profile.name,
                if profile.match_processes.is_empty() {
                    "(none)".to_string()
                } else {
                    profile.match_processes.join(", ")
                }
            );
        }
        ProfileCommand::Unassign { name, patterns } => {
            let profile = app
                .unassign_match(&name, &patterns)
                .map_err(|e| e.to_string())?;
            println!(
                "Profile '{}' match: {}",
                profile.name,
                if profile.match_processes.is_empty() {
                    "(none)".to_string()
                } else {
                    profile.match_processes.join(", ")
                }
            );
        }
        ProfileCommand::Watch => {
            profiles::watch_profiles(&state_path)?;
        }
    }
    Ok(())
}

fn run(cli: Cli) -> Result<(), String> {
    match cli.command.unwrap_or(Command::Gui { tray: false }) {
        Command::Status { json } => {
            let mut app = App::new();
            let snapshot = app.device_snapshot();
            let status = snapshot.status.ok_or_else(|| {
                snapshot
                    .error
                    .unwrap_or_else(|| "base station not connected".into())
            })?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&status.to_json())
                        .map_err(|e| e.to_string())?
                );
            } else {
                print_status(&status);
            }
        }
        Command::Monitor { raw, chatmix } => {
            let device = ArctisNovaPro::open()?;
            if let Some(state) = chatmix {
                let enabled = bool_state(&state)?;
                device.set_chatmix_reporting(enabled)?;
                println!(
                    "ChatMix dial reporting set to {}",
                    if enabled { "on" } else { "off" }
                );
            }
            println!("Monitoring base station events (Ctrl+C to stop).");
            loop {
                if let Some(frame) = device.read_frame(500)? {
                    if raw {
                        let line = frame
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect::<Vec<_>>()
                            .join(" ");
                        println!("{line}");
                    }
                    if let Some(event) = parse_event(&frame) {
                        println!("{}", format_event(event));
                        let _ = std::io::stdout().flush();
                    }
                }
            }
        }
        Command::Anc { mode } => {
            let device = ArctisNovaPro::open()?;
            device.set_noise_control(&mode)?;
            println!(
                "Noise control: {}",
                if mode == "on" { "anc" } else { mode.as_str() }
            );
        }
        Command::Brightness { level } => {
            let device = ArctisNovaPro::open()?;
            device.set_brightness(level)?;
            println!("Brightness: {level}/10");
        }
        Command::AutoOff { value } => {
            let index = auto_off_index(&value)?;
            let device = ArctisNovaPro::open()?;
            device.set_auto_off(index)?;
            println!("Auto-off: {}", AUTO_OFF_LABELS[index as usize]);
        }
        Command::Sidetone { level } => {
            let device = ArctisNovaPro::open()?;
            device.set_sidetone(level)?;
            println!("Sidetone: {level}/3");
        }
        Command::MicGain { level } => {
            let device = ArctisNovaPro::open()?;
            device.set_mic_gain(level)?;
            println!("Microphone gain: {level}/10");
        }
        Command::Volume { attenuation } => {
            let device = ArctisNovaPro::open()?;
            device.set_volume_attenuation(attenuation)?;
            println!("Volume attenuation: {attenuation}/56");
        }
        Command::Chatmix { state } => {
            let enabled = bool_state(&state)?;
            let device = ArctisNovaPro::open()?;
            device.set_chatmix_reporting(enabled)?;
            println!("ChatMix dial reporting: {}", if enabled { "on" } else { "off" });
        }
        Command::BaseIcon { state } => {
            let enabled = bool_state(&state)?;
            let device = ArctisNovaPro::open()?;
            device.set_sonar_icon(enabled)?;
            println!("Base-station icon state: {}", if enabled { "on" } else { "off" });
        }
        Command::Eq { command } => match command {
            EqCommand::Preset { preset } => {
                let device = ArctisNovaPro::open()?;
                device.set_eq_preset(preset)?;
                println!("EQ preset: {preset}");
            }
            EqCommand::Custom { bands } => {
                if bands.len() != 10 {
                    return Err("exactly 10 EQ band values are required".into());
                }
                let device = ArctisNovaPro::open()?;
                device.set_eq(&bands)?;
                println!(
                    "EQ custom preset: {} dB",
                    bands
                        .iter()
                        .map(|db| format!("{db:+.1}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        },
        Command::Display { command } => match command {
            DisplayCommand::Text {
                text,
                x,
                y,
                scale,
                invert,
            } => {
                let device = ArctisNovaPro::open()?;
                let (w, h) = coldsteel::oled::Bitmap::text_size(&text, scale);
                let cx = x.unwrap_or(((coldsteel::oled::WIDTH as i32 - w) / 2).max(0));
                let cy = y.unwrap_or(((coldsteel::oled::HEIGHT as i32 - h) / 2).max(0));
                device.display_text(&text, cx, cy, scale, invert)?;
            }
            DisplayCommand::Image { path } => {
                let device = ArctisNovaPro::open()?;
                device.display_image(&path)?;
            }
            DisplayCommand::Brightness { level } => {
                let device = ArctisNovaPro::open()?;
                device.set_oled_brightness(level)?;
                println!("OLED brightness: {level}/10");
            }
            DisplayCommand::Restore => {
                let device = ArctisNovaPro::open()?;
                device.return_to_ui()?;
            }
        },
        Command::Mix { command } => match command {
            MixCommand::Run { target } => {
                mixer::run_mixer(None, None, target)?;
            }
            MixCommand::Status { json } => {
                let info = mixer::check_state()?;
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&info).map_err(|e| e.to_string())?
                    );
                } else {
                    print_mixer_summary(&info);
                }
            }
            MixCommand::Volume { channel, percent } => {
                let app = App::new();
                let state = app
                    .set_channel_volume(&channel, percent)
                    .map_err(|e| e.to_string())?;
                println!(
                    "{channel}: {}%",
                    state.channels.get(&channel).unwrap_or_default()
                );
            }
            MixCommand::Balance { balance } => {
                let app = App::new();
                let (_state, game, chat) = app
                    .set_balance(balance)
                    .map_err(|e| e.to_string())?;
                println!("ChatMix balance: {balance:+} (game={game}%, chat={chat}%)");
            }
            MixCommand::Sinks => {
                let state = coldsteel::config::load_mixer_state(&mixer_state_path());
                let selected = state
                    .target
                    .or(mixer::detect_output_sink()?);
                let sinks = mixer::selectable_sinks()?;
                if sinks.is_empty() {
                    return Err(mixer::NO_OUTPUTS.into());
                }
                for name in sinks {
                    println!("{} {name}", if Some(&name) == selected.as_ref() { "*" } else { " " });
                }
            }
            MixCommand::Target { sink } => {
                let target = if sink == "auto" { None } else { Some(sink.as_str()) };
                let app = App::new();
                app.set_target(target).map_err(|e| e.to_string())?;
                println!(
                    "Mixer output target: {}",
                    target.unwrap_or("auto-detect Arctis base station")
                );
            }
            MixCommand::Default { channel } => {
                let sink = mixer::sink_name(&channel);
                let app = App::new();
                app.set_default_channel(&channel)
                    .map_err(|e| e.to_string())?;
                println!("Default sink: {sink}");
            }
            MixCommand::Config => {
                let state = coldsteel::config::load_mixer_state(&mixer_state_path());
                let target = match state.target.clone() {
                    Some(target) => Some(target),
                    None => mixer::detect_output_sink()?,
                }
                .ok_or("no output target found; pass a sink or set `mix target`")?;
                let mut spec = mixer::GraphSpec::from_state(&state, &target)?;
                spec.sofa_path = mixer::find_hrtf_path();
                spec.mic_source = mixer::detect_input_source().ok().flatten();
                print!("{}", mixer::render_graph(&spec)?);
            }
            MixCommand::Dial { mode } => {
                let parsed = mixer::parse_dial_mode(&mode)?;
                let app = App::new();
                app.set_dial_mode(parsed).map_err(|e| e.to_string())?;
                println!("Dial mode: {}", dial_mode_name(parsed));
            }
            MixCommand::Spatial {
                channel,
                enabled,
                distance,
                immersion,
            } => {
                let on = match enabled.as_str() {
                    "on" | "true" | "1" => true,
                    "off" | "false" | "0" => false,
                    _ => return Err("spatial enabled must be on or off".into()),
                };
                if !mixer::HAS_EFFECTS {
                    eprintln!("coldsteel: saved, but not audible here: {}", mixer::NO_EFFECTS);
                }
                let app = App::new();
                let state = app
                    .set_channel_spatial(&channel, on, distance, immersion)
                    .map_err(|e| e.to_string())?;
                let fx = state.sonar.get(&channel).cloned().unwrap_or_default();
                println!(
                    "{channel} spatial: {} distance={:.2} immersion={:.2}",
                    if fx.spatial { "on" } else { "off" },
                    fx.spatial_distance,
                    fx.spatial_immersion
                );
            }
            MixCommand::MicNoise { enabled } => {
                let on = bool_state(&enabled)?;
                if !mixer::HAS_EFFECTS {
                    eprintln!("coldsteel: saved, but not audible here: {}", mixer::NO_EFFECTS);
                }
                let app = App::new();
                app.set_mic_noise_suppression(on)
                    .map_err(|e| e.to_string())?;
                println!("Microphone noise suppression: {}", if on { "on" } else { "off" });
            }
        },
        Command::Profile { command } => run_profile(command)?,
        Command::Preset { command } => match command {
            PresetCommand::List { channel } => {
                let channels: Vec<&str> = match channel.as_deref() {
                    Some(channel) => {
                        check_preset_channel(channel)?;
                        vec![channel]
                    }
                    None => coldsteel::sonar::SONAR_CHANNELS.to_vec(),
                };
                let lib_path = coldsteel::presets::presets_path();
                for channel in channels {
                    let builtins = coldsteel::sonar::preset_names(channel);
                    let names = coldsteel::presets::preset_names(channel, &lib_path);
                    let user_count = names
                        .iter()
                        .filter(|name| !builtins.contains(&name.as_str()))
                        .count();
                    println!(
                        "{channel}: {} built-in, {user_count} custom",
                        builtins.len()
                    );
                    for name in names {
                        let tag = if builtins.contains(&name.as_str()) {
                            "built-in"
                        } else {
                            "custom"
                        };
                        println!("  {name} [{tag}]");
                    }
                }
            }
            PresetCommand::Save {
                channel,
                name,
                overwrite,
            } => {
                check_preset_channel(&channel)?;
                let state = coldsteel::config::load_mixer_state(&mixer_state_path());
                let fx = state
                    .sonar
                    .get(&channel)
                    .cloned()
                    .ok_or_else(|| format!("unknown channel '{channel}'"))?;
                let saved = coldsteel::presets::save_preset(
                    &coldsteel::presets::presets_path(),
                    &channel,
                    &name,
                    &fx,
                    overwrite,
                )?;
                println!("Saved preset '{saved}' for {channel}");
            }
            PresetCommand::Apply { channel, name } => {
                check_preset_channel(&channel)?;
                if !mixer::HAS_EFFECTS {
                    eprintln!("coldsteel: saved, but not audible here: {}", mixer::NO_EFFECTS);
                }
                let app = App::new();
                let _ = app
                    .set_channel_preset(&channel, &name)
                    .map_err(|e| e.to_string())?;
                println!("Applied preset '{name}' to {channel}");
            }
            PresetCommand::Delete { channel, name } => {
                check_preset_channel(&channel)?;
                coldsteel::presets::delete_preset(
                    &coldsteel::presets::presets_path(),
                    &channel,
                    &name,
                )?;
                println!("Deleted preset '{name}' for {channel}");
            }
            PresetCommand::Export { path } => {
                coldsteel::presets::export_library(&coldsteel::presets::presets_path(), &path)?;
                println!("Exported presets to {}", path.display());
            }
            PresetCommand::Import { path, overwrite } => {
                let count = coldsteel::presets::import_library(
                    &coldsteel::presets::presets_path(),
                    &path,
                    overwrite,
                )?;
                println!("Imported {count} preset(s)");
            }
        },
        Command::Gui { tray } => {
            coldsteel::gui::run(tray)?;
        }
        Command::Gamesense { port } => {
            coldsteel::gamesense::serve(port)?;
        }
        Command::Devices => {
            let devices = coldsteel::devices::detect();
            if devices.is_empty() {
                println!("no SteelSeries devices detected");
            }
            for device in devices {
                let hidraw = device.hidraw.as_deref().unwrap_or("-");
                let audio = device.audio_sink.as_deref().unwrap_or("-");
                println!(
                    "{}  {:04x}  hidraw={hidraw} audio={audio}  {}",
                    device.name,
                    device.pid,
                    device.support_label()
                );
            }
        }
        Command::Serve { host, port, open } => {
            web::serve(&host, port, open)?;
        }
        Command::Update { command } => match command {
            UpdateCommand::Check => {
                let release = coldsteel::update::check()?;
                println!("current: {}", coldsteel::update::current_version());
                println!("latest:  {}", release.version);
                if release.newer {
                    println!("update available: {}", release.asset_name);
                } else {
                    println!("already up to date");
                }
            }
            UpdateCommand::Install => {
                let release = coldsteel::update::check()?;
                println!("{}", coldsteel::update::install(&release)?);
            }
        },
        Command::Replay { command } => match command {
            ReplayCommand::On => {
                let status = coldsteel::replay::set_enabled(true)?;
                println!(
                    "replay on: {}s via {} -> {}",
                    status.seconds,
                    status.backend,
                    status.dir.display()
                );
            }
            ReplayCommand::Off => {
                coldsteel::replay::set_enabled(false)?;
                println!("replay off");
            }
            ReplayCommand::Toggle => {
                let status = coldsteel::replay::toggle()?;
                println!("replay {}", if status.running { "on" } else { "off" });
                print_replay_status(&status);
            }
            ReplayCommand::Save => {
                println!("{}", coldsteel::replay::save()?);
            }
            ReplayCommand::List => {
                let clips = coldsteel::replay::list_clips();
                if clips.is_empty() {
                    println!("no clips saved yet");
                } else {
                    for clip in clips {
                        println!(
                            "{}  {}  {}",
                            clip.name,
                            format_clip_size(clip.size),
                            clip.path.display()
                        );
                    }
                }
            }
            ReplayCommand::Status => {
                let status = coldsteel::replay::status();
                print_replay_status(&status);
            }
            ReplayCommand::Config {
                seconds,
                post_seconds,
                fps,
                audio,
                dir,
            } => {
                let audio = match audio {
                    Some(text) => Some(bool_state(&text)?),
                    None => None,
                };
                let status =
                    coldsteel::replay::configure(seconds, post_seconds, fps, audio, dir)?;
                print_replay_status(&status);
            }
        },
    }
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    if let Err(error) = run(cli) {
        eprintln!("coldsteel: error: {error}");
        std::process::exit(1);
    }
}
