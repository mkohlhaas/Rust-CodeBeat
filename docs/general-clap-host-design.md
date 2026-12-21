# General CLAP Host Design

**Status:** Finalized  
**Target:** Working general CLAP host  
**Platform:** Arch Linux, JACK via PipeWire-jack  
**Scope:** Loads any CLAP plugin; no synthesizer-specific quirks in the host core

---

## 1. Core principles

| Principle | Meaning |
|---|---|
| **Plugin is opaque** | The host knows nothing about a plugin's internal DSP, file formats, or block structure. It interacts only through CLAP extensions. |
| **Exact timestamps** | Events are delivered to the plugin at their exact CLAP `time` offset within the process block. The host imposes no grid, quantization, or rounding. |
| **Declared ports** | Audio and note port layout, channel counts, and the main output are read from the plugin's declared extensions, not hard-coded. |
| **Opaque state** | `state.load`/`state.save` bytes are passed through untouched. The host does not parse `.fxp`, `sub3`, XML, or any other container. |
| **Trust plugin metadata** | `ParamInfo.default_value`, `get_latency`, parameter flags, and port flags are taken at face value as reported by the plugin. |
| **Multi-plugin** | Different tracks in the same session may run different CLAP plugin types simultaneously. |

---

## 2. Architecture

The entire stack is **pure Rust**: the host library, the application, and the scribbletune-style pattern compiler. The host is an in-process Rust library. Your Rust application links against it, loads CLAP bundles, creates tracks, and calls `process_block()` directly from its audio callback (JACK via PipeWire-jack on Arch Linux).

```
┌─────────────────────────────────────┐
│ Rust application (in-process)       │
│  - Load CLAP bundles by explicit    │
│    bundle path per track            │
│  - Create tracks with plugins       │
│  - Compile scribbletune patterns    │
│  - Call process_block() per block   │
└──────────────┬──────────────────────┘
               │ direct Rust calls
┌──────────────▼──────────────────────┐
│ Host library (same process)         │
│  - Box<dyn PluginProcessor> per track│
│  - Exact-timestamp event dispatch   │
│  - Port-driven audio wiring         │
└─────────────────────────────────────┘
```

There is no separate daemon, no Unix socket, no NDJSON protocol, no Go control plane, and no FFI boundary. Events and audio buffers are passed directly through Rust function calls.

Pattern generation (scribbletune-style) happens in your Rust application and feeds events into `process_block()` directly. The host library never knows about patterns, chords, or scales — it only receives absolute frame-stamped note and parameter events.

---

## 3. Direct API

### PluginProcessor trait (object-safe)

Each track owns a boxed trait object wrapping a started CLAP audio processor:

```rust
trait PluginProcessor: Send {
    /// Process one block. `events` carry exact block-relative CLAP `time` offsets.
    /// `audio` provides input/output buffers matched to the plugin's declared ports.
    fn process_block(
        &mut self,
        block_start: u64,
        n_frames: usize,
        events: &[ScheduledEvent],
        audio: &mut AudioBuffers,
    ) -> Result<(), AudioError>;

    /// Observed capabilities of this plugin instance (read at load time).
    fn caps(&self) -> PluginCaps;

    /// Declared port layout for buffer allocation.
    fn port_layout(&self) -> PortLayout;
}
```

### Track

```rust
pub struct Track {
    pub name: String,
    pub processor: Box<dyn PluginProcessor>,
    pub gain: f32,
    pub pan: f32,
    pub mute: bool,
}
```

### Host

```rust
pub struct Host {
    sample_rate: f64,
    tracks: Vec<Track>,
    frame_counter: u64,
}

impl Host {
    /// Create a new host at the given sample rate.
    pub fn new(sample_rate: f64) -> Self { ... }

    /// Load a CLAP bundle and create a track.
    /// `bundle_path` is explicit; `plugin_id` selects inside the bundle (None = first).
    pub fn add_track(
        &mut self,
        name: &str,
        bundle_path: &str,
        plugin_id: Option<&str>,
    ) -> Result<(), HostError> { ... }

    /// Replace a track's plugin state with opaque bytes.
    pub fn load_state(&mut self, track: &str, bytes: &[u8]) -> Result<(), HostError> { ... }

    /// Schedule frame-stamped events for delivery on the next `process_block` call.
    pub fn schedule(&mut self, events: Vec<ScheduledEvent>) { ... }

    /// Process one audio block. Call this from your JACK/PipeWire process callback.
    pub fn process_block(
        &mut self,
        n_frames: usize,
        input_audio: &[&[&[f32]]],   // [port][channel][frame]
        output_audio: &mut [&mut [&mut [f32]]], // [port][channel][frame]
    ) -> Result<(), HostError> { ... }

    /// Dump a track's CLAP parameter table.
    pub fn param_list(&self, track: &str) -> Vec<ParamFact> { ... }
}
```

### ScheduledEvent

```rust
pub enum ScheduledEvent {
    NoteOn { frame: u64, track: usize, key: u8, velocity: f64 },
    NoteOff { frame: u64, track: usize, key: u8 },
    Param { frame: u64, track: usize, id: u32, value: f64 },
}
```

Events carry **absolute host frame stamps**. The host converts them to block-relative CLAP `time` offsets internally:

```
event.frame - block_start  →  CLAP event time
```

No `floor(frame / N) * N`, no "early by up to N samples," no host-imposed grid.

---

## 4. Plugin capability model

Capabilities are **observed at load time by querying the plugin's CLAP extensions**, not hard-coded per plugin name:

```rust
pub struct PluginCaps {
    /// If the plugin internally quantizes events to a fixed grid, the grid size
    /// in samples. `None` means the plugin honors exact timestamps (the expected
    /// case for a well-behaved CLAP plugin).
    pub quantize_grid: Option<u64>,

    /// Whether the plugin accepts variable block sizes (min_frames_count <
    /// max_frames_count).
    pub variable_blocks: bool,

    /// Whether `ParamInfo.default_value` is trustworthy.
    pub trust_defaults: bool,

    /// Whether `get_latency` may be queried before activation.
    pub latency_anytime: bool,

    /// Declared note input port index and preferred dialect, if any.
    pub note_port: Option<NotePortInfo>,
}
```

A plugin that quantizes internally reports its grid as an observation. The host may surface this to the user, but it does **not** force every plugin onto that grid.

---

## 5. Event dispatch

Events are delivered at exact block-relative timestamps. The host does not quantize, round, or impose a grid. If a plugin internally quantizes (e.g. Surge XT's 32-sample block), that behavior is contained inside the plugin; the host reports the frames it actually sent.

`late_event` reporting uses exact frames: an event is late if its effective frame is below the block end that has already started processing.

---

## 6. Audio port wiring

- Inputs and outputs are allocated per the plugin's declared `PluginAudioPorts`.
- The main output is the port with the `IS_MAIN` flag. If none is marked main, fall back to port 0.
- Channel counts come from the port declarations (stereo, mono, quad, etc.).
- Audio input content is whatever your application provides (silence, microphone, sidechain, etc.). The host does not zero inputs by default.

---

## 7. State management

```rust
// The application passes opaque bytes directly:
host.load_state("bass", &bytes)?;
```

No `.fxp` detection, no `sub3` extraction, no XML parsing. Format conversion, if needed, happens outside the host (in your patch management tooling).

---

## 8. Parameters

- Parameter identity is the CLAP parameter ID (`u32`).
- Names, modules, min/max, defaults, and text come from `ParamInfo`.
- `default_value` is trusted unless the plugin proves otherwise.
- Human-readable aliases (e.g. `filter/1/cutoff`) are a concern of the UI/pattern layer above the host, not the host itself.

---

## 9. Latency

Queried via `PluginLatency` at any time, as CLAP permits. The host does not defer the query until after activation.

---

## 10. Block size

`min_frames_count` and `max_frames_count` are negotiated with the plugin during activation. The host passes the block size it receives from the JACK callback through to `process()`. Variable blocks are supported when the plugin declares them.

---

## 11. Multi-plugin sessions

Each track can load a different CLAP bundle. The engine holds one `Box<dyn PluginProcessor>` per track, so any combination of CLAP plugins runs in the same audio callback with independent event queues and state.

---

## 12. Pattern layer (scribbletune-style)

The host does not implement patterns. Your application compiles scribbletune-style strings into `ScheduledEvent` values and passes them to `Host::schedule()` or directly into `process_block()`:

- **String notation:** `c4 d4 e4 f4`, `c4*2`, `[c4 e4 g4]` chords, `r` for rests
- **Output:** absolute frame-stamped `note_on`/`note_off` events
- **Integration:** your application generates events and feeds them to the host via direct Rust calls

---

## 13. Non-goals (explicitly out of scope)

- **No Surge XT special-casing.** No `sub3`, `.fxp`, `SURGE_BLOCK`, `Pckn(0,0,key,1)`, zeroed inputs, or port-0-main assumptions in the host core.
- **No Cardinal special-casing.** Same principle.
- **No Strudel/TidalCycles pattern language.** Scribbletune-style string notation lives outside the host.
- **No alias key format.** Human-readable parameter names are the UI layer's concern.
- **No Go control plane / FFI / cgo.** The entire stack is pure Rust: host library, application, and pattern compiler. Events and audio buffers pass through direct Rust function calls.
- **No offline render built into the host library.** Offline rendering is a separate tool that uses the same `PluginProcessor` trait.
- **No plugin-format conversion.** Unwrapping `.fxp`, VST presets, etc. happens outside the host.
- **No directory scanning.** Plugins are loaded by explicit bundle path per track.

---

## 14. Finalized decisions

| Question | Decision |
|---|---|
| Audio backend | JACK via PipeWire-jack (Arch Linux only) |
| Plugin discovery | Explicit bundle paths per track |
| Plugin erasure | `Box<dyn PluginProcessor>` trait object |
| Pattern behavior | scribbletune-style strings; host receives only absolute frame-stamped events |

---

*End of design.*
