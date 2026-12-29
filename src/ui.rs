use std::io::{self, Stdout, Write};
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::queue;
use crossterm::style::{
    Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use crossterm::terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};

use crate::command::{CommandInput, SubmitOutcome};
use crate::engine::{GameState, Plane};
use crate::map::AirspaceMap;
use crate::types::{Coord, Destination, PlaneStatus};

/// RAII terminal guard guaranteeing raw mode and alternate screen are always restored.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let mut out = io::stdout();
        queue!(out, EnterAlternateScreen, Hide, Clear(ClearType::All))?;
        out.flush()?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = queue!(out, ResetColor, Show, LeaveAlternateScreen);
        let _ = out.flush();
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellStyle {
    Border,
    EmptyDot,
    Line,
    Exit,
    Beacon,
    Airport,
    PlaneMarked,
    PlaneLowFuel,
    PlaneUnmarked,
}

#[derive(Debug, Clone, Copy)]
struct RadarCell {
    chars: [char; 2],
    style: CellStyle,
}

impl RadarCell {
    const fn new(c0: char, c1: char, style: CellStyle) -> Self {
        Self {
            chars: [c0, c1],
            style,
        }
    }
}

/// Build the 2-column-per-cell radar buffer for the current game state.
fn build_radar_cells(state: &GameState) -> Vec<Vec<RadarCell>> {
    let map = &state.map;
    let w = map.width as usize;
    let h = map.height as usize;

    let mut grid = vec![vec![RadarCell::new('.', ' ', CellStyle::EmptyDot); w]; h];

    // 1. Borders
    for x in 0..w {
        grid[0][x] = RadarCell::new('-', '-', CellStyle::Border);
        grid[h - 1][x] = RadarCell::new('-', '-', CellStyle::Border);
    }
    for row in &mut grid {
        row[0] = RadarCell::new('|', ' ', CellStyle::Border);
        row[w - 1] = RadarCell::new('|', ' ', CellStyle::Border);
    }
    grid[0][0] = RadarCell::new('+', '-', CellStyle::Border);
    grid[0][w - 1] = RadarCell::new('+', ' ', CellStyle::Border);
    grid[h - 1][0] = RadarCell::new('+', '-', CellStyle::Border);
    grid[h - 1][w - 1] = RadarCell::new('+', ' ', CellStyle::Border);

    // 2. Guide lines
    for seg in &map.lines {
        let dx = (seg.end.x - seg.start.x).signum();
        let dy = (seg.end.y - seg.start.y).signum();
        let (ch0, ch1) = match (dx, dy) {
            (0, 0) => ('+', ' '),
            (_, 0) => ('-', '-'),
            (0, _) => ('|', ' '),
            (a, b) if a == b => ('\\', ' '),
            _ => ('/', ' '),
        };

        let mut cur = seg.start;
        loop {
            if map.is_inside_strict(cur) {
                let x = cur.x as usize;
                let y = cur.y as usize;
                let existing = grid[y][x];
                let cell = if existing.style == CellStyle::Line && existing.chars[0] != ch0 {
                    RadarCell::new('+', ' ', CellStyle::Line)
                } else {
                    RadarCell::new(ch0, ch1, CellStyle::Line)
                };
                grid[y][x] = cell;
            }
            if cur == seg.end {
                break;
            }
            cur = Coord::new(cur.x + dx, cur.y + dy);
        }
    }

    // 3. Exits (along borders)
    for (idx, exit) in map.exits.iter().enumerate() {
        let digit = char::from_digit(idx as u32, 10).unwrap_or('?');
        let x = exit.pos.x as usize;
        let y = exit.pos.y as usize;
        let pad = if y == 0 || y == h - 1 {
            if x == w - 1 {
                ' '
            } else {
                '-'
            }
        } else {
            ' '
        };
        grid[y][x] = RadarCell::new(digit, pad, CellStyle::Exit);
    }

    // 4. Beacons
    for (idx, beacon) in map.beacons.iter().enumerate() {
        let digit = char::from_digit(idx as u32, 10).unwrap_or('?');
        let x = beacon.pos.x as usize;
        let y = beacon.pos.y as usize;
        grid[y][x] = RadarCell::new('*', digit, CellStyle::Beacon);
    }

    // 5. Airports
    for (idx, airport) in map.airports.iter().enumerate() {
        let digit = char::from_digit(idx as u32, 10).unwrap_or('?');
        let x = airport.pos.x as usize;
        let y = airport.pos.y as usize;
        grid[y][x] = RadarCell::new(airport.dir.airport_char(), digit, CellStyle::Airport);
    }

    // 6. Airborne planes (draw unmarked first so marked planes take visual precedence).
    let mut planes: Vec<&Plane> = state.airborne.iter().collect();
    planes.sort_by_key(|p| {
        (
            if p.status == PlaneStatus::Marked {
                1
            } else {
                0
            },
            p.altitude,
        )
    });

    for plane in planes {
        if map.is_in_bounds(plane.pos) {
            let x = plane.pos.x as usize;
            let y = plane.pos.y as usize;
            let alt_char = char::from_digit(plane.altitude.clamp(0, 9) as u32, 10).unwrap_or('0');
            let style = if plane.is_low_fuel() {
                CellStyle::PlaneLowFuel
            } else if plane.status == PlaneStatus::Marked {
                CellStyle::PlaneMarked
            } else {
                CellStyle::PlaneUnmarked
            };
            grid[y][x] = RadarCell::new(plane.letter(), alt_char, style);
        }
    }

    grid
}

/// Plain-text radar snapshot (handy for headless verification and tests).
pub fn render_radar_plain(state: &GameState) -> Vec<String> {
    build_radar_cells(state)
        .into_iter()
        .map(|row| {
            let mut s = String::with_capacity(row.len() * 2);
            for cell in row {
                s.push(cell.chars[0]);
                s.push(cell.chars[1]);
            }
            s
        })
        .collect()
}

pub struct RunResult {
    pub safe_planes: u32,
    pub time_ticks: u32,
    pub real_secs: u64,
    pub quit_early: bool,
    pub reason: Option<String>,
}

/// Run the interactive terminal session for the given `AirspaceMap`.
pub fn run_interactive(mut state: GameState) -> io::Result<RunResult> {
    let _guard = TerminalGuard::enter()?;
    let mut stdout = io::stdout();

    let mut input = CommandInput::new();
    let mut last_status = format!(
        "Arena: {} (update every {}s)",
        state.map.name, state.map.update_secs
    );
    let session_start = Instant::now();
    let mut last_tick = Instant::now();
    let tick_interval = Duration::from_secs(state.map.update_secs.max(1));
    let mut quit_early = false;

    draw_screen(
        &mut stdout,
        &state,
        &input,
        &last_status,
        tick_interval,
        last_tick,
    )?;

    loop {
        if state.is_over() {
            draw_screen(
                &mut stdout,
                &state,
                &input,
                &last_status,
                tick_interval,
                last_tick,
            )?;
            // Wait for user acknowledgement on game over.
            if let Event::Key(KeyEvent {
                code, modifiers, ..
            }) = event::read()?
            {
                let is_exit = matches!(
                    code,
                    KeyCode::Enter
                        | KeyCode::Char('q')
                        | KeyCode::Char('Q')
                        | KeyCode::Esc
                        | KeyCode::Char(' ')
                ) || (code == KeyCode::Char('c')
                    && modifiers.contains(KeyModifiers::CONTROL));
                if is_exit {
                    break;
                }
            }
            continue;
        }

        let elapsed = last_tick.elapsed();
        let remaining = tick_interval.saturating_sub(elapsed);
        let poll_timeout = remaining.min(Duration::from_millis(100));

        if event::poll(poll_timeout)? {
            match event::read()? {
                Event::Key(key) => {
                    if handle_key(
                        key,
                        &mut state,
                        &mut input,
                        &mut last_status,
                        &mut last_tick,
                        &mut stdout,
                    )? {
                        quit_early = true;
                        break;
                    }
                    draw_screen(
                        &mut stdout,
                        &state,
                        &input,
                        &last_status,
                        tick_interval,
                        last_tick,
                    )?;
                }
                Event::Resize(_, _) => {
                    queue!(stdout, Clear(ClearType::All))?;
                    draw_screen(
                        &mut stdout,
                        &state,
                        &input,
                        &last_status,
                        tick_interval,
                        last_tick,
                    )?;
                }
                _ => {}
            }
        }

        if !state.is_over() && last_tick.elapsed() >= tick_interval {
            state.step();
            last_tick = Instant::now();
            draw_screen(
                &mut stdout,
                &state,
                &input,
                &last_status,
                tick_interval,
                last_tick,
            )?;
        }
    }

    Ok(RunResult {
        safe_planes: state.safe_planes,
        time_ticks: state.clock,
        real_secs: session_start.elapsed().as_secs(),
        quit_early,
        reason: state.game_over.as_ref().map(|r| r.to_string()),
    })
}

/// Returns `true` if the user requested to quit.
fn handle_key<W: Write>(
    key: KeyEvent,
    state: &mut GameState,
    input: &mut CommandInput,
    last_status: &mut String,
    last_tick: &mut Instant,
    stdout: &mut W,
) -> io::Result<bool> {
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('c') | KeyCode::Char('d') => return Ok(true),
            KeyCode::Char('l') => {
                queue!(stdout, Clear(ClearType::All))?;
                return Ok(false);
            }
            KeyCode::Char('u') => {
                input.clear();
                return Ok(false);
            }
            _ => return Ok(false),
        }
    }

    match key.code {
        KeyCode::Esc => {
            input.clear();
        }
        KeyCode::Backspace => {
            input.backspace();
        }
        KeyCode::Enter => match input.submit() {
            SubmitOutcome::FastForward => {
                state.step();
                *last_tick = Instant::now();
            }
            SubmitOutcome::Command { plane, command } => {
                let text = input.display_text();
                match state.apply_command(plane, command) {
                    Ok(()) => {
                        *last_status = format!("Sent: {}", text);
                        input.clear();
                    }
                    Err(err) => {
                        input.set_error(err.message);
                    }
                }
            }
            SubmitOutcome::Incomplete(_) => {}
        },
        KeyCode::Char(ch) => {
            input.push_char(ch);
        }
        _ => {}
    }

    Ok(false)
}

fn draw_screen(
    out: &mut Stdout,
    state: &GameState,
    input: &CommandInput,
    last_status: &str,
    tick_interval: Duration,
    last_tick: Instant,
) -> io::Result<()> {
    let (term_w, term_h) = terminal::size().unwrap_or((80, 24));
    draw_screen_with_size(
        out,
        term_w,
        term_h,
        state,
        input,
        last_status,
        tick_interval,
        last_tick,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_screen_with_size<W: Write>(
    out: &mut W,
    term_w: u16,
    term_h: u16,
    state: &GameState,
    input: &CommandInput,
    last_status: &str,
    tick_interval: Duration,
    last_tick: Instant,
) -> io::Result<()> {
    let map: &AirspaceMap = &state.map;
    let radar_cols = (map.width as u16) * 2;
    let radar_rows = map.height as u16;
    let min_w = radar_cols + 18;
    let min_h = radar_rows + 3;

    if term_w < min_w || term_h < min_h {
        queue!(
            out,
            Clear(ClearType::All),
            MoveTo(0, 0),
            Print(format!(
                "Terminal too small ({}x{}). Need at least {}x{} for '{}'.",
                term_w, term_h, min_w, min_h, map.name
            )),
            MoveTo(0, 1),
            Print("Resize your terminal or press Ctrl-C to quit.")
        )?;
        out.flush()?;
        return Ok(());
    }

    // 1. Radar pane (top-left)
    let grid = build_radar_cells(state);
    for (y, row) in grid.iter().enumerate() {
        queue!(out, MoveTo(0, y as u16))?;
        for cell in row {
            match cell.style {
                CellStyle::Border => {
                    queue!(out, SetForegroundColor(Color::DarkGrey))?;
                }
                CellStyle::EmptyDot => {
                    queue!(out, SetForegroundColor(Color::DarkGrey))?;
                }
                CellStyle::Line => {
                    queue!(out, SetForegroundColor(Color::Blue))?;
                }
                CellStyle::Exit => {
                    queue!(
                        out,
                        SetForegroundColor(Color::Yellow),
                        SetAttribute(Attribute::Bold)
                    )?;
                }
                CellStyle::Beacon => {
                    queue!(
                        out,
                        SetForegroundColor(Color::Cyan),
                        SetAttribute(Attribute::Bold)
                    )?;
                }
                CellStyle::Airport => {
                    queue!(
                        out,
                        SetForegroundColor(Color::Green),
                        SetAttribute(Attribute::Bold)
                    )?;
                }
                CellStyle::PlaneMarked => {
                    queue!(
                        out,
                        SetAttribute(Attribute::Reverse),
                        SetAttribute(Attribute::Bold),
                        SetForegroundColor(Color::White)
                    )?;
                }
                CellStyle::PlaneLowFuel => {
                    queue!(
                        out,
                        SetBackgroundColor(Color::Red),
                        SetForegroundColor(Color::White),
                        SetAttribute(Attribute::Bold)
                    )?;
                }
                CellStyle::PlaneUnmarked => {
                    queue!(out, SetForegroundColor(Color::Grey))?;
                }
            }
            let buf: [u8; 2] = [cell.chars[0] as u8, cell.chars[1] as u8];
            let s = std::str::from_utf8(&buf).unwrap_or("  ");
            queue!(out, Print(s), ResetColor)?;
        }
    }

    // 2. Information pane (top-right)
    let info_col = radar_cols + 1;
    let info_w = term_w.saturating_sub(info_col) as usize;
    for y in 0..radar_rows {
        queue!(out, MoveTo(info_col, y), Print(" ".repeat(info_w)))?;
    }

    let header = format!("Time: {:<4} Safe: {}", state.clock, state.safe_planes);
    queue!(
        out,
        MoveTo(info_col, 0),
        SetAttribute(Attribute::Bold),
        Print(truncate(&header, info_w)),
        ResetColor
    )?;

    queue!(
        out,
        MoveTo(info_col, 1),
        SetForegroundColor(Color::DarkGrey),
        Print(truncate("pl dt  comm", info_w)),
        ResetColor
    )?;

    let mut row_cursor: u16 = 2;
    let mut airborne_sorted: Vec<&Plane> = state.airborne.iter().collect();
    airborne_sorted.sort_by_key(|p| p.id);

    for p in airborne_sorted {
        if row_cursor >= radar_rows {
            break;
        }
        let line = p.info_line();
        queue!(out, MoveTo(info_col, row_cursor))?;
        if p.is_low_fuel() {
            queue!(
                out,
                SetForegroundColor(Color::Red),
                SetAttribute(Attribute::Bold)
            )?;
        } else if p.status != PlaneStatus::Marked {
            queue!(out, SetForegroundColor(Color::DarkGrey))?;
        }
        queue!(out, Print(truncate(&line, info_w)), ResetColor)?;
        row_cursor += 1;
    }

    if !state.ground.is_empty() && row_cursor + 1 < radar_rows {
        row_cursor += 1; // Classic blank line separating air & ground planes.
        let mut ground_sorted: Vec<&Plane> = state.ground.iter().collect();
        ground_sorted.sort_by_key(|p| p.id);

        for p in ground_sorted {
            if row_cursor >= radar_rows {
                break;
            }
            let origin_tag = match p.origin {
                Destination::Airport(a) => format!("@ A{}", a),
                Destination::Exit(e) => format!("@ E{}", e),
            };
            let take_off_note = if p.target_altitude > 0 {
                format!("-> {}000ft", p.target_altitude)
            } else {
                origin_tag
            };
            let line = format!("{}0 {}: {}", p.letter(), p.destination, take_off_note);
            queue!(
                out,
                MoveTo(info_col, row_cursor),
                SetForegroundColor(Color::Green),
                Print(truncate(&line, info_w)),
                ResetColor
            )?;
            row_cursor += 1;
        }
    }

    // 3. Input pane (bottom-left)
    let input_row = radar_rows;
    let input_w = radar_cols as usize;
    for dy in 0..3 {
        if input_row + dy < term_h {
            queue!(out, MoveTo(0, input_row + dy), Print(" ".repeat(input_w)))?;
        }
    }

    if let Some(reason) = &state.game_over {
        queue!(
            out,
            MoveTo(0, input_row),
            SetForegroundColor(Color::Red),
            SetAttribute(Attribute::Bold),
            Print(truncate(&format!("GAME OVER: {}", reason), input_w)),
            ResetColor
        )?;
        if input_row + 1 < term_h {
            queue!(
                out,
                MoveTo(0, input_row + 1),
                SetForegroundColor(Color::Yellow),
                Print(truncate(
                    &format!(
                        "Final: {} safe in {} ticks. Press Enter or 'q' to exit.",
                        state.safe_planes, state.clock
                    ),
                    input_w
                )),
                ResetColor
            )?;
        }
    } else {
        let prompt = format!("> {}_", input.display_text());
        queue!(out, MoveTo(0, input_row))?;
        if input.error_message.is_some() {
            queue!(
                out,
                SetAttribute(Attribute::Underlined),
                SetForegroundColor(Color::Red)
            )?;
        }
        queue!(out, Print(truncate(&prompt, input_w)), ResetColor)?;

        if input_row + 1 < term_h {
            queue!(out, MoveTo(0, input_row + 1))?;
            if let Some(err) = &input.error_message {
                queue!(
                    out,
                    SetForegroundColor(Color::Red),
                    Print(truncate(err, input_w)),
                    ResetColor
                )?;
            } else if let Some(help) = &input.help_hint {
                queue!(
                    out,
                    SetForegroundColor(Color::Cyan),
                    Print(truncate(&format!("? {}", help), input_w)),
                    ResetColor
                )?;
            } else {
                let secs_left = tick_interval
                    .saturating_sub(last_tick.elapsed())
                    .as_secs_f32()
                    .ceil() as u64;
                let bar = format!(
                    "{} | Next: {}s | ? help | Enter tick",
                    last_status, secs_left
                );
                queue!(
                    out,
                    SetForegroundColor(Color::DarkGrey),
                    Print(truncate(&bar, input_w)),
                    ResetColor
                )?;
            }
        }
    }

    // 4. Author / Credit pane (bottom-right)
    let credits = [
        "Air Traffic Control",
        "BSD: Ed James (1986)",
        "Rust port: atc-rs",
    ];
    for (dy, text) in credits.iter().enumerate() {
        let r = input_row + dy as u16;
        if r < term_h {
            queue!(
                out,
                MoveTo(info_col, r),
                Print(" ".repeat(info_w)),
                MoveTo(info_col, r),
                SetForegroundColor(Color::DarkGrey),
                Print(truncate(text, info_w)),
                ResetColor
            )?;
        }
    }

    out.flush()
}

fn truncate(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::GameOverReason;
    use crate::map::{load_builtin_map, parse_map};
    use crate::rng::Rng;
    use crate::types::{Direction, HeadingCommand, PlaneKind};

    #[allow(clippy::too_many_arguments)]
    fn make_plane(
        id: u8,
        kind: PlaneKind,
        status: PlaneStatus,
        pos: Coord,
        altitude: i32,
        fuel: i32,
        origin: Destination,
        destination: Destination,
        on_ground: bool,
    ) -> Plane {
        Plane {
            id,
            kind,
            status,
            pos,
            dir: Direction::EAST,
            heading_cmd: HeadingCommand::Maintain,
            delayed: None,
            altitude,
            target_altitude: altitude,
            fuel,
            origin,
            destination,
            on_ground,
            move_parity: 0,
        }
    }

    #[test]
    fn truncate_respects_max_chars() {
        assert_eq!(truncate("hello", 10), "hello");
        assert_eq!(truncate("hello", 5), "hello");
        assert_eq!(truncate("hello world", 5), "hello");
        assert_eq!(truncate("", 3), "");
    }

    #[test]
    fn handle_key_covers_control_navigation_and_command_submission() {
        let map = load_builtin_map("default").unwrap().unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(7));
        state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(10, 7),
            7,
            40,
            Destination::Exit(0),
            Destination::Exit(2),
            false,
        ));

        let mut input = CommandInput::new();
        let mut last_status = String::from("init");
        let mut last_tick = Instant::now();
        let mut buf: Vec<u8> = Vec::new();

        // Ctrl-C and Ctrl-D request quit.
        assert!(handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &mut state,
            &mut input,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap());
        assert!(handle_key(
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
            &mut state,
            &mut input,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap());

        // Ctrl-L writes terminal clear sequence without quitting.
        assert!(!handle_key(
            KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL),
            &mut state,
            &mut input,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap());
        assert!(!buf.is_empty());

        // Unhandled Ctrl key is a no-op.
        assert!(!handle_key(
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
            &mut state,
            &mut input,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap());

        // Empty Enter fast-forwards the clock.
        assert_eq!(state.clock, 0);
        assert!(!handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap());
        assert_eq!(state.clock, 1);

        // Type partial command, test Backspace, Ctrl-U, Esc, and unhandled key.
        for ch in ['a', 'a'] {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut last_status,
                &mut last_tick,
                &mut buf,
            )
            .unwrap();
        }
        assert_eq!(input.display_text(), "a: altitude ");

        // Submitting incomplete command sets error message.
        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(input.error_message.is_some());

        handle_key(
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: ");

        handle_key(
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            &mut state,
            &mut input,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(input.is_empty());

        handle_key(
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        handle_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(input.is_empty());

        // Non-char key (Tab) is ignored.
        handle_key(
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();

        // Submit valid command to plane 'a' -> updates last_status and clears input.
        for ch in ['a', 'a', '9'] {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut last_status,
                &mut last_tick,
                &mut buf,
            )
            .unwrap();
        }
        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(last_status.contains("Sent:"));
        assert!(input.is_empty());
        assert_eq!(state.find_plane('a').unwrap().target_altitude, 9);

        // Submit command for nonexistent plane 'z' -> sets error on input.
        for ch in ['z', 'm'] {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut last_status,
                &mut last_tick,
                &mut buf,
            )
            .unwrap();
        }
        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(input
            .error_message
            .as_deref()
            .unwrap_or("")
            .contains("No plane 'z'"));
    }

    #[test]
    fn draw_screen_renders_small_terminal_active_session_and_game_over() {
        let map_src = "\
            update = 5; newplane = 5; width = 12; height = 10;\n\
            exit: (0 4 d) (11 4 a) (5 0 x) (5 9 w);\n\
            beacon: (6 4);\n\
            airport: (3 6 w);\n\
            line: [ (1 1) (1 1) ] [ (1 4) (10 4) ] [ (6 1) (6 8) ] [ (2 2) (7 7) ] [ (2 7) (7 2) ];\n";
        let map = parse_map("ui_test", map_src).unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(1));

        // Add marked, unmarked, and low-fuel airborne planes (including overlapping cell).
        state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Unmarked,
            Coord::new(4, 4),
            5,
            30,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        ));
        state.airborne.push(make_plane(
            1,
            PlaneKind::Prop,
            PlaneStatus::Marked,
            Coord::new(4, 4),
            7,
            30,
            Destination::Exit(0),
            Destination::Airport(0),
            false,
        ));
        state.airborne.push(make_plane(
            2,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(8, 5),
            6,
            5, // low fuel
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        ));

        // Add ground planes: one waiting at airport, one cleared for takeoff (with Exit origin variant).
        state.ground.push(make_plane(
            3,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(3, 6),
            0,
            30,
            Destination::Airport(0),
            Destination::Exit(1),
            true,
        ));
        let mut cleared_ground = make_plane(
            4,
            PlaneKind::Prop,
            PlaneStatus::Marked,
            Coord::new(3, 6),
            0,
            30,
            Destination::Exit(0),
            Destination::Exit(2),
            true,
        );
        cleared_ground.target_altitude = 5;
        state.ground.push(cleared_ground);

        let mut input = CommandInput::new();
        let tick_interval = Duration::from_secs(5);
        let last_tick = Instant::now();

        // 1. Terminal too small warning.
        let mut small_buf = Vec::new();
        draw_screen_with_size(
            &mut small_buf,
            20,
            8,
            &state,
            &input,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let small_out = String::from_utf8(small_buf).unwrap();
        assert!(small_out.contains("Terminal too small"));

        // 2. Normal size with default status bar.
        let mut normal_buf = Vec::new();
        draw_screen_with_size(
            &mut normal_buf,
            80,
            24,
            &state,
            &input,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let normal_out = String::from_utf8(normal_buf).unwrap();
        assert!(normal_out.contains("Time:"));
        assert!(normal_out.contains("Air Traffic Control"));
        assert!(normal_out.contains("@ A0"));
        assert!(normal_out.contains("-> 5000ft"));
        assert!(normal_out.contains("Ready"));

        // 3. Help hint state.
        input.push_char('?');
        let mut help_buf = Vec::new();
        draw_screen_with_size(
            &mut help_buf,
            80,
            24,
            &state,
            &input,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let help_out = String::from_utf8(help_buf).unwrap();
        assert!(help_out.contains("plane letter"));

        // 4. Error message state.
        input.set_error("Invalid altitude");
        let mut err_buf = Vec::new();
        draw_screen_with_size(
            &mut err_buf,
            80,
            24,
            &state,
            &input,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let err_out = String::from_utf8(err_buf).unwrap();
        assert!(err_out.contains("Invalid altitude"));

        // 5. Game over banner.
        state.game_over = Some(GameOverReason::OutOfFuel { plane: 'c' });
        let mut over_buf = Vec::new();
        draw_screen_with_size(
            &mut over_buf,
            80,
            24,
            &state,
            &input,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let over_out = String::from_utf8(over_buf).unwrap();
        assert!(over_out.contains("GAME OVER:"));
        assert!(over_out.contains("Final: 0 safe"));
    }
}
