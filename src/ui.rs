use std::io::{self, Stdout, Write};
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers,
    MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::queue;
use crossterm::style::{
    Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use crossterm::terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};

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
        let _ = queue!(
            out,
            DisableMouseCapture,
            ResetColor,
            Show,
            LeaveAlternateScreen
        );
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

    fn activate<W: Write>(&mut self, stdout: &mut W) -> io::Result<()> {
        if !self.active {
            self.active = true;
            queue!(stdout, EnableMouseCapture)?;
        }
        Ok(())
    }

    fn deactivate<W: Write>(&mut self, stdout: &mut W) -> io::Result<()> {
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
    PlaneSelected,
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

fn highlighted_plane(
    state: &GameState,
    input: &CommandInput,
    cursor: BeaconCursor,
    confirm_quit: bool,
) -> Option<char> {
    if state.classic_mode || state.is_over() || confirm_quit || cursor.active {
        None
    } else {
        input.selected_plane()
    }
}

fn plane_matches_selected(plane: &Plane, selected_plane: Option<char>) -> bool {
    selected_plane.is_some_and(|ch| plane.letter().to_ascii_lowercase() == ch)
}

/// Build the 2-column-per-cell radar buffer for the current game state.
fn build_radar_cells(state: &GameState, selected_plane: Option<char>) -> Vec<Vec<RadarCell>> {
    let map = &state.map;
    let w = map.width as usize;
    let h = map.height as usize;

    let mut grid = vec![vec![RadarCell::new('.', ' ', CellStyle::EmptyDot); w]; h];

    // 1. Borders
    grid[0].fill(RadarCell::new('-', '-', CellStyle::Border));
    grid[h - 1].fill(RadarCell::new('-', '-', CellStyle::Border));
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

    // 6. Airborne planes (draw unmarked first, then marked, with the actively
    //    targeted command plane taking highest visual precedence).
    let mut planes: Vec<&Plane> = state.airborne.iter().collect();
    planes.sort_by_key(|p| {
        let priority = if plane_matches_selected(p, selected_plane) {
            2
        } else if p.status == PlaneStatus::Marked {
            1
        } else {
            0
        };
        (priority, p.altitude)
    });

    for plane in planes {
        if map.is_in_bounds(plane.pos) {
            let x = plane.pos.x as usize;
            let y = plane.pos.y as usize;
            let alt_char = char::from_digit(plane.altitude.clamp(0, 9) as u32, 10).unwrap_or('0');
            let style = if plane_matches_selected(plane, selected_plane) {
                CellStyle::PlaneSelected
            } else if plane.is_low_fuel() {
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
    build_radar_cells(state, None)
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

    let mut input = CommandInput::new().with_classic_mode(state.classic_mode);
    let mut cursor = BeaconCursor::new(&state.map);
    let mut confirm_quit = false;
    let mut last_status = if state.classic_mode {
        format!(
            "Arena: {} [classic] (update every {}s)",
            state.map.name, state.map.update_secs
        )
    } else {
        format!(
            "Arena: {} (update every {}s)",
            state.map.name, state.map.update_secs
        )
    };
    let session_start = Instant::now();
    let mut last_tick = Instant::now();
    let tick_interval = Duration::from_secs(state.map.update_secs.max(1));
    let mut quit_early = false;

    draw_screen(
        &mut stdout,
        &state,
        &input,
        cursor,
        confirm_quit,
        &last_status,
        tick_interval,
        last_tick,
    )?;

    loop {
        if state.is_over() {
            confirm_quit = false;
            cursor.deactivate(&mut stdout)?;
            draw_screen(
                &mut stdout,
                &state,
                &input,
                cursor,
                confirm_quit,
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
                        &mut cursor,
                        &mut confirm_quit,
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
                        confirm_quit,
                        &last_status,
                        tick_interval,
                        last_tick,
                    )?;
                }
                Event::Mouse(mouse) => {
                    if cursor.active && !confirm_quit {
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
                            confirm_quit,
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
                        confirm_quit,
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
                confirm_quit,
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

fn handle_mouse<W: Write>(
    mouse: MouseEvent,
    state: &mut GameState,
    input: &mut CommandInput,
    cursor: &mut BeaconCursor,
    last_status: &mut String,
    stdout: &mut W,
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

/// Returns `true` if the user confirmed quitting.
#[allow(clippy::too_many_arguments)]
fn handle_key<W: Write>(
    key: KeyEvent,
    state: &mut GameState,
    input: &mut CommandInput,
    cursor: &mut BeaconCursor,
    confirm_quit: &mut bool,
    last_status: &mut String,
    last_tick: &mut Instant,
    stdout: &mut W,
) -> io::Result<bool> {
    if *confirm_quit {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('d') => return Ok(true),
                KeyCode::Char('c') => return Ok(false),
                KeyCode::Char('l') => {
                    queue!(stdout, Clear(ClearType::All))?;
                    return Ok(false);
                }
                _ => {
                    *confirm_quit = false;
                    return Ok(false);
                }
            }
        }
        return match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y')
                if !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                Ok(true)
            }
            _ => {
                *confirm_quit = false;
                Ok(false)
            }
        };
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('c') => {
                *confirm_quit = true;
                return Ok(false);
            }
            KeyCode::Char('d') => return Ok(true),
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

    // Enter beacon-placement mode when command prompt is empty (unless classic mode).
    if !state.classic_mode
        && input.is_empty()
        && matches!(key.code, KeyCode::Tab | KeyCode::Char('*'))
    {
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
            SubmitOutcome::Cleared => {}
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

#[allow(clippy::too_many_arguments)]
fn draw_screen(
    out: &mut Stdout,
    state: &GameState,
    input: &CommandInput,
    cursor: BeaconCursor,
    confirm_quit: bool,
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
        cursor,
        confirm_quit,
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
    cursor: BeaconCursor,
    confirm_quit: bool,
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
        let line1 = if confirm_quit {
            "Really quit? (y/n) "
        } else {
            "Resize your terminal or press Ctrl-C to quit."
        };
        queue!(
            out,
            Clear(ClearType::All),
            MoveTo(0, 0),
            Print(format!(
                "Terminal too small ({}x{}). Need at least {}x{} for '{}'.",
                term_w, term_h, min_w, min_h, map.name
            )),
            MoveTo(0, 1),
            Print(line1)
        )?;
        out.flush()?;
        return Ok(());
    }

    // 1. Radar pane (top-left)
    let selected_plane = highlighted_plane(state, input, cursor, confirm_quit);
    let mut grid = build_radar_cells(state, selected_plane);
    if cursor.active && map.is_in_bounds(cursor.pos) {
        let cx = cursor.pos.x as usize;
        let cy = cursor.pos.y as usize;
        if state.validate_beacon_pos(cursor.pos).is_ok() {
            let next_digit = char::from_digit(map.beacons.len() as u32, 10).unwrap_or('?');
            grid[cy][cx] = RadarCell::new('*', next_digit, CellStyle::CursorValid);
        } else {
            let existing = grid[cy][cx];
            grid[cy][cx] = RadarCell::new(
                existing.chars[0],
                existing.chars[1],
                CellStyle::CursorInvalid,
            );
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
                CellStyle::PlaneSelected => {
                    queue!(
                        out,
                        SetBackgroundColor(Color::Yellow),
                        SetForegroundColor(Color::Black),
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

    let mut row_cursor: u16;
    if state.classic_mode {
        queue!(
            out,
            MoveTo(info_col, 1),
            SetForegroundColor(Color::DarkGrey),
            Print(truncate("pl dt  comm", info_w)),
            ResetColor
        )?;
        row_cursor = 2;
    } else {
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
            queue!(
                out,
                SetForegroundColor(Color::Cyan),
                SetAttribute(Attribute::Bold)
            )?;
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
        row_cursor = 3;
    }
    let mut airborne_sorted: Vec<&Plane> = state.airborne.iter().collect();
    airborne_sorted.sort_by_key(|p| p.id);

    for p in airborne_sorted {
        if row_cursor >= radar_rows {
            break;
        }
        let line = p.info_line();
        queue!(out, MoveTo(info_col, row_cursor))?;
        if plane_matches_selected(p, selected_plane) {
            queue!(
                out,
                SetForegroundColor(Color::Yellow),
                SetAttribute(Attribute::Bold)
            )?;
        } else if p.is_low_fuel() {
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
            queue!(out, MoveTo(info_col, row_cursor))?;
            if plane_matches_selected(p, selected_plane) {
                queue!(
                    out,
                    SetForegroundColor(Color::Yellow),
                    SetAttribute(Attribute::Bold)
                )?;
            } else {
                queue!(out, SetForegroundColor(Color::Green))?;
            }
            queue!(out, Print(truncate(&line, info_w)), ResetColor)?;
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
        let prompt = if confirm_quit {
            format!("> {}", input.display_text())
        } else {
            format!("> {}_", input.display_text())
        };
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

    if !state.is_over() && confirm_quit && input_row + 2 < term_h {
        queue!(
            out,
            MoveTo(0, input_row + 2),
            SetForegroundColor(Color::Yellow),
            SetAttribute(Attribute::Bold),
            Print(truncate("Really quit? (y/n) _", input_w)),
            ResetColor
        )?;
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
        let mut cursor = BeaconCursor::new(&state.map);
        let mut confirm_quit = false;
        let mut last_status = String::from("init");
        let mut last_tick = Instant::now();
        let mut buf: Vec<u8> = Vec::new();

        // Ctrl-C enters quit confirmation instead of quitting immediately; 'n' cancels.
        assert!(!handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap());
        assert!(confirm_quit);
        assert!(!handle_key(
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap());
        assert!(!confirm_quit);
        assert!(input.is_empty());

        // Ctrl-D requests immediate quit.
        assert!(handle_key(
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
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
            &mut cursor,
            &mut confirm_quit,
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
            &mut cursor,
            &mut confirm_quit,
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
            &mut cursor,
            &mut confirm_quit,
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
                &mut cursor,
                &mut confirm_quit,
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
            &mut cursor,
            &mut confirm_quit,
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
            &mut cursor,
            &mut confirm_quit,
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
            &mut cursor,
            &mut confirm_quit,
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
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        handle_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(input.is_empty());

        // Unhandled non-char key (F1) is ignored.
        handle_key(
            KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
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
                &mut cursor,
                &mut confirm_quit,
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
            &mut cursor,
            &mut confirm_quit,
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
                &mut cursor,
                &mut confirm_quit,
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
            &mut cursor,
            &mut confirm_quit,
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

        // Pressing Enter while a command error is displayed clears the error and buffer without ticking.
        let clock_before = state.clock;
        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(input.error_message.is_none());
        assert!(input.is_empty());
        assert_eq!(state.clock, clock_before);
    }

    #[test]
    fn enter_clears_incomplete_and_empty_prompt_errors_without_ticking() {
        let map = load_builtin_map("default").unwrap().unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(7));
        let mut input = CommandInput::new();
        let mut cursor = BeaconCursor::new(&state.map);
        let mut confirm_quit = false;
        let mut last_status = String::from("init");
        let mut last_tick = Instant::now();
        let mut buf: Vec<u8> = Vec::new();

        // 1. Incomplete command error: Enter sets error, second Enter clears error and buffer.
        for ch in ['a', 'a'] {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut cursor,
                &mut confirm_quit,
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
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(input.error_message.is_some());
        assert_eq!(input.display_text(), "a: altitude ");
        assert_eq!(state.clock, 0);

        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(input.error_message.is_none());
        assert!(input.is_empty());
        assert_eq!(state.clock, 0);

        // 2. Empty-prompt error (e.g. '*' with 0 beacon credits): Enter clears error without fast-forwarding.
        handle_key(
            KeyEvent::new(KeyCode::Char('*'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(input.error_message.is_some());
        assert!(input.is_empty());

        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(input.error_message.is_none());
        assert!(input.is_empty());
        assert_eq!(state.clock, 0);

        // Subsequent Enter on clean empty prompt fast-forwards as usual.
        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert_eq!(state.clock, 1);
    }

    #[test]
    fn ctrl_c_quit_confirmation_flow() {
        let map = load_builtin_map("default").unwrap().unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(11));
        let mut input = CommandInput::new();
        let mut cursor = BeaconCursor::new(&state.map);
        let mut confirm_quit = false;
        let mut last_status = String::from("init");
        let mut last_tick = Instant::now();
        let mut buf: Vec<u8> = Vec::new();

        // Start typing a command; Ctrl-C should preserve the partial command buffer.
        handle_key(
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: ");

        assert!(!handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap());
        assert!(confirm_quit);
        assert_eq!(input.display_text(), "a: ");

        // Pressing Ctrl-C again keeps confirmation active without quitting.
        assert!(!handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap());
        assert!(confirm_quit);

        // Ctrl-L clears/redraws while keeping confirmation active.
        buf.clear();
        assert!(!handle_key(
            KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap());
        assert!(confirm_quit);
        assert!(!buf.is_empty());

        // Non-y key (e.g. 'n', 'N', Esc, or other Ctrl key) cancels and does not leak into input.
        for cancel_key in [
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT),
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        ] {
            confirm_quit = true;
            assert!(!handle_key(
                cancel_key,
                &mut state,
                &mut input,
                &mut cursor,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut buf,
            )
            .unwrap());
            assert!(!confirm_quit);
            assert_eq!(input.display_text(), "a: ");
        }

        // 'y', 'Y', and Ctrl-D confirm quitting.
        for confirm_key in [
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::SHIFT),
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        ] {
            confirm_quit = true;
            assert!(handle_key(
                confirm_key,
                &mut state,
                &mut input,
                &mut cursor,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut buf,
            )
            .unwrap());
        }
    }

    #[test]
    fn beacon_cursor_mode_keyboard_mouse_and_notifications() {
        let map = load_builtin_map("default").unwrap().unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(3));
        let mut input = CommandInput::new();
        let mut cursor = BeaconCursor::new(&state.map);
        let mut confirm_quit = false;
        let mut last_status = String::from("init");
        let mut last_tick = Instant::now();
        let mut buf: Vec<u8> = Vec::new();

        // Attempting to enter beacon mode with 0 credits sets an error.
        handle_key(
            KeyEvent::new(KeyCode::Char('*'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(!cursor.active);
        assert!(input
            .error_message
            .as_deref()
            .unwrap_or("")
            .contains("Need 3 safe"));

        // Earn 1 credit by exiting 3 planes via step_with_notifications.
        for _ in 0..3 {
            state.airborne.push(make_plane(
                0,
                PlaneKind::Jet,
                PlaneStatus::Marked,
                Coord::new(28, 7),
                9,
                40,
                Destination::Exit(0),
                Destination::Exit(2),
                false,
            ));
            step_with_notifications(&mut state, &mut last_status);
        }
        assert_eq!(state.beacon_credits, 1);
        assert!(last_status.contains("Beacon credit earned"));

        // Enter beacon mode with Tab, move in all 4 directions, cancel with Ctrl-U.
        handle_key(
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(cursor.active);
        let start = cursor.pos;

        for code in [
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Char('k'),
            KeyCode::Char('j'),
            KeyCode::Char('h'),
            KeyCode::Char('l'),
            KeyCode::F(2),
        ] {
            handle_key(
                KeyEvent::new(code, KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut cursor,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut buf,
            )
            .unwrap();
        }
        assert_eq!(cursor.pos, start);

        handle_key(
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(!cursor.active);

        // Re-enter with '*', move onto existing beacon 0 (12, 7) -> Enter fails cleanly.
        handle_key(
            KeyEvent::new(KeyCode::Char('*'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        cursor.pos = Coord::new(12, 7);
        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(cursor.active);
        assert!(input
            .error_message
            .as_deref()
            .unwrap_or("")
            .contains("already has beacon"));

        // Non-left mouse event and out-of-bounds click are ignored.
        handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Moved,
                column: 10,
                row: 5,
                modifiers: KeyModifiers::NONE,
            },
            &mut state,
            &mut input,
            &mut cursor,
            &mut last_status,
            &mut buf,
        )
        .unwrap();
        handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 70,
                row: 5,
                modifiers: KeyModifiers::NONE,
            },
            &mut state,
            &mut input,
            &mut cursor,
            &mut last_status,
            &mut buf,
        )
        .unwrap();
        assert!(cursor.active);

        // Click on airport (20, 15) -> col 40, row 15 -> sets error and stays active.
        handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 40,
                row: 15,
                modifiers: KeyModifiers::NONE,
            },
            &mut state,
            &mut input,
            &mut cursor,
            &mut last_status,
            &mut buf,
        )
        .unwrap();
        assert!(cursor.active);
        assert!(input
            .error_message
            .as_deref()
            .unwrap_or("")
            .contains("airport"));

        // Click valid cell (5, 5) -> col 10, row 5 -> places beacon *2 and exits cursor mode.
        handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 10,
                row: 5,
                modifiers: KeyModifiers::NONE,
            },
            &mut state,
            &mut input,
            &mut cursor,
            &mut last_status,
            &mut buf,
        )
        .unwrap();
        assert!(!cursor.active);
        assert_eq!(state.beacons_added, 1);
        assert!(last_status.contains("Placed beacon *2"));

        // Grant another credit, enter cursor mode, cancel with Esc, re-enter, place via Enter.
        state.beacon_credits = 1;
        handle_key(
            KeyEvent::new(KeyCode::Char('*'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        handle_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(!cursor.active);

        handle_key(
            KeyEvent::new(KeyCode::Char('*'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        cursor.pos = Coord::new(6, 6);
        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut buf,
        )
        .unwrap();
        assert!(!cursor.active);
        assert_eq!(state.beacons_added, 2);
        assert!(last_status.contains("Placed beacon *3"));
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
        let mut cursor = BeaconCursor::new(&state.map);
        let tick_interval = Duration::from_secs(5);
        let last_tick = Instant::now();

        // 1. Terminal too small warning (normal and quit-confirm).
        let mut small_buf = Vec::new();
        draw_screen_with_size(
            &mut small_buf,
            20,
            8,
            &state,
            &input,
            cursor,
            false,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let small_out = String::from_utf8(small_buf).unwrap();
        assert!(small_out.contains("Terminal too small"));
        assert!(small_out.contains("Ctrl-C to quit"));

        let mut small_quit_buf = Vec::new();
        draw_screen_with_size(
            &mut small_quit_buf,
            20,
            8,
            &state,
            &input,
            cursor,
            true,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let small_quit_out = String::from_utf8(small_quit_buf).unwrap();
        assert!(small_quit_out.contains("Really quit? (y/n)"));

        // 2. Normal size with default status bar.
        let mut normal_buf = Vec::new();
        draw_screen_with_size(
            &mut normal_buf,
            80,
            24,
            &state,
            &input,
            cursor,
            false,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let normal_out = String::from_utf8(normal_buf).unwrap();
        assert!(normal_out.contains("Time:"));
        assert!(normal_out.contains("Bcn: 0 (next @3)"));
        assert!(normal_out.contains("Air Traffic Control"));
        assert!(normal_out.contains("@ A0"));
        assert!(normal_out.contains("-> 5000ft"));
        assert!(normal_out.contains("Ready"));
        assert!(!normal_out.contains("Really quit? (y/n)"));

        // 2b. Normal size with quit confirmation active.
        let mut quit_buf = Vec::new();
        draw_screen_with_size(
            &mut quit_buf,
            80,
            24,
            &state,
            &input,
            cursor,
            true,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let quit_out = String::from_utf8(quit_buf).unwrap();
        assert!(quit_out.contains("Really quit? (y/n) _"));

        // 3. Help hint state.
        input.push_char('?');
        let mut help_buf = Vec::new();
        draw_screen_with_size(
            &mut help_buf,
            80,
            24,
            &state,
            &input,
            cursor,
            false,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let help_out = String::from_utf8(help_buf).unwrap();
        assert!(help_out.contains("a-z (plane)"));
        assert!(help_out.contains("*/Tab"));

        // 4. Error message state.
        input.set_error("Invalid altitude");
        let mut err_buf = Vec::new();
        draw_screen_with_size(
            &mut err_buf,
            80,
            24,
            &state,
            &input,
            cursor,
            false,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let err_out = String::from_utf8(err_buf).unwrap();
        assert!(err_out.contains("Invalid altitude"));

        // 5. Beacon cursor mode: valid cell, invalid cell (airport), and error overlay.
        state.beacon_credits = 1;
        cursor.active = true;
        cursor.pos = Coord::new(2, 2);
        input.clear();
        let mut cur_valid_buf = Vec::new();
        draw_screen_with_size(
            &mut cur_valid_buf,
            80,
            24,
            &state,
            &input,
            cursor,
            false,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let cur_valid_out = String::from_utf8(cur_valid_buf).unwrap();
        assert!(cur_valid_out.contains("PLACE *1"));
        assert!(cur_valid_out.contains("Valid cell"));
        assert!(cur_valid_out.contains("Bcn: 1"));

        cursor.pos = Coord::new(3, 6); // Airport 0 -> invalid cell
        let mut cur_invalid_buf = Vec::new();
        draw_screen_with_size(
            &mut cur_invalid_buf,
            80,
            24,
            &state,
            &input,
            cursor,
            false,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let cur_invalid_out = String::from_utf8(cur_invalid_buf).unwrap();
        assert!(cur_invalid_out.contains("Cannot place on airport"));

        input.set_error("Placement blocked");
        let mut cur_err_buf = Vec::new();
        draw_screen_with_size(
            &mut cur_err_buf,
            80,
            24,
            &state,
            &input,
            cursor,
            false,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let cur_err_out = String::from_utf8(cur_err_buf).unwrap();
        assert!(cur_err_out.contains("Placement blocked"));
        cursor.active = false;

        // 6. Game over banner.
        state.game_over = Some(GameOverReason::OutOfFuel { plane: 'c' });
        let mut over_buf = Vec::new();
        draw_screen_with_size(
            &mut over_buf,
            80,
            24,
            &state,
            &input,
            cursor,
            false,
            "Ready",
            tick_interval,
            last_tick,
        )
        .unwrap();
        let over_out = String::from_utf8(over_buf).unwrap();
        assert!(over_out.contains("GAME OVER:"));
        assert!(over_out.contains("Final: 0 safe"));
    }

    #[test]
    fn classic_mode_hides_beacon_hud_and_disables_placement_controls() {
        let map = load_builtin_map("default").unwrap().unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(3)).with_classic_mode(true);
        let mut input = CommandInput::new().with_classic_mode(true);
        let mut cursor = BeaconCursor::new(&state.map);
        let mut confirm_quit = false;
        let mut last_status = String::from("Arena: default [classic]");
        let mut last_tick = Instant::now();
        let mut buf: Vec<u8> = Vec::new();

        // Guiding 3 planes in classic mode earns 0 credits and triggers no beacon notification.
        for _ in 0..3 {
            state.airborne.push(make_plane(
                0,
                PlaneKind::Jet,
                PlaneStatus::Marked,
                Coord::new(28, 7),
                9,
                40,
                Destination::Exit(0),
                Destination::Exit(2),
                false,
            ));
            step_with_notifications(&mut state, &mut last_status);
        }
        assert_eq!(state.safe_planes, 3);
        assert_eq!(state.beacon_credits, 0);
        assert_eq!(state.beacons_earned, 0);
        assert!(!last_status.contains("Beacon credit"));

        // Pressing '*' or Tab at an empty prompt does not activate cursor mode or set an error.
        for code in [KeyCode::Char('*'), KeyCode::Tab] {
            handle_key(
                KeyEvent::new(code, KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut cursor,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut buf,
            )
            .unwrap();
            assert!(!cursor.active);
            assert!(input.error_message.is_none());
            assert!(input.is_empty());
        }

        // HUD omits `Bcn:` line, and `?` help omits `*/Tab`.
        let mut normal_buf = Vec::new();
        draw_screen_with_size(
            &mut normal_buf,
            80,
            24,
            &state,
            &input,
            cursor,
            false,
            &last_status,
            Duration::from_secs(5),
            last_tick,
        )
        .unwrap();
        let normal_out = String::from_utf8(normal_buf).unwrap();
        assert!(normal_out.contains("Time:"));
        assert!(normal_out.contains("pl dt  comm"));
        assert!(!normal_out.contains("Bcn:"));

        input.push_char('?');
        let mut help_buf = Vec::new();
        draw_screen_with_size(
            &mut help_buf,
            80,
            24,
            &state,
            &input,
            cursor,
            false,
            &last_status,
            Duration::from_secs(5),
            last_tick,
        )
        .unwrap();
        let help_out = String::from_utf8(help_buf).unwrap();
        assert!(help_out.contains("a-z (plane)"));
        assert!(!help_out.contains("*/Tab"));
    }

    fn styled_radar_token(style: CellStyle, token: &str) -> String {
        let mut buf = Vec::new();
        match style {
            CellStyle::PlaneSelected => {
                queue!(
                    buf,
                    SetBackgroundColor(Color::Yellow),
                    SetForegroundColor(Color::Black),
                    SetAttribute(Attribute::Bold)
                )
                .unwrap();
            }
            CellStyle::PlaneLowFuel => {
                queue!(
                    buf,
                    SetBackgroundColor(Color::Red),
                    SetForegroundColor(Color::White),
                    SetAttribute(Attribute::Bold)
                )
                .unwrap();
            }
            CellStyle::PlaneMarked => {
                queue!(
                    buf,
                    SetAttribute(Attribute::Reverse),
                    SetAttribute(Attribute::Bold),
                    SetForegroundColor(Color::White)
                )
                .unwrap();
            }
            _ => unreachable!("unused helper style"),
        }
        queue!(buf, Print(token), ResetColor).unwrap();
        String::from_utf8(buf).unwrap()
    }

    fn styled_info_line(color: Color, bold: bool, text: &str) -> String {
        let mut buf = Vec::new();
        queue!(buf, SetForegroundColor(color)).unwrap();
        if bold {
            queue!(buf, SetAttribute(Attribute::Bold)).unwrap();
        }
        queue!(buf, Print(text), ResetColor).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn radar_cells_highlight_selected_plane_and_elevate_z_order() {
        let map_src = "\
            update = 5; newplane = 5; width = 12; height = 10;\n\
            exit: (0 4 d) (11 4 a) (5 0 x) (5 9 w);\n\
            beacon: (6 4);\n\
            airport: (3 6 w);\n";
        let map = parse_map("select_radar", map_src).unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(1));

        // Overlapping cell (4, 4): unmarked jet 'a' (alt 5) under marked prop 'B' (alt 7).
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
        // Low-fuel jet 'c' at (8, 5).
        state.airborne.push(make_plane(
            2,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(8, 5),
            6,
            5,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        ));

        // No selection: marked 'B' draws above unmarked 'a', and 'c' has low-fuel style.
        let grid_none = build_radar_cells(&state, None);
        assert_eq!(grid_none[4][4].chars, ['B', '7']);
        assert_eq!(grid_none[4][4].style, CellStyle::PlaneMarked);
        assert_eq!(grid_none[5][8].chars, ['c', '6']);
        assert_eq!(grid_none[5][8].style, CellStyle::PlaneLowFuel);

        // Selecting 'a' elevates 'a' above 'B' with PlaneSelected style.
        let grid_a = build_radar_cells(&state, Some('a'));
        assert_eq!(grid_a[4][4].chars, ['a', '5']);
        assert_eq!(grid_a[4][4].style, CellStyle::PlaneSelected);
        assert_eq!(grid_a[5][8].style, CellStyle::PlaneLowFuel);

        // Selecting 'b' matches uppercase prop 'B' case-insensitively.
        let grid_b = build_radar_cells(&state, Some('b'));
        assert_eq!(grid_b[4][4].chars, ['B', '7']);
        assert_eq!(grid_b[4][4].style, CellStyle::PlaneSelected);

        // Selecting low-fuel plane 'c' overrides PlaneLowFuel on the radar.
        let grid_c = build_radar_cells(&state, Some('c'));
        assert_eq!(grid_c[5][8].chars, ['c', '6']);
        assert_eq!(grid_c[5][8].style, CellStyle::PlaneSelected);
    }

    #[test]
    fn draw_screen_highlights_targeted_plane_across_states_and_respects_classic_mode() {
        let map_src = "\
            update = 5; newplane = 5; width = 12; height = 10;\n\
            exit: (0 4 d) (11 4 a) (5 0 x) (5 9 w);\n\
            beacon: (6 4);\n\
            airport: (3 6 w);\n";
        let map = parse_map("select_ui", map_src).unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(1));

        let plane_a = make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Unmarked,
            Coord::new(4, 4),
            5,
            30,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        );
        let plane_b = make_plane(
            1,
            PlaneKind::Prop,
            PlaneStatus::Marked,
            Coord::new(4, 4),
            7,
            30,
            Destination::Exit(0),
            Destination::Airport(0),
            false,
        );
        let plane_c = make_plane(
            2,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(8, 5),
            6,
            5, // low fuel
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        );
        let plane_d = make_plane(
            3,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(3, 6),
            0,
            30,
            Destination::Airport(0),
            Destination::Exit(1),
            true,
        );

        let line_a = plane_a.info_line();
        let line_c = plane_c.info_line();
        assert!(line_c.contains('*'));
        let line_d = "d0 E1: @ A0";

        state.airborne.push(plane_a);
        state.airborne.push(plane_b);
        state.airborne.push(plane_c);
        state.ground.push(plane_d);

        let cursor = BeaconCursor::new(&state.map);
        let tick_interval = Duration::from_secs(5);
        let last_tick = Instant::now();

        let render = |st: &GameState, inp: &CommandInput, confirm_quit: bool| -> String {
            let mut buf = Vec::new();
            draw_screen_with_size(
                &mut buf,
                80,
                24,
                st,
                inp,
                cursor,
                confirm_quit,
                "Ready",
                tick_interval,
                last_tick,
            )
            .unwrap();
            String::from_utf8(buf).unwrap()
        };

        // 1. Typing 'a' highlights unmarked jet 'a' on radar (above 'B') and bold yellow in info pane.
        let mut input = CommandInput::new();
        input.push_char('a');
        let out_a = render(&state, &input, false);
        assert!(out_a.contains(&styled_radar_token(CellStyle::PlaneSelected, "a5")));
        assert!(out_a.contains(&styled_info_line(Color::Yellow, true, &line_a)));

        // 2. Typing 'c' (low fuel) highlights 'c6' on radar and bold yellow in info pane while keeping '*'.
        input.clear();
        input.push_char('c');
        let out_c = render(&state, &input, false);
        assert!(out_c.contains(&styled_radar_token(CellStyle::PlaneSelected, "c6")));
        assert!(out_c.contains(&styled_info_line(Color::Yellow, true, &line_c)));

        // 3. Command error preserves the highlight so Backspace edits remain visually anchored.
        input.set_error("Incomplete command");
        let out_err = render(&state, &input, false);
        assert!(out_err.contains(&styled_radar_token(CellStyle::PlaneSelected, "c6")));
        assert!(out_err.contains(&styled_info_line(Color::Yellow, true, &line_c)));

        // 4. Ctrl-C quit confirmation suppresses the highlight.
        input.error_message = None;
        let out_quit = render(&state, &input, true);
        assert!(!out_quit.contains(&styled_radar_token(CellStyle::PlaneSelected, "c6")));
        assert!(out_quit.contains(&styled_radar_token(CellStyle::PlaneLowFuel, "c6")));
        assert!(out_quit.contains(&styled_info_line(Color::Red, true, &line_c)));

        // 5. Typing ground plane 'd' highlights its ground info-pane row in bold yellow.
        input.clear();
        input.push_char('d');
        let out_d = render(&state, &input, false);
        assert!(out_d.contains(&styled_info_line(Color::Yellow, true, line_d)));
        assert!(!out_d.contains(&styled_info_line(Color::Green, false, line_d)));

        // 6. Unknown plane letter highlights nothing and leaves normal prompt intact.
        input.clear();
        input.push_char('z');
        let out_z = render(&state, &input, false);
        assert!(out_z.contains("> z: _"));
        assert!(!out_z.contains(&styled_radar_token(CellStyle::PlaneSelected, "a5")));
        assert!(!out_z.contains(&styled_radar_token(CellStyle::PlaneSelected, "B7")));
        assert!(!out_z.contains(&styled_radar_token(CellStyle::PlaneSelected, "c6")));

        // 7. Classic mode disables the typing highlight completely.
        state.classic_mode = true;
        input.clear();
        input.push_char('c');
        let out_classic = render(&state, &input, false);
        assert!(!out_classic.contains(&styled_radar_token(CellStyle::PlaneSelected, "c6")));
        assert!(out_classic.contains(&styled_radar_token(CellStyle::PlaneLowFuel, "c6")));
        assert!(out_classic.contains(&styled_info_line(Color::Red, true, &line_c)));

        // 8. Game over suppresses the highlight even in default mode.
        state.classic_mode = false;
        state.game_over = Some(GameOverReason::OutOfFuel { plane: 'c' });
        let out_over = render(&state, &input, false);
        assert!(!out_over.contains(&styled_radar_token(CellStyle::PlaneSelected, "c6")));
        assert!(out_over.contains(&styled_radar_token(CellStyle::PlaneLowFuel, "c6")));
        assert!(out_over.contains(&styled_info_line(Color::Red, true, &line_c)));
    }
}
