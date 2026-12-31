# AGENTS.md

Guidance for coding agents working in `atc-rs` — a Rust port of the classic BSD Games Air Traffic Controller (`atc`) terminal game, with gameplay additions and a classic mode.

## Tech Stack

- **Language:** Rust (Edition 2021, stable toolchain)
- **Package / Targets:** Single Cargo package (`atc-rs`, BSD-3-Clause) producing:
  - Library crate: `atc_rs` (`src/lib.rs`)
  - Binary crate: `atc` (`src/main.rs`)
- **Runtime Dependencies:** Only [`crossterm` `0.28`](Cargo.toml) for cross-platform terminal rendering, raw mode, keyboard, and mouse input.
- **Zero-Extra-Crate Design:** CLI argument parsing, deterministic PRNG (SplitMix64), airspace map lexer/parser, and TSV high-score persistence are all implemented directly with `std`. Avoid adding new dependencies unless strictly necessary.
- **Canonical Upstream Reference:** When verifying classic `atc` mechanics, match the **bsdgames** (Debian `bsdgames`, e.g., `vattam/BSDGames` under `atc/`) implementation rather than OpenBSD or NetBSD forks.

## Repository Structure

```text
.
├── Cargo.toml                 # Package metadata, [[bin]] "atc", crossterm dependency
├── Cargo.lock                 # Checked-in lockfile (CI builds with --locked)
├── README.md                  # User documentation, features, CLI & command reference
├── LICENSE                    # BSD-3-Clause license
├── .github/workflows/ci.yml   # GitHub Actions CI: fmt, clippy, llvm-cov (>= 80% lines)
├── assets/
│   └── demo.gif               # Gameplay demo embedded in README.md
├── games/                     # 15 classic BSD airspace map definitions + Game_List
│   ├── Game_List              # Canonical ordering of built-in games ("default" first)
│   └── default, easy, ...     # Embedded at compile time via include_str! in src/map.rs
├── src/
│   ├── lib.rs                 # Library root re-exporting all 7 public modules
│   ├── main.rs                # CLI flag parser, entrypoint, non-interactive modes
│   ├── types.rs               # Core domain types: Coord, Direction, PlaneKind/Status, Destination, HeadingCommand, NavTarget, DelayedCommand
│   ├── rng.rs                 # Lightweight deterministic SplitMix64 PRNG (-r <seed>)
│   ├── map.rs                 # Built-in map registry, .atc tokenizer/parser, geometry validator, map resolution
│   ├── engine.rs              # GameState simulation loop, plane movement/spawning/collisions, commands, earned live beacons
│   ├── command.rs             # Single-key BSD command completion state machine, ? help hints, token backspace
│   ├── score.rs               # XDG/HOME data dir, TSV high-score persistence, scoreboard formatting, finish_game
│   └── ui.rs                  # Crossterm TUI, TerminalGuard RAII, radar/info rendering, beacon cursor, -H previews
└── tests/
    └── atc_tests.rs           # Integration & CLI binary test suite
```

## Build, Run, Lint & Test Commands

```bash
# Build
cargo build
cargo build --release

# Run the game
cargo run                      # Play default airspace
cargo run -- -l                # List all 15 built-in games
cargo run -- -g easy -r 42     # Play a specific game with a deterministic seed
cargo run -- -c                # Classic BSD rules (disables live beacons, auto-mark/ignore, command highlight)
cargo run -- -i                # Opt-in auto-ignore on safe exit/landing courses & auto-unmark on off-course delays
cargo run -- -H                # Opt-in magenta/red flight-path & turn-target preview highlighting
cargo run -- -s                # Display high-score table
cargo run -- -p                # Print persistent data directory path

# Format (CI check)
cargo fmt --all                # Apply formatting
cargo fmt --all -- --check     # Verify formatting matches rustfmt defaults

# Lint (CI check)
cargo clippy --all-targets --locked -- -D warnings

# Test
cargo test --locked            # Run all unit tests (lib + bin) and integration tests

# Coverage (CI check — requires cargo-llvm-cov + llvm-tools-preview)
cargo llvm-cov --locked --fail-under-lines 80
```

### CI Requirements (`.github/workflows/ci.yml`)

Every push to `main` and every pull request runs:
1. `cargo fmt --all -- --check`
2. `cargo clippy --all-targets --locked -- -D warnings`
3. `cargo llvm-cov --locked --fail-under-lines 80`

Always run formatting, clippy (with `-D warnings`), and the full test suite before finishing changes, and keep line coverage at or above **80%**.

## Architecture & Coding Conventions

### Decoupled, Headless-Testable Design
- Keep core simulation (`src/engine.rs`), command parsing (`src/command.rs`), map parsing (`src/map.rs`), and scoring (`src/score.rs`) completely independent of `crossterm` and terminal I/O.
- Write rendering and output functions against generic `W: std::io::Write` writers (e.g., `finish_game`, `draw_screen`) and keep radar cell assembly pure (`build_radar_cells`, `render_radar_plain`) so UI behavior is directly testable without a live TTY.
- Terminal raw mode, alternate screen, cursor visibility, and mouse capture are managed exclusively through the RAII `TerminalGuard` in `src/ui.rs` so terminal state is always restored on exit or error.

### Game Modes & Classic Parity
- **Default mode** adds enhancements over original BSD `atc`: earned live beacons (exponential milestones `3, 9, 21, 45, ...`, tagged as `<game>+<n>b` in scores), delayed airport commands/holding patterns, auto-marking unmarked/ignored planes on non-delayed altitude, turn, or circle changes, active-command plane highlighting, and empty-prompt `>` fast-forward until the next plane spawns, a plane newly reports low fuel, or an unmarked plane becomes marked (`GameState::step_until_next_plane`, capped at `FAST_FORWARD_MAX_TICKS`).
- **Opt-in `-i` / `--auto-ignore` (`GameState::auto_ignore`)**: Off by default and overridden by `-c`. Automatically ignores planes placed on a safe exit/landing course and unmarks marked/previously-safe planes on off-course delayed commands (with bottom status-bar feedback).
- **Classic mode (`-c` / `--classic`)** must cleanly disable all non-classic enhancements (`GameState::classic_mode`, `CommandInput::classic_mode`, including `-i` / `--auto-ignore`). Any new non-classic UX enhancement should respect `classic_mode` or be opt-in behind a flag like `UiOptions::highlight_commands` (`-H` / `--highlight`).
- Preserve core BSD simulation invariants:
  - Jets (`a`–`z`) move every tick; prop planes (`A`–`Z`) move in global lockstep on even ticks.
  - Max 90° turn (2 compass steps) and 1000 ft altitude change per movement.
  - Max 10 exits, 10 beacons, and 10 airports (`MAX_OBJECTS = 10`); max 26 active planes (`MAX_PLANES = 26`).
  - Delayed `@b<n>` commands require the beacon to lie strictly ahead along the plane's flight path (`Direction::is_in_flight_path`).
  - Exits require altitude 9 (9000 ft); airports require altitude 0 and matching runway heading.

### Error Handling & Types
- Use small, explicit domain error types implementing `fmt::Display` (and `std::error::Error` when exposed across boundaries): `MapParseError`, `CommandError`, `BeaconPlacementError`, and `GameOverReason`.
- Use `std::io::Result` for terminal and filesystem operations and `Result<_, String>` for CLI flag parsing in `src/main.rs`.
- Prefer `const fn`, `Copy` value types (`Coord`, `Direction`, small enums), and builder-style modifiers (`with_classic_mode`) where idiomatic.

### Built-in Maps
- All 15 classic airspaces live in `games/` and are compiled into the binary via `include_str!` in `BUILTIN_GAMES` (`src/map.rs`).
- Keep `BUILTIN_GAMES` synchronized with `games/Game_List` (`default` must remain first).

### Testing Conventions
- **Integration tests (`tests/atc_tests.rs`):** Test public APIs, simulation rules, map validation, command parsing, score persistence, and non-interactive CLI invocations (via `env!("CARGO_BIN_EXE_atc")`).
- **Module unit tests (`#[cfg(test)] mod tests`):** Place alongside private implementation logic in `src/main.rs`, `src/command.rs`, and `src/ui.rs` (for CLI parsing, internal command state, key/mouse handlers, ANSI rendering, and highlight previews).
- **Determinism:** Use `GameState::new_empty(map, Rng::from_seed(...))` when constructing controlled simulation scenarios so tests never depend on wall-clock entropy or random spawns.
- **Filesystem isolation:** When testing score persistence or custom map loading, write to unique paths under `std::env::temp_dir()` and clean up afterward; never touch the user's real `XDG_DATA_HOME`/`HOME` score file.

### Formatting & Style
- Use default `rustfmt` formatting (no `rustfmt.toml` overrides).
- Keep all targets free of compiler and `clippy` warnings (`--all-targets -- -D warnings`).
- Document public types, constants, and non-obvious BSD parity behaviors with concise `///` doc comments.

### Git & Pull Requests
- Use Conventional Commits prefixes (`feat:`, `fix:`, `refactor:`, `docs:`, `test:`, `chore:`, etc.) for commit messages and PR titles.
