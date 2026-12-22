# Project Design

**Status:** Draft  
**Platform:** Arch Linux, JACK via PipeWire-jack  
**Language:** Pure Rust (host library, application, clip/pattern compiler, YAML compiler, CLI, LSP server, TUI)  
**Scope:** A YAML-driven live music engine with an Ableton Live–style organization (Tracks, Clips, Scenes in a Session grid, plus an Arrangement timeline). Scribbletune-style clips drive any CLAP synthesizer through a general-purpose Rust audio host.

---

## 1. What it is

A headless-capable, YAML-driven music engine. The user edits a single project YAML file (e.g. `arrangement.yaml`) in Neovim. A Rust daemon watches the file, compiles and validates it, and applies changes at the next musical boundary without interrupting playback. The daemon drives one or more CLAP plugin instances through the same Rust process, mixing and outputting audio via JACK/PipeWire-jack.

The mandatory live UI is a Rust TUI that consumes host state directly in-process and controls playback. Neovim integration is an LSP server: it provides language intelligence (diagnostics, completion, hover, symbols, go-to-definition) for the project YAML, and does not host playback panels, highlights, keymaps, or buttons. Playback also runs fully headless.

Everything is Rust: the audio host, the YAML compiler, the clip/pattern engine, the clock, the state machine, the CLI, the LSP server, and the TUI. No external control plane and no daemon written in another language. CLAP and JACK are C APIs, reached through `clack` and a JACK binding; the point is that no part of the project is written in a second language, not that the process never crosses an FFI boundary.

---

## 2. Workflow

```
edit the project YAML file in Neovim
         │
         ├─ LSP (stdio) → diagnostics, completion, hover on the current buffer
         │
         ▼ save
fsnotify detects save → debounce → compile + validate
         │
         ├─ valid  → apply at next cycle boundary (session keeps playing)
         └─ invalid → old session keeps playing; TUI shows the error location
         │
         ▼
Rust clip compiler expands patterns → frame-stamped events → Rust host
         │
         ▼
Rust host renders CLAP plugins → JACK/PipeWire output
         │
         ▼
Rust TUI (same process) reads host state and sends playback controls directly
```

### Daily use

1. Open the project YAML file in Neovim. The LSP reports diagnostics and completions as you edit; unsaved edits do not affect playback.
2. Edit clip notes/patterns (Scribbletune-style), scenes, track plugins, gain/pan.
3. Save. The engine recompiles and applies changes at the next cycle boundary; invalid saves leave the old session playing.
4. Watch the Rust TUI's Session grid and now-playing display to see what is active.
5. Use the TUI's keys or clickable regions to launch scenes, play a clip or track, play/stop, adjust mix, and panic (all notes off).

### Headless use

Run `codebeat play project.yaml` without any UI. It reads the project YAML file, starts the transport, and outputs audio. Control via direct function calls if run as a library, or via the CLI. There is no Unix socket or JSON state stream in v1; the interactive UI is the in-process TUI.

---

## 3. Architecture

```
┌─────────────────────────────────────────────────────────────────────────────────┐
│ codebeat process (CLI / TUI / headless engine)                                  │
│  ┌─────────────────┐  ┌──────────────────┐  ┌─────────────────────────────┐    │
│  │ YAML compiler   │  │ Clip compiler    │  │ Musical clock / cycle state │    │
│  │ + validator     │  │ (scribbletune)   │  │ + scene / arrangement state │    │
│  │ (source spans)  │  │ → events + spans │  │ machine + follow actions    │    │
│  └─────────────────┘  └──────────────────┘  └─────────────────────────────┘    │
│  fsnotify watcher (debounced)                                                   │
│  CLI  ·  Rust TUI (mandatory live UI, direct Rust calls)                         │
└───────────────┬──────────────────────────────────────────────┬──────────────────┘
                │ direct Rust calls                            │ clock_info, param_list,
                │ configure / load_state / schedule / set_mixer│ late_event, xrun, errors
                ▼                                              ▼
┌─────────────────────────────────────────────────────────────────────────────────┐
│ host library (same Rust process, in-process library)                            │
│  General CLAP host: N × plugin instances, opaque patch state bytes via CLAP     │
│  Box<dyn PluginProcessor> per track, exact-timestamp event dispatch             │
│  Port wiring from declared PluginAudioPorts / IS_MAIN                           │
│  JACK/PipeWire process callback → process_block() → mix → limiter → output      │
│  Sample counter = timing truth                                                  │
└─────────────────────────────────────────────────────────────────────────────────┘

Neovim ── LSP over stdio ── `codebeat lsp` (compiler diagnostics/language features only)
```

### Pure Rust throughout

The entire stack is Rust. The audio host library, CLI, and TUI live in the same process, so no socket bridges two languages inside the engine. The CLI and TUI call control methods (`configure`, `schedule`, `set_mixer`, `clock_info`) directly; **only the JACK/PipeWire callback calls `Host::process_block()`**, and it runs on the real-time thread. The LSP server is a separate editor-facing process over stdio that shares the YAML compiler and never connects to the audio engine.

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

**Installed plugin check (2026-12-22).** Every locally installed bundle was checked with `clap-info` and with `codebeat params`, `codebeat save_state`, and `codebeat play --duration … --no-connect`. All nine plugins load, process, expose parameters, and save state without host errors or `HOST_MISBEHAVING`:

| Bundle / plugin | Wrapper | Observed |
|---|---|---|
| `Dexed.clap` / `com.digital-suburban.dexed` | JUCE | 156 params; 0 in / 1 stereo out; note input works |
| `Stochas.clap` / `org.surge-synth-team.stochas` | JUCE | 56 params; note-effect sequencer (note in/out); loads and processes; note output needs track routing to drive a synth (M12) |
| `Surge XT.clap` / `org.surge-synth-team.surge-xt` | JUCE | 775 params; stereo instrument plus scene outputs; main output selected |
| `Surge XT Effects.clap` / `org.surge-synth-team.surge-xt-fx` | JUCE | 13 params; audio effect (2 in / 1 out) with no note input; needs audio-input routing to act as an insert (M12) |
| `Cardinal.clap/Cardinal.clap` / `studio.kx.distrho.cardinal` | DPF | 4 stereo in / 4 stereo out; 39 exposed parameter slots by default (patch-dependent) |
| `Cardinal.clap/CardinalSynth.clap` / `studio.kx.distrho.cardinal#synth` | DPF | stereo instrument; 39 parameter slots by default (patch-dependent) |
| `Cardinal.clap/CardinalFX.clap` / `studio.kx.distrho.cardinal#fx` | DPF | stereo audio effect; 39 parameter slots by default; needs audio-input routing (M12) |
| `Odin2.clap` / `com.thewavewarden.odin2` | JUCE-style extension set | 258 params; loads, processes and saves state; 17 extensions requested, 7 unimplemented and `NULL`-logged |
| `~/.clap/u-he/TyrellN6.64.clap` / `com.u-he.TyrellN6` | custom u-he CLAP | 94 params; loads, processes and saves state; 25 extensions requested, 15 unimplemented and `NULL`-logged; outside the JUCE/DPF wrapper guarantee |

`Cardinal` parameter names and ranges can change with the loaded patch, so aliases are resolved against the live `param_list` for that track's loaded state. `Stochas`, `Surge XT Effects`, and `CardinalFX` are supported at the host/plugin level now; using them as sequencers or inserts in a project requires the routing work in M12.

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
| YAML compiler/validator | Parses the project YAML file, validates structure/references and track aliases/parameter values against the CLAP parameter catalog, produces source-spanned diagnostics |
| Parameter bindings | Resolves each track's `aliases` and `params` to CLAP parameter IDs via `param_list`, validates ranges/flags, and emits `ScheduledEvent::ParamValue` events after `load_state` |
| Clip compiler | Pure-Rust implementation of Scribbletune's clip approach: expands notes/pattern/subdiv/shuffle/sizzle/accent into frame-stamped `ScheduledEvent`s; reports source spans |
| Musical clock | Owns cycle position (`cps`), maps cycles ↔ absolute frames, emits cycle boundaries |
| Scene/arrangement state machine | Holds active scene, queued launches, follow actions, arrangement playhead |
| Event scheduler | Sends frame-stamped events to the host via direct Rust calls |
| fsnotify watcher | Watches the YAML parent directory, debounces saves, recompiles on change |
| CLI | Command-line interface calling host methods directly (same process): `play`, `tui`, `validate`, `lsp`, `probe`, `params`, `save_state` |
| Rust TUI | Mandatory live UI consuming host state and sending controls via direct Rust calls (same process) |
| LSP server | `codebeat lsp --stdio`: JSON-RPC Language Server Protocol over stdio providing compiler diagnostics and editor language features; shares the YAML compiler and spans, never controls playback |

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

### 4.3 Clip compiler (module in `codebeat`)

A module inside the `codebeat` binary crate, not a separate crate. It implements Scribbletune's clip approach (see <https://scribbletune.com/documentation/core/clip>) in pure Rust: no JavaScript runtime or npm dependency. It compiles a clip into frame-stamped `ScheduledEvent`s and knows nothing about CLAP, plugins, or audio.

**Clip properties:**
- `notes` — a whitespace-separated note string or a YAML sequence. A sequence entry may itself be a sequence of notes for a chord; chord notes trigger together. Note names use scientific pitch: `c4` = MIDI 60, `a4` = 69; sharps (`c#4`) and flats (`db4`) are accepted.
- `pattern` — Scribbletune pattern string:
  - `x` triggers the next note (or chord) in `notes`; notes wrap when exhausted.
  - `-` is a rest/no trigger.
  - `_` sustains the preceding note, extending its duration by one step at the current subdivision level; consecutive underscores extend it further.
  - `[ ... ]` is a bracketed subdivision group occupying one parent step and dividing it equally among its contents; groups may nest.
  - `R` is a random position: with `randomNotes`, it randomly selects a note from `randomNotes`; otherwise it randomly triggers/skips the position (with `accentLow` velocity), per Scribbletune's documented semantics.
- `subdiv` — base step duration, default `4n`. Valid values: `1m`, `2m`, `3m`, `4m`, `1n`, `2n`, `4n`, `8n`, `16n`. v1 assumes 4/4: `4n` = 1/4 cycle, `8n` = 1/8 cycle, `16n` = 1/16 cycle, `1n` = 1 cycle; a measure (`m`) is one cycle per bar, so `2m` spans two cycles.
- `shuffle` — randomize the order of the notes deterministically.
- `sizzle` — velocity shaping: `true`/`sin`, `cos`, `rampUp`, or `rampDown`; `sizzleReps` repeats the shape every N triggers.
- `accent` — pattern string of `x`/`-` positions selecting accented vs low velocity; `amp` (accented) and `accentLow` (unaccented) use Scribbletune's defaults/units and are normalized to CLAP velocity `0.0..=1.0`. When both `accent` and `sizzle` are set, velocities combine using Scribbletune's averaging rule.
- `randomNotes` — alternative note pool for `R`.
- `seed` — optional deterministic RNG seed.

Engine-level clip fields (`track`, `cycles`) are separate from the Scribbletune musical properties:
- `track` selects the destination track.
- `cycles` repeats the compiled clip iteration N times (default `1`). One iteration's length is the pattern's total duration after subdivision; it is not forced to be exactly one cycle. Scene `follow.after` remains measured in engine cycles.

**Timing and event generation:**
- Event frames are computed from absolute cycle positions, not by accumulating rounded step lengths, so rounding does not drift.
- Note-on occurs at the trigger's start; note-off occurs after the trigger's duration, extended by any `_` sustains. A single `x` lasts one base step unless sustained. There is no separate `legato` property: underscores control note length.
- `R` and `shuffle` use a deterministic PRNG seeded from `seed` when present, otherwise derived from the clip name and absolute cycle iteration index. This makes hot reloads, tests, and restarts reproducible while still allowing deterministic variation between loops.
- A `cps` change starts a new tempo epoch at the cycle boundary where it applies: `cycle(frame) = epoch_cycle + (frame − epoch_frame) × cps / sample_rate`. Cycle position stays continuous, with no jump.
- Invalid pattern characters, unbalanced brackets, unknown subdivisions, bad note names, and invalid sizzle values are reported as source-spanned diagnostics by the YAML/clip compiler.

**Worked example** — 48 kHz, `cps: 0.5625` (135 BPM at 4 beats/cycle), so one cycle is `48000 / 0.5625 ≈ 85333.33` frames. `8n` is one eighth of a cycle ≈ 10666.67 frames:

| Clip | Pattern | `notes` | Cycle 1 events (frame: on/off) |
|---|---|---|---|
| `kick` | `x-x-x-x-` | `C1` | 0/10667, 21333/32000, 42667/53334, 64000/74667 |
| `acid` | `x_x_x_x_` | `C1 E1 G1 C2` | 0/21333, 21333/42667, 42667/64000, 64000/85333 |

`kick` has eight `8n` steps; triggers at steps 0, 2, 4, 6 each last one step. `acid` also has eight `8n` steps; each trigger is sustained by the following `_`, so each note lasts two steps (one quarter cycle) and the four notes cover one cycle.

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
    plugin_id: com.example.drums           # optional; defaults to first plugin in bundle
    patch: patches/909-kit                  # project-relative patch, decoded before load_state
    gain: 0.9
    pan: 0.0
    mute: false
    aliases:
      cutoff: filter/1/cutoff               # parameter reference (see below)
  bass:
    plugin: /usr/lib/clap/Surge XT.clap
    patch: patches/acid-bass
    gain: 0.8
    pan: 0.0
    mute: false
    aliases:
      cutoff: /A Filters//A Filter 1 Cutoff  # exact path from `codebeat params`
      resonance: 8095466                     # or a numeric CLAP parameter ID
    params:
      cutoff: 0.35                           # plain CLAP value in [min, max]
      resonance: 0.7
  lead:
    plugin: /usr/lib/clap/example.clap
    patch: patches/lead
    gain: 0.7
    pan: 0.0
    mute: false
```

### Parameter bindings

- **Catalog:** loading a track's plugin yields its CLAP parameter catalog via `host.param_list(track)` (`id`, `name`, `module`, `min`, `max`, `default`, `flags`). `codebeat params <bundle> [--plugin-id <id>]` prints the same catalog for authoring: ID, `module/name` path, current value, min/max/default, flags. Catalog entries can depend on the loaded patch (notably Cardinal), so resolution uses the track's plugin and patch.
- **`aliases`:** maps a track-local human name to a parameter reference. A reference is a numeric CLAP parameter ID, the exact `module/name` path as printed by `codebeat params`, or a bare `name` only when it matches exactly one parameter in the catalog. Unknown or ambiguous references are compile errors with source spans and candidate paths.
- **`params`:** mapping of parameter name/reference to value. Keys resolve through the track's `aliases` first, otherwise by the same reference rules. Values are **plain CLAP values in `[min_value, max_value]`**, not normalized `0..1` (`Tyrell/Cutoff` is 30..150; Dexed `Cutoff` is 0..1). Out-of-range values and read-only parameters are errors; stepped parameters are passed through and quantized by the plugin.
- **Precedence and timing:** a track's `patch` (`state.load`) is applied first, then `params` override it; omitted parameters keep the patch/plugin value. Values compile to frame-stamped `ScheduledEvent::ParamValue` events: applied at the first block after activation on initial load, and at the next cycle boundary on hot reload. A change that only edits parameter values schedules events without rebuilding the plugin; plugin/plugin-ID/patch changes rebuild the track at the boundary.
- **Validation split:** structural, clip, scene, and reference validation never load plugins. Alias/range validation needs the plugin catalog and runs in `codebeat validate` (headless plugin load, no JACK) and in the LSP as a debounced/cached check; both use the same diagnostics and spans. The host itself never resolves aliases (§9).

### Clips

```yaml
clips:
  kick:
    track: drums
    notes: C1
    pattern: 'x-x-x-x-'
    subdiv: 8n
    accent: 'x--x'
    amp: 100
    accentLow: 50
    cycles: 1
  perc:
    track: drums
    notes: [C1, C1, E1, G1]
    pattern: 'x-x-x-x-'
    subdiv: 16n
    sizzle: rampUp
    sizzleReps: 4
    cycles: 1
  acid:
    track: bass
    notes: 'C1 E1 G1 C2'
    pattern: 'x_x_x_x_'
    subdiv: 8n
    shuffle: true
    seed: 7
    cycles: 4
  random_lead:
    track: lead
    notes: 'C4 D4 E4 G4'
    randomNotes: 'C5 E5 G5'
    pattern: 'xxRx'
    subdiv: 8n
```

`notes` may also contain chord groups, e.g. `notes: [[C4, E4, G4], [D4, F4, A4]]`. Optional Scribbletune shaping properties use their documented defaults when omitted; `track`, `notes`, and `pattern` are required.

### Scenes

```yaml
scenes:
  intro:
    key: i              # optional TUI launch key
    clips: { drums: [kick] }
    follow: { after: 8, next: build }
  build:
    key: b
    clips: { drums: [kick, perc] }
    follow: { after: 8, next: drop }
  drop:
    key: d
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

### ScheduledEvent (event model)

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

The CLI and TUI are Rust crates that call `Host` methods directly; there is no socket, no NDJSON, and no serialization boundary for playback control.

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

### External interfaces

- **Neovim / editors:** the LSP server `codebeat lsp --stdio` (§8.1) provides language intelligence only. It shares the YAML compiler, not host state, and never controls playback.
- **Headless control:** `codebeat play project.yaml` runs the engine without UI; other CLI commands operate on files or perform offline work.
- **No v1 playback socket:** the Unix socket / NDJSON state stream is not part of v1. The TUI is the live control surface and runs in the same process as the engine.

Patch files are decoded into opaque bytes before `load_state`; the host only calls CLAP `state.load`.

---

## 8. UI

### 8.1 Editor integration: LSP server

Neovim (and any LSP-capable editor) integrates through `codebeat lsp --stdio`, a Rust JSON-RPC Language Server Protocol server over stdio. `lsp` is an always-built subcommand, not a global `--lsp` flag: it is a separate long-lived process mode with its own lifecycle, mutually exclusive with playing or running the TUI. `--stdio` is the only transport in v1 (plain `codebeat lsp` may default to stdio). It reuses the YAML compiler and validator (see §4.1) so editor diagnostics and `codebeat validate` agree; plugin-catalog checks run debounced/cached (see §5, Parameter bindings).

- **Lifecycle:** compile the current buffer text in memory on `didOpen`, `didChange`, and `didSave`; publish diagnostics with line/column positions converted from byte spans to LSP UTF-16 positions. Unsaved edits are validated independently and never reach the audio engine.
- **Diagnostics:** YAML syntax and schema errors, duplicate track/clip/scene names, unknown track/clip/scene references, missing required fields, invalid clip properties (pattern characters, nested brackets, `subdiv`, note names, `sizzle`, `randomNotes`, `accent`), and parameter/plugin validation errors (unknown or ambiguous parameter aliases, out-of-range values, read-only parameters) available from the shared compiler.
- **Completion:** schema keys and enum values, track/clip/scene names where references are expected, note names, and clip property values.
- **Hover, document symbols, go-to-definition:** hover help for project schema keys and clip fields; document symbols for tracks, clips, and scenes; go-to-definition for clip, track, and scene references.
- **Editor coupling:** no custom Neovim Lua plugin is required beyond configuring the built-in LSP client (for example, `vim.lsp.config('codebeat', { cmd = { 'codebeat', 'lsp', '--stdio' }, filetypes = { 'yaml' }, root_markers = { '*.yaml' } })` and `vim.lsp.enable('codebeat')`).
- **Not included:** no in-buffer active-scene/clip highlighting, no revision-guarded decorations, no Now Playing or Session grid panels, no editor keymaps or buttons, and no playback state stream. The LSP never controls playback.

### 8.2 Rust TUI (mandatory, primary live UI)

`codebeat tui project.yaml` runs the engine and terminal UI in the same process, using direct Rust calls and host state. `codebeat play project.yaml` is the headless counterpart. The TUI is mandatory in v1, not a fallback.

- Built with a pure-Rust terminal stack (planned `ratatui` + `crossterm`); works in a terminal split next to Neovim, inside `:terminal`, or over SSH.
- **Session view:** Session grid of tracks/clips/scenes with active and queued highlights; now-playing display; transport status (cycle/beat position, cps/BPM, play/stop, errors). Arrangement timeline remains post-v1.
- **Controls:** scene launch, single-clip playback, whole-track playback, transport play/stop, panic/all-notes-off, per-track gain/pan/mute, master gain/mute. Controls are activated by keys or by mouse-clickable regions; scene entries can use the optional `key:` field. `Esc` has no audio action in the TUI (usable for closing local overlays/help).

| TUI control | Action | Scope |
|---|---|---|
| Scene key / scene button | Launch scene | Whole scene (all its clips across tracks) |
| `c` / clip button | Play single clip | One clip on its track only |
| `t` / track button | Play whole track | All clips assigned to that track |
| `Space` / play button | Play/stop transport | Global start/stop |
| `Shift-Esc` / panic button | All notes off | Silence all sounding notes |
| Track gain/pan/mute controls | Adjust track mix | Individual track (defined in YAML, source of truth; replaceable by dynamic functions later) |
| Master gain/mute controls | Adjust master mix | Global (defined in session `mixer:`, source of truth; replaceable by dynamic functions later) |

### Optional later

- Browser/tablet monitor served by the daemon, server-rendered Rust HTML + a small vanilla-JS file. Optional; not planned now.

---

## 9. Non-Goals (Explicitly Out of Scope)

- **No plugin names in the host core.** Behaviour differences between plugins are measured data (`HostProfile`, §3), never code paths: no `if plugin == …`, no hard-coded block sizes or grids. Coverage is generic by wrapper family. Mixer values are plain floats for now; dynamic function support is a later milestone.
- **No obligation to implement every CLAP extension.** Unimplemented extensions return `NULL` from `get_extension` and are logged; an extension is added when a real plugin requests it. This is valid CLAP and keeps the host small.
- **No alias resolution in the host.** Human-readable parameter names are the Rust control plane's concern.
- **No OSC control surface at runtime.**
- **No JavaScript runtime.** Clips use Scribbletune's approach and documented semantics, reimplemented in pure Rust; there is no Node.js/npm dependency at runtime or build time.
- **No editor-side playback UI.** Neovim gets LSP language features only: no in-buffer active-scene/clip highlighting, revision-guarded decorations, Now Playing/Session panels, editor keymaps/buttons, or playback state stream. The Rust TUI is the live control surface.
- **No Unix socket/NDJSON playback control in v1.** Headless use is via CLI/direct calls; the TUI runs in-process.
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

### M5 — Project YAML schema and validator
- Typed project model (session, mixer, tracks, clips, scenes) parsed with source spans
- Structural/semantic validation: required fields, duplicate names, unknown track/clip/scene references
- Shared diagnostic type with byte spans and a UTF-16 conversion helper for LSP
- `codebeat validate project.yaml` exits nonzero on errors and prints spans; syntax/structure only (plugin-catalog checks land in M6)
- Fixture tests for valid/invalid projects

### M6 — Parameter bindings and catalog
- Track `aliases`/`params` resolution against `param_list`: numeric ID, exact `module/name`, unique bare name; unknown/ambiguous errors with spans
- Validate plain values against min/max and read-only flags; patch < params precedence
- Compile track params into frame-stamped `ScheduledEvent::ParamValue` events after `load_state`; tests across Dexed, Surge XT, Cardinal and TyrellN6
- `codebeat validate` plugin-catalog checks (headless plugin instance, no JACK); same diagnostics shared with the LSP

### M7 — Scribbletune clip compiler
- Pure-Rust expansion of notes/chords, pattern grammar `x - _ R [...]`, `subdiv`, `shuffle`, `sizzle`/`sizzleReps`, `accent`/`amp`/`accentLow`, `randomNotes`, `cycles`
- Deterministic RNG from `seed` or hash of clip name + absolute iteration index
- Clip-relative event timeline and source-span errors for bad patterns/properties; tests for the worked examples in §4.3
- No clock or JACK yet

### M8 — Musical clock and event scheduler
- Cycles ↔ frames mapping, tempo epochs, fixed 4/4, cycle boundaries
- Lookahead horizon `min(lookahead, next_boundary)`; `never_early` compensation using the measured `HostProfile`; late-event detection
- Merge clip note events and parameter events per block; offline tests with synthetic frame clocks
- No hot reload yet

### M9 — Multi-track project playback
- Instantiate project tracks (bundle, `plugin_id`, patch, params, mixer) and master limiter
- JACK startup; `codebeat play project.yaml` headless plays the `start` scene with its clips, initial parameters and mixer; clean shutdown
- Session grid only; no live scene switching yet
- Done when a YAML project plays through installed synths on PipeWire-JACK

### M10 — Session state and live launch controls
- Session state machine: active/queued clips, transport play/stop, scene/clip/track launch, quantization (`none`, `1/4`, `1 cycle`, `4 cycles`)
- Follow actions, panic via `CLAP_EVENT_NOTE_CHOKE`, in-process control API methods
- Mixer changes via direct calls; tests offline/no-connect; no TUI yet

### M11 — Hot reload and atomic graph swap
- fsnotify parent-directory watcher and debounce; compile current file, keep old session playing if invalid
- Apply at next cycle boundary with the lookahead horizon; prepare-then-publish track/plugin swap; reclaim old graph off-thread
- Parameter-only edits schedule `ParamValue` events without rebuilding the plugin; enforce the real-time contract (no allocation, locks, I/O, logging, or panics on the audio thread)

### M12 — Effects and note routing
- Audio-input routing / per-track plugin chains (inserts) so audio effects (`Surge XT Effects`, `CardinalFX`) can process track audio
- Route note output from note-effect plugins (`Stochas`) to target tracks; YAML schema for chains/routing and validation
- Done when an installed effect and Stochas can be used in a project

### M13 — Mandatory Rust TUI: session view
- `codebeat tui project.yaml`: engine and TUI in one process, using `ratatui` + `crossterm`
- Read-only Session grid (active/queued highlights), now-playing and transport status, errors/status line
- Clean terminal setup/teardown; usable in a terminal split, `:terminal`, or over SSH

### M14 — Mandatory Rust TUI: controls
- Keyboard and mouse-clickable controls for scene/clip/track launch, play/stop, panic, track gain/pan/mute, master gain/mute
- Scene `key:` bindings; local help/overlays; `Esc` has no audio action in the TUI
- Same-process direct Rust control calls; no socket

### M15 — LSP diagnostics and lifecycle
- `codebeat lsp --stdio`: JSON-RPC framing, initialize/shutdown, didOpen/didChange/didSave, UTF-16 span conversion
- Publish diagnostics from the shared pure validator immediately; debounced/cached plugin-catalog parameter diagnostics
- Native Neovim LSP configuration documented; no Lua UI plugin or playback control

### M16 — LSP language features
- Completion (schema keys/enums, track/clip/scene names, note names, clip property values, parameter aliases)
- Hover docs, document symbols (tracks/clips/scenes), go-to-definition for track/clip/scene and parameter references
- Protocol tests using JSON-RPC fixtures

### M17 — Polish
- `codebeat scan` (optional bundle discovery)
- Host supervision/restart with state restore
- Documentation and example project YAML; optional browser monitor remains out of scope

---

## 11. Environment (this machine)

- Rust 1.100.1 / cargo 1.100.1, gcc, pkg-config
- PipeWire 1.6.12 running; clock 48 kHz, quantum 1024 (min 32, max 2048); JACK via PipeWire-jack (`jack` pkg-config 3.1612.0)
- PipeWire tools (`pw-link`, `pw-cli`, `pw-dump`, `pw-record`, `pw-metadata`)
- Installed CLAP bundles: `Surge XT.clap`, `Surge XT Effects.clap`, `Dexed.clap`, `Stochas.clap`, `Odin2.clap` (JUCE/JUCE-style); `Cardinal.clap/` directory with `Cardinal`, `CardinalSynth`, `CardinalFX` (DPF); `~/.clap/u-he/TyrellN6.64.clap` (custom u-he)
- `clap-info` CLI installed for scanning/validating bundles
- Implemented crates: `clack-host 0.2` (vendored patch), `clack-extensions 0.2`, `jack 0.14`
- Planned UI/editor crates (pure Rust): `ratatui` + `crossterm` for the TUI; `lsp-server` + `lsp-types` for LSP over stdio

---

## 12. Resolved Questions

None remain open.

- **AudioBuffers representation:** host-owned planar buffers (`Vec<f32>` per channel, handed to the plugin as `&mut [f32]`).
- **Pattern/clip compiler location:** a module inside the `codebeat` binary crate — not a separate crate.
- **Clip semantics:** clips use Scribbletune's approach and documented semantics (notes, `x`/`-`/`_`/`R`/nested `[...]` pattern, `subdiv`, `shuffle`, `sizzle`/`sizzleReps`, `accent`/`amp`/`accentLow`, `randomNotes`), implemented in pure Rust with no JS runtime. A clip iteration's length derives from its pattern and subdivision; `cycles` repeats it; event frames compute from absolute cycle positions. Fixed 4/4 for v1; `c4` = MIDI 60; a `cps` change starts a new tempo epoch at a cycle boundary.
- **Clip randomness:** `R` and `shuffle` are deterministic via `seed`, defaulting to a hash of clip name and absolute cycle iteration index, so hot reloads and tests are reproducible.
- **Variable block size:** supported (`min_frames_count < max_frames_count`); sizes must be multiples of the coarsest measured grid.
- **Limiter:** built-in lookahead limiter in Rust on the master bus.
- **Session vs Arrangement:** Session grid only for v1; Arrangement post-v1.
- **First milestone:** audible via JACK (load Surge XT, play a note through PipeWire-JACK).
- **Patches:** opaque CLAP state bytes; no `.fxp`/`.sub3` decoding.
- **Parameter YAML:** per-track `aliases` and `params`. References resolve by numeric CLAP ID, exact `module/name` path, or unique bare name against the plugin's live `param_list`; values are plain CLAP values in `[min, max]` (not normalized). `patch` state loads first and `params` override it. Parameter changes are frame-stamped `ParamValue` events; value-only edits do not rebuild the plugin. The host never resolves aliases.
- **Installed plugin coverage:** all nine installed plugins load, process, expose parameters, and save state. `Stochas` (note-effect), `Surge XT Effects`, and `CardinalFX` (audio effects) need audio/note routing before they are useful in a project; that is M12. `Odin2` and custom-wrapper `TyrellN6` are smoke-tested but outside the JUCE/DPF wrapper guarantee.
- **LSP CLI:** `codebeat lsp --stdio` is an always-built subcommand, not a global `--lsp` flag; stdio is the only transport in v1. It is a separate process from playback and never controls the engine.
- **Editor integration:** Neovim and other editors use the LSP server `codebeat lsp --stdio` for language intelligence only (diagnostics, completion, hover, document symbols, go-to-definition). No Neovim Lua UI plugin, revision-guarded in-buffer highlights, Now Playing/Session grid panels, editor keymaps/buttons, or playback state stream.
- **UI order:** the Rust TUI is mandatory and is the primary live UI (M13–M14); the LSP server follows (M15–M16). The TUI keeps its own playback key controls and clickable regions.
- **Playback control transport:** no Unix socket/NDJSON protocol in v1. The CLI and TUI call the in-process Rust API directly; `codebeat play project.yaml` is headless.
- **Note port dialect:** negotiated per port from `clap_note_port_info.supported_dialects` — use `preferred_dialect` if supported, otherwise CLAP dialect if offered, otherwise MIDI. MIDI here is only a CLAP note-event encoding (no external MIDI in v1); SysEx, MIDI 2 and MPE are unused.
- **Timing policy:** exact-frame events plus the measured `HostProfile`, compensated per track with `never_early` (`ceil`); `nearest` is the opt-out.
- **Plugin GUIs:** `clap.gui` is returned as `NULL` and logged until wanted; the main-loop set exists so GUI hosting can be added without redesigning.

---

*End of design.*
