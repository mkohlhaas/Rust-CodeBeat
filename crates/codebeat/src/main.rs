use clap_host::{
    Anchor, AudioBuffers, AudioConfig, AudioError, ClapPluginProcessor, ClapPluginSession,
    ClockInfo, HostClock, HostProfile, MasterBus, MasterMixer, PluginProcessor, Rounding,
    ScheduledEvent, TrackMixer,
};
use codebeat::diagnostic::render_diagnostic;
use codebeat::project::validate_str;
use profiles::{ProfileSource, ProfileStore};
use std::error::Error;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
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
    gain: f32,
    pan: f32,
    mute: bool,
    master_gain: f32,
    master_mute: bool,
    state: Option<PathBuf>,
}

struct ProbeArgs {
    bundle: PathBuf,
    plugin_id: Option<String>,
}

struct SaveStateArgs {
    bundle: PathBuf,
    plugin_id: Option<String>,
    output: PathBuf,
}

struct ParamsArgs {
    bundle: PathBuf,
    plugin_id: Option<String>,
}

struct ValidateArgs {
    project: PathBuf,
}

enum Command {
    Play(PlayArgs),
    Probe(ProbeArgs),
    SaveState(SaveStateArgs),
    Params(ParamsArgs),
    Validate(ValidateArgs),
}

fn main() {
    match run() {
        Ok(code) => {
            if code != 0 {
                std::process::exit(code);
            }
        }
        Err(err) => {
            eprintln!("codebeat: {err}");
            std::process::exit(1);
        }
    }
}

fn run() -> Result<i32, Box<dyn Error>> {
    match parse_args()? {
        Command::Play(args) => {
            run_play(args)?;
            Ok(0)
        }
        Command::Probe(args) => {
            run_probe(args)?;
            Ok(0)
        }
        Command::SaveState(args) => {
            run_save_state(args)?;
            Ok(0)
        }
        Command::Params(args) => {
            run_params(args)?;
            Ok(0)
        }
        Command::Validate(args) => run_validate(args),
    }
}

fn run_validate(args: ValidateArgs) -> Result<i32, Box<dyn Error>> {
    let source = std::fs::read_to_string(&args.project).map_err(|err| {
        cli_error(&format!(
            "cannot read project file {}: {err}",
            args.project.display()
        ))
    })?;
    let result = validate_str(&source);
    if result.is_valid() {
        println!("{}: ok", args.project.display());
        return Ok(0);
    }

    let file_name = args.project.display().to_string();
    for diagnostic in &result.diagnostics {
        eprint!("{}", render_diagnostic(&source, &file_name, diagnostic));
    }
    Ok(1)
}

fn default_audio_config() -> AudioConfig {
    AudioConfig {
        sample_rate: 48_000.0,
        min_frames_count: MIN_FRAMES,
        max_frames_count: MAX_FRAMES,
    }
}

fn run_save_state(args: SaveStateArgs) -> Result<(), Box<dyn Error>> {
    let mut session = ClapPluginSession::load(
        &args.bundle,
        args.plugin_id.as_deref(),
        default_audio_config(),
    )?;
    let bytes = session.save_state()?;
    std::fs::write(&args.output, &bytes)?;
    println!(
        "saved {} bytes from {} [{}] v{} to {}",
        bytes.len(),
        session.plugin_name(),
        session.plugin_id(),
        session.plugin_version(),
        args.output.display()
    );
    Ok(())
}

fn run_params(args: ParamsArgs) -> Result<(), Box<dyn Error>> {
    let mut session = ClapPluginSession::load(
        &args.bundle,
        args.plugin_id.as_deref(),
        default_audio_config(),
    )?;
    let params = session.param_list()?;
    if params.is_empty() {
        println!("{} has no parameters", session.plugin_name());
        return Ok(());
    }
    for param in params {
        let value = session
            .param_value(param.id)?
            .map_or_else(|| "none".to_string(), |value| value.to_string());
        let path = if param.module.is_empty() {
            param.name.clone()
        } else {
            format!("{}/{}", param.module, param.name)
        };
        println!(
            "{}\t{}\tvalue={}\tmin={} max={} default={}\tflags=0x{:x}",
            param.id,
            path,
            value,
            param.min_value,
            param.max_value,
            param.default_value,
            param.flags
        );
    }
    Ok(())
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
    session.set_mixer(TrackMixer {
        gain: args.gain,
        pan: args.pan,
        mute: args.mute,
    });
    if let Some(state_path) = &args.state {
        let bytes = std::fs::read(state_path)?;
        session.load_state(&bytes)?;
        eprintln!(
            "loaded state: {} ({} bytes)",
            state_path.display(),
            bytes.len()
        );
    }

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
    let mut master_bus = MasterBus::new(f64::from(sample_rate));
    master_bus.set_mixer(MasterMixer {
        gain: args.master_gain,
        mute: args.master_mute,
    });
    let stop_frame = (run_secs * f64::from(sample_rate)).ceil() as u64;
    let rendered_frames = Arc::new(AtomicU64::new(0));
    let playback = Playback {
        processor: Some(processor),
        master: AudioBuffers::new(2, MAX_FRAMES as usize),
        master_bus,
        clock: HostClock::new(f64::from(sample_rate)),
        events,
        out_l,
        out_r,
        frame_pos: 0,
        stop_frame,
        rendered_frames: Arc::clone(&rendered_frames),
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

    // JACK runs the audio callback while the main thread services the plugin's
    // main-thread event loop (timers, POSIX fds, and on_main_thread callbacks).
    // Wait until the audio callback has processed the final block and stopped
    // processing on the audio thread, with a safety margin if the graph stalls.
    let deadline = Instant::now() + Duration::from_secs_f64(run_secs + 1.0);
    loop {
        let now = Instant::now();
        if rendered_frames.load(Ordering::Acquire) >= stop_frame || now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        let timeout = remaining.min(Duration::from_millis(20));
        let _service = session.poll_main_thread(timeout);
    }

    let (_client, _notification, mut playback) = active.deactivate()?;
    let clock_info = playback.clock_info();
    if let Some(processor) = playback.processor.take() {
        session.shutdown(processor);
    }
    if let Some(err) = playback.last_error {
        return Err(Box::new(err));
    }
    eprintln!(
        "done: rendered {:.2}s of audio ({} frames)",
        run_secs, clock_info.frame
    );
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
        "save_state" => Ok(Command::SaveState(parse_save_state_args(args)?)),
        "params" => Ok(Command::Params(parse_params_args(args)?)),
        "validate" => Ok(Command::Validate(parse_validate_args(args)?)),
        other => Err(cli_error(&format!(
            "unknown command {other:?}; expected `play`, `probe`, `save_state`, `params` or `validate`"
        ))),
    }
}

fn parse_validate_args(args: impl Iterator<Item = String>) -> Result<ValidateArgs, Box<dyn Error>> {
    let mut project: Option<PathBuf> = None;

    for arg in args {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            other if other.starts_with('-') => {
                return Err(cli_error(&format!("unknown argument {other:?}")));
            }
            other => {
                if project.is_some() {
                    return Err(cli_error(&format!("unexpected argument {other:?}")));
                }
                project = Some(PathBuf::from(other));
            }
        }
    }

    let project = project.ok_or_else(|| cli_error("validate requires a project file path"))?;
    Ok(ValidateArgs { project })
}

fn parse_play_args(args: impl Iterator<Item = String>) -> Result<PlayArgs, Box<dyn Error>> {
    let mut args = args;
    let mut bundle: Option<PathBuf> = None;
    let mut plugin_id: Option<String> = None;
    let mut duration: Option<f64> = None;
    let mut no_connect = false;
    let mut timing_policy = TimingPolicy::default();
    let mut gain = 1.0f32;
    let mut pan = 0.0f32;
    let mut mute = false;
    let mut master_gain = 1.0f32;
    let mut master_mute = false;
    let mut state: Option<PathBuf> = None;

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
            "--gain" => {
                let value = args
                    .next()
                    .ok_or_else(|| cli_error("--gain requires a number"))?;
                gain = value
                    .parse::<f32>()
                    .map_err(|_| cli_error("--gain must be a number"))?;
            }
            "--pan" => {
                let value = args
                    .next()
                    .ok_or_else(|| cli_error("--pan requires a number"))?;
                pan = value
                    .parse::<f32>()
                    .map_err(|_| cli_error("--pan must be a number"))?;
            }
            "--mute" => {
                mute = true;
            }
            "--master-gain" => {
                let value = args
                    .next()
                    .ok_or_else(|| cli_error("--master-gain requires a number"))?;
                master_gain = value
                    .parse::<f32>()
                    .map_err(|_| cli_error("--master-gain must be a number"))?;
            }
            "--master-mute" => {
                master_mute = true;
            }
            "--state" => {
                let value = args
                    .next()
                    .ok_or_else(|| cli_error("--state requires a path"))?;
                state = Some(PathBuf::from(value));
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
        gain,
        pan,
        mute,
        master_gain,
        master_mute,
        state,
    })
}

fn parse_save_state_args(
    args: impl Iterator<Item = String>,
) -> Result<SaveStateArgs, Box<dyn Error>> {
    let mut args = args;
    let mut bundle: Option<PathBuf> = None;
    let mut plugin_id: Option<String> = None;
    let mut output: Option<PathBuf> = None;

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
            "--output" | "-o" => {
                let value = args
                    .next()
                    .ok_or_else(|| cli_error("--output requires a path"))?;
                output = Some(PathBuf::from(value));
            }
            "--help" | "-h" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            other if other.starts_with('-') => {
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

    let bundle = bundle.ok_or_else(|| cli_error("save_state requires a bundle path"))?;
    let output = output.ok_or_else(|| cli_error("save_state requires --output <path>"))?;
    Ok(SaveStateArgs {
        bundle,
        plugin_id,
        output,
    })
}

fn parse_params_args(args: impl Iterator<Item = String>) -> Result<ParamsArgs, Box<dyn Error>> {
    let mut args = args;
    let mut bundle: Option<PathBuf> = None;
    let mut plugin_id: Option<String> = None;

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
            "--help" | "-h" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            other if other.starts_with('-') => {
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

    let bundle = bundle.ok_or_else(|| cli_error("params requires a bundle path"))?;
    Ok(ParamsArgs { bundle, plugin_id })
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
        "  codebeat play --bundle <path> [--plugin-id <id>] [--duration <secs>] [--no-connect] [--state <file>]",
        "                [--gain <n>] [--pan <n>] [--mute] [--master-gain <n>] [--master-mute] [--timing-policy <never-early|nearest>]",
        "  codebeat probe <bundle> [--plugin-id <id>]",
        "  codebeat save_state <bundle> --output <file> [--plugin-id <id>]",
        "  codebeat params <bundle> [--plugin-id <id>]",
        "  codebeat validate <project.cbeat>",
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
    master_bus: MasterBus,
    clock: HostClock,
    events: Vec<ScheduledEvent>,
    out_l: jack::Port<jack::AudioOut>,
    out_r: jack::Port<jack::AudioOut>,
    frame_pos: u64,
    stop_frame: u64,
    rendered_frames: Arc<AtomicU64>,
    last_error: Option<AudioError>,
}

impl Playback {
    fn clock_info(&self) -> ClockInfo {
        self.clock.clock_info()
    }
}

impl jack::ProcessHandler for Playback {
    fn process(&mut self, _client: &jack::Client, ps: &jack::ProcessScope) -> jack::Control {
        let n_frames = ps.n_frames() as usize;
        let Self {
            processor,
            master,
            master_bus,
            clock,
            events,
            out_l,
            out_r,
            frame_pos,
            stop_frame,
            rendered_frames,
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

        if *frame_pos >= *stop_frame {
            if let Some(processor) = processor.as_mut() {
                processor.stop_processing();
            }
            out_l_buf.fill(0.0);
            out_r_buf.fill(0.0);
            *frame_pos += n_frames as u64;
            clock.set_frame(*frame_pos);
            rendered_frames.store(*frame_pos, Ordering::Release);
            return jack::Control::Continue;
        }

        master.clear(n_frames);
        if let Some(processor) = processor.as_mut() {
            match processor.process_block(*frame_pos, n_frames, events, master) {
                Ok(()) => {
                    master_bus.process(master, n_frames);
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
        clock.set_frame(*frame_pos);
        if *frame_pos >= *stop_frame
            && let Some(processor) = processor.as_mut()
        {
            // Stop on the audio thread as CLAP requires; deactivation happens
            // later on the main thread.
            processor.stop_processing();
        }
        rendered_frames.store(*frame_pos, Ordering::Release);
        jack::Control::Continue
    }
}
