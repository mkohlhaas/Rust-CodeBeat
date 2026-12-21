# Project Design

**Status:** Draft  
**Platform:** Arch Linux, JACK via PipeWire-jack  
**Language:** Pure Rust (host library, application, pattern compiler, YAML compiler, CLI, TUI)  
**Scope:** A YAML-driven live music engine with an Ableton Live–style organization (Tracks, Clips, Scenes in a Session grid, plus an Arrangement timeline). Patterns drive any CLAP synthesizer through a general-purpose Rust audio host.

---

## 1. What it is

A headless, YAML-driven music engine. The user edits a single project YAML file (e.g. `arrangement.yaml`) in Neovim. A Rust daemon watches the file, compiles and validates it, and applies changes at the next musical boundary without interrupting playback. The daemon drives one or more CLAP plugin instances through the same Rust process, mixing and outputting audio via JACK/PipeWire-jack.

The UI is read-only: a Neovim plugin (Lua) consumes a JSON state stream over the socket; the Rust TUI consumes host state directly in-process. Both show the Session grid, Arrangement timeline, and cycle/beat position. Playback also runs fully headless.

Everything is Rust: the audio host, the YAML compiler, the pattern engine, the clock, the state machine, the CLI, and the TUI. No external control plane and no daemon written in another language. CLAP and JACK are C APIs, reached through `clack` and a JACK binding; the point is that no part of the project is written in a second language, not that the process never crosses an FFI boundary.

---

## 2. Workflow

```
edit the project YAML file in Neovim
         │
         ▼
fsnotify detects save → debounce → compile + validate
         │
         ├─ valid  → apply at next cycle boundary (session keeps playing)
         └─ invalid → old session keeps playing; error with line/column shown
         │
         ▼
Rust pattern engine compiles patterns → frame-stamped events → Rust host
         │
         ▼
Rust host renders CLAP plugins → JACK/PipeWire output
         │
         ▼
JSON state stream → Neovim plugin; Rust TUI reads host state directly (read-only monitors)
```

### Daily use

1. Open the project YAML file in Neovim.
2. Edit clip patterns, scenes, track plugins, gain/pan.
3. Save. The daemon recompiles and applies at the next cycle boundary.
4. Watch the Neovim buffer highlights (active clip) or the TUI session grid to see what is playing.
5. Press a scene key to launch scenes, `c` to play a single clip, `t` to play a whole track, `Space` to play/stop, `Shift-Esc` for all notes off (panic). `Esc` alone is reserved for Neovim normal mode.

### Headless use

Run without any UI. It reads the project YAML file, starts the transport, and outputs audio. Control via direct function calls if run as a library, or via the CLI. External clients (e.g. Neovim) connect over a Unix socket using NDJSON.

---

## 3. Architecture

```
┌─────────────────────────────────────────────────────────────────────────────────┐
│ host (single Rust binary, headless daemon)                                      │
│  ┌─────────────────┐  ┌──────────────────┐  ┌─────────────────────────────┐    │
│  │ YAML compiler   │  │ Pattern engine   │  │ Musical clock / cycle state │    │
│  │ + validator     │  │ (scribbletune)   │  │ + scene / arrangement state │    │
│  │ (source spans)  │  │ → events + spans │  │ machine + follow actions    │    │
│  └─────────────────┘  └──────────────────┘  └─────────────────────────────┘    │
│  fsnotify watcher (debounced)                                                   │
│  CLI client  ·  Rust TUI client (direct Rust calls)                             │
│  Unix socket server (NDJSON) — external clients only (Neovim plugin)            │
└───────────────┬──────────────────────────────────────────────┬──────────────────┘
                │ direct Rust calls                            │ clock_info, param_list,
                │ configure / load_state / schedule / set_mixer│ late_event, xrun, state stream
                ▼                                              ▼
┌─────────────────────────────────────────────────────────────────────────────────┐
│ host library (same Rust process, in-process library)                            │
│  General CLAP host: N × plugin instances, opaque patch state bytes via CLAP     │
│  Box<dyn PluginProcessor> per track, exact-timestamp event dispatch             │
│  Port wiring from declared PluginAudioPorts / IS_MAIN                           │
│  JACK/PipeWire process callback → process_block() → mix → limiter → output      │
│  Sample counter = timing truth                                                  │
└─────────────────────────────────────────────────────────────────────────────────┘

Neovim plugin (Lua) ─── reads the JSON state stream over Unix socket (NDJSON)
```

### Pure Rust throughout

The entire stack is Rust. The audio host library, CLI, and TUI live in the same process, so no socket bridges two languages inside the daemon. The CLI and TUI call control methods (`configure`, `schedule`, `set_mixer`, `clock_info`) directly; **only the JACK/PipeWire callback calls `Host::process_block()`**, and it runs on the real-time thread. A Unix socket (NDJSON) is used only for external clients such as the Neovim plugin.

### Host coverage model

The host makes no assumptions about any specific synthesizer and never special-cases one by name. Coverage is defined by **wrapper family**, not by plugin: the large majority of CLAP plugins in the wild are built on one of a handful of frameworks, and each framework requests a fixed set of extensions.

Verified on this machine by scanning the installed bundles. The lists are the wrapper's union, so they over-report what any single plugin uses:

| Family | Installed examples | Extensions referenced |
|---|---|---|
| **JUCE** (`clap-juce-extensions`) | Dexed, Stochas, Surge XT, Surge XT Effects | `audio-ports`, `audio-ports-activation`, `audio-ports-config`, `context-menu`, `gui`, `latency`, `log`, `note-name`, `note-ports`, `param-indication`, `params`, `posix-fd-support`, `preset-load`, `remote-controls`, `render`, `resource-directory`, `state`, `state-context`, `tail`, `thread-check`, `thread-pool`, `timer-support`, `track-info`, `voice-info` |
| **DPF** (DISTRHO) | Cardinal, CardinalSynth, CardinalFX | `audio-ports`, `gui`, `latency`, `note-ports`, `params`, `posix-fd-support`, `state`, `timer-support` |

**Core set (always implemented).** Seven extensions are enough to load, play and save on both families:

| Extension | Host provides |
|---|---|
| `clap.audio-ports` | port discovery, `rescan` |
| `clap.note-ports` | note port discovery, dialect negotiation |
| `clap.params` | `rescan`, `clear`, `request_flush` |
| `clap.state` | `mark_dirty` |
| `clap.latency` | `changed` |
| `clap.log` | `log` |
| `clap.thread-check` | `is_main_thread`, `is_audio_thread` |

**Note dialect (MIDI is only an event encoding).** CLAP note ports advertise dialects in `supported_dialects`, and notes travel inside `clap_process` as either semantic `clap_event_note` events (the CLAP dialect) or 3-byte MIDI 1.0 messages wrapped in `clap_event_midi` (the MIDI dialect). This is not external MIDI: no MIDI hardware, files, JACK MIDI ports, CC, or MIDI clock. Both installed wrapper families default to the MIDI dialect (`clap-juce-extensions` adds the CLAP dialect only when the plugin opts in; DPF advertises MIDI only), so the host negotiates per port. In v1 it uses the port's `preferred_dialect` if supported, otherwise CLAP dialect if offered, otherwise MIDI, and implements the minimal note-on/note-off encoder. SysEx, MIDI 2, and MPE are not used in v1.

**Main-loop set (needed by both families).** `clap.timer-support` and `clap.posix-fd-support` are requested by JUCE *and* DPF, so the host must own a main-thread event loop: a timer queue, an fd poll set, and `on_main_thread` dispatch. `clap.thread-pool` may return `false`; plugins fall back.

**Everything else: NULL and log.** Any extension not implemented returns `NULL` from `get_extension` and is logged at `INFO` with the plugin name. That log is the to-do list: an extension gets implemented when a real plugin asks for it, never because the specification lists it. Returning `NULL` is valid CLAP — plugins must degrade gracefully — and it is how DAWs behave.

**Bundle forms.** A bundle path may be a shared object (`Surge XT.clap`) or a directory holding several plugins (`Cardinal.clap` contains `Cardinal`, `CardinalSynth` and `CardinalFX`). Both are supported; `plugin_id` selects inside a bundle and defaults to the first plugin.

### Quantization profile (measured, not queried)

CLAP provides no way to ask a plugin whether it quantizes events internally, and several do: Surge XT runs events on a 32-sample grid anchored at stream start and rounds down (verified in its source). The host therefore keeps a profile per plugin, produced by **measurement**:

```rust
pub struct HostProfile {
    pub grid: Option<u64>,   // None = sample-exact
    pub anchor: Anchor,      // StreamStart | BlockStart
    pub round: Rounding,     // Floor | Ceil | Nearest
}
```

- **Measurement.** Offline-render the plugin and sweep the gap `k` between two note-ons; `Δ(k)` is a staircase whose first step is `grid`. Attack shape and latency cancel because both onsets share them. A second pass uses a block size coprime with the measured grid to distinguish `StreamStart` from `BlockStart`. The probe is asserted against ground truth: Surge XT must measure `grid = 32`, `StreamStart`, `Floor`; Dexed measures `grid = 64`, `StreamStart`, `Ceil`.
- **Storage.** Keyed by `clap_plugin_descriptor.id` + version and cached in `~/.cache/codebeat/profiles.toml`. A hand-written override may live in `~/.config/codebeat/profiles.toml` and is logged when it wins. Profiles are machine state and never part of the project YAML.
- **Compensation.** Default policy is per-track `never_early`: event stamps are pre-rounded up to `grid`, so a plugin that floors lands exactly on the requested frame. `nearest` is the opt-out. Without this, two tracks on different plugins drift apart by up to one grid.

Block size is a multiple of the coarsest measured grid (32 samples today) and starts at frame 0. This is not cosmetic: with an aligned block the grid coincides with block boundaries, so rounding is always early and bounded; with a sub-32 or unaligned block, events can land late instead and compensation goes the wrong way.

---

## 4. Components

### 4.1 Rust control plane (same binary as the host)

Crate layout: `clap-host` is the audio-host library; `codebeat` is the binary and contains the control plane, the pattern compiler as a module (see §4.3), the CLI and UI glue.

| Responsibility | Details |
|---|---|
| YAML compiler/validator | Parses the project YAML file, validates aliases against the CLAP parameter catalog, produces source-spanned diagnostics |
| Pattern engine | Compiles scribbletune-style pattern strings into absolute frame-stamped `ScheduledEvent`s |
| Musical clock | Owns cycle position (`cps`), maps cycles ↔ absolute frames, emits cycle boundaries |
| Scene/arrangement state machine | Holds active scene, queued launches, follow actions, arrangement playhead |
| Event scheduler | Sends frame-stamped events to the host via direct Rust calls |
| fsnotify watcher | Watches the YAML parent directory, debounces saves, recompiles on change |
| CLI | Command-line interface calling host methods directly (same process) |
| Rust TUI | TUI client consuming host state via direct Rust calls (same process) |
| Unix socket server | NDJSON protocol for external clients (Neovim plugin): `configure`, `load_state`, `schedule`, `set_mixer`, `clock_info`, `hello` |

### 4.2 Rust audio host (`host`)

| Responsibility | Details |
|---|---|
| CLAP loading | Loads bundles (file or directory) by explicit path, instantiates plugins via clack; selects by `plugin_id` |
| `PluginProcessor` trait | Object-safe wrapper per track; `process_block`, `profile`, `port_layout` |
| Event dispatch | Converts absolute event frames to block-relative CLAP `time` offsets; exact timestamps, no host grid |
| Port wiring | Allocates input/output buffers from declared `PluginAudioPorts`; auto-detects `IS_MAIN` |
| State management | Passes opaque bytes to `state.load`/`state.save`; no plugin-format parsing |
| Mixer | Per-track gain/pan/mute and master gain/mute. Values are defined in the project YAML as static defaults (source of truth for initial state) but can later be replaced by dynamic functions (automation, LFO, envelope) for time-varying control. Managed via `set_mixer()` at runtime or by editing the YAML and saving. Applied each block in `process_block()` during the mix stage. |
| JACK/PipeWire | `process_callback` → `Host::process_block()`; runs on the real-time Rust thread |
| Main-thread event loop | Timer queue, fd poll set, thread pool, `on_main_thread` dispatch; satisfies `timer-support`, `posix-fd-support`, `thread-pool` and `request_callback` |

```rust
/// One started CLAP instance. Object-safe; one per track.
pub trait PluginProcessor: Send {
    /// Process one block. Events carry exact block-relative CLAP `time` offsets.
    fn process_block(
        &mut self,
        block_start: u64,
        n_frames: usize,
        events: &[ScheduledEvent],
        audio: &mut AudioBuffers,
    ) -> Result<(), AudioError>;

    /// Measured behaviour of this instance (see "Quantization profile").
    fn profile(&self) -> HostProfile;

    /// Declared port layout, used for buffer allocation.
    fn port_layout(&self) -> PortLayout;
}
```

### 4.3 Pattern compiler (module in `codebeat`)

A module inside the `codebeat` binary crate, not a separate crate. It compiles pattern strings into frame-stamped `ScheduledEvent`s and knows nothing about CLAP, plugins, or audio.

**Syntax (scribbletune-inspired):**
- `c4 d4 e4 f4` — whitespace-separated tokens; each top-level token takes an equal share of the cycle
- `c4*2` — subdivide: the token is split into 2 equal sub-steps, the note/chord retriggered at each
- `[c4 e4 g4]` — chord: one token, all notes trigger together at its start
- `r` — rest: one token with no events

**Timing — the pattern fills one cycle:**
- A clip's `pattern` is exactly one cycle long and repeats for `cycles` cycles (`cycles: 4` means the pattern loops four times).
- `token_frames = cycle_frames / token_count`, where `cycle_frames = sample_rate / cps`.
- Event frames are computed from the absolute cycle position (`k + i / token_count`), not by accumulating rounded step lengths, so rounding does not drift.
- Note-off is at `note_on + legato × token_frames`.
- Note names use scientific pitch: `c4` = MIDI 60, `a4` = 69; sharps (`c#4`) and flats (`db4`) are accepted.
- A `cps` change starts a new tempo epoch at the cycle boundary where it applies: `cycle(frame) = epoch_cycle + (frame − epoch_frame) × cps / sample_rate`. Cycle position stays continuous, with no jump.

**Worked example** — 48 kHz, `cps: 0.5625` (135 BPM at 4 beats/cycle), so one cycle is `48000 / 0.5625 ≈ 85333.33` frames:

| Clip | Pattern | Cycle 1 events (frame: on/off) |
|---|---|---|
| `kick` | `c1*4`, legato 0.5 | 0/10667, 21333/32000, 42667/53334, 64000/74667 |
| `acid` | `[c1 e1 g1] r`, legato 0.8 | chord on 0, off 34133; rest at 42667; repeats every 85333 frames |

`kick` has one top-level token (`c1*4`) subdivided into four 21333-frame steps. `acid` has two top-level tokens, so the chord fills 42667 frames and the rest fills the other half of the cycle.

---

## 5. Data Model

### Session

```yaml
session:
  cps: 0.5625          # cycles per second (135 BPM at 4 beats/cycle)
  quantize: 1 cycle    # none | 1/4 | 1 cycle | 4 cycles
  autoplay: true
  start: intro         # scene entered on load

mixer:
  master_gain: 1.0
  master_mute: false
```

### Tracks

```yaml
tracks:
  drums:
    plugin: /usr/lib/clap/example.clap    # explicit bundle path
    patch: patches/909-kit                  # project-relative patch, decoded before load_state
    gain: 0.9
    pan: 0.0
    mute: false
    aliases:
      cutoff: filter/1/cutoff               # resolved to a CLAP parameter ID
  bass:
    plugin: /usr/lib/clap/example.clap
    patch: patches/acid-bass
    gain: 0.8
    pan: 0.0
    mute: false
    aliases:
      cutoff: filter/1/cutoff
      drive: waveshaper/drive
```

### Clips

```yaml
clips:
  kick:
    track: drums
    cycles: 1
    legato: 0.5
    pattern: 'c1*4'
  perc:
    track: drums
    cycles: 1
    legato: 0.5
    pattern: '[c1 c1 e1 g1]'
  acid:
    track: bass
    cycles: 4
    legato: 0.8
    pattern: '[c1 e1 g1] r'
```

### Scenes

```yaml
scenes:
  intro:
    key: "intro"
    clips: { drums: [kick] }
    follow: { after: 8, next: build }
  build:
    key: "build"
    clips: { drums: [kick, perc] }
    follow: { after: 8, next: drop }
  drop:
    key: "drop"
    clips: { drums: [kick, perc], bass: [acid] }
    follow: { after: 16, next: self }
```

### Arrangement (optional, post-v1)

v1 is Session-only; the timeline is a later milestone.

```yaml
arrangement:
  loop: [0, 64]
  clips:
    - { clip: kick, start: 0,  length: 64 }
    - { clip: acid, start: 16, length: 32 }
```

### ScheduledEvent (wire protocol)

```json
{ "kind": "note_on",  "frame": 1024, "track": "drums", "key": 36, "velocity": 0.8 }
{ "kind": "note_off", "frame": 2048, "track": "drums", "key": 36 }
{ "kind": "param",    "frame": 2048, "track": "bass",  "id": 4092842705, "value": 0.9 }
```

---

## 6. Timing Model

- **Host sample counter** (frames since stream start) is the single time base. `clap_process.steady_time` carries it to every plugin and advances by `frames_count` on each call.
- **Cycles are a pure function of the frame counter** within a tempo epoch: `cycle(frame) = epoch_cycle + (frame − epoch_frame) × cps / sample_rate`. There is no wall clock and no periodic re-sync, because there is nothing to drift against. A `cps` change starts a new epoch at the cycle boundary where it applies. Events are sent ~50–100 ms ahead of the block that will consume them: at the current 1024-frame quantum (21.3 ms at 48 kHz) that is 2–5 blocks.
- **The host** processes each CLAP instance in the blocks JACK delivers — variable in size, because the PipeWire quantum can change — and passes each block's events timestamped relative to its start. Block sizes must be multiples of the coarsest measured grid (32 samples); PipeWire quantums here are (min 32, max 2048). It does **not** split a plugin `process()` call at arbitrary event frames.
- **Two kinds of boundary.** Note and parameter events are exact-frame. Track-set changes, patch changes and mixer swaps happen at the first *block* boundary at or after the cycle boundary, because a processor cannot be swapped mid-block.
- **Lookahead horizon.** The scheduler never schedules past the next cycle boundary: its horizon is `min(lookahead, next_boundary)`. Otherwise a hot reload at the boundary would leave events already queued for the old configuration.
- **Prepare then publish.** New or reconfigured plugins are loaded, activated and state-loaded on the control thread, then published to the audio thread by an atomic swap. The audio thread swaps at a block boundary and the old graph is reclaimed off-thread. `configure`, `load_state` and patch changes are never performed on the audio thread.
- **Real-time contract.** The audio thread allocates nothing, takes no locks, performs no I/O, logs nothing and does not panic. Events arrive through a fixed-capacity queue; configuration arrives through an atomic swap.
- **Plugin quantization** is measured, not queried. An event stamped for frame F takes effect on the plugin's own grid (see "Quantization profile"), and the host compensates per track with the `never_early` policy so that the plugin's rounding lands on the requested frame.
- **Cycle boundaries** are instants where the cycle position is an integer (1.0, 2.0, 3.0, …). Scene launches, hot reload, clip removal, and patch changes take effect at the next cycle boundary.
- **Late event:** An event is `late_event` if it reaches the host after the host has started the block containing its effective frame. The scheduler can widen its lookahead lead if needed.

---

## 7. Control API (v1)

### In-process (same process)

The CLI and TUI are Rust crates that call `Host` methods directly; there is no socket, no NDJSON, no serialization boundary.

| Method | Meaning |
|---|---|
| `host.configure(tracks, ...)` | Replace track set; each track: bundle path, plugin ID, state bytes, gain/pan/mute |
| `host.load_state(track, bytes)` | Opaque state bytes for a track (cycle-boundary patch change) |
| `host.schedule(events)` | Frame-stamped note/parameter events |
| `host.set_mixer(...)` | Gain/pan/mute without reconfiguring tracks |
| `host.clock_info()` | Coherent frame + timestamp snapshot |
| `host.param_list(track)` | Dump the parameter table (`ParamInfo`: id, name, module, min/max, default, flags) |
| `host.shutdown()` | Stop the host cleanly |

The host reports back via direct returns and callbacks: `started`, `param_list`, `late_event`, `xrun`, `error`, `clock_info`. The audio callback is the only caller of `process_block`; control methods are called from the control thread and take effect as described in §6.

### Out-of-process (Unix socket, NDJSON)

External clients (e.g. the Neovim plugin) connect over a Unix domain socket using newline-delimited JSON. The same operations are available:

| Op | Direction | Meaning |
|---|---|---|
| `hello` | client → host | Handshake, protocol version |
| `configure` | client → host | Replace track set; each track: bundle path, plugin ID, state bytes, gain/pan/mute |
| `load_state` | client → host | Opaque state bytes for a track (cycle-boundary patch change) |
| `schedule` | client → host | Frame-stamped note/parameter events |
| `set_mixer` | client → host | Gain/pan/mute without reconfiguring tracks |
| `clock_info` | client → host | Request coherent frame + timestamp snapshot |
| `shutdown` | client → host | Stop the host cleanly |
| `started` / `param_list` / `late_event` / `xrun` / `error` / `clock_info` | host → client | Responses and notifications |

Patch files are decoded into opaque bytes before `load_state`; the host only calls CLAP `state.load`.

---

## 8. UI

### Neovim plugin (primary, Lua)

- **In-buffer highlighting** in the project YAML file: active scene lines, active clip entries.
- **Revision guard:** Highlights show only while the buffer is unmodified and its content hash matches the revision the daemon compiled. First keystroke clears them; they return after a save + successful compile.
- **Panels** (read-only floating/scratch buffers): Now Playing, Session grid, Arrangement timeline (post-v1).
- **Keymaps:** scene keys launch scenes, `c` play a single clip, `t` play a whole track, `Space` play/stop, `Shift-Esc` panic; commands to open/close panels. `Esc` alone is reserved for Neovim normal mode.
- **Buttons:** panels include clickable button regions for each scene, clip, and track (launch scene, play clip, play track, play/stop, all notes off). Buttons mirror the keymaps and are activated by mouse click or keyboard focus in panels.
- Lua, no framework dependency; consumes the JSON state stream over the Unix socket (NDJSON) from the daemon.

**Playback controls (both UIs):**

| Control / Button | Action | Scope |
|---|---|---|
| Scene key / scene button | Launch scene | Whole scene (all its clips across tracks) |
| `c` / clip button | Play single clip | One clip on its track only |
| `t` / track button | Play whole track | All clips assigned to that track |
| `Space` / play button | Play/stop transport | Global start/stop |
| `Shift-Esc` / panic button | All notes off | Silence all sounding notes |
| `Esc` | Neovim normal mode | Reserved by Neovim, no audio action |
| Track gain/pan/mute buttons | Adjust track mix | Individual track (defined in YAML, source of truth; replaceable by dynamic functions later) |
| Master gain/mute buttons | Adjust master mix | Global (defined in session `mixer:`, source of truth; replaceable by dynamic functions later) |

### Rust TUI (early, fallback)

- Terminal UI consuming the host state directly: Session grid with per-clip / per-scene / per-track launch buttons, now-playing with highlights, status line. Buttons are activated by key or mouse click. `Esc` has no audio function in the TUI.
- Runs in a terminal split next to Neovim or inside `:terminal`; works over SSH.

### Optional later

- Browser/tablet monitor served by the daemon, server-rendered Rust HTML + a small vanilla-JS file. Optional; not planned now.

---

## 9. Non-Goals (Explicitly Out of Scope)

- **No plugin names in the host core.** Behaviour differences between plugins are measured data (`HostProfile`, §3), never code paths: no `if plugin == …`, no hard-coded block sizes or grids. Coverage is generic by wrapper family. Mixer values are plain floats for now; dynamic function support is a later milestone.
- **No obligation to implement every CLAP extension.** Unimplemented extensions return `NULL` from `get_extension` and are logged; an extension is added when a real plugin requests it. This is valid CLAP and keeps the host small.
- **No alias resolution in the host.** Human-readable parameter names are the Rust control plane's concern.
- **No OSC control surface at runtime.**
- **No offline render inside the host library.** Offline rendering is a separate tool (the probe and the test harness) built on `PluginProcessor`.
- **No plugin-format conversion in the host.** Patch files are decoded before `load_state`.
- **No implicit directory scanning.** Plugins are loaded by explicit bundle path per track. A `codebeat scan` command may list installed bundles and their extensions; the daemon never scans on startup.

---

## 10. Implementation Plan (Milestones)

### M1 — Audible via JACK
- `clap-host`: bundle load (file and directory), minimal `clap_host`, `activate`, port discovery, `PluginProcessor`, `process_block`, note-on/off dispatch, master sum
- `codebeat`: `jack` client with 2 output ports, `process → Host::process_block`; `codebeat play --bundle <path>` plays a short hardcoded note sequence
- Done when Surge XT sounds through PipeWire-JACK and `pw-record` captures the onset

### M2 — Probe and quantization profile
- `codebeat probe <bundle>`: offline render, sweep the gap between two note-ons, measure `HostProfile`
- Asserted against ground truth: Surge XT = 32 / StreamStart / Floor; Dexed = 64 / StreamStart / Ceil (measured, not sample-exact)
- Cache `~/.cache/codebeat/profiles.toml`; `never_early` compensation applied at scheduling time
- Runs in CI (no JACK, no real-time thread)

### M3 — Mixer, limiter, params, state
- Per-track gain/pan/mute and master gain/mute; built-in lookahead limiter on master
- `param_list` from `ParamInfo` (values are plain, not normalized), `params::flush`
- `state.save` / `state.load` opaque bytes; CLI `save_state` writes `.state` files used by `patch:`
- `set_mixer`, `clock_info`, `shutdown`

### M4 — Main-thread event loop and coverage
- Timer queue, fd poll set, thread pool, `on_main_thread` dispatch; `request_restart`, `request_callback`
- Core 7 + main-loop set; `NULL`-and-log for every unimplemented extension
- Done when every installed JUCE and DPF plugin loads and plays, and its extension requests appear in the log

### M5 — Control plane
- YAML compiler/validator with source spans
- Pattern module: the "fills one cycle" rules and worked example in §4.3
- Musical clock: cycles ↔ frames, tempo epochs, cycle boundaries
- `codebeat play project.yaml` with scenes, no hot reload yet
- Session grid only; Arrangement deferred

### M6 — Live engine
- fsnotify debounce, hot reload at the next cycle boundary
- Lookahead horizon `min(lookahead, next_boundary)`; prepare-then-publish graph swap
- Enforce the real-time contract (no allocation, locks, I/O, logging, or panics on the audio thread)
- Follow actions; panic via `CLAP_EVENT_NOTE_CHOKE`
- NDJSON Unix socket, state stream, `hello` snapshot

### M7 — Neovim plugin
- Lua: revision-guarded in-buffer highlights, Now Playing and Session grid panels, keymaps and buttons
- `--validate` CLI

### M8 — Polish
- `codebeat scan` (optional bundle discovery)
- Host supervision/restart with state restore
- Rust TUI (optional)
- Documentation and example project YAML

---

## 11. Environment (this machine)

- Rust 1.100.1 / cargo 1.100.1, gcc, pkg-config
- PipeWire 1.6.12 running; clock 48 kHz, quantum 1024 (min 32, max 2048); JACK via PipeWire-jack (`jack` pkg-config 3.1612.0)
- PipeWire tools (`pw-link`, `pw-cli`, `pw-dump`, `pw-record`, `pw-metadata`)
- Installed CLAP bundles: `Surge XT.clap`, `Surge XT Effects.clap`, `Dexed.clap`, `Stochas.clap` (JUCE); `Cardinal.clap/` directory with `Cardinal`, `CardinalSynth`, `CardinalFX` (DPF)
- Crates: `clack-host 0.2`, `clack-extensions 0.2`, `jack 0.14`

---

## 12. Resolved Questions

None remain open.

- **AudioBuffers representation:** host-owned planar buffers (`Vec<f32>` per channel, handed to the plugin as `&mut [f32]`).
- **Pattern compiler location:** a module inside the `codebeat` binary crate — not a separate crate.
- **Variable block size:** supported (`min_frames_count < max_frames_count`); sizes must be multiples of the coarsest measured grid.
- **Limiter:** built-in lookahead limiter in Rust on the master bus.
- **Pattern semantics:** the pattern fills one cycle and repeats for `cycles` cycles, computed from absolute cycle positions (§4.3); `c4` = MIDI 60. A `cps` change starts a new tempo epoch at a cycle boundary.
- **Session vs Arrangement:** Session grid only for v1; Arrangement post-v1.
- **First milestone:** audible via JACK (load Surge XT, play a note through PipeWire-JACK).
- **Patches:** opaque CLAP state bytes; no `.fxp`/`.sub3` decoding.
- **UI order:** Neovim plugin first; Rust TUI optional/later.
- **Note port dialect:** negotiated per port from `clap_note_port_info.supported_dialects` — use `preferred_dialect` if supported, otherwise CLAP dialect if offered, otherwise MIDI. MIDI here is only a CLAP note-event encoding (no external MIDI in v1); SysEx, MIDI 2 and MPE are unused.
- **Timing policy:** exact-frame events plus the measured `HostProfile`, compensated per track with `never_early` (`ceil`); `nearest` is the opt-out.
- **Plugin GUIs:** `clap.gui` is returned as `NULL` and logged until wanted; the main-loop set exists so GUI hosting can be added without redesigning.

---

*End of design.*
