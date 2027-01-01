# atc-rs

A Rust port of the classic BSD Games **Air Traffic Controller (`atc`)** terminal game, originally written by Ed James (UC Berkeley, 1986), with gameplay additions enabled by default (pass `-c` / `--classic` for original BSD rules).

![Gameplay demo of atc-rs](assets/demo.gif)

## Features

- **All 15 classic BSD Games airspaces** bundled (`default`, `easy`, `crossover`, `Killer`, `game_2`, `Atlantis`, `OHare`, `Tic-Tac-Toe`, `airports`, `box`, `crosshatch`, `game_3`, `game_4`, `novice`, `two-corners`) plus support for loading custom `.atc` map files.
- **Core BSD simulation rules**:
  - Jets (`a`–`z`) move every tick; Prop planes (`A`–`Z`) move every other tick.
  - Max 90° turn rate per movement, 1000 ft altitude step per movement, fuel tracking with low-fuel `*` alerts, 3D collision detection, airport takeoffs & directional landings, and 9000 ft exit clearances.
- **Classic interactive single-key command completion**:
  - Supports all immediate (`a`, `ac`/`a+`, `ad`/`a-`, `m`, `i`, `u`) and delayable (`c`, `cl`, `cr`, `t<dir>`, `tl`/`t-`, `tr`/`t+`, `tL`, `tR`, `tt[abe*]`) commands plus delayed commands at beacons (`abN` / `@bN`) and, outside `-c` classic mode, airports (`aaN` / `@aN`) with `Up`/`Down` arrow keys to shift the trigger cell by any number of spaces after or before along the flight path (except delayed airport circles), as well as delaying turns, circles, and altitude/takeoff commands after `n` game clock ticks (`a[t]<n>` / `@[t]<n>`, `1`–`999`) or delaying airborne altitude changes at beacons/airports (`a[b*a]N` / `@[b*a]N`, plus `Up`/`Down` offsets).
  - Live `?` context-sensitive help, token-level `Backspace`, empty `Enter` / mid-command `.` fast-forward, empty-prompt `>` fast-forward to the next arriving plane (unless `-c`), and `Ctrl-L` redraw.
- **Earned live beacons**: Earn beacon credits on an exponential curve (`3, 9, 21, 45, ...` safe planes), then press `*` or `Tab` to place new beacons live on the radar with arrow/`hjkl` keys or mouse click (up to 10 total beacons `*0`–`*9`). High scores from runs with placed beacons are tagged (e.g., `default+2b`).
- **Auto-marking on new flight commands**: In default mode, unmarked and ignored planes automatically re-mark when given a non-delayed altitude, turn, or circle command that changes their flight plan (delayed `@bN`/`@aN`/`@<n>` commands do not auto-mark).
- **Active-command plane highlighting**: In default mode, typing a plane letter highlights the targeted plane on the radar (yellow background, elevated above overlapping planes) and in the info pane (bold yellow, including ground planes) until the command is submitted or cleared. Pass `-c` (`--classic`) to disable earned live beacons, delayed airport/altitude/tick commands, auto-marking/ignoring, and active-command plane highlighting and play with original BSD rules.
- **Opt-in auto-ignoring & auto-unmarking (`-i` / `--auto-ignore`)**: Off by default (and disabled when combined with `-c`). When enabled, any flight command (including delayed `@bN`/`@aN`/`@<n>` turns, circles, altitude changes, or ground takeoff clearances) that puts a plane on a deterministic safe course to land or exit at the required altitude with enough fuel automatically ignores it (`i`) and reports `Sent (auto-ignored): ...` in the status bar. Delayed `@bN`/`@aN`/`@<n>` commands that do not result in a safe exit or landing automatically unmark (`u`) marked or previously safe planes (`Sent (auto-unmarked): ...`) so they stay dimmed until the delayed maneuver triggers and re-marks them; subsequent altitude changes on an unmarked delayed plane keep it unmarked (or auto-ignore it if the new altitude makes the course safe). Explicit `m`/`u`/`i` commands are always honored.
- **Opt-in flight-path & target highlighting (`-H` / `--highlight`)**: Off by default. When enabled, typing a plane letter highlights its existing destination, current/planned heading ray or circling orbit, and any queued delayed beacon/airport/tick maneuver in magenta; typing a turn (`t<dir>`, `tl`/`tr`/`tL`/`tR`, `tt[abe*]<n>`), circle (`c`/`cl`/`cr`), or delayed trigger (`@b<n>` / `@a<n>` / `@[t]<n>`) highlights the new projected path/orbit and typed target(s) in bright red behind planes, beacons, and airports. Delayed airborne altitude changes mark the exact starting cell with bold inverted `↑<n>`/`↓<n>`/`→<n>`, and non-landing airborne altitude changes (immediate or delayed) mark where the plane levels off with bold inverted `=<n>` (red while typing, magenta once active/queued; or highlight the exit/beacon/airport itself when starting or completing directly on it). When a plane is descending to altitude 0 (or while typing `a0`/`ad<n>` — immediate or delayed — to 0), direction and circling highlights end at the exact touchdown cell marked with a bold inverted light-brown `><` (or highlight the airport itself in light brown when touching down there).
- **Classic CLI options** (`-u`/`-?`, `-l`, `-s`/`-t`, `-p`, `-c`/`--classic`, `-i`/`--auto-ignore`, `-H`/`--highlight`, `-g`/`-f <game>`, `-r <seed>`) and high-score tracking.

## Quick Start

```bash
# List all 15 available games
cargo run -- -l

# Play the default airspace
cargo run

# Play with opt-in auto-ignore on safe exit/landing courses & auto-unmark on off-course delays
cargo run -- -i

# Play with opt-in magenta/red flight-path and turn-target highlighting
cargo run -- -H

# Play with original BSD rules (disables earned live beacons, airport/altitude/tick delays, auto-mark/ignore, and command highlighting)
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
| `a[b*a]<n>` / `@[b*a]<n>` | Append to any turn, circle, or (unless `-c`) airborne altitude command to execute upon reaching beacon `#n` (or airport `#n`, unless `-c`; circles at airports enter a left/right holding pattern lined up with the runway). Outside `-c`, press `Up` / `Down` arrow keys after the digit to shift the trigger cell by `+1` / `-1` space per press (`1 after`, `2 after`, ... or `1 before`, `2 before`, ...) along the flight path (not supported for delayed airport circles) |
| `a[t]<n>` / `@[t]<n>` | Append to any turn, circle, or altitude/takeoff command (unless `-c`) to execute after `n` game clock ticks (`1`–`999`, optional `t` prefix; e.g. `atd@3`, `aa0@t4`, `ba7@2`). Press `Up`/`Down` arrow keys while entering a delayable command (or its tick count) to increment/decrement `n` live by `1` for jets or `2` for props (`0` returns to immediate). A plane may hold both a delayed heading and a delayed altitude simultaneously |
| `m` / `i` / `u` | Mark / Ignore / Unmark plane (auto-marks on new altitude/turn/circle unless `-c`; with `-i`, also auto-ignores safe exit/landing courses and auto-unmarks off-course delays) |
| `*` / `Tab` (empty) | Enter live beacon-placement mode (arrows/`hjkl`/click, `Enter` place, `Esc` cancel) |
| `?` | Show valid next keys |
| `.` | Advance clock by one tick (works both while entering a command and on an empty prompt) |
| `Enter` (empty) | Advance clock immediately (fast-forward) |
| `>` (empty) | Fast-forward (animated) until the next plane arrives, a plane reports low fuel or becomes marked, or the game ends; any key stops (unless `-c`) |
| `Ctrl-L` / `Ctrl-C` | Redraw screen / Quit (`y/n` confirmation) |
