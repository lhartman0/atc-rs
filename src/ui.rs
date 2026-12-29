use std::io::{self, Stdout, Write};
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers,
    MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::queue;
use crossterm::style::{Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor};
use crossterm::terminal::{
    self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen,
};

use crate::command::{CommandInput, SubmitOutcome};
use crate::engine::{GameState, Plane};
use crate::map::{AirspaceMap, MAX_OBJECTS};
use crate::types::{Coord, Destination, PlaneStatus};

/// RAII terminal guard guaranteeing raw mode, mouse capture, and alternate screen are always restored.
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
        let _ = queue!(out, DisableMouseCapture, ResetColor, Show, LeaveAlternateScreen);
        let _ = out.flush();
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Debug, Clone, Copy)]
struct BeaconCursor {
    active: bool,
    pos: Coord,
}

impl BeaconCursor {
    fn new(map: &AirspaceMap) -> Self {
        let x = (map.width / 2).clamp(1, (map.width - 2).max(1));
        let y = (map.height / 2).clamp(1, (map.height - 2).max(1));
        Self {
            active: false,
            pos: Coord::new(x, y),
        }
    }

    fn move_by(&mut self, map: &AirspaceMap, dx: i32, dy: i32) {
        self.pos.x = (self.pos.x + dx).clamp(1, (map.width - 2).max(1));
        self.pos.y = (self.pos.y + dy).clamp(1, (map.height - 2).max(1));
    }

    fn activate(&mut self, stdout: &mut Stdout) -> io::Result<()> {
        if !self.active {
            self.active = true;
            queue!(stdout, EnableMouseCapture)?;
        }
        Ok(())
    }

    fn deactivate(&mut self, stdout: &mut Stdout) -> io::Result<()> {
        if self.active {
            self.active = false;
            queue!(stdout, DisableMouseCapture)?;
        }
        Ok(())
    }
}

/// Convert a terminal `(column, row)` click into a radar grid `Coord`, if within the radar bounds.
pub fn screen_to_radar_coord(map: &AirspaceMap, col: u16, row: u16) -> Option<Coord> {
    let radar_cols = (map.width as u16) * 2;
    let radar_rows = map.height as u16;
    if col < radar_cols && row < radar_rows {
        Some(Coord::new((col / 2) as i32, row as i32))
    } else {
        None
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
    CursorValid,
    CursorInvalid,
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
    for y in 0..h {
        grid[y][0] = RadarCell::new('|', ' ', CellStyle::Border);
        grid[y][w - 1] = RadarCell::new('|', ' ', CellStyle::Border);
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
            if x == w - 1 { ' ' } else { '-' }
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
            if p.status == PlaneStatus::Marked { 1 } else { 0 },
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
    pub beacons_added: usize,
    pub score_game_name: String,
    pub quit_early: bool,
    pub reason: Option<String>,
}

/// Run the interactive terminal session for the given `AirspaceMap`.
pub fn run_interactive(mut state: GameState) -> io::Result<RunResult> {
    let _guard = TerminalGuard::enter()?;
    let mut stdout = io::stdout();

    let mut input = CommandInput::new();
    let mut cursor = BeaconCursor::new(&state.map);
    let mut last_status = format!("Arena: {} (update every {}s)", state.map.name, state.map.update_secs);
    let session_start = Instant::now();
    let mut last_tick = Instant::now();
    let tick_interval = Duration::from_secs(state.map.update_secs.max(1));
    let mut quit_early = false;

    draw_screen(
        &mut stdout,
        &state,
        &input,
        cursor,
        &last_status,
        tick_interval,
        last_tick,
    )?;

    loop {
        if state.is_over() {
            cursor.deactivate(&mut stdout)?;
            draw_screen(
                &mut stdout,
                &state,
                &input,
                cursor,
                &last_status,
                tick_interval,
                last_tick,
            )?;
            // Wait for user acknowledgement on game over.
            if let Event::Key(KeyEvent { code, modifiers, .. }) = event::read()? {
                let is_exit = matches!(code, KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc | KeyCode::Char(' '))
                    || (code == KeyCode::Char('c') && modifiers.contains(KeyModifiers::CONTROL));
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
                        &mut cursor,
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
                        cursor,
                        &last_status,
                        tick_interval,
                        last_tick,
                    )?;
                }
                Event::Mouse(mouse) => {
                    if cursor.active {
                        handle_mouse(
                            mouse,
                            &mut state,
                            &mut input,
                            &mut cursor,
                            &mut last_status,
                            &mut stdout,
                        )?;
                        draw_screen(
                            &mut stdout,
                            &state,
                            &input,
                            cursor,
                            &last_status,
                            tick_interval,
                            last_tick,
                        )?;
                    }
                }
                Event::Resize(_, _) => {
                    queue!(stdout, Clear(ClearType::All))?;
                    draw_screen(
                        &mut stdout,
                        &state,
                        &input,
                        cursor,
                        &last_status,
                        tick_interval,
                        last_tick,
                    )?;
                }
                _ => {}
            }
        }

        if !state.is_over() && last_tick.elapsed() >= tick_interval {
            step_with_notifications(&mut state, &mut last_status);
            last_tick = Instant::now();
            draw_screen(
                &mut stdout,
                &state,
                &input,
                cursor,
                &last_status,
                tick_interval,
                last_tick,
            )?;
        }
    }

    let score_game_name = state.score_game_name();
    Ok(RunResult {
        safe_planes: state.safe_planes,
        time_ticks: state.clock,
        real_secs: session_start.elapsed().as_secs(),
        beacons_added: state.beacons_added,
        score_game_name,
        quit_early,
        reason: state.game_over.as_ref().map(|r| r.to_string()),
    })
}

fn step_with_notifications(state: &mut GameState, last_status: &mut String) {
    let prev_earned = state.beacons_earned;
    state.step();
    if state.beacons_earned > prev_earned {
        *last_status = format!(
            "Beacon credit earned ({} ready)! Press * or Tab to place",
            state.beacon_credits
        );
    }
}

fn handle_mouse(
    mouse: MouseEvent,
    state: &mut GameState,
    input: &mut CommandInput,
    cursor: &mut BeaconCursor,
    last_status: &mut String,
    stdout: &mut Stdout,
) -> io::Result<()> {
    if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
        return Ok(());
    }
    let Some(target) = screen_to_radar_coord(&state.map, mouse.column, mouse.row) else {
        return Ok(());
    };
    if state.map.is_inside_strict(target) {
        cursor.pos = target;
    }
    match state.place_beacon(target) {
        Ok(idx) => {
            cursor.deactivate(stdout)?;
            input.clear();
            *last_status = format!("Placed beacon *{} at ({}, {})", idx, target.x, target.y);
        }
        Err(err) => {
            input.set_error(err.to_string());
        }
    }
    Ok(())
}

/// Returns `true` if the user requested to quit.
fn handle_key(
    key: KeyEvent,
    state: &mut GameState,
    input: &mut CommandInput,
    cursor: &mut BeaconCursor,
    last_status: &mut String,
    last_tick: &mut Instant,
    stdout: &mut Stdout,
) -> io::Result<bool> {
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('c') | KeyCode::Char('d') => return Ok(true),
            KeyCode::Char('l') => {
                queue!(stdout, Clear(ClearType::All))?;
                return Ok(false);
            }
            KeyCode::Char('u') => {
                if cursor.active {
                    cursor.deactivate(stdout)?;
                }
                input.clear();
                return Ok(false);
            }
            _ => return Ok(false),
        }
    }

    if cursor.active {
        match key.code {
            KeyCode::Esc | KeyCode::Tab | KeyCode::Char('*') => {
                cursor.deactivate(stdout)?;
                input.clear();
            }
            KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('K') => {
                cursor.move_by(&state.map, 0, -1);
                input.error_message = None;
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Char('J') => {
                cursor.move_by(&state.map, 0, 1);
                input.error_message = None;
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Char('H') => {
                cursor.move_by(&state.map, -1, 0);
                input.error_message = None;
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Char('L') => {
                cursor.move_by(&state.map, 1, 0);
                input.error_message = None;
            }
            KeyCode::Enter | KeyCode::Char(' ') => match state.place_beacon(cursor.pos) {
                Ok(idx) => {
                    cursor.deactivate(stdout)?;
                    input.clear();
                    *last_status = format!(
                        "Placed beacon *{} at ({}, {})",
                        idx, cursor.pos.x, cursor.pos.y
                    );
                }
                Err(err) => {
                    input.set_error(err.to_string());
                }
            },
            _ => {}
        }
        return Ok(false);
    }

    // Enter beacon-placement mode when command prompt is empty.
    if input.is_empty() && matches!(key.code, KeyCode::Tab | KeyCode::Char('*')) {
        match state.can_enter_beacon_mode() {
            Ok(()) => {
                input.clear();
                cursor.activate(stdout)?;
            }
            Err(err) => {
                input.set_error(err.to_string());
            }
        }
        return Ok(false);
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
                step_with_notifications(state, last_status);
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
    cursor: BeaconCursor,
    last_status: &str,
    tick_interval: Duration,
    last_tick: Instant,
) -> io::Result<()> {
    let (term_w, term_h) = terminal::size().unwrap_or((80, 24));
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
    let mut grid = build_radar_cells(state);
    if cursor.active && map.is_in_bounds(cursor.pos) {
        let cx = cursor.pos.x as usize;
        let cy = cursor.pos.y as usize;
        if state.validate_beacon_pos(cursor.pos).is_ok() {
            let next_digit = char::from_digit(map.beacons.len() as u32, 10).unwrap_or('?');
            grid[cy][cx] = RadarCell::new('*', next_digit, CellStyle::CursorValid);
        } else {
            let existing = grid[cy][cx];
            grid[cy][cx] = RadarCell::new(existing.chars[0], existing.chars[1], CellStyle::CursorInvalid);
        }
    }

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
                    queue!(out, SetForegroundColor(Color::Yellow), SetAttribute(Attribute::Bold))?;
                }
                CellStyle::Beacon => {
                    queue!(out, SetForegroundColor(Color::Cyan), SetAttribute(Attribute::Bold))?;
                }
                CellStyle::Airport => {
                    queue!(out, SetForegroundColor(Color::Green), SetAttribute(Attribute::Bold))?;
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
                CellStyle::CursorValid => {
                    queue!(
                        out,
                        SetBackgroundColor(Color::Cyan),
                        SetForegroundColor(Color::Black),
                        SetAttribute(Attribute::Bold)
                    )?;
                }
                CellStyle::CursorInvalid => {
                    queue!(
                        out,
                        SetBackgroundColor(Color::Red),
                        SetForegroundColor(Color::White),
                        SetAttribute(Attribute::Bold)
                    )?;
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

    let beacon_hud = if state.beacon_credits > 0 {
        match state.next_beacon_milestone() {
            Some(next) => format!("Bcn: {} (next @{})", state.beacon_credits, next),
            None => format!("Bcn: {} (* to add)", state.beacon_credits),
        }
    } else {
        match state.next_beacon_milestone() {
            Some(next) => format!("Bcn: 0 (next @{})", next),
            None => format!("Bcn: max ({}/{})", map.beacons.len(), MAX_OBJECTS),
        }
    };
    queue!(out, MoveTo(info_col, 1))?;
    if state.beacon_credits > 0 {
        queue!(out, SetForegroundColor(Color::Cyan), SetAttribute(Attribute::Bold))?;
    } else {
        queue!(out, SetForegroundColor(Color::DarkGrey))?;
    }
    queue!(out, Print(truncate(&beacon_hud, info_w)), ResetColor)?;

    queue!(
        out,
        MoveTo(info_col, 2),
        SetForegroundColor(Color::DarkGrey),
        Print(truncate("pl dt  comm", info_w)),
        ResetColor
    )?;

    let mut row_cursor: u16 = 3;
    let mut airborne_sorted: Vec<&Plane> = state.airborne.iter().collect();
    airborne_sorted.sort_by_key(|p| p.id);

    for p in airborne_sorted {
        if row_cursor >= radar_rows {
            break;
        }
        let line = p.info_line();
        queue!(out, MoveTo(info_col, row_cursor))?;
        if p.is_low_fuel() {
            queue!(out, SetForegroundColor(Color::Red), SetAttribute(Attribute::Bold))?;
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
    } else if cursor.active {
        let next_idx = map.beacons.len();
        let prompt = if input_w >= 54 {
            format!(
                "PLACE *{} ({},{}) — Arrows/hjkl/Click, Enter, Esc",
                next_idx, cursor.pos.x, cursor.pos.y
            )
        } else {
            format!(
                "PLACE *{} ({},{}) Ent/Clk/Esc",
                next_idx, cursor.pos.x, cursor.pos.y
            )
        };
        queue!(
            out,
            MoveTo(0, input_row),
            SetForegroundColor(Color::Cyan),
            SetAttribute(Attribute::Bold),
            Print(truncate(&prompt, input_w)),
            ResetColor
        )?;

        if input_row + 1 < term_h {
            queue!(out, MoveTo(0, input_row + 1))?;
            if let Some(err) = &input.error_message {
                queue!(
                    out,
                    SetForegroundColor(Color::Red),
                    Print(truncate(err, input_w)),
                    ResetColor
                )?;
            } else if let Err(err) = state.validate_beacon_pos(cursor.pos) {
                queue!(
                    out,
                    SetForegroundColor(Color::Yellow),
                    Print(truncate(&err.to_string(), input_w)),
                    ResetColor
                )?;
            } else {
                let secs_left = tick_interval
                    .saturating_sub(last_tick.elapsed())
                    .as_secs_f32()
                    .ceil() as u64;
                let msg = format!(
                    "Valid cell ({} credit(s) left) | Next tick: {}s",
                    state.beacon_credits, secs_left
                );
                queue!(
                    out,
                    SetForegroundColor(Color::Green),
                    Print(truncate(&msg, input_w)),
                    ResetColor
                )?;
            }
        }
    } else {
        let prompt = format!("> {}_", input.display_text());
        queue!(out, MoveTo(0, input_row))?;
        if input.error_message.is_some() {
            queue!(out, SetAttribute(Attribute::Underlined), SetForegroundColor(Color::Red))?;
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
