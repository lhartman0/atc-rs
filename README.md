# atc-rs

A faithful Rust port of the classic BSD Games **Air Traffic Controller (`atc`)** terminal game, originally written by Ed James (UC Berkeley, 1986).

![Gameplay demo of atc-rs](assets/demo.gif)

## Features

- **All 15 classic BSD Games airspaces** bundled (`default`, `easy`, `crossover`, `Killer`, `game_2`, `Atlantis`, `OHare`, `Tic-Tac-Toe`, `airports`, `box`, `crosshatch`, `game_3`, `game_4`, `novice`, `two-corners`) plus support for loading custom `.atc` map files.
- **Faithful simulation rules**:
  - Jets (`a`–`z`) move every tick; Prop planes (`A`–`Z`) move every other tick.
  - Max 90° turn rate per movement, 1000 ft altitude step per movement, fuel tracking with low-fuel `*` alerts, 3D collision detection, airport takeoffs & directional landings, and 9000 ft exit clearances.
- **Classic interactive single-key command completion**:
  - Supports all immediate (`a`, `ac`/`a+`, `ad`/`a-`, `m`, `i`, `u`) and delayable (`c`, `cl`, `cr`, `t<dir>`, `tl`/`t-`, `tr`/`t+`, `tL`, `tR`, `tt[abe*]`) commands plus beacon delays (`abN` / `@bN`).
  - Live `?` context-sensitive help, token-level `Backspace`, empty `Enter` fast-forward, and `Ctrl-L` redraw.
- **Earned live beacons & swappable beacon numbers**: Earn beacon credits on an exponential curve (`3, 9, 21, 45, ...` safe planes), then press `*` or `Tab` to enter beacon cursor mode to place new beacons with arrow/`hjkl` keys or mouse click (up to 10 total beacons `*0`–`*9`) or swap any two existing beacon numbers (`*a <-> *b`) by clicking two beacons, pressing `Enter` on two beacons, or pressing beacon digits `0`–`9` (even with 0 credits when at least 2 beacons exist). Queued delayed `@bN` commands automatically follow swapped beacons. High scores from runs with placed beacons are tagged (e.g., `default+2b`); swapping beacon numbers does not affect score tags.
- **Auto-marking on new flight commands**: In default mode, unmarked and ignored planes automatically re-mark when given a non-delayed altitude or turn command that changes their flight plan (delayed `@bN` commands and circling do not auto-mark).
- **Active-command plane highlighting**: In default mode, typing a plane letter highlights the targeted plane on the radar (yellow background, elevated above overlapping planes) and in the info pane (bold yellow, including ground planes) until the command is submitted or cleared. Pass `-c` (`--classic`) to disable earned live beacons, command auto-marking, and active-command plane highlighting and play with original BSD rules.
- **Opt-in flight-path & target highlighting (`-H` / `--highlight`)**: Off by default. When enabled, typing a plane letter highlights its existing destination, current/planned heading ray or circling orbit, and any queued delayed beacon/maneuver in magenta; typing a turn (`t<dir>`, `tl`/`tr`/`tL`/`tR`, `tt[abe*]<n>`), circle (`c`/`cl`/`cr`), or delayed beacon (`@b<n>`) highlights the new projected path/orbit and typed target(s) in bright red behind planes, beacons, and airports.
- **Classic CLI options** (`-u`/`-?`, `-l`, `-s`/`-t`, `-p`, `-c`/`--classic`, `-H`/`--highlight`, `-g`/`-f <game>`, `-r <seed>`) and high-score tracking.

## Quick Start

```bash
# List all 15 available games
cargo run -- -l

# Play the default airspace
cargo run

# Play with opt-in magenta/red flight-path and turn-target highlighting
cargo run -- -H

# Play with original BSD rules (disables earned live beacons, auto-marking, and command highlighting)
cargo run -- -c

# Play a specific game with a deterministic seed
cargo run -- -g easy -r 42

# View high scores
cargo run -- -s
```

## Controls & Command Reference

All commands begin with a plane letter (`a`–`z`, case-insensitive).

| Command | Meaning |
| --- | --- |
| `a<0-9>` | Climb/descend to altitude (thousands of feet) |
| `ac<n>` / `a+<n>` | Climb by `n` thousand feet |
| `ad<n>` / `a-<n>` | Descend by `n` thousand feet |
| `t<dir>` | Turn to compass heading (`wedcxzaq`: `w`=0° N, `d`=90° E, `x`=180° S, `a`=270° W) |
| `tl` / `t-` `[dir]` | Turn left 45° (or relative angle) |
| `tr` / `t+` `[dir]` | Turn right 45° (or relative angle) |
| `tL` / `tR` | Hard left / hard right (90°) |
| `tt[abe*]<n>` | Turn towards airport / beacon / exit `#n` |
| `c` / `cl` / `cr` | Circle (clockwise by default, or left/right) |
| `ab<n>` / `@b<n>` | Append to any turn/circle to execute upon reaching beacon `#n` |
| `m` / `i` / `u` | Mark / Ignore / Unmark plane (auto-marks on new altitude/turn unless `-c`) |
| `*` / `Tab` (empty) | Enter live beacon mode to place or swap beacons (arrows/`hjkl`/click, `Enter` place/select, `0`–`9` swap, `Backspace` deselect, `Esc` cancel; disabled in `-c`) |
| `?` | Show valid next keys |
| `Enter` (empty) | Advance clock immediately (fast-forward) |
| `Ctrl-L` / `Ctrl-C` | Redraw screen / Quit (`y/n` confirmation) |
