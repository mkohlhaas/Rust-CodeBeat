use clap_host::{
    AudioBuffers, AudioConfig, AudioError, ClapPluginProcessor, ClapPluginSession,
    PluginProcessor, ScheduledEvent,
};
use std::error::Error;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

const MAX_FRAMES: u32 = 4096;
const MIN_FRAMES: u32 = 32;

struct PlayArgs {
    bundle: PathBuf,
    plugin_id: Option<String>,
    duration: Option<f64>,
    no_connect: bool,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("codebeat: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let args = parse_args()?;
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

    let mut session = ClapPluginSession::load(
        &args.bundle,
        args.plugin_id.as_deref(),
        config,
    )?;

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

    let out_l = client.register_port("out_l", jack::AudioOut::default())?;
    let out_r = client.register_port("out_r", jack::AudioOut::default())?;

    let events = note_sequence(u64::from(sample_rate));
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

fn parse_args() -> Result<PlayArgs, Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let Some(command) = args.next() else {
        return Err(cli_error(
            "usage: codebeat play --bundle <path> [--plugin-id <id>] [--duration <secs>] [--no-connect]",
        ));
    };
    if command == "--help" || command == "-h" {
        println!(
            "usage: codebeat play --bundle <path> [--plugin-id <id>] [--duration <secs>] [--no-connect]"
        );
        std::process::exit(0);
    }
    if command != "play" {
        return Err(cli_error(&format!(
            "unknown command {command:?}; expected `play`"
        )));
    }

    let mut bundle: Option<PathBuf> = None;
    let mut plugin_id: Option<String> = None;
    let mut duration: Option<f64> = None;
    let mut no_connect = false;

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
    })
}

fn cli_error(message: &str) -> Box<dyn Error> {
    Box::new(io::Error::new(io::ErrorKind::InvalidInput, message.to_string()))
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
