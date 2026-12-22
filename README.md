# CodeBeat

A pure-Rust, YAML-driven live music engine that hosts CLAP plugins through JACK/PipeWire.

This README lists the commands that currently exist (through milestone M5). Project playback and
the live Neovim/TUI workflow are designed in [`docs/project-design.md`](docs/project-design.md) but
are not implemented yet.

## Milestones

| Milestone | Summary | Status |
|---|---|---|
| M1 — Audible via JACK | CLAP bundle loading, JACK output, `play --bundle`, hardcoded note sequence | ✅ Done (`9c13dae`) |
| M2 — Probe and quantization profile | Offline quantization probe, profile cache, timing compensation | ✅ Done (`66ecf72`) |
| M3 — Mixer, limiter, params, state | Gain/pan/mute, master limiter, parameter listing, state save/load | ✅ Done (`d02e66e`) |
| M4 — Main-thread event loop and coverage | Timers, fd polling, thread pool, `on_main_thread`, extension logging | ✅ Done (`0bf296b`) |
| M5 — Project YAML schema and validator | Spanned typed model, static reference validation, `validate`, fixtures/tests | ✅ Done (`0450e87`) |
| M6 — Parameter bindings and catalog | Resolve aliases/params against plugin catalog, validate ranges, compile param events | ⏳ Not started |
| M7 — Scribbletune clip compiler | Expand notes/chords, patterns, subdivisions, shuffle, sizzle, accents, randomness | ⏳ Not started |
| M8 — Musical clock and event scheduler | Cycle/frame mapping, tempo epochs, lookahead scheduling, timing compensation | ⏳ Not started |
| M9 — Standalone project playback | `codebeat play project.cbeat` headless project playback | ⏳ Not started |
| M10 — Session state and live launch controls | Active/queued clips, transport, scene/clip launch, follow actions, panic | ⏳ Not started |
| M11 — Hot reload and atomic graph swap | File watcher, debounce, compile/apply at cycle boundary, safe graph replacement | ⏳ Not started |
| M12 — Effects and note routing | Audio chains/inserts and note-output routing for effect/note-effect plugins | ⏳ Not started |
| M13 — Local TUI control endpoint and transport | Private Unix socket protocol, app-spawned TUI frontend | ⏳ Not started |
| M14 — Mandatory Rust TUI: session view | `ratatui` session grid, now-playing/transport status, errors | ⏳ Not started |
| M15 — Mandatory Rust TUI: controls | Keyboard/mouse controls for launch, transport, mixer, panic, help | ⏳ Not started |
| M16 — LSP application host and diagnostics | `codebeat` over stdio, diagnostics, Neovim integration, lifecycle management | ⏳ Not started |
| M17 — LSP language features | Completion, hover, document symbols, go-to-definition, protocol tests | ⏳ Not started |
| M18 — Polish | Bundle scan, supervision/restart, docs and example project | ⏳ Not started |

## Build and run

From the repository root:

```sh
cargo build --offline
./target/debug/codebeat --help
```

Or use `cargo run --offline -- <command> ...` during development. All examples below use the built
binary directly.

## Current commands

```text
usage:
  codebeat play --bundle <path> [--plugin-id <id>] [--duration <secs>] [--no-connect] [--state <file>]
                [--gain <n>] [--pan <n>] [--mute] [--master-gain <n>] [--master-mute] [--timing-policy <never-early|nearest>]
  codebeat probe <bundle> [--plugin-id <id>]
  codebeat save_state <bundle> --output <file> [--plugin-id <id>]
  codebeat params <bundle> [--plugin-id <id>]
  codebeat validate <project.cbeat>
```

Every command also accepts `--help` / `-h`.

---

### `codebeat play`

Plays a short built-in test note sequence through one CLAP plugin into JACK. This is a
single-plugin smoke/playback command; it does not read `.cbeat` project files yet.

```sh
codebeat play --bundle "/usr/lib/clap/Surge XT.clap"
```

Useful options:

- `--bundle <path>` — CLAP bundle path (required).
- `--plugin-id <id>` — choose a plugin when a bundle exposes more than one.
- `--duration <secs>` — run duration; the sequence is always allowed to finish with a small tail.
- `--no-connect` — do not auto-connect the `out_l`/`out_r` ports to `system:playback_1`/`system:playback_2`.
- `--state <file>` — load raw CLAP state saved by `save_state`.
- `--gain <n>` — track gain (default `1.0`).
- `--pan <n>` — track pan, `-1.0` to `1.0` (default `0.0`).
- `--mute` — mute the track.
- `--master-gain <n>` — master gain (default `1.0`).
- `--master-mute` — mute the master bus.
- `--timing-policy <never-early|nearest>` (alias `--timing`) — how measured plugin quantization grids
  are compensated. `never-early` / `never_early` is the default; `nearest` minimizes average error.

`play` asks JACK for the running sample rate and looks up the plugin's measured profile in
`~/.cache/codebeat/profiles.toml` (or the override `~/.config/codebeat/profiles.toml`). If no profile
exists, it prints a warning and assumes sample-exact timing until you run `codebeat probe`.

If auto-connect fails, list ports and connect manually:

```sh
pw-link -l
pw-link codebeat:out_l system:playback_1
pw-link codebeat:out_r system:playback_2
```

---

### `codebeat probe`

Measures a plugin's internal event-quantization grid/rounding/anchor offline (no JACK) and caches
the result in `~/.cache/codebeat/profiles.toml`.

```sh
codebeat probe "/usr/lib/clap/Dexed.clap"
```

Bundle can be positional or passed with `--bundle`; use `--plugin-id` for multi-plugin bundles.
Run this once for each plugin so `play` can schedule events according to the measured profile.

Example output:

```text
Dexed [com.digital-suburban.dexed] v...
measured profile: grid=... anchor=... round=...
cached in /home/you/.cache/codebeat/profiles.toml
```

---

### `codebeat save_state`

Loads a plugin and writes its current CLAP state to a file.

```sh
codebeat save_state "/usr/lib/clap/Dexed.clap" --output /tmp/dexed.state
# or:
codebeat save_state --bundle "/usr/lib/clap/Dexed.clap" -o /tmp/dexed.state
```

Options:

- Bundle path positional or `--bundle <path>`.
- `--output <file>` / `-o <file>` — output path (required).
- `--plugin-id <id>` — select a plugin in a multi-plugin bundle.

Load that state back with:

```sh
codebeat play --bundle "/usr/lib/clap/Dexed.clap" --state /tmp/dexed.state
```

---

### `codebeat params`

Lists a plugin's CLAP parameters, including ID, module/name path, current value, range, default, and
raw flags.

```sh
codebeat params "/usr/lib/clap/Surge XT.clap"
```

Output is tab-separated, one parameter per line, for example:

```text
8095466	A Filters/A Filter 1 Cutoff	value=...	min=... max=... default=...	flags=0x...
```

Useful for finding the numeric IDs or `module/name` paths used in project `aliases` and `params`.

---

### `codebeat validate`

Offline project-file validation (no audio, no plugin loading yet). Parses YAML and checks the static
schema: required/unknown fields, duplicate names, value ranges, and track/clip/scene references.

```sh
codebeat validate crates/codebeat/tests/fixtures/valid.cbeat
# valid.cbeat: ok
```

Invalid files exit nonzero and print source-spanned diagnostics, for example:

```text
crates/codebeat/tests/fixtures/invalid_references.cbeat:3:8: error: unknown scene `missing_intro` referenced by session.start
  |
3 |   start: missing_intro
  |          ^^^^^^^^^^^^^
```

Plugin-catalog parameter checks and full clip/pattern compilation are scheduled for later milestones;
for now `validate` checks the project structure statically.

Try the bundled fixtures:

```sh
codebeat validate crates/codebeat/tests/fixtures/valid.cbeat
codebeat validate crates/codebeat/tests/fixtures/invalid_references.cbeat
codebeat validate crates/codebeat/tests/fixtures/duplicate_names.cbeat
codebeat validate crates/codebeat/tests/fixtures/missing_required.cbeat
```

## Installed plugins on this machine

```text
/usr/lib/clap/Dexed.clap
/usr/lib/clap/Stochas.clap
/usr/lib/clap/Surge XT.clap
/usr/lib/clap/Surge XT Effects.clap
/usr/lib/clap/Odin2.clap
/usr/lib/clap/Cardinal.clap/Cardinal.clap
/usr/lib/clap/Cardinal.clap/CardinalSynth.clap
/usr/lib/clap/Cardinal.clap/CardinalFX.clap
~/.clap/u-he/TyrellN6.64.clap
```

All of the above load, process audio, expose parameters, and save state. Note-effect/effect plugins
(`Stochas`, `Surge XT Effects`, `CardinalFX`) need routing support before they are useful in a full
project, and `Odin2`/`TyrellN6` are outside the JUCE/DPF coverage guarantee.

## Environment

- Linux with PipeWire-JACK running for `play` (e.g. PipeWire at 48 kHz).
- Rust 1.100.1 / Cargo 1.100.1.
- Plugin profiles: `~/.cache/codebeat/profiles.toml` (cache) and `~/.config/codebeat/profiles.toml`
  (optional override, wins over cache).
- Re-run `codebeat probe` after upgrading a plugin version, since profiles are keyed by
  `plugin-id@plugin-version`.
