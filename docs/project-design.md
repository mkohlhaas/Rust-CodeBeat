# Project Design

**Status:** Draft  
**Platform:** Arch Linux, JACK via PipeWire-jack  
**Language:** Pure Rust (host library, application, pattern compiler, YAML compiler, CLI, TUI)  
**Scope:** A YAML-driven live music engine with an Ableton Live–style organization (Tracks, Clips, Scenes in a Session grid, plus an Arrangement timeline). Patterns drive any CLAP synthesizer through a general-purpose Rust audio host.

---

## 1. What it is

A headless, YAML-driven music engine. The user edits a single project YAML file (e.g. `arrangement.yaml`) in Neovim. A Rust daemon watches the file, compiles and validates it, and applies changes at the next musical boundary without interrupting playback. The daemon drives one or more CLAP plugin instances through the same Rust process, mixing and outputting audio via JACK/PipeWire-jack.

The UI is read-only: a Neovim plugin (Lua) consumes a JSON state stream over the socket; the Rust TUI consumes host state directly in-process. Both show the Session grid, Arrangement timeline, and cycle/beat position. Playback also runs fully headless.

Everything is Rust: the audio host, the YAML compiler, the pattern engine, the clock, the state machine, the CLI, and the TUI. No external control plane, no FFI boundary, no daemon written in another language.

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

The entire stack is Rust. The audio host library, CLI, and TUI live in the same process. There is no FFI boundary and no socket bridging two languages within the daemon — CLI and TUI call `Host::process_block()` directly. A Unix socket (NDJSON) is used only for external clients such as the Neovim plugin.

### Plugin-agnostic host

The Rust host makes no assumptions about any specific synthesizer. Any CLAP plugin loads the same way: by explicit bundle path, with declared ports, opaque state bytes, and exact-timestamp events. If a plugin internally quantizes events, that is observed in `HostPluginProfile.quantize_grid`, not enforced by the host.

---

## 4. Components

### 4.1 Rust control plane (same binary as the host)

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
| CLAP loading | Loads bundles by explicit path, instantiates plugins via clack |
| `PluginProcessor` trait | Object-safe wrapper per track; `process_block`, `caps`, `port_layout` |
| Event dispatch | Converts absolute event frames to block-relative CLAP `time` offsets; exact timestamps, no host grid |
| Port wiring | Allocates input/output buffers from declared `PluginAudioPorts`; auto-detects `IS_MAIN` |
| State management | Passes opaque bytes to `state.load`/`state.save`; no plugin-format parsing |
| Mixer | Per-track gain/pan/mute and master gain/mute. Values are defined in the project YAML as static defaults (source of truth for initial state) but can later be replaced by dynamic functions (automation, LFO, envelope) for time-varying control. Managed via `set_mixer()` at runtime or by editing the YAML and saving. Applied each block in `process_block()` during the mix stage. |
| JACK/PipeWire | `process_callback` → `Host::process_block()`; runs on the real-time Rust thread |

### 4.3 Pattern compiler (scribbletune-style)

A separate concern in Rust that compiles pattern strings into `ScheduledEvent`s. It knows nothing about CLAP, plugins, or audio.

**Syntax (scribbletune-inspired):**
- `c4 d4 e4 f4` — sequence of notes
- `c4*2` — repeat a note/chord for two steps
- `[c4 e4 g4]` — chord
- `r` — rest (silence for one step)

**Timing:** Each step consumes `step_frames`, derived from BPM, step division, and sample rate. Events are stamped with absolute host frames.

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

mixer:
  master_gain: 1.0
  master_mute: false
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

### Arrangement (optional, later milestone)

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

- **Host sample counter** (frames since stream start) is the single time base.
- **Rust maps cycle clock to absolute frames** using `clock_info` (frame + timestamp), sends events ~50–100 ms ahead, and re-syncs periodically to absorb drift.
- **The host** processes each CLAP instance in fixed blocks (size a multiple of 32, starting at frame 0) and passes each block's events timestamped relative to its start. It does **not** split a plugin `process()` call at arbitrary event frames.
- **Plugin quantization:** If a plugin internally quantizes, an event stamped for frame F takes effect at the plugin's own grid boundary — deterministic and potentially early relative to the requested frame. This is the plugin's behavior, observed in `HostPluginProfile.quantize_grid`, not enforced by the host.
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
| `host.shutdown()` | Stop the host cleanly |

The host reports back via direct returns and callbacks: `started`, `param_list`, `late_event`, `xrun`, `error`, `clock_info`.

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
- **Panels** (read-only floating/scratch buffers): Now Playing, Session grid, Arrangement timeline.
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

- **No plugin special-casing in the host core.** No hard-coded plugin-specific block sizes, event grids, port assumptions, zeroed inputs, or port-0-main assumptions in the host core. Mixer values are plain floats for now; dynamic function support is a later milestone.
- **No alias key format in the host.** Human-readable parameter names are the Rust control plane's concern.
- **No OSC at runtime.** No PipeWire `filter-chain`, no launcher script.
- **No offline render built into the host library.** Offline rendering is a separate tool using `PluginProcessor`.
- **No plugin-format conversion in the host.** Patch format conversion happens before `load_state`.
- **No directory scanning.** Plugins are loaded by explicit bundle path per track.

---

## 10. Implementation Plan (Phases)

### Phase 1 — Rust audio host skeleton
- `Host` struct, `PluginProcessor` trait, `ScheduledEvent` enum
- Load one CLAP plugin, render silence via JACK callback
- Exact-timestamp event dispatch, no host grid

### Phase 2 — Port wiring and mixer
- Allocate input/output buffers from declared `PluginAudioPorts`
- Auto-detect `IS_MAIN` output
- Per-track gain/pan/mute stored on `Track`; master gain/mute stored on `Host` (static YAML values for Phase 2, replaceable by dynamic functions later)
- Mix stage: each track's main output is scaled by gain/pan, summed to the master bus, then scaled by master gain/mute, then passed through the optional limiter

### Phase 3 — State and parameters
- `load_state` with opaque bytes
- `param_list` dump from `ParamInfo`; trust `default_value`

### Phase 4 — Rust control plane core
- YAML compiler/validator with source spans
- Pattern engine (scribbletune-style) → frame-stamped events
- Musical clock: cycles ↔ frames, cycle boundaries
- CLI client calling host methods directly

### Phase 5 — Integration
- Rust daemon → Rust host via direct calls
- Scene launches, follow actions, hot reload on YAML save
- Loopback recording confirms onset timing under the agreed timing policy

### Phase 6 — UI
- Rust TUI
- Neovim plugin (Lua): in-buffer highlights with revision guard, panels, keymaps

### Phase 7 — Polish
- Host supervision/restart with state restore
- Built-in lookahead limiter
- `--validate` CLI
- Documentation and example project YAML file

---

## 11. Environment (this machine)

- Rust 1.98.1 / cargo, gcc, pkg-config
- PipeWire tools (`pw-link`, `pw-cli`, `pw-dump`, `pw-record`)

---

## 12. Open Questions

1. **AudioBuffers representation:** Should `process_block` accept port→channel→frame slices or a flat interleaved buffer with metadata?
2. **Note port dialect:** Default to CLAP, or negotiate with the plugin's preferred dialect?
3. **Pattern compiler location:** Separate crate or module inside the application binary?
4. **Variable block size:** Fixed equal blocks for M1, or support `min_frames_count < max_frames_count`?
5. **Limiter:** Built-in lookahead limiter in Rust, or host a CLAP limiter plugin?
6. **Timing policy:** Accept the plugin's grid, pre-quantise stamps to nearest grid, or never-early (`ceil`)?

---

*End of design.*
