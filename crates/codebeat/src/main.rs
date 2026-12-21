use clap_host::{
    Anchor, AudioBuffers, AudioConfig, AudioError, ClapPluginProcessor, ClapPluginSession,
    HostProfile, PluginProcessor, Rounding, ScheduledEvent,
};
use profiles::{ProfileSource, ProfileStore};
use std::error::Error;
use std::io;
use std::path::PathBuf;
use std::time::Duration;
use timing::{TimingPolicy, compensate_frame};

mod probe;
mod profiles;
mod timing;

const MAX_FRAMES: u32 = 4096;
const MIN_FRAMES: u32 = 32;

struct PlayArgs {
    bundle: PathBuf,
    plugin_id: Option<String>,
    duration: Option<f64>,
    no_connect: bool,
    timing_policy: TimingPolicy,
}

struct ProbeArgs {
    bundle: PathBuf,
    plugin_id: Option<String>,
}

enum Command {
    Play(PlayArgs),
    Probe(ProbeArgs),
}

fn main() {
    if let Err(err) = run() {
        eprintln!("codebeat: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    match parse_args()? {
        Command::Play(args) => run_play(args),
        Command::Probe(args) => run_probe(args),
    }
}

fn run_probe(args: ProbeArgs) -> Result<(), Box<dyn Error>> {
    let outcome = probe::probe_bundle(&args.bundle, args.plugin_id.as_deref())?;
    println!(
        "{} [{}] v{}",
        outcome.plugin_name, outcome.plugin_id, outcome.plugin_version
    );
    println!("measured profile: {}", profile_summary(&outcome.profile));

    let mut store = ProfileStore::load_default()?;
    store.cache_profile(&outcome.plugin_id, &outcome.plugin_version, outcome.profile)?;
    println!("cached in {}", store.cache_path().display());

    if let Some(resolved) = store.resolve(&outcome.plugin_id, &outcome.plugin_version)
        && matches!(resolved.source, ProfileSource::Override(_))
    {
        println!(
            "effective profile (override): {}",
            profile_summary(&resolved.profile)
        );
    }
    Ok(())
}

fn run_play(args: PlayArgs) -> Result<(), Box<dyn Error>> {
    let config = AudioConfig {
        sample_rate: 48_000.0,
        min_frames_count: MIN_FRAMES,
        max_frames_count: MAX_FRAMES,
    };

    // JACK's actual sample rate can differ from 48 kHz; load the plugin using JACK's rate.
    let (client, _status) = jack::Client::new("codebeat", jack::ClientOptions::default())?;
    let sample_rate = client.sample_rate();
    let client_name = client.name().to_string();
    let config = AudioConfig {
        sample_rate: f64::from(sample_rate),
        ..config
    };

    let mut session = ClapPluginSession::load(&args.bundle, args.plugin_id.as_deref(), config)?;

    eprintln!(
        "loaded {} [{}] v{}",
        session.plugin_name(),
        session.plugin_id(),
        session.plugin_version()
    );
    eprintln!(
        "audio outs: {} ({} channels), audio ins: {}, note ins: {}",
        session.layout().audio_outputs.len(),
        session
            .layout()
            .audio_outputs
            .iter()
            .map(|p| p.channel_count)
            .sum::<u32>(),
        session.layout().audio_inputs.len(),
        session.layout().note_inputs.len(),
    );

    let store = ProfileStore::load_default()?;
    let profile = match store.resolve(session.plugin_id(), session.plugin_version()) {
        Some(resolved) => {
            eprintln!(
                "profile: {} ({})",
                profile_summary(&resolved.profile),
                source_label(&resolved.source)
            );
            resolved.profile
        }
        None => {
            eprintln!(
                "warning: no cached profile for {}@{}; assuming sample-exact (run `codebeat probe` to measure)",
                session.plugin_id(),
                session.plugin_version()
            );
            HostProfile::default()
        }
    };
    session.set_profile(profile);

    let out_l = client.register_port("out_l", jack::AudioOut::default())?;
    let out_r = client.register_port("out_r", jack::AudioOut::default())?;

    let mut events = note_sequence(u64::from(sample_rate));
    for event in &mut events {
        event.frame = compensate_frame(event.frame, &profile, args.timing_policy);
    }
    events.sort_by_key(|event| event.frame);
    let sequence_end_secs = events
        .iter()
        .map(|e| e.frame as f64 / f64::from(sample_rate))
        .fold(0.0f64, f64::max);
    let run_secs = match args.duration {
        Some(d) => d.max(sequence_end_secs + 0.25),
        None => sequence_end_secs + 0.5,
    };

    let processor = session.start()?;
    let playback = Playback {
        processor: Some(processor),
        master: AudioBuffers::new(2, MAX_FRAMES as usize),
        events,
        out_l,
        out_r,
        frame_pos: 0,
        last_error: None,
    };

    let active = client.activate_async((), playback)?;

    if !args.no_connect {
        let client_ref = active.as_client();
        let out_l_name = format!("{client_name}:out_l");
        let out_r_name = format!("{client_name}:out_r");
        for (source, destination) in [
            (out_l_name.as_str(), "system:playback_1"),
            (out_r_name.as_str(), "system:playback_2"),
        ] {
            if let Err(err) = client_ref.connect_ports_by_name(source, destination) {
                eprintln!("warning: could not connect {source} -> {destination}: {err}");
            }
        }
    }

    std::thread::sleep(Duration::from_secs_f64(run_secs));

    let (_client, _notification, mut playback) = active.deactivate()?;
    if let Some(processor) = playback.processor.take() {
        session.stop(processor);
    }
    if let Some(err) = playback.last_error {
        return Err(Box::new(err));
    }
    eprintln!("done: rendered {:.2}s of audio", run_secs);
    Ok(())
}

fn parse_args() -> Result<Command, Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let Some(command) = args.next() else {
        return Err(cli_error(&usage()));
    };
    match command.as_str() {
        "--help" | "-h" => {
            println!("{}", usage());
            std::process::exit(0);
        }
        "play" => Ok(Command::Play(parse_play_args(args)?)),
        "probe" => Ok(Command::Probe(parse_probe_args(args)?)),
        other => Err(cli_error(&format!(
            "unknown command {other:?}; expected `play` or `probe`"
        ))),
    }
}

fn parse_play_args(args: impl Iterator<Item = String>) -> Result<PlayArgs, Box<dyn Error>> {
    let mut args = args;
    let mut bundle: Option<PathBuf> = None;
    let mut plugin_id: Option<String> = None;
    let mut duration: Option<f64> = None;
    let mut no_connect = false;
    let mut timing_policy = TimingPolicy::default();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bundle" => {
                let value = args
                    .next()
                    .ok_or_else(|| cli_error("--bundle requires a path"))?;
                bundle = Some(PathBuf::from(value));
            }
            "--plugin-id" => {
                let value = args
                    .next()
                    .ok_or_else(|| cli_error("--plugin-id requires a value"))?;
                plugin_id = Some(value);
            }
            "--duration" => {
                let value = args
                    .next()
                    .ok_or_else(|| cli_error("--duration requires seconds"))?;
                duration = Some(
                    value
                        .parse::<f64>()
                        .map_err(|_| cli_error("--duration must be a number"))?,
                );
            }
            "--no-connect" => {
                no_connect = true;
            }
            "--timing-policy" | "--timing" => {
                let value = args
                    .next()
                    .ok_or_else(|| cli_error("--timing-policy requires a value"))?;
                timing_policy = value.parse().map_err(|msg: String| cli_error(&msg))?;
            }
            "--help" | "-h" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            other => {
                return Err(cli_error(&format!("unknown argument {other:?}")));
            }
        }
    }

    let bundle = bundle.ok_or_else(|| cli_error("--bundle is required"))?;
    Ok(PlayArgs {
        bundle,
        plugin_id,
        duration,
        no_connect,
        timing_policy,
    })
}

fn parse_probe_args(args: impl Iterator<Item = String>) -> Result<ProbeArgs, Box<dyn Error>> {
    let mut args = args;
    let mut bundle: Option<PathBuf> = None;
    let mut plugin_id: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--plugin-id" => {
                let value = args
                    .next()
                    .ok_or_else(|| cli_error("--plugin-id requires a value"))?;
                plugin_id = Some(value);
            }
            "--bundle" => {
                let value = args
                    .next()
                    .ok_or_else(|| cli_error("--bundle requires a path"))?;
                bundle = Some(PathBuf::from(value));
            }
            "--help" | "-h" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            other if other.starts_with("--") => {
                return Err(cli_error(&format!("unknown argument {other:?}")));
            }
            other => {
                if bundle.is_some() {
                    return Err(cli_error(&format!("unexpected argument {other:?}")));
                }
                bundle = Some(PathBuf::from(other));
            }
        }
    }

    let bundle = bundle.ok_or_else(|| cli_error("probe requires a bundle path"))?;
    Ok(ProbeArgs { bundle, plugin_id })
}

fn usage() -> String {
    [
        "usage:",
        "  codebeat play --bundle <path> [--plugin-id <id>] [--duration <secs>] [--no-connect] [--timing-policy <never-early|nearest>]",
        "  codebeat probe <bundle> [--plugin-id <id>]",
    ]
    .join("\n")
}

fn cli_error(message: &str) -> Box<dyn Error> {
    Box::new(io::Error::new(
        io::ErrorKind::InvalidInput,
        message.to_string(),
    ))
}

fn profile_summary(profile: &HostProfile) -> String {
    let grid = profile
        .grid
        .map_or_else(|| "none".to_string(), |grid| grid.to_string());
    let anchor = match profile.anchor {
        Anchor::StreamStart => "stream_start",
        Anchor::BlockStart => "block_start",
    };
    let round = match profile.round {
        Rounding::Floor => "floor",
        Rounding::Ceil => "ceil",
        Rounding::Nearest => "nearest",
    };
    format!("grid={grid} anchor={anchor} round={round}")
}

fn source_label(source: &ProfileSource) -> String {
    match source {
        ProfileSource::Cache(path) => format!("cached in {}", path.display()),
        ProfileSource::Override(path) => format!("override in {}", path.display()),
    }
}

fn note_sequence(sample_rate: u64) -> Vec<ScheduledEvent> {
    let start = sample_rate / 10; // 100 ms
    let note_len = sample_rate * 35 / 100; // 350 ms
    let gap = sample_rate * 5 / 100; // 50 ms
    let step = note_len + gap;
    let notes = [60u8, 64, 67, 72];
    let velocity = 0.8f32;

    let mut events = Vec::with_capacity(notes.len() * 2);
    for (i, &key) in notes.iter().enumerate() {
        let on = start + i as u64 * step;
        let off = on + note_len;
        events.push(ScheduledEvent::note_on(on, key, velocity));
        events.push(ScheduledEvent::note_off(off, key, 0.0));
    }
    events
}

struct Playback {
    processor: Option<ClapPluginProcessor>,
    master: AudioBuffers,
    events: Vec<ScheduledEvent>,
    out_l: jack::Port<jack::AudioOut>,
    out_r: jack::Port<jack::AudioOut>,
    frame_pos: u64,
    last_error: Option<AudioError>,
}

impl jack::ProcessHandler for Playback {
    fn process(&mut self, _client: &jack::Client, ps: &jack::ProcessScope) -> jack::Control {
        let n_frames = ps.n_frames() as usize;
        let Self {
            processor,
            master,
            events,
            out_l,
            out_r,
            frame_pos,
            last_error,
        } = self;

        let out_l_buf = out_l.as_mut_slice(ps);
        let out_r_buf = out_r.as_mut_slice(ps);

        if n_frames > master.max_frames() {
            out_l_buf.fill(0.0);
            out_r_buf.fill(0.0);
            if last_error.is_none() {
                *last_error = Some(AudioError::FramesExceedCapacity {
                    requested: n_frames,
                    capacity: master.max_frames(),
                });
            }
            return jack::Control::Continue;
        }

        master.clear(n_frames);
        if let Some(processor) = processor.as_mut() {
            match processor.process_block(*frame_pos, n_frames, events, master) {
                Ok(()) => {
                    out_l_buf.copy_from_slice(&master.channel(0)[..n_frames]);
                    out_r_buf.copy_from_slice(&master.channel(1)[..n_frames]);
                }
                Err(err) => {
                    out_l_buf.fill(0.0);
                    out_r_buf.fill(0.0);
                    if last_error.is_none() {
                        *last_error = Some(err);
                    }
                }
            }
        } else {
            out_l_buf.fill(0.0);
            out_r_buf.fill(0.0);
        }

        *frame_pos += n_frames as u64;
        jack::Control::Continue
    }
}
