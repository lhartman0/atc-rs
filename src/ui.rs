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
use crate::engine::{
    FastForwardStop, GameState, Plane, PlaneCommand, FAST_FORWARD_MAX_TICKS, MAX_ALTITUDE,
};
use crate::map::{AirspaceMap, MAX_OBJECTS};
use crate::types::{
    AltitudeLevelOff, CircleDir, Coord, DelayLocation, DelayTrigger, DelayedAltitude,
    DelayedAltitudeStart, DelayedCommand, Destination, Direction, HeadingCommand, NavTarget,
    PlaneKind, PlaneStatus,
};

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

/// Optional UI display features (off by default unless enabled via CLI flags).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UiOptions {
    /// Highlight flight paths and typed turn targets in magenta / red while typing (`-H` / `--highlight`).
    pub highlight_commands: bool,
}

/// 256-color light brown / tan (`#d7af87`) used for `-H` touchdown cells and landing airports.
const TOUCHDOWN_COLOR: Color = Color::AnsiValue(180);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellStyle {
    Border,
    EmptyDot,
    Line,
    ExistingLine,
    PreviewLine,
    ExistingAltitude,
    PreviewAltitude,
    Touchdown,
    Exit,
    Beacon,
    Airport,
    ExistingTarget,
    PreviewTarget,
    PlaneSelected,
    PlaneMarked,
    PlaneLowFuel,
    PlaneLowFuelUnmarked,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PreviewRay {
    origin: Coord,
    /// Plane's heading upon entering `origin` (used to trace multi-tick turns > 90°).
    entry_dir: Direction,
    /// Final target heading of the ray.
    dir: Direction,
    /// Optional stop coordinate (used for approach legs ending at a delayed location).
    stop_at: Option<Coord>,
    /// When `true`, draw the `stop_at` cell as part of the ray before stopping (used for `delta = 5` holding turn-in).
    stop_inclusive: bool,
    /// Optional maximum number of movement steps to trace along this ray (used for tick-delayed pre-segments).
    max_steps: Option<usize>,
    /// Optional movement steps until touchdown (altitude 0), inclusive.
    /// When set, the ray stops after `touchdown_steps` cells and marks that final cell with `"><"`.
    touchdown_steps: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PreviewCircle {
    origin: Coord,
    entry_dir: Direction,
    circle_dir: CircleDir,
    /// Optional straight entry steps along `entry_dir` before starting the 90° circle turns.
    pre_steps: u8,
    /// Whether to mark `origin` itself as an orbit cell (`o `) when starting on an empty orbit corner.
    draw_origin: bool,
    /// Optional maximum number of movement steps to trace along this circle (used for tick-delayed pre-segments).
    max_steps: Option<usize>,
    /// Optional movement steps until touchdown (altitude 0), inclusive.
    touchdown_steps: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct CommandPreview {
    /// Existing flight-plan rays rendered in `Magenta` (current/planned heading, approach leg, delayed turn).
    existing_rays: Vec<PreviewRay>,
    /// Existing holding-pattern orbits rendered in `Magenta` (active or queued delayed circle).
    existing_circles: Vec<PreviewCircle>,
    /// Existing flight-plan targets rendered in bold `Magenta` (destination and existing delayed beacon/airport).
    existing_targets: Vec<NavTarget>,
    /// Queued delayed altitude start marker rendered in bold reverse `Magenta`.
    existing_altitude_start: Option<DelayedAltitudeStart>,
    /// Existing non-landing altitude completion marker (`=<alt>`) rendered in bold reverse `Magenta`.
    existing_altitude_end: Option<AltitudeLevelOff>,
    /// Newly typed turn ray rendered in bright `Red`.
    active_ray: Option<PreviewRay>,
    /// Newly typed circling holding-pattern orbit rendered in bright `Red`.
    active_circle: Option<PreviewCircle>,
    /// Newly typed navigation target (`tt[abe]<n>`) rendered in bold bright `Red`.
    active_target: Option<NavTarget>,
    /// Newly typed delayed location (`@b<n>` / `@a<n>`) rendered in bold bright `Red`.
    active_delay_target: Option<NavTarget>,
    /// Newly typed delayed altitude start marker rendered in bold reverse `Red`.
    active_altitude_start: Option<DelayedAltitudeStart>,
    /// Newly typed non-landing altitude completion marker (`=<alt>`) rendered in bold reverse `Red`.
    active_altitude_end: Option<AltitudeLevelOff>,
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

fn destination_to_nav_target(dest: Destination) -> NavTarget {
    match dest {
        Destination::Exit(idx) => NavTarget::Exit(idx),
        Destination::Airport(idx) => NavTarget::Airport(idx),
    }
}

const fn chebyshev_dist(a: Coord, b: Coord) -> usize {
    let dx = (b.x - a.x).unsigned_abs() as usize;
    let dy = (b.y - a.y).unsigned_abs() as usize;
    if dx > dy {
        dx
    } else {
        dy
    }
}

fn apply_pending_for_preview(
    state: &GameState,
    plane: &Plane,
    pending: Option<&PlaneCommand>,
) -> (Plane, bool) {
    let mut sim = plane.clone();
    if plane.on_ground || plane.altitude <= 0 {
        return (sim, false);
    }
    let mut pending_alt_applied = false;
    match pending {
        Some(&PlaneCommand::SetAltitude(alt)) if (0..=MAX_ALTITUDE).contains(&alt) => {
            sim.target_altitude = alt;
            sim.delayed_altitude = None;
            pending_alt_applied = true;
        }
        Some(&PlaneCommand::Climb(delta))
            if delta >= 0 && plane.altitude + delta <= MAX_ALTITUDE =>
        {
            sim.target_altitude = plane.altitude + delta;
            sim.delayed_altitude = None;
            pending_alt_applied = true;
        }
        Some(&PlaneCommand::Descend(delta)) if delta >= 0 && plane.altitude - delta >= 0 => {
            sim.target_altitude = plane.altitude - delta;
            sim.delayed_altitude = None;
            pending_alt_applied = true;
        }
        Some(&PlaneCommand::DelayedAltitude { action, trigger }) => {
            let da = DelayedAltitude { trigger, action };
            if state.project_delayed_altitude_start(plane, da).is_some() {
                sim.delayed_altitude = Some(da);
                pending_alt_applied = true;
            }
        }
        Some(cmd) => {
            // Reflect pending heading commands so an existing delayed altitude accurately tracks
            // the previewed trajectory.
            let apply_heading =
                |sim: &mut Plane, action: HeadingCommand, at: Option<DelayTrigger>| match at {
                    Some(trigger @ DelayTrigger::Location { .. }) => {
                        sim.heading_cmd = HeadingCommand::Maintain;
                        sim.delayed = Some(DelayedCommand { trigger, action });
                    }
                    Some(trigger @ DelayTrigger::AfterTicks(_)) => {
                        sim.delayed = Some(DelayedCommand { trigger, action });
                    }
                    None => {
                        sim.delayed = None;
                        sim.heading_cmd = action;
                    }
                };
            match *cmd {
                PlaneCommand::TurnTo { dir, at } => {
                    apply_heading(&mut sim, HeadingCommand::TurnTo(dir), at);
                }
                PlaneCommand::Circle { dir, at } => {
                    apply_heading(&mut sim, HeadingCommand::Circle(dir), at);
                }
                PlaneCommand::TurnRelative {
                    clockwise,
                    steps,
                    at,
                } => {
                    let base_dir = match at {
                        Some(DelayTrigger::AfterTicks(ticks)) if ticks > 0 => {
                            let mut b = plane.clone();
                            b.delayed = None;
                            state.project_plane_after_ticks(&b, ticks).0.dir
                        }
                        _ => plane.planned_heading(),
                    };
                    let dir = if clockwise {
                        base_dir.turn_cw(steps)
                    } else {
                        base_dir.turn_ccw(steps)
                    };
                    apply_heading(&mut sim, HeadingCommand::TurnTo(dir), at);
                }
                PlaneCommand::TurnTowards { target, at } => {
                    if let Ok(target_pos) = state.resolve_nav_target(target) {
                        let origin_pos = match at {
                            Some(DelayTrigger::Location { location, offset }) => state
                                .resolve_nav_target(location.to_nav_target())
                                .ok()
                                .map(|a| offset.apply(a, plane.dir)),
                            Some(DelayTrigger::AfterTicks(ticks)) if ticks > 0 => {
                                let mut b = plane.clone();
                                b.delayed = None;
                                Some(state.project_plane_after_ticks(&b, ticks).0.pos)
                            }
                            _ => Some(plane.pos),
                        };
                        if let Some(dir) =
                            origin_pos.and_then(|from| Direction::towards(from, target_pos))
                        {
                            apply_heading(&mut sim, HeadingCommand::TurnTo(dir), at);
                        }
                    }
                }
                _ => {}
            }
        }
        None => {}
    }
    (sim, pending_alt_applied)
}

fn push_existing_pre_segment(
    plane: &Plane,
    moves: usize,
    touchdown_steps: Option<usize>,
    preview: &mut CommandPreview,
) {
    if moves == 0 {
        return;
    }
    match plane.heading_cmd {
        HeadingCommand::Circle(circle_dir) => {
            preview.existing_circles.push(PreviewCircle {
                origin: plane.pos,
                entry_dir: plane.dir,
                circle_dir,
                pre_steps: 0,
                draw_origin: false,
                max_steps: Some(moves),
                touchdown_steps,
            });
        }
        HeadingCommand::EnterCircle {
            dir,
            steps,
            circle_dir,
        } => {
            preview.existing_circles.push(PreviewCircle {
                origin: plane.pos,
                entry_dir: dir,
                circle_dir,
                pre_steps: steps,
                draw_origin: false,
                max_steps: Some(moves),
                touchdown_steps,
            });
        }
        HeadingCommand::Maintain | HeadingCommand::TurnTo(_) => {
            preview.existing_rays.push(PreviewRay {
                origin: plane.pos,
                entry_dir: plane.dir,
                dir: plane.planned_heading(),
                stop_at: None,
                stop_inclusive: false,
                max_steps: Some(moves),
                touchdown_steps,
            });
        }
    }
}

fn command_preview(
    state: &GameState,
    input: &CommandInput,
    cursor: BeaconCursor,
    confirm_quit: bool,
    options: UiOptions,
) -> CommandPreview {
    if !options.highlight_commands || state.is_over() || confirm_quit || cursor.active {
        return CommandPreview::default();
    }
    let Some(letter) = input.selected_plane() else {
        return CommandPreview::default();
    };
    let Some(plane) = state.find_plane(letter) else {
        return CommandPreview::default();
    };

    let mut preview = CommandPreview::default();
    let dest_target = destination_to_nav_target(plane.destination);
    if state.resolve_nav_target(dest_target).is_ok() {
        preview.existing_targets.push(dest_target);
    }

    let pending_cmd = input.pending_command();
    let (preview_plane, pending_alt_applied) = apply_pending_for_preview(state, plane, pending_cmd);
    let touchdown_steps = state.simulate_touchdown_steps(&preview_plane);

    if !plane.on_ground && plane.altitude > 0 {
        if pending_alt_applied {
            if let Some(&PlaneCommand::DelayedAltitude { action, trigger }) = pending_cmd {
                preview.active_altitude_start = state
                    .project_delayed_altitude_start(plane, DelayedAltitude { trigger, action });
            }
            preview.active_altitude_end = state.simulate_altitude_level_off(&preview_plane);
        } else {
            if let Some(da) = plane.delayed_altitude {
                preview.existing_altitude_start =
                    state.project_delayed_altitude_start(&preview_plane, da);
            }
            preview.existing_altitude_end = state.simulate_altitude_level_off(&preview_plane);
        }
    }

    let populate_existing = |preview: &mut CommandPreview| {
        if plane.on_ground {
            preview.existing_rays.push(PreviewRay {
                origin: plane.pos,
                entry_dir: plane.dir,
                dir: plane.dir,
                stop_at: None,
                stop_inclusive: false,
                max_steps: None,
                touchdown_steps: None,
            });
            return;
        }
        if let Some(da) = plane.delayed_altitude {
            if let Some(nav) = da.trigger.to_nav_target() {
                if state.resolve_nav_target(nav).is_ok() && !preview.existing_targets.contains(&nav)
                {
                    preview.existing_targets.push(nav);
                }
            }
        }
        if let Some(delayed) = plane.delayed {
            match delayed.trigger {
                DelayTrigger::Location { location, offset } => {
                    let nav = location.to_nav_target();
                    if let Ok(anchor_pos) = state.resolve_nav_target(nav) {
                        if !preview.existing_targets.contains(&nav) {
                            preview.existing_targets.push(nav);
                        }
                        if let (
                            DelayLocation::Airport(idx),
                            offset,
                            HeadingCommand::Circle(circle_dir),
                        ) = (location, offset, delayed.action)
                        {
                            if offset.is_at() {
                                if let Some(entry) =
                                    state.airport_circle_entry(idx, plane.dir, circle_dir)
                                {
                                    let remaining_steps = if plane
                                        .dir
                                        .is_in_flight_path(plane.pos, entry.trigger_pos)
                                    {
                                        preview.existing_rays.push(PreviewRay {
                                            origin: plane.pos,
                                            entry_dir: plane.dir,
                                            dir: plane.dir,
                                            stop_at: Some(entry.trigger_pos),
                                            stop_inclusive: entry.entry_steps > 1,
                                            max_steps: None,
                                            touchdown_steps,
                                        });
                                        let dist = chebyshev_dist(plane.pos, entry.trigger_pos);
                                        touchdown_steps.map(|s| s.saturating_sub(dist))
                                    } else {
                                        touchdown_steps
                                    };
                                    if remaining_steps != Some(0) {
                                        preview.existing_circles.push(PreviewCircle {
                                            origin: entry.trigger_pos,
                                            entry_dir: entry.entry_dir,
                                            circle_dir,
                                            pre_steps: entry.entry_steps,
                                            draw_origin: entry.entry_steps == 1
                                                && entry.trigger_pos != anchor_pos,
                                            max_steps: None,
                                            touchdown_steps: remaining_steps,
                                        });
                                    }
                                    return;
                                }
                            }
                        }
                        let trigger_pos = offset.apply(anchor_pos, plane.dir);
                        let is_circle = matches!(
                            delayed.action,
                            HeadingCommand::Circle(_) | HeadingCommand::EnterCircle { .. }
                        );
                        let remaining_steps = if plane.dir.is_in_flight_path(plane.pos, trigger_pos)
                        {
                            preview.existing_rays.push(PreviewRay {
                                origin: plane.pos,
                                entry_dir: plane.dir,
                                dir: plane.dir,
                                stop_at: Some(trigger_pos),
                                stop_inclusive: !offset.is_at() && !is_circle,
                                max_steps: None,
                                touchdown_steps,
                            });
                            let dist = chebyshev_dist(plane.pos, trigger_pos);
                            touchdown_steps.map(|s| s.saturating_sub(dist))
                        } else {
                            touchdown_steps
                        };
                        if remaining_steps != Some(0) && state.map.is_inside_strict(trigger_pos) {
                            let draw_origin = !offset.is_at() && trigger_pos != plane.pos;
                            match delayed.action {
                                HeadingCommand::TurnTo(dir) => {
                                    preview.existing_rays.push(PreviewRay {
                                        origin: trigger_pos,
                                        entry_dir: plane.dir,
                                        dir,
                                        stop_at: None,
                                        stop_inclusive: false,
                                        max_steps: None,
                                        touchdown_steps: remaining_steps,
                                    });
                                }
                                HeadingCommand::Circle(circle_dir) => {
                                    preview.existing_circles.push(PreviewCircle {
                                        origin: trigger_pos,
                                        entry_dir: plane.dir,
                                        circle_dir,
                                        pre_steps: 0,
                                        draw_origin,
                                        max_steps: None,
                                        touchdown_steps: remaining_steps,
                                    });
                                }
                                HeadingCommand::EnterCircle {
                                    dir,
                                    steps,
                                    circle_dir,
                                } => {
                                    preview.existing_circles.push(PreviewCircle {
                                        origin: trigger_pos,
                                        entry_dir: dir,
                                        circle_dir,
                                        pre_steps: steps,
                                        draw_origin,
                                        max_steps: None,
                                        touchdown_steps: remaining_steps,
                                    });
                                }
                                HeadingCommand::Maintain => {}
                            }
                        }
                        return;
                    }
                }
                DelayTrigger::AfterTicks(ticks) => {
                    let mut base = plane.clone();
                    base.delayed = None;
                    let (projected, moves) = state.project_plane_after_ticks(&base, ticks);
                    push_existing_pre_segment(plane, moves, touchdown_steps, preview);
                    let remaining_steps = touchdown_steps.map(|s| s.saturating_sub(moves));
                    if remaining_steps != Some(0) && state.map.is_inside_strict(projected.pos) {
                        let draw_origin = moves > 0 && projected.pos != plane.pos;
                        match delayed.action {
                            HeadingCommand::TurnTo(dir) => {
                                preview.existing_rays.push(PreviewRay {
                                    origin: projected.pos,
                                    entry_dir: projected.dir,
                                    dir,
                                    stop_at: None,
                                    stop_inclusive: false,
                                    max_steps: None,
                                    touchdown_steps: remaining_steps,
                                });
                            }
                            HeadingCommand::Circle(circle_dir) => {
                                preview.existing_circles.push(PreviewCircle {
                                    origin: projected.pos,
                                    entry_dir: projected.dir,
                                    circle_dir,
                                    pre_steps: 0,
                                    draw_origin,
                                    max_steps: None,
                                    touchdown_steps: remaining_steps,
                                });
                            }
                            HeadingCommand::EnterCircle {
                                dir,
                                steps,
                                circle_dir,
                            } => {
                                preview.existing_circles.push(PreviewCircle {
                                    origin: projected.pos,
                                    entry_dir: dir,
                                    circle_dir,
                                    pre_steps: steps,
                                    draw_origin,
                                    max_steps: None,
                                    touchdown_steps: remaining_steps,
                                });
                            }
                            HeadingCommand::Maintain => {}
                        }
                    }
                    return;
                }
            }
        }
        match plane.heading_cmd {
            HeadingCommand::Circle(circle_dir) => {
                preview.existing_circles.push(PreviewCircle {
                    origin: plane.pos,
                    entry_dir: plane.dir,
                    circle_dir,
                    pre_steps: 0,
                    draw_origin: false,
                    max_steps: None,
                    touchdown_steps,
                });
            }
            HeadingCommand::EnterCircle {
                dir,
                steps,
                circle_dir,
            } => {
                preview.existing_circles.push(PreviewCircle {
                    origin: plane.pos,
                    entry_dir: dir,
                    circle_dir,
                    pre_steps: steps,
                    draw_origin: false,
                    max_steps: None,
                    touchdown_steps,
                });
            }
            HeadingCommand::Maintain | HeadingCommand::TurnTo(_) => {
                preview.existing_rays.push(PreviewRay {
                    origin: plane.pos,
                    entry_dir: plane.dir,
                    dir: plane.planned_heading(),
                    stop_at: None,
                    stop_inclusive: false,
                    max_steps: None,
                    touchdown_steps,
                });
            }
        }
    };

    if plane.on_ground {
        populate_existing(&mut preview);
        return preview;
    }

    let Some(cmd) = pending_cmd else {
        populate_existing(&mut preview);
        return preview;
    };

    // Resolve delay origin for pending heading commands:
    // returns (trigger_pos, entry_dir_at_trigger, remaining_touchdown_steps, draw_circle_origin).
    let resolve_delay_origin = |at: Option<DelayTrigger>,
                                stop_inclusive_on_offset: bool,
                                preview: &mut CommandPreview|
     -> Option<(Coord, Direction, Option<usize>, bool)> {
        match at {
            Some(DelayTrigger::Location { location, offset }) => {
                let nav = location.to_nav_target();
                let anchor_pos = state.resolve_nav_target(nav).ok()?;
                preview.active_delay_target = Some(nav);
                let trigger_pos = offset.apply(anchor_pos, plane.dir);
                if offset.is_before()
                    && plane.dir.is_in_flight_path(plane.pos, anchor_pos)
                    && plane.pos != trigger_pos
                    && !plane.dir.is_in_flight_path(plane.pos, trigger_pos)
                {
                    return None;
                }
                let remaining_steps = if plane.dir.is_in_flight_path(plane.pos, trigger_pos) {
                    preview.existing_rays.push(PreviewRay {
                        origin: plane.pos,
                        entry_dir: plane.dir,
                        dir: plane.dir,
                        stop_at: Some(trigger_pos),
                        stop_inclusive: stop_inclusive_on_offset && !offset.is_at(),
                        max_steps: None,
                        touchdown_steps,
                    });
                    let dist = chebyshev_dist(plane.pos, trigger_pos);
                    touchdown_steps.map(|s| s.saturating_sub(dist))
                } else {
                    touchdown_steps
                };
                if !state.map.is_inside_strict(trigger_pos) {
                    return None;
                }
                let draw_origin = !offset.is_at() && trigger_pos != plane.pos;
                Some((trigger_pos, plane.dir, remaining_steps, draw_origin))
            }
            Some(DelayTrigger::AfterTicks(ticks)) => {
                if ticks == 0 {
                    return None;
                }
                let mut base = plane.clone();
                base.delayed = None;
                let (projected, moves) = state.project_plane_after_ticks(&base, ticks);
                push_existing_pre_segment(plane, moves, touchdown_steps, preview);
                let remaining_steps = touchdown_steps.map(|s| s.saturating_sub(moves));
                if !state.map.is_inside_strict(projected.pos) {
                    return None;
                }
                let draw_origin = moves > 0 && projected.pos != plane.pos;
                Some((projected.pos, projected.dir, remaining_steps, draw_origin))
            }
            None => Some((plane.pos, plane.dir, touchdown_steps, false)),
        }
    };

    match *cmd {
        PlaneCommand::TurnTo { dir, at } => {
            if let Some((origin, entry_dir, remaining_steps, _)) =
                resolve_delay_origin(at, true, &mut preview)
            {
                if remaining_steps != Some(0) {
                    preview.active_ray = Some(PreviewRay {
                        origin,
                        entry_dir,
                        dir,
                        stop_at: None,
                        stop_inclusive: false,
                        max_steps: None,
                        touchdown_steps: remaining_steps,
                    });
                }
            }
        }
        PlaneCommand::TurnRelative {
            clockwise,
            steps,
            at,
        } => {
            if let Some((origin, entry_dir, remaining_steps, _)) =
                resolve_delay_origin(at, true, &mut preview)
            {
                if remaining_steps != Some(0) {
                    let base = match at {
                        Some(DelayTrigger::AfterTicks(_)) => entry_dir,
                        _ => plane.planned_heading(),
                    };
                    let dir = if clockwise {
                        base.turn_cw(steps)
                    } else {
                        base.turn_ccw(steps)
                    };
                    preview.active_ray = Some(PreviewRay {
                        origin,
                        entry_dir,
                        dir,
                        stop_at: None,
                        stop_inclusive: false,
                        max_steps: None,
                        touchdown_steps: remaining_steps,
                    });
                }
            }
        }
        PlaneCommand::TurnTowards { target, at } => {
            let origin = resolve_delay_origin(at, true, &mut preview);
            if let Ok(target_pos) = state.resolve_nav_target(target) {
                preview.active_target = Some(target);
                if let Some((from, entry_dir, remaining_steps, _)) = origin {
                    if remaining_steps != Some(0) {
                        if let Some(dir) = Direction::towards(from, target_pos) {
                            preview.active_ray = Some(PreviewRay {
                                origin: from,
                                entry_dir,
                                dir,
                                stop_at: None,
                                stop_inclusive: false,
                                max_steps: None,
                                touchdown_steps: remaining_steps,
                            });
                        }
                    }
                }
            }
        }
        PlaneCommand::Circle {
            dir,
            at:
                Some(DelayTrigger::Location {
                    location: DelayLocation::Airport(idx),
                    offset,
                }),
        } if offset.is_at() => {
            if let (Ok(airport_pos), Some(entry)) = (
                state.resolve_nav_target(NavTarget::Airport(idx)),
                state.airport_circle_entry(idx, plane.dir, dir),
            ) {
                preview.active_delay_target = Some(NavTarget::Airport(idx));
                let remaining_steps = if plane.dir.is_in_flight_path(plane.pos, entry.trigger_pos) {
                    preview.existing_rays.push(PreviewRay {
                        origin: plane.pos,
                        entry_dir: plane.dir,
                        dir: plane.dir,
                        stop_at: Some(entry.trigger_pos),
                        stop_inclusive: entry.entry_steps > 1,
                        max_steps: None,
                        touchdown_steps,
                    });
                    let dist = chebyshev_dist(plane.pos, entry.trigger_pos);
                    touchdown_steps.map(|s| s.saturating_sub(dist))
                } else {
                    touchdown_steps
                };
                if remaining_steps != Some(0) {
                    preview.active_circle = Some(PreviewCircle {
                        origin: entry.trigger_pos,
                        entry_dir: entry.entry_dir,
                        circle_dir: dir,
                        pre_steps: entry.entry_steps,
                        draw_origin: entry.entry_steps == 1 && entry.trigger_pos != airport_pos,
                        max_steps: None,
                        touchdown_steps: remaining_steps,
                    });
                }
            }
        }
        PlaneCommand::Circle { dir, at } => {
            if let Some((origin, entry_dir, remaining_steps, draw_origin)) =
                resolve_delay_origin(at, false, &mut preview)
            {
                if remaining_steps != Some(0) {
                    preview.active_circle = Some(PreviewCircle {
                        origin,
                        entry_dir,
                        circle_dir: dir,
                        pre_steps: 0,
                        draw_origin,
                        max_steps: None,
                        touchdown_steps: remaining_steps,
                    });
                }
            }
        }
        PlaneCommand::DelayedAltitude { trigger, .. } => {
            if let Some(nav) = trigger.to_nav_target() {
                if state.resolve_nav_target(nav).is_ok() {
                    preview.active_delay_target = Some(nav);
                }
            }
            populate_existing(&mut preview);
        }
        PlaneCommand::SetAltitude(_)
        | PlaneCommand::Climb(_)
        | PlaneCommand::Descend(_)
        | PlaneCommand::Mark
        | PlaneCommand::Ignore
        | PlaneCommand::Unmark => {
            populate_existing(&mut preview);
        }
    }

    preview
}

fn dir_line_chars(dir: Direction) -> (char, char) {
    match dir.delta() {
        (_, 0) => ('-', '-'),
        (0, _) => ('|', ' '),
        (a, b) if a == b => ('\\', ' '),
        _ => ('/', ' '),
    }
}

fn draw_preview_ray(
    grid: &mut [Vec<RadarCell>],
    map: &AirspaceMap,
    ray: PreviewRay,
    line_style: CellStyle,
) {
    if ray.touchdown_steps == Some(0) || ray.max_steps == Some(0) {
        return;
    }
    let mut cur = ray.origin;
    let mut cur_dir = ray.entry_dir;
    let mut step = 1usize;
    loop {
        cur_dir = cur_dir.step_toward(ray.dir);
        let (dx, dy) = cur_dir.delta();
        cur = Coord::new(cur.x + dx, cur.y + dy);
        if !map.is_inside_strict(cur) {
            break;
        }
        let x = cur.x as usize;
        let y = cur.y as usize;
        if ray.touchdown_steps == Some(step) {
            grid[y][x] = RadarCell::new('>', '<', CellStyle::Touchdown);
            break;
        }
        if ray.stop_at == Some(cur) && !ray.stop_inclusive {
            break;
        }
        let (ch0, ch1) = dir_line_chars(cur_dir);
        grid[y][x] = RadarCell::new(ch0, ch1, line_style);
        if ray.stop_at == Some(cur) || ray.max_steps == Some(step) {
            break;
        }
        step += 1;
    }
}

fn draw_preview_circle(
    grid: &mut [Vec<RadarCell>],
    map: &AirspaceMap,
    circle: PreviewCircle,
    line_style: CellStyle,
) {
    if circle.touchdown_steps == Some(0)
        || circle.max_steps == Some(0)
        || !map.is_inside_strict(circle.origin)
    {
        return;
    }
    if circle.draw_origin {
        let ox = circle.origin.x as usize;
        let oy = circle.origin.y as usize;
        grid[oy][ox] = RadarCell::new('o', ' ', line_style);
    }
    let mut cur = circle.origin;
    let mut dir = circle.entry_dir;
    let pre = circle.pre_steps as usize;
    let total_steps = match (circle.touchdown_steps, circle.max_steps) {
        (Some(t), Some(m)) => t.min(m),
        (Some(t), None) => t,
        (None, Some(m)) => m,
        (None, None) => pre + 3,
    };
    for step in 1..=total_steps {
        if step > pre {
            dir = match circle.circle_dir {
                CircleDir::Left => dir.turn_ccw(2),
                CircleDir::Right => dir.turn_cw(2),
            };
        }
        let (dx, dy) = dir.delta();
        cur = Coord::new(cur.x + dx, cur.y + dy);
        if !map.is_inside_strict(cur) {
            break;
        }
        if cur == circle.origin
            && pre == 0
            && !(circle.draw_origin && circle.touchdown_steps == Some(step))
        {
            continue;
        }
        let x = cur.x as usize;
        let y = cur.y as usize;
        if circle.touchdown_steps == Some(step) {
            grid[y][x] = RadarCell::new('>', '<', CellStyle::Touchdown);
        } else {
            grid[y][x] = RadarCell::new('o', ' ', line_style);
        }
    }
}

fn draw_altitude_start(
    grid: &mut [Vec<RadarCell>],
    map: &AirspaceMap,
    marker: DelayedAltitudeStart,
    style: CellStyle,
) {
    if !map.is_inside_strict(marker.pos) {
        return;
    }
    let x = marker.pos.x as usize;
    let y = marker.pos.y as usize;
    if grid[y][x].style == CellStyle::Touchdown {
        return;
    }
    let arrow = if marker.target_alt > marker.current_alt {
        '↑'
    } else if marker.target_alt < marker.current_alt {
        '↓'
    } else {
        '→'
    };
    let digit = char::from_digit(marker.target_alt.clamp(0, 9) as u32, 10).unwrap_or('0');
    grid[y][x] = RadarCell::new(arrow, digit, style);
}

fn draw_altitude_end(
    grid: &mut [Vec<RadarCell>],
    map: &AirspaceMap,
    marker: AltitudeLevelOff,
    style: CellStyle,
) {
    if !map.is_inside_strict(marker.pos) && map.exit_at(marker.pos).is_none() {
        return;
    }
    let x = marker.pos.x as usize;
    let y = marker.pos.y as usize;
    if grid[y][x].style == CellStyle::Touchdown {
        return;
    }
    let digit = char::from_digit(marker.altitude.clamp(0, 9) as u32, 10).unwrap_or('0');
    grid[y][x] = RadarCell::new('=', digit, style);
}

/// Build the 2-column-per-cell radar buffer for the current game state.
fn build_radar_cells(
    state: &GameState,
    selected_plane: Option<char>,
    preview: &CommandPreview,
) -> Vec<Vec<RadarCell>> {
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

    // 2.5. Command preview rays & circling orbits (drawn behind exits, beacons, airports, and planes;
    //      bright red active previews draw over magenta existing previews).
    for &ray in &preview.existing_rays {
        draw_preview_ray(&mut grid, map, ray, CellStyle::ExistingLine);
    }
    for &circle in &preview.existing_circles {
        draw_preview_circle(&mut grid, map, circle, CellStyle::ExistingLine);
    }
    if let Some(ray) = preview.active_ray {
        draw_preview_ray(&mut grid, map, ray, CellStyle::PreviewLine);
    }
    if let Some(circle) = preview.active_circle {
        draw_preview_circle(&mut grid, map, circle, CellStyle::PreviewLine);
    }

    // 2.75. Altitude start (`↑n`/`↓n`/`→n`) and non-landing completion (`=n`) markers (drawn over
    //       rays/orbits while preserving Touchdown cells and keeping landmarks/planes readable).
    if let Some(marker) = preview.existing_altitude_start {
        draw_altitude_start(&mut grid, map, marker, CellStyle::ExistingAltitude);
    }
    if let Some(marker) = preview.existing_altitude_end {
        draw_altitude_end(&mut grid, map, marker, CellStyle::ExistingAltitude);
    }
    if let Some(marker) = preview.active_altitude_start {
        draw_altitude_start(&mut grid, map, marker, CellStyle::PreviewAltitude);
    }
    if let Some(marker) = preview.active_altitude_end {
        draw_altitude_end(&mut grid, map, marker, CellStyle::PreviewAltitude);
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
        let nav = NavTarget::Exit(idx);
        let style = if grid[y][x].style == CellStyle::PreviewAltitude {
            CellStyle::PreviewAltitude
        } else if grid[y][x].style == CellStyle::ExistingAltitude
            && preview.active_target != Some(nav)
        {
            CellStyle::ExistingAltitude
        } else if preview.active_target == Some(nav) {
            CellStyle::PreviewTarget
        } else if preview.existing_targets.contains(&nav) {
            CellStyle::ExistingTarget
        } else {
            CellStyle::Exit
        };
        grid[y][x] = RadarCell::new(digit, pad, style);
    }

    // 4. Beacons
    for (idx, beacon) in map.beacons.iter().enumerate() {
        let digit = char::from_digit(idx as u32, 10).unwrap_or('?');
        let x = beacon.pos.x as usize;
        let y = beacon.pos.y as usize;
        let nav = NavTarget::Beacon(idx);
        let style = if grid[y][x].style == CellStyle::PreviewAltitude {
            CellStyle::PreviewAltitude
        } else if grid[y][x].style == CellStyle::ExistingAltitude
            && preview.active_target != Some(nav)
            && preview.active_delay_target != Some(nav)
        {
            CellStyle::ExistingAltitude
        } else if preview.active_target == Some(nav) || preview.active_delay_target == Some(nav) {
            CellStyle::PreviewTarget
        } else if preview.existing_targets.contains(&nav) {
            CellStyle::ExistingTarget
        } else {
            CellStyle::Beacon
        };
        grid[y][x] = RadarCell::new('*', digit, style);
    }

    // 5. Airports
    for (idx, airport) in map.airports.iter().enumerate() {
        let digit = char::from_digit(idx as u32, 10).unwrap_or('?');
        let x = airport.pos.x as usize;
        let y = airport.pos.y as usize;
        let nav = NavTarget::Airport(idx);
        let style = if grid[y][x].style == CellStyle::Touchdown {
            CellStyle::Touchdown
        } else if grid[y][x].style == CellStyle::PreviewAltitude {
            CellStyle::PreviewAltitude
        } else if grid[y][x].style == CellStyle::ExistingAltitude
            && preview.active_target != Some(nav)
            && preview.active_delay_target != Some(nav)
        {
            CellStyle::ExistingAltitude
        } else if preview.active_target == Some(nav) || preview.active_delay_target == Some(nav) {
            CellStyle::PreviewTarget
        } else if preview.existing_targets.contains(&nav) {
            CellStyle::ExistingTarget
        } else {
            CellStyle::Airport
        };
        grid[y][x] = RadarCell::new(airport.dir.airport_char(), digit, style);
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
                if plane.status == PlaneStatus::Marked {
                    CellStyle::PlaneLowFuel
                } else {
                    CellStyle::PlaneLowFuelUnmarked
                }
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
    build_radar_cells(state, None, &CommandPreview::default())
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
pub fn run_interactive(state: GameState) -> io::Result<RunResult> {
    run_interactive_with_options(state, UiOptions::default())
}

/// Run the interactive terminal session with explicit UI options.
pub fn run_interactive_with_options(
    mut state: GameState,
    options: UiOptions,
) -> io::Result<RunResult> {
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
    let mut fast_forward: Option<FastForward> = None;

    draw_screen(
        &mut stdout,
        &state,
        &input,
        cursor,
        confirm_quit,
        &last_status,
        tick_interval,
        last_tick,
        options,
    )?;

    loop {
        if state.is_over() {
            confirm_quit = false;
            fast_forward = None;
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
                options,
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
        let frame = if fast_forward.is_some() {
            FAST_FORWARD_FRAME
        } else {
            tick_interval
        };
        let remaining = frame.saturating_sub(elapsed);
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
                        &mut fast_forward,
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
                        options,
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
                            options,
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
                        options,
                    )?;
                }
                _ => {}
            }
        }

        if !state.is_over() && last_tick.elapsed() >= frame {
            match fast_forward.as_mut() {
                Some(ff) => {
                    if ff.tick(&mut state, &mut last_status) {
                        fast_forward = None;
                    }
                }
                None => step_with_notifications(&mut state, &mut last_status),
            }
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
                options,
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

/// Interval between animated ticks while fast-forwarding to the next plane (`>`).
const FAST_FORWARD_FRAME: Duration = Duration::from_millis(50);

/// An active fast-forward-to-next-plane session (`>` on an empty prompt; non-classic only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FastForward {
    start_spawned: u32,
    start_beacons_earned: u32,
    ticks: u32,
}

impl FastForward {
    fn start(state: &GameState, last_status: &mut String) -> Self {
        *last_status = "Fast-forwarding to next plane... (any key stops)".to_string();
        Self {
            start_spawned: state.planes_spawned,
            start_beacons_earned: state.beacons_earned,
            ticks: 0,
        }
    }

    /// Advance one tick. Returns `true` (and writes a summary status) once a new plane has
    /// spawned, an airborne plane newly reports low fuel or becomes marked, the game is over, or
    /// the safety cap is reached.
    fn tick(&mut self, state: &mut GameState, last_status: &mut String) -> bool {
        let stop = state.fast_forward_tick(self.start_spawned);
        self.ticks += 1;
        let summary = match stop {
            Some(FastForwardStop::NewPlane(Some(letter))) => format!(
                "Fast-forwarded {} ticks: plane {} arrived",
                self.ticks, letter
            ),
            Some(FastForwardStop::NewPlane(None)) => {
                format!("Fast-forwarded {} ticks: new plane arrived", self.ticks)
            }
            Some(FastForwardStop::LowFuel(letter)) => format!(
                "Fast-forward stopped after {} ticks: plane {} is low on fuel",
                self.ticks, letter
            ),
            Some(FastForwardStop::Marked(letter)) => format!(
                "Fast-forward stopped after {} ticks: plane {} marked",
                self.ticks, letter
            ),
            Some(FastForwardStop::GameOver) => format!("Fast-forwarded {} ticks", self.ticks),
            Some(FastForwardStop::Limit) | None if self.ticks >= FAST_FORWARD_MAX_TICKS => {
                format!(
                    "Fast-forward stopped after {} ticks: no plane arrived",
                    self.ticks
                )
            }
            Some(FastForwardStop::Limit) | None => return false,
        };
        *last_status = self.with_beacon_note(summary, state);
        true
    }

    /// Stop early on user request (any keypress).
    fn cancel(self, state: &GameState, last_status: &mut String) {
        *last_status = self.with_beacon_note(
            format!("Fast-forward stopped after {} ticks", self.ticks),
            state,
        );
    }

    fn with_beacon_note(&self, summary: String, state: &GameState) -> String {
        if state.beacons_earned > self.start_beacons_earned && state.beacon_credits > 0 {
            format!(
                "{}; beacon credit earned ({} ready, * or Tab)",
                summary, state.beacon_credits
            )
        } else {
            summary
        }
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

/// Tick-delay increment/decrement step for `Up`/`Down` arrow keys: prop planes move every 2 ticks,
/// so stepping by 2 advances/rewinds their projected position by 1 cell per press.
fn delay_tick_step(state: &GameState, input: &CommandInput) -> i32 {
    if input
        .selected_plane()
        .and_then(|letter| state.find_plane(letter))
        .is_some_and(|plane| plane.kind == PlaneKind::Prop)
    {
        2
    } else {
        1
    }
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
    fast_forward: &mut Option<FastForward>,
    stdout: &mut W,
) -> io::Result<bool> {
    // Any keypress interrupts an active fast-forward and is otherwise consumed.
    if let Some(ff) = fast_forward.take() {
        ff.cancel(state, last_status);
        return Ok(false);
    }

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

    // Fast-forward until the next plane arrives (unless classic mode).
    if !state.classic_mode && input.is_empty() && key.code == KeyCode::Char('>') {
        input.error_message = None;
        input.help_hint = None;
        *fast_forward = Some(FastForward::start(state, last_status));
        return Ok(false);
    }

    match key.code {
        KeyCode::Esc => {
            input.clear();
        }
        KeyCode::Backspace => {
            input.backspace();
        }
        KeyCode::Char('.') if !key.modifiers.contains(KeyModifiers::ALT) => {
            input.error_message = None;
            input.help_hint = None;
            step_with_notifications(state, last_status);
            *last_tick = Instant::now();
        }
        KeyCode::Enter => match input.submit() {
            SubmitOutcome::FastForward => {
                step_with_notifications(state, last_status);
                *last_tick = Instant::now();
            }
            SubmitOutcome::Cleared => {}
            SubmitOutcome::Command { plane, command } => {
                let text = input.display_text();
                let track_auto_status = state.auto_ignore_enabled();
                let is_explicit_ignore = matches!(command, PlaneCommand::Ignore);
                let is_explicit_unmark = matches!(command, PlaneCommand::Unmark);
                let (prev_status, was_safe) = if track_auto_status {
                    state
                        .find_plane(plane)
                        .map(|p| (Some(p.status), state.is_plane_on_safe_course(p)))
                        .unwrap_or((None, false))
                } else {
                    (None, false)
                };
                match state.apply_command(plane, command) {
                    Ok(()) => {
                        let status_tag = if !track_auto_status {
                            None
                        } else if let Some(p) = state.find_plane(plane) {
                            if !is_explicit_ignore
                                && p.status == PlaneStatus::Ignored
                                && state.is_plane_on_safe_course(p)
                                && (prev_status != Some(PlaneStatus::Ignored) || !was_safe)
                            {
                                Some("auto-ignored")
                            } else if !is_explicit_unmark
                                && p.status == PlaneStatus::Unmarked
                                && prev_status != Some(PlaneStatus::Unmarked)
                            {
                                Some("auto-unmarked")
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        *last_status = match status_tag {
                            Some(tag) => format!("Sent ({}): {}", tag, text.trim_end()),
                            None => format!("Sent: {}", text),
                        };
                        input.clear();
                    }
                    Err(err) => {
                        input.set_error(err.message);
                    }
                }
            }
            SubmitOutcome::Incomplete(_) => {}
        },
        KeyCode::Up if !key.modifiers.contains(KeyModifiers::ALT) => {
            if !input.adjust_delay_offset(1) {
                let step = delay_tick_step(state, input);
                input.adjust_delay_ticks(step);
            }
        }
        KeyCode::Down if !key.modifiers.contains(KeyModifiers::ALT) => {
            if !input.adjust_delay_offset(-1) {
                let step = delay_tick_step(state, input);
                input.adjust_delay_ticks(-step);
            }
        }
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
    options: UiOptions,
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
        options,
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
    options: UiOptions,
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
    let preview = command_preview(state, input, cursor, confirm_quit, options);
    let mut grid = build_radar_cells(state, selected_plane, &preview);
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
                CellStyle::ExistingLine => {
                    queue!(out, SetForegroundColor(Color::Magenta))?;
                }
                CellStyle::PreviewLine => {
                    queue!(out, SetForegroundColor(Color::Red))?;
                }
                CellStyle::ExistingAltitude => {
                    queue!(
                        out,
                        SetAttribute(Attribute::Reverse),
                        SetAttribute(Attribute::Bold),
                        SetForegroundColor(Color::Magenta)
                    )?;
                }
                CellStyle::PreviewAltitude => {
                    queue!(
                        out,
                        SetAttribute(Attribute::Reverse),
                        SetAttribute(Attribute::Bold),
                        SetForegroundColor(Color::Red)
                    )?;
                }
                CellStyle::Touchdown => {
                    queue!(
                        out,
                        SetAttribute(Attribute::Reverse),
                        SetAttribute(Attribute::Bold),
                        SetForegroundColor(TOUCHDOWN_COLOR)
                    )?;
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
                CellStyle::ExistingTarget => {
                    queue!(
                        out,
                        SetForegroundColor(Color::Magenta),
                        SetAttribute(Attribute::Bold)
                    )?;
                }
                CellStyle::PreviewTarget => {
                    queue!(
                        out,
                        SetForegroundColor(Color::Red),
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
                CellStyle::PlaneLowFuelUnmarked => {
                    queue!(out, SetForegroundColor(Color::DarkRed))?;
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
            let mut buf = [0u8; 8];
            let l0 = cell.chars[0].encode_utf8(&mut buf).len();
            let l1 = cell.chars[1].encode_utf8(&mut buf[l0..]).len();
            let s = std::str::from_utf8(&buf[..l0 + l1]).unwrap_or("  ");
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
            if p.status == PlaneStatus::Marked {
                queue!(
                    out,
                    SetForegroundColor(Color::Red),
                    SetAttribute(Attribute::Bold)
                )?;
            } else {
                queue!(out, SetForegroundColor(Color::DarkRed))?;
            }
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
            } else if let Some(da) = p.delayed_altitude {
                format!("{} @ {}", da.action.short_label(), da.trigger)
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
                let tick_hint = if input.is_empty() {
                    "./Enter tick"
                } else {
                    ". tick"
                };
                let bar = format!(
                    "{} | Next: {}s | ? help | {}",
                    last_status, secs_left, tick_hint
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
    use crate::types::{DelayOffset, Direction, HeadingCommand, PlaneKind};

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
            delayed_altitude: None,
            altitude,
            target_altitude: altitude,
            fuel,
            origin,
            destination,
            on_ground,
        }
    }

    #[test]
    fn truncate_respects_max_chars() {
        assert_eq!(truncate("hello", 10), "hello");
        assert_eq!(truncate("hello", 5), "hello");
        assert_eq!(truncate("hello world", 5), "hello");
        assert_eq!(truncate("", 3), "");
    }

    fn press(
        code: KeyCode,
        state: &mut GameState,
        input: &mut CommandInput,
        cursor: &mut BeaconCursor,
        last_status: &mut String,
        fast_forward: &mut Option<FastForward>,
    ) -> bool {
        let mut confirm_quit = false;
        let mut last_tick = Instant::now();
        let mut buf: Vec<u8> = Vec::new();
        handle_key(
            KeyEvent::new(code, KeyModifiers::NONE),
            state,
            input,
            cursor,
            &mut confirm_quit,
            last_status,
            &mut last_tick,
            fast_forward,
            &mut buf,
        )
        .unwrap()
    }

    #[test]
    fn fast_forward_key_starts_and_any_key_cancels() {
        let map = load_builtin_map("default").unwrap().unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(7));
        let mut input = CommandInput::new();
        let mut cursor = BeaconCursor::new(&state.map);
        let mut status = String::new();
        let mut ff = None;

        assert!(!press(
            KeyCode::Char('>'),
            &mut state,
            &mut input,
            &mut cursor,
            &mut status,
            &mut ff
        ));
        assert!(ff.is_some());
        assert!(status.contains("Fast-forwarding"));
        assert!(input.is_empty());

        // Any key (even a plane letter) cancels and is consumed.
        assert!(!press(
            KeyCode::Char('a'),
            &mut state,
            &mut input,
            &mut cursor,
            &mut status,
            &mut ff
        ));
        assert!(ff.is_none());
        assert!(input.is_empty());
        assert_eq!(status, "Fast-forward stopped after 0 ticks");

        // Mid-command, `>` is not a fast-forward trigger.
        press(
            KeyCode::Char('a'),
            &mut state,
            &mut input,
            &mut cursor,
            &mut status,
            &mut ff,
        );
        press(
            KeyCode::Char('>'),
            &mut state,
            &mut input,
            &mut cursor,
            &mut status,
            &mut ff,
        );
        assert!(ff.is_none());
        input.clear();

        // Beacon-cursor mode swallows `>` without starting fast-forward.
        state.beacon_credits = 1;
        press(
            KeyCode::Char('*'),
            &mut state,
            &mut input,
            &mut cursor,
            &mut status,
            &mut ff,
        );
        assert!(cursor.active);
        press(
            KeyCode::Char('>'),
            &mut state,
            &mut input,
            &mut cursor,
            &mut status,
            &mut ff,
        );
        assert!(ff.is_none());
    }

    #[test]
    fn fast_forward_key_disabled_in_classic_mode() {
        let map = load_builtin_map("default").unwrap().unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(7)).with_classic_mode(true);
        let mut input = CommandInput::new().with_classic_mode(true);
        let mut cursor = BeaconCursor::new(&state.map);
        let mut status = String::from("init");
        let mut ff = None;
        press(
            KeyCode::Char('>'),
            &mut state,
            &mut input,
            &mut cursor,
            &mut status,
            &mut ff,
        );
        assert!(ff.is_none());
        assert_eq!(status, "init");
    }

    #[test]
    fn fast_forward_tick_stops_on_spawn_low_fuel_game_over_and_cap() {
        let map = load_builtin_map("default").unwrap().unwrap();

        // Stops on the exact spawn tick and names the new plane.
        let mut state = GameState::new_empty(map.clone(), Rng::from_seed(5));
        state.next_plane_tick = 3;
        let mut status = String::new();
        let mut ff = FastForward::start(&state, &mut status);
        assert!(!ff.tick(&mut state, &mut status));
        assert!(!ff.tick(&mut state, &mut status));
        assert!(ff.tick(&mut state, &mut status));
        assert_eq!(state.clock, 3);
        let letter = state.last_spawned.unwrap();
        assert_eq!(
            status,
            format!("Fast-forwarded 3 ticks: plane {} arrived", letter)
        );

        // Stops when an airborne plane newly reports low fuel (takes priority over spawn).
        let mut state = GameState::new_empty(map.clone(), Rng::from_seed(5));
        state.next_plane_tick = 2;
        state.airborne.push(make_plane(
            2,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(10, 7),
            7,
            crate::engine::LOW_FUEL_THRESHOLD + 2,
            Destination::Exit(0),
            Destination::Exit(2),
            false,
        ));
        let mut ff = FastForward::start(&state, &mut status);
        assert!(!ff.tick(&mut state, &mut status));
        assert!(ff.tick(&mut state, &mut status));
        assert_eq!(
            status,
            "Fast-forward stopped after 2 ticks: plane c is low on fuel"
        );

        // Stops when an unmarked plane becomes marked (e.g. delayed beacon command triggers).
        let mut state = GameState::new_empty(map.clone(), Rng::from_seed(5));
        state.next_plane_tick = 10;
        let mut d = make_plane(
            3,
            PlaneKind::Jet,
            PlaneStatus::Unmarked,
            Coord::new(11, 7),
            7,
            40,
            Destination::Exit(6),
            Destination::Exit(4),
            false,
        );
        d.delayed = Some(DelayedCommand {
            trigger: DelayTrigger::at(DelayLocation::Beacon(0)), // (12, 7) on default map
            action: HeadingCommand::TurnTo(Direction::SOUTH),
        });
        state.airborne.push(d);
        let mut ff = FastForward::start(&state, &mut status);
        assert!(!ff.tick(&mut state, &mut status));
        assert!(ff.tick(&mut state, &mut status));
        assert_eq!(status, "Fast-forward stopped after 2 ticks: plane d marked");

        // Stops on game over (head-on collision).
        let mut state = GameState::new_empty(map.clone(), Rng::from_seed(5));
        let mut a = make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(10, 7),
            7,
            40,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        );
        a.dir = Direction::EAST;
        let mut b = make_plane(
            1,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(13, 7),
            7,
            40,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        );
        b.dir = Direction::WEST;
        state.airborne.push(a);
        state.airborne.push(b);
        let mut ff = FastForward::start(&state, &mut status);
        assert!(ff.tick(&mut state, &mut status));
        assert!(state.is_over());
        assert_eq!(status, "Fast-forwarded 1 ticks");

        // Safety cap when nothing can ever spawn.
        let mut state = GameState::new_empty(map, Rng::from_seed(5));
        let mut ff = FastForward::start(&state, &mut status);
        ff.ticks = FAST_FORWARD_MAX_TICKS - 1;
        assert!(ff.tick(&mut state, &mut status));
        assert!(status.contains("no plane arrived"));

        // Beacon credits earned during a fast-forward are mentioned in the summary.
        state.beacons_earned += 1;
        state.beacon_credits = 1;
        ff.cancel(&state, &mut status);
        assert!(status.contains("beacon credit earned (1 ready"));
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
                &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
                &mut None,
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
            &mut None,
            &mut buf,
        )
        .unwrap();
        assert!(last_status.contains("Sent:"));
        assert!(input.is_empty());
        assert_eq!(state.find_plane('a').unwrap().target_altitude, 9);
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);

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
                &mut None,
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
            &mut None,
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
            &mut None,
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
                &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
                &mut None,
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
                &mut None,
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
            &mut None,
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
            &mut None,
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
                &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            &mut None,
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
            UiOptions::default(),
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
            UiOptions::default(),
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
            UiOptions::default(),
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
            UiOptions::default(),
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
            UiOptions::default(),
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
            UiOptions::default(),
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
            UiOptions::default(),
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
            UiOptions::default(),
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
            UiOptions::default(),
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
            UiOptions::default(),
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
                &mut None,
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
            UiOptions::default(),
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
            UiOptions::default(),
        )
        .unwrap();
        let help_out = String::from_utf8(help_buf).unwrap();
        assert!(help_out.contains("a-z (plane)"));
        assert!(!help_out.contains("*/Tab"));
    }

    fn styled_radar_token(style: CellStyle, token: &str) -> String {
        let mut buf = Vec::new();
        match style {
            CellStyle::ExistingLine => {
                queue!(buf, SetForegroundColor(Color::Magenta)).unwrap();
            }
            CellStyle::PreviewLine => {
                queue!(buf, SetForegroundColor(Color::Red)).unwrap();
            }
            CellStyle::ExistingAltitude => {
                queue!(
                    buf,
                    SetAttribute(Attribute::Reverse),
                    SetAttribute(Attribute::Bold),
                    SetForegroundColor(Color::Magenta)
                )
                .unwrap();
            }
            CellStyle::PreviewAltitude => {
                queue!(
                    buf,
                    SetAttribute(Attribute::Reverse),
                    SetAttribute(Attribute::Bold),
                    SetForegroundColor(Color::Red)
                )
                .unwrap();
            }
            CellStyle::Touchdown => {
                queue!(
                    buf,
                    SetAttribute(Attribute::Reverse),
                    SetAttribute(Attribute::Bold),
                    SetForegroundColor(TOUCHDOWN_COLOR)
                )
                .unwrap();
            }
            CellStyle::ExistingTarget => {
                queue!(
                    buf,
                    SetForegroundColor(Color::Magenta),
                    SetAttribute(Attribute::Bold)
                )
                .unwrap();
            }
            CellStyle::PreviewTarget => {
                queue!(
                    buf,
                    SetForegroundColor(Color::Red),
                    SetAttribute(Attribute::Bold)
                )
                .unwrap();
            }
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
            CellStyle::PlaneLowFuelUnmarked => {
                queue!(buf, SetForegroundColor(Color::DarkRed)).unwrap();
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

        let empty_preview = CommandPreview::default();

        // No selection: marked 'B' draws above unmarked 'a', and 'c' has low-fuel style.
        let grid_none = build_radar_cells(&state, None, &empty_preview);
        assert_eq!(grid_none[4][4].chars, ['B', '7']);
        assert_eq!(grid_none[4][4].style, CellStyle::PlaneMarked);
        assert_eq!(grid_none[5][8].chars, ['c', '6']);
        assert_eq!(grid_none[5][8].style, CellStyle::PlaneLowFuel);

        // Selecting 'a' elevates 'a' above 'B' with PlaneSelected style.
        let grid_a = build_radar_cells(&state, Some('a'), &empty_preview);
        assert_eq!(grid_a[4][4].chars, ['a', '5']);
        assert_eq!(grid_a[4][4].style, CellStyle::PlaneSelected);
        assert_eq!(grid_a[5][8].style, CellStyle::PlaneLowFuel);

        // Selecting 'b' matches uppercase prop 'B' case-insensitively.
        let grid_b = build_radar_cells(&state, Some('b'), &empty_preview);
        assert_eq!(grid_b[4][4].chars, ['B', '7']);
        assert_eq!(grid_b[4][4].style, CellStyle::PlaneSelected);

        // Selecting low-fuel plane 'c' overrides PlaneLowFuel on the radar.
        let grid_c = build_radar_cells(&state, Some('c'), &empty_preview);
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
                UiOptions::default(),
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

    #[test]
    fn low_fuel_ignored_and_unmarked_planes_use_muted_dark_red_style() {
        let map_src = "\
            update = 5; newplane = 5; width = 12; height = 10;\n\
            exit: (0 4 d) (11 4 a) (5 0 x) (5 9 w);\n\
            beacon: (6 4);\n\
            airport: (3 6 w);\n";
        let map = parse_map("low_fuel_muted", map_src).unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(1));

        // Low-fuel Marked plane 'a' at (3, 4).
        let plane_marked = make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(3, 4),
            7,
            5,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        );
        // Low-fuel Ignored plane 'b' at (7, 4).
        let plane_ignored = make_plane(
            1,
            PlaneKind::Jet,
            PlaneStatus::Ignored,
            Coord::new(7, 4),
            6,
            5,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        );
        // Low-fuel Unmarked plane 'C' at (9, 5).
        let plane_unmarked = make_plane(
            2,
            PlaneKind::Prop,
            PlaneStatus::Unmarked,
            Coord::new(9, 5),
            5,
            5,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        );

        let line_marked = plane_marked.info_line();
        let line_ignored = plane_ignored.info_line();
        let line_unmarked = plane_unmarked.info_line();
        assert!(line_marked.contains('*'));
        assert!(line_ignored.contains('*'));
        assert!(line_unmarked.contains('*'));

        state.airborne.push(plane_marked);
        state.airborne.push(plane_ignored);
        state.airborne.push(plane_unmarked);

        // 1. Radar CellStyle classification.
        let empty_preview = CommandPreview::default();
        let grid = build_radar_cells(&state, None, &empty_preview);
        assert_eq!(grid[4][3].style, CellStyle::PlaneLowFuel);
        assert_eq!(grid[4][7].style, CellStyle::PlaneLowFuelUnmarked);
        assert_eq!(grid[5][9].style, CellStyle::PlaneLowFuelUnmarked);

        // 2. Selecting an ignored low-fuel plane still elevates it to PlaneSelected.
        let grid_sel = build_radar_cells(&state, Some('b'), &empty_preview);
        assert_eq!(grid_sel[4][7].style, CellStyle::PlaneSelected);
        assert_eq!(grid_sel[5][9].style, CellStyle::PlaneLowFuelUnmarked);

        // 3. ANSI rendering on radar and info pane (default and classic mode).
        let cursor = BeaconCursor::new(&state.map);
        let tick_interval = Duration::from_secs(5);
        let last_tick = Instant::now();
        let render = |st: &GameState, inp: &CommandInput| -> String {
            let mut buf = Vec::new();
            draw_screen_with_size(
                &mut buf,
                80,
                24,
                st,
                inp,
                cursor,
                false,
                "Ready",
                tick_interval,
                last_tick,
                UiOptions::default(),
            )
            .unwrap();
            String::from_utf8(buf).unwrap()
        };

        let mut input = CommandInput::new();
        let out = render(&state, &input);
        assert!(out.contains(&styled_radar_token(CellStyle::PlaneLowFuel, "a7")));
        assert!(out.contains(&styled_radar_token(CellStyle::PlaneLowFuelUnmarked, "b6")));
        assert!(out.contains(&styled_radar_token(CellStyle::PlaneLowFuelUnmarked, "C5")));
        assert!(!out.contains(&styled_radar_token(CellStyle::PlaneLowFuel, "b6")));
        assert!(!out.contains(&styled_radar_token(CellStyle::PlaneLowFuel, "C5")));
        assert!(out.contains(&styled_info_line(Color::Red, true, &line_marked)));
        assert!(out.contains(&styled_info_line(Color::DarkRed, false, &line_ignored)));
        assert!(out.contains(&styled_info_line(Color::DarkRed, false, &line_unmarked)));
        assert!(!out.contains(&styled_info_line(Color::Red, true, &line_ignored)));
        assert!(!out.contains(&styled_info_line(Color::Red, true, &line_unmarked)));

        // 4. Typing 'b' highlights the ignored low-fuel plane in yellow on radar and info pane.
        input.push_char('b');
        let out_sel = render(&state, &input);
        assert!(out_sel.contains(&styled_radar_token(CellStyle::PlaneSelected, "b6")));
        assert!(out_sel.contains(&styled_info_line(Color::Yellow, true, &line_ignored)));

        // 5. Classic mode preserves muted low-fuel styling for ignored/unmarked planes.
        state.classic_mode = true;
        let out_classic = render(&state, &input);
        assert!(out_classic.contains(&styled_radar_token(CellStyle::PlaneLowFuelUnmarked, "b6")));
        assert!(out_classic.contains(&styled_info_line(Color::DarkRed, false, &line_ignored)));
    }

    #[test]
    fn command_preview_highlights_existing_flight_plans_and_delays_in_magenta() {
        use crate::types::DelayedCommand;

        let map_src = "\
            update = 5; newplane = 5; width = 12; height = 10;\n\
            exit: (0 4 d) (11 4 a) (5 0 x) (5 9 w);\n\
            beacon: (6 4) (8 2);\n\
            airport: (3 6 w);\n";
        let map = parse_map("preview_existing", map_src).unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(1));

        // Plane 'a' at (3, 4) heading EAST toward beacon *0 (6, 4), destination Exit 1 (11, 4).
        let plane_a = make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(3, 4),
            7,
            30,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        );
        // Plane 'b' at (2, 4) heading EAST with delayed turn NE at beacon *0 (6, 4), destination Exit 2 (5, 0).
        let mut plane_b = make_plane(
            1,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(2, 4),
            5,
            30,
            Destination::Exit(0),
            Destination::Exit(2),
            false,
        );
        plane_b.delayed = Some(DelayedCommand {
            trigger: DelayTrigger::at(DelayLocation::Beacon(0)),
            action: HeadingCommand::TurnTo(Direction::NORTH_EAST),
        });
        // Plane 'c' at (4, 7) currently circling, destination Airport 0 (3, 6).
        let mut plane_c = make_plane(
            2,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(4, 7),
            6,
            30,
            Destination::Exit(0),
            Destination::Airport(0),
            false,
        );
        plane_c.heading_cmd = HeadingCommand::Circle(CircleDir::Right);
        // Plane 'd' on ground at Airport 0 (3, 6) facing NORTH, destination Exit 3 (5, 9).
        let mut plane_d = make_plane(
            3,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(3, 6),
            0,
            30,
            Destination::Airport(0),
            Destination::Exit(3),
            true,
        );
        plane_d.dir = Direction::NORTH;
        // Plane 'e' at (2, 4) heading EAST with delayed Circle at beacon *0 (6, 4).
        let mut plane_e = make_plane(
            4,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(2, 4),
            9,
            30,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        );
        plane_e.delayed = Some(DelayedCommand {
            trigger: DelayTrigger::at(DelayLocation::Beacon(0)),
            action: HeadingCommand::Circle(CircleDir::Left),
        });
        // Plane 'f' at (1, 6) heading EAST with delayed turn SOUTH at Airport 0 (3, 6).
        let mut plane_f = make_plane(
            5,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(1, 6),
            5,
            30,
            Destination::Exit(0),
            Destination::Exit(3),
            false,
        );
        plane_f.delayed = Some(DelayedCommand {
            trigger: DelayTrigger::at(DelayLocation::Airport(0)),
            action: HeadingCommand::TurnTo(Direction::SOUTH),
        });

        state.airborne.push(plane_a);
        state.airborne.push(plane_b);
        state.airborne.push(plane_c);
        state.airborne.push(plane_e);
        state.airborne.push(plane_f);
        state.ground.push(plane_d);

        let cursor = BeaconCursor::new(&state.map);
        let opts_on = UiOptions {
            highlight_commands: true,
        };
        let opts_off = UiOptions::default();

        // 1. Off by default: typing 'a' produces no preview rays or targets.
        let mut input = CommandInput::new();
        input.push_char('a');
        assert_eq!(
            command_preview(&state, &input, cursor, false, opts_off),
            CommandPreview::default()
        );

        // 2. Typing 'a' with -H highlights Exit 1 in Magenta and draws EAST ray behind beacon *0 and planes.
        let prev_a = command_preview(&state, &input, cursor, false, opts_on);
        let grid_a = build_radar_cells(&state, Some('a'), &prev_a);
        assert_eq!(grid_a[4][11].style, CellStyle::ExistingTarget); // Exit 1
        assert_eq!(grid_a[4][0].style, CellStyle::Exit); // Exit 0 untouched
        assert_eq!(grid_a[4][4].chars, ['-', '-']);
        assert_eq!(grid_a[4][4].style, CellStyle::ExistingLine);
        assert_eq!(grid_a[4][5].style, CellStyle::ExistingLine);
        assert_eq!(grid_a[4][6].chars, ['*', '0']); // Beacon stays on top of ray
        assert_eq!(grid_a[4][6].style, CellStyle::Beacon);
        assert_eq!(grid_a[4][7].style, CellStyle::ExistingLine);
        assert_eq!(grid_a[4][10].style, CellStyle::ExistingLine);
        // Plane 'a' itself stays highlighted in PlaneSelected.
        assert_eq!(grid_a[4][3].style, CellStyle::PlaneSelected);

        // Non-heading commands ('aa9') preserve existing Magenta highlights and mark climb completion at (5,4) =9.
        input.push_char('a');
        input.push_char('9');
        let prev_aa9 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_aa9.existing_rays, prev_a.existing_rays);
        assert_eq!(prev_aa9.existing_targets, prev_a.existing_targets);
        assert_eq!(
            prev_aa9.active_altitude_end,
            Some(AltitudeLevelOff {
                pos: Coord::new(5, 4),
                altitude: 9,
            })
        );

        // 3. Typing 'b' (existing delayed turn NE @ b0) highlights Exit 2 and *0 in Magenta,
        //    stops approach leg at *0, and extends NE ray from *0 to border (behind *1 at (8,2)).
        input.clear();
        input.push_char('b');
        let prev_b = command_preview(&state, &input, cursor, false, opts_on);
        let grid_b = build_radar_cells(&state, Some('b'), &prev_b);
        assert_eq!(grid_b[0][5].style, CellStyle::ExistingTarget); // Exit 2
        assert_eq!(grid_b[4][6].style, CellStyle::ExistingTarget); // Delayed beacon *0

        // Approach leg: (3,4) has plane 'a' on top; (4,4) and (5,4) are Magenta '--'; (7,4) is NOT lit!
        assert_eq!(grid_b[4][3].chars, ['a', '7']);
        assert_eq!(grid_b[4][4].style, CellStyle::ExistingLine);
        assert_eq!(grid_b[4][5].style, CellStyle::ExistingLine);
        assert_eq!(grid_b[4][7].style, CellStyle::EmptyDot);
        // Post-beacon NE ray from (6,4): (7,3) -> '/', (8,2) has beacon *1 on top, (9,1) -> '/'.
        assert_eq!(grid_b[3][7].chars, ['/', ' ']);
        assert_eq!(grid_b[3][7].style, CellStyle::ExistingLine);
        assert_eq!(grid_b[2][8].chars, ['*', '1']);
        assert_eq!(grid_b[2][8].style, CellStyle::Beacon);
        assert_eq!(grid_b[1][9].chars, ['/', ' ']);
        assert_eq!(grid_b[1][9].style, CellStyle::ExistingLine);

        // 4. Typing 'e' (existing delayed circle left @ b0) shows approach leg to *0,
        //    *0 in Magenta, and CCW holding orbit around *0: (6,3), (5,3), (5,4) in Magenta.
        input.clear();
        input.push_char('e');
        let prev_e = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_e.existing_rays.len(), 1);
        assert_eq!(prev_e.existing_rays[0].stop_at, Some(Coord::new(6, 4)));
        assert_eq!(
            prev_e.existing_circles,
            vec![PreviewCircle {
                origin: Coord::new(6, 4),
                entry_dir: Direction::EAST,
                circle_dir: CircleDir::Left,
                pre_steps: 0,
                draw_origin: false,
                max_steps: None,
                touchdown_steps: None,
            }]
        );
        assert!(prev_e.existing_targets.contains(&NavTarget::Beacon(0)));
        let grid_e = build_radar_cells(&state, Some('e'), &prev_e);
        assert_eq!(grid_e[4][4].chars, ['-', '-']);
        assert_eq!(grid_e[4][4].style, CellStyle::ExistingLine);
        assert_eq!(grid_e[4][5].chars, ['o', ' ']);
        assert_eq!(grid_e[4][5].style, CellStyle::ExistingLine);
        assert_eq!(grid_e[3][6].chars, ['o', ' ']);
        assert_eq!(grid_e[3][6].style, CellStyle::ExistingLine);
        assert_eq!(grid_e[3][5].chars, ['o', ' ']);
        assert_eq!(grid_e[3][5].style, CellStyle::ExistingLine);
        assert_eq!(grid_e[4][6].chars, ['*', '0']);
        assert_eq!(grid_e[4][6].style, CellStyle::ExistingTarget);

        // 5. Typing 'c' (currently circling right at (4,7) heading EAST, no delay)
        //    highlights Airport 0 and the CW orbit (4,8), (3,8), (3,7) in Magenta.
        input.clear();
        input.push_char('c');
        let prev_c = command_preview(&state, &input, cursor, false, opts_on);
        assert!(prev_c.existing_rays.is_empty());
        assert_eq!(
            prev_c.existing_circles,
            vec![PreviewCircle {
                origin: Coord::new(4, 7),
                entry_dir: Direction::EAST,
                circle_dir: CircleDir::Right,
                pre_steps: 0,
                draw_origin: false,
                max_steps: None,
                touchdown_steps: None,
            }]
        );
        let grid_c = build_radar_cells(&state, Some('c'), &prev_c);
        assert_eq!(grid_c[6][3].style, CellStyle::ExistingTarget);
        assert_eq!(grid_c[8][4].chars, ['o', ' ']);
        assert_eq!(grid_c[8][4].style, CellStyle::ExistingLine);
        assert_eq!(grid_c[8][3].chars, ['o', ' ']);
        assert_eq!(grid_c[8][3].style, CellStyle::ExistingLine);
        assert_eq!(grid_c[7][3].chars, ['o', ' ']);
        assert_eq!(grid_c[7][3].style, CellStyle::ExistingLine);
        assert_eq!(grid_c[7][4].style, CellStyle::PlaneSelected);

        // 6. Typing ground plane 'd' highlights Exit 3 and NORTH takeoff ray in Magenta;
        //    even typing a turn command on a ground plane stays in Magenta existing-only mode.
        input.clear();
        input.push_char('d');
        let prev_d = command_preview(&state, &input, cursor, false, opts_on);
        let grid_d = build_radar_cells(&state, Some('d'), &prev_d);
        assert_eq!(grid_d[9][5].style, CellStyle::ExistingTarget); // Exit 3
        assert_eq!(grid_d[5][3].chars, ['|', ' ']);
        assert_eq!(grid_d[5][3].style, CellStyle::ExistingLine);
        assert_eq!(grid_d[1][3].style, CellStyle::ExistingLine);
        input.push_char('t');
        input.push_char('d');
        assert!(command_preview(&state, &input, cursor, false, opts_on)
            .active_ray
            .is_none());
        // 7. Typing 'f' (existing delayed turn SOUTH @ a0) highlights Exit 3 and Airport 0 in Magenta,
        //    stops approach leg at Airport 0 (3,6), and extends SOUTH ray from Airport 0.
        input.clear();
        input.push_char('f');
        let prev_f = command_preview(&state, &input, cursor, false, opts_on);
        let grid_f = build_radar_cells(&state, Some('f'), &prev_f);
        assert_eq!(grid_f[9][5].style, CellStyle::ExistingTarget); // Exit 3
        assert_eq!(grid_f[6][3].style, CellStyle::ExistingTarget); // Delayed Airport 0
        assert_eq!(grid_f[6][2].chars, ['-', '-']);
        assert_eq!(grid_f[6][2].style, CellStyle::ExistingLine);
        assert_eq!(grid_f[6][4].style, CellStyle::EmptyDot); // Approach stops at Airport 0
        assert_eq!(grid_f[7][3].chars, ['|', ' ']);
        assert_eq!(grid_f[7][3].style, CellStyle::ExistingLine);
        assert_eq!(grid_f[8][3].style, CellStyle::ExistingLine);
    }

    #[test]
    fn command_preview_highlights_active_turns_targets_delays_and_ansi_output() {
        let map_src = "\
            update = 5; newplane = 5; width = 12; height = 10;\n\
            exit: (0 4 d) (11 4 a) (5 0 x) (5 9 w);\n\
            beacon: (6 4) (8 2);\n\
            airport: (3 6 w);\n";
        let map = parse_map("preview_active", map_src).unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(1));

        // Plane 'a' at (3, 4) heading EAST, planned heading SOUTH_EAST, destination Exit 1 (11, 4).
        let mut plane_a = make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(3, 4),
            7,
            30,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        );
        plane_a.heading_cmd = HeadingCommand::TurnTo(Direction::SOUTH_EAST);
        state.airborne.push(plane_a);

        // Plane 'b' at (3, 3) heading SOUTH toward Airport 0 (3, 6), destination Exit 1 (11, 4).
        let mut plane_b = make_plane(
            1,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(3, 3),
            5,
            30,
            Destination::Exit(2),
            Destination::Exit(1),
            false,
        );
        plane_b.dir = Direction::SOUTH;
        state.airborne.push(plane_b);

        let cursor = BeaconCursor::new(&state.map);
        let opts_on = UiOptions {
            highlight_commands: true,
        };

        // 1. Direct turn 'atx' (SOUTH): bright Red '|' ray from (3,4) down to (3,8); Airport 0 at (3,6) stays on top;
        //    assigned destination Exit 1 stays Magenta.
        let mut input = CommandInput::new();
        for ch in ['a', 't', 'x'] {
            input.push_char(ch);
        }
        let prev = command_preview(&state, &input, cursor, false, opts_on);
        let grid = build_radar_cells(&state, Some('a'), &prev);
        assert_eq!(grid[5][3].chars, ['|', ' ']);
        assert_eq!(grid[5][3].style, CellStyle::PreviewLine);
        assert_eq!(grid[6][3].chars, ['^', '0']); // Airport stays visible on top
        assert_eq!(grid[6][3].style, CellStyle::Airport);
        assert_eq!(grid[7][3].style, CellStyle::PreviewLine);
        assert_eq!(grid[8][3].style, CellStyle::PreviewLine);
        assert_eq!(grid[4][11].style, CellStyle::ExistingTarget); // Destination Exit 1 stays Magenta

        // Backspace back to 'at' restores existing Magenta planned-heading (SE) ray.
        input.backspace();
        let prev_back = command_preview(&state, &input, cursor, false, opts_on);
        assert!(prev_back.active_ray.is_none());
        assert_eq!(prev_back.existing_rays.len(), 1);
        assert_eq!(prev_back.existing_rays[0].dir, Direction::SOUTH_EAST);

        // 2. Relative turn 'atl' turns 45 deg CCW from planned_heading (SE -> EAST); 'd' refines to 90 deg CCW (NE).
        input.push_char('l');
        let prev_rel1 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_rel1.active_ray.unwrap().dir, Direction::EAST);
        input.push_char('d');
        let prev_rel2 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_rel2.active_ray.unwrap().dir, Direction::NORTH_EAST);

        // 3. Turn towards Exit 1 ('atte1'): upgrades destination Exit 1 from Magenta to bright Red PreviewTarget.
        input.clear();
        for ch in ['a', 't', 't', 'e', '1'] {
            input.push_char(ch);
        }
        let prev_exit = command_preview(&state, &input, cursor, false, opts_on);
        let grid_exit = build_radar_cells(&state, Some('a'), &prev_exit);
        assert_eq!(grid_exit[4][11].style, CellStyle::PreviewTarget);
        assert_eq!(grid_exit[4][4].style, CellStyle::PreviewLine);

        // 4. Turn towards Airport 0 ('atta0') and Beacon 1 ('ttb1').
        input.clear();
        for ch in ['a', 't', 't', 'a', '0'] {
            input.push_char(ch);
        }
        let prev_ap = command_preview(&state, &input, cursor, false, opts_on);
        let grid_ap = build_radar_cells(&state, Some('a'), &prev_ap);
        assert_eq!(grid_ap[6][3].style, CellStyle::PreviewTarget);
        assert_eq!(prev_ap.active_ray.unwrap().dir, Direction::SOUTH);

        input.clear();
        for ch in ['a', 't', 't', 'b', '1'] {
            input.push_char(ch);
        }
        let prev_bcn = command_preview(&state, &input, cursor, false, opts_on);
        let grid_bcn = build_radar_cells(&state, Some('a'), &prev_bcn);
        assert_eq!(grid_bcn[2][8].style, CellStyle::PreviewTarget);

        // 5. Delayed turn towards Exit 2 at Beacon *0 ('atte2@b0'):
        //    approach leg (3,4)->(6,4) is Magenta, Beacon *0 and Exit 2 are bright Red, ray from *0 is bright Red.
        input.clear();
        for ch in ['a', 't', 't', 'e', '2', '@', 'b', '0'] {
            input.push_char(ch);
        }
        let prev_del = command_preview(&state, &input, cursor, false, opts_on);
        let grid_del = build_radar_cells(&state, Some('a'), &prev_del);
        assert_eq!(grid_del[4][4].style, CellStyle::ExistingLine);
        assert_eq!(grid_del[4][5].style, CellStyle::ExistingLine);
        assert_eq!(grid_del[4][6].style, CellStyle::PreviewTarget); // *0
        assert_eq!(grid_del[0][5].style, CellStyle::PreviewTarget); // Exit 2
        assert_eq!(grid_del[4][11].style, CellStyle::ExistingTarget); // Destination Exit 1
        assert_eq!(prev_del.active_ray.unwrap().origin, Coord::new(6, 4));
        assert_eq!(prev_del.active_ray.unwrap().dir, Direction::NORTH);
        assert_eq!(grid_del[3][6].chars, ['|', ' ']);
        assert_eq!(grid_del[3][6].style, CellStyle::PreviewLine);

        // 5b. Delayed turn at Airport 0 ('btd@a0'):
        //     approach leg (3,3)->(3,6) is Magenta, Airport 0 is bright Red, EAST ray from (3,6) is bright Red.
        input.clear();
        for ch in ['b', 't', 'd', '@', 'a', '0'] {
            input.push_char(ch);
        }
        let prev_ap_del = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_ap_del.active_delay_target, Some(NavTarget::Airport(0)));
        let grid_ap_del = build_radar_cells(&state, Some('b'), &prev_ap_del);
        assert_eq!(grid_ap_del[5][3].chars, ['|', ' ']);
        assert_eq!(grid_ap_del[5][3].style, CellStyle::ExistingLine);
        assert_eq!(grid_ap_del[6][3].chars, ['^', '0']);
        assert_eq!(grid_ap_del[6][3].style, CellStyle::PreviewTarget); // Airport 0
        assert_eq!(grid_ap_del[7][3].style, CellStyle::EmptyDot); // Approach stops at Airport 0
        assert_eq!(grid_ap_del[6][4].chars, ['-', '-']);
        assert_eq!(grid_ap_del[6][4].style, CellStyle::PreviewLine);

        // 5c. Delayed circle left at Airport 0 ('bcl@a0', plane 'b' heading SOUTH into NORTH-facing Airport 0):
        //     enters CCW runway-aligned holding pattern on the left (west) side: (3,6) -> (2,6) -> (2,7) -> (3,7) -> (3,6) heading NORTH.
        input.clear();
        for ch in ['b', 'c', 'l', '@', 'a', '0'] {
            input.push_char(ch);
        }
        let prev_ap_circ = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(
            prev_ap_circ.active_delay_target,
            Some(NavTarget::Airport(0))
        );
        assert_eq!(
            prev_ap_circ.active_circle,
            Some(PreviewCircle {
                origin: Coord::new(3, 6),
                entry_dir: Direction::WEST,
                circle_dir: CircleDir::Left,
                pre_steps: 1,
                draw_origin: false,
                max_steps: None,
                touchdown_steps: None,
            })
        );
        let grid_ap_circ = build_radar_cells(&state, Some('b'), &prev_ap_circ);
        assert_eq!(grid_ap_circ[6][3].style, CellStyle::PreviewTarget);
        assert_eq!(grid_ap_circ[6][2].chars, ['o', ' ']);
        assert_eq!(grid_ap_circ[6][2].style, CellStyle::PreviewLine);
        assert_eq!(grid_ap_circ[7][2].chars, ['o', ' ']);
        assert_eq!(grid_ap_circ[7][2].style, CellStyle::PreviewLine);
        assert_eq!(grid_ap_circ[7][3].chars, ['o', ' ']);
        assert_eq!(grid_ap_circ[7][3].style, CellStyle::PreviewLine);
        assert_eq!(grid_ap_circ[6][4].style, CellStyle::EmptyDot);

        // 6. Delayed circle ('ac@b0'): approach leg Magenta, beacon *0 bright Red,
        //    no active ray, and bright Red CW orbit around *0: (6,5), (5,5), (5,4).
        input.clear();
        for ch in ['a', 'c', '@', 'b', '0'] {
            input.push_char(ch);
        }
        let prev_circ = command_preview(&state, &input, cursor, false, opts_on);
        assert!(prev_circ.active_ray.is_none());
        assert_eq!(prev_circ.active_delay_target, Some(NavTarget::Beacon(0)));
        assert_eq!(prev_circ.existing_rays.len(), 1);
        assert_eq!(
            prev_circ.active_circle,
            Some(PreviewCircle {
                origin: Coord::new(6, 4),
                entry_dir: Direction::EAST,
                circle_dir: CircleDir::Right,
                pre_steps: 0,
                draw_origin: false,
                max_steps: None,
                touchdown_steps: None,
            })
        );
        let grid_circ = build_radar_cells(&state, Some('a'), &prev_circ);
        assert_eq!(grid_circ[4][4].chars, ['-', '-']);
        assert_eq!(grid_circ[4][4].style, CellStyle::ExistingLine);
        assert_eq!(grid_circ[4][5].chars, ['o', ' ']);
        assert_eq!(grid_circ[4][5].style, CellStyle::PreviewLine);
        assert_eq!(grid_circ[5][6].chars, ['o', ' ']);
        assert_eq!(grid_circ[5][6].style, CellStyle::PreviewLine);
        assert_eq!(grid_circ[5][5].chars, ['o', ' ']);
        assert_eq!(grid_circ[5][5].style, CellStyle::PreviewLine);
        assert_eq!(grid_circ[4][6].style, CellStyle::PreviewTarget);

        // 7. Nonexistent target ('atte9') and nonexistent delayed beacon/airport degrade cleanly.
        input.clear();
        for ch in ['a', 't', 't', 'e', '9'] {
            input.push_char(ch);
        }
        let prev_bad_exit = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_bad_exit.active_target, None);
        assert_eq!(prev_bad_exit.active_ray, None);

        input.clear();
        for ch in ['a', 't', 't', 'e', '2', '@', 'b', '9'] {
            input.push_char(ch);
        }
        let prev_bad_bcn = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_bad_bcn.active_target, Some(NavTarget::Exit(2)));
        assert_eq!(prev_bad_bcn.active_delay_target, None);
        assert_eq!(prev_bad_bcn.active_ray, None);

        input.clear();
        for ch in ['b', 't', 'd', '@', 'a', '9'] {
            input.push_char(ch);
        }
        let prev_bad_ap = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_bad_ap.active_delay_target, None);
        assert_eq!(prev_bad_ap.active_ray, None);

        // 8. ANSI rendering check: verifies Magenta & Red escape sequences, suppression, and -c + -H compatibility.
        input.clear();
        for ch in ['a', 't', 't', 'e', '2', '@', 'b', '0'] {
            input.push_char(ch);
        }
        let tick_interval = Duration::from_secs(5);
        let last_tick = Instant::now();
        let render = |st: &GameState,
                      inp: &CommandInput,
                      cur: BeaconCursor,
                      confirm_quit: bool,
                      opts: UiOptions|
         -> String {
            let mut buf = Vec::new();
            draw_screen_with_size(
                &mut buf,
                80,
                24,
                st,
                inp,
                cur,
                confirm_quit,
                "Ready",
                tick_interval,
                last_tick,
                opts,
            )
            .unwrap();
            String::from_utf8(buf).unwrap()
        };

        // Default (off): no Magenta or Red preview tokens.
        let out_off = render(&state, &input, cursor, false, UiOptions::default());
        assert!(!out_off.contains(&styled_radar_token(CellStyle::PreviewTarget, "2-")));
        assert!(!out_off.contains(&styled_radar_token(CellStyle::PreviewLine, "| ")));
        assert!(!out_off.contains(&styled_radar_token(CellStyle::ExistingLine, "--")));

        // Enabled (-H): renders Magenta approach '--', Magenta dest '1 ', bright Red '*0', '2-', and '| '.
        let out_on = render(&state, &input, cursor, false, opts_on);
        assert!(out_on.contains(&styled_radar_token(CellStyle::ExistingLine, "--")));
        assert!(out_on.contains(&styled_radar_token(CellStyle::ExistingTarget, "1 ")));
        assert!(out_on.contains(&styled_radar_token(CellStyle::PreviewTarget, "*0")));
        assert!(out_on.contains(&styled_radar_token(CellStyle::PreviewTarget, "2-")));
        assert!(out_on.contains(&styled_radar_token(CellStyle::PreviewLine, "| ")));

        // Classic mode + -H: disables yellow plane highlight but honors explicit -H preview.
        state.classic_mode = true;
        let out_classic_h = render(&state, &input, cursor, false, opts_on);
        assert!(!out_classic_h.contains(&styled_radar_token(CellStyle::PlaneSelected, "a7")));
        assert!(out_classic_h.contains(&styled_radar_token(CellStyle::PreviewTarget, "2-")));
        assert!(out_classic_h.contains(&styled_radar_token(CellStyle::PreviewLine, "| ")));
        state.classic_mode = false;

        // Quit confirmation, beacon cursor mode, and game over suppress preview.
        let out_quit = render(&state, &input, cursor, true, opts_on);
        assert!(!out_quit.contains(&styled_radar_token(CellStyle::PreviewTarget, "2-")));

        let mut active_cursor = cursor;
        active_cursor.active = true;
        let out_cur = render(&state, &input, active_cursor, false, opts_on);
        assert!(!out_cur.contains(&styled_radar_token(CellStyle::PreviewTarget, "2-")));

        state.game_over = Some(GameOverReason::OutOfFuel { plane: 'a' });
        let out_over = render(&state, &input, cursor, false, opts_on);
        assert!(!out_over.contains(&styled_radar_token(CellStyle::PreviewTarget, "2-")));
    }

    #[test]
    fn command_preview_highlights_circling_orbits_and_matches_simulation() {
        let map_src = "\
            update = 5; newplane = 5; width = 12; height = 10;\n\
            exit: (0 4 d) (11 4 a) (5 0 x) (5 9 w);\n\
            beacon: (6 4) (8 2);\n\
            airport: (9 7 w);\n";
        let map = parse_map("preview_circle", map_src).unwrap();
        let cursor = BeaconCursor::new(&map);
        let opts_on = UiOptions {
            highlight_commands: true,
        };

        // 1. Immediate circle ('ac', 'acl', 'acr') flips sides live and reverts on Backspace.
        let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1));
        let mut plane_a = make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(4, 4),
            7,
            40,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        );
        plane_a.dir = Direction::NORTH_EAST;
        state.airborne.push(plane_a);

        let mut input = CommandInput::new();
        input.push_char('a');
        input.push_char('c');
        let prev_default = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(
            prev_default.active_circle,
            Some(PreviewCircle {
                origin: Coord::new(4, 4),
                entry_dir: Direction::NORTH_EAST,
                circle_dir: CircleDir::Right,
                pre_steps: 0,
                draw_origin: false,
                max_steps: None,
                touchdown_steps: None,
            })
        );
        let grid_cw = build_radar_cells(&state, Some('a'), &prev_default);
        // Diagonal CW diamond from (4,4) facing NE: (5,5), (4,6), (3,5).
        for (x, y) in [(5, 5), (4, 6), (3, 5)] {
            assert_eq!(grid_cw[y][x].chars, ['o', ' ']);
            assert_eq!(grid_cw[y][x].style, CellStyle::PreviewLine);
        }
        assert_eq!(grid_cw[5][4].style, CellStyle::EmptyDot); // Center of diamond untouched

        // Typing 'l' flips to CCW diamond: (3,3), (2,4), (3,5).
        input.push_char('l');
        let prev_ccw = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_ccw.active_circle.unwrap().circle_dir, CircleDir::Left);
        let grid_ccw = build_radar_cells(&state, Some('a'), &prev_ccw);
        for (x, y) in [(3, 3), (2, 4), (3, 5)] {
            assert_eq!(grid_ccw[y][x].chars, ['o', ' ']);
            assert_eq!(grid_ccw[y][x].style, CellStyle::PreviewLine);
        }
        assert_eq!(grid_ccw[5][5].style, CellStyle::EmptyDot);

        // Backspace back to 'ac' restores CW; backspacing 'c' restores existing Magenta NE ray.
        input.backspace();
        assert_eq!(
            command_preview(&state, &input, cursor, false, opts_on),
            prev_default
        );
        input.backspace();
        let prev_existing = command_preview(&state, &input, cursor, false, opts_on);
        assert!(prev_existing.active_circle.is_none());
        assert_eq!(prev_existing.existing_rays.len(), 1);
        assert_eq!(prev_existing.existing_rays[0].dir, Direction::NORTH_EAST);

        // Nonexistent delayed beacon ('ac@b9') degrades cleanly with no active circle.
        for ch in ['c', '@', 'b', '9'] {
            input.push_char(ch);
        }
        let prev_bad = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_bad.active_delay_target, None);
        assert_eq!(prev_bad.active_circle, None);

        // 2. Border clipping: circling into the border stops at the boundary without drawing unreachable cells.
        let mut border_state = GameState::new_empty(map.clone(), Rng::from_seed(2));
        let mut edge_plane = make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(2, 5),
            7,
            40,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        );
        edge_plane.dir = Direction::NORTH_EAST;
        border_state.airborne.push(edge_plane);
        let mut edge_input = CommandInput::new();
        for ch in ['a', 'c', 'l'] {
            edge_input.push_char(ch);
        }
        // CCW from (2,5) NE: step 1 -> (1,4) inside, step 2 -> (0,5) border (stops!), step 3 -> (1,6) NOT drawn.
        let edge_prev = command_preview(&border_state, &edge_input, cursor, false, opts_on);
        let edge_grid = build_radar_cells(&border_state, Some('a'), &edge_prev);
        assert_eq!(edge_grid[4][1].chars, ['o', ' ']);
        assert_eq!(edge_grid[4][1].style, CellStyle::PreviewLine);
        assert_eq!(edge_grid[5][0].style, CellStyle::Border); // Border preserved
        assert_eq!(edge_grid[6][1].style, CellStyle::EmptyDot); // Unreachable post-border cell not drawn

        // 3. Exact simulation parity: previewed 'o ' cells match the exact 3 cells visited by GameState::step()
        //    for both cardinal & diagonal headings and both Left & Right circle directions.
        for heading in [Direction::EAST, Direction::NORTH_EAST] {
            for circle_dir in [CircleDir::Left, CircleDir::Right] {
                let mut sim = GameState::new_empty(map.clone(), Rng::from_seed(3));
                let mut p = make_plane(
                    0,
                    PlaneKind::Jet,
                    PlaneStatus::Marked,
                    Coord::new(5, 5),
                    7,
                    40,
                    Destination::Exit(0),
                    Destination::Exit(1),
                    false,
                );
                p.dir = heading;
                sim.airborne.push(p);

                let mut ci = CommandInput::new();
                ci.push_char('a');
                ci.push_char('c');
                ci.push_char(match circle_dir {
                    CircleDir::Left => 'l',
                    CircleDir::Right => 'r',
                });
                let prev = command_preview(&sim, &ci, cursor, false, opts_on);
                let grid = build_radar_cells(&sim, Some('a'), &prev);
                let mut previewed: Vec<Coord> = Vec::new();
                for (y, row) in grid.iter().enumerate() {
                    for (x, cell) in row.iter().enumerate() {
                        if cell.style == CellStyle::PreviewLine && cell.chars == ['o', ' '] {
                            previewed.push(Coord::new(x as i32, y as i32));
                        }
                    }
                }

                sim.apply_command(
                    'a',
                    PlaneCommand::Circle {
                        dir: circle_dir,
                        at: None,
                    },
                )
                .unwrap();
                let mut visited: Vec<Coord> = Vec::new();
                for _ in 0..3 {
                    sim.step();
                    visited.push(sim.find_plane('a').unwrap().pos);
                }
                sim.step();
                assert_eq!(sim.find_plane('a').unwrap().pos, Coord::new(5, 5));

                previewed.sort_by_key(|c| (c.x, c.y));
                visited.sort_by_key(|c| (c.x, c.y));
                assert_eq!(previewed, visited);
            }
        }

        // 4. ANSI output check for bright Red active circle and Magenta existing circle.
        let tick_interval = Duration::from_secs(5);
        let last_tick = Instant::now();
        let render = |st: &GameState, inp: &CommandInput, opts: UiOptions| -> String {
            let mut buf = Vec::new();
            draw_screen_with_size(
                &mut buf,
                80,
                24,
                st,
                inp,
                cursor,
                false,
                "Ready",
                tick_interval,
                last_tick,
                opts,
            )
            .unwrap();
            String::from_utf8(buf).unwrap()
        };

        input.clear();
        for ch in ['a', 'c', 'l'] {
            input.push_char(ch);
        }
        let out_active = render(&state, &input, opts_on);
        assert!(out_active.contains(&styled_radar_token(CellStyle::PreviewLine, "o ")));
        let out_off = render(&state, &input, UiOptions::default());
        assert!(!out_off.contains(&styled_radar_token(CellStyle::PreviewLine, "o ")));

        state.airborne[0].heading_cmd = HeadingCommand::Circle(CircleDir::Left);
        input.clear();
        input.push_char('a');
        let out_existing = render(&state, &input, opts_on);
        assert!(out_existing.contains(&styled_radar_token(CellStyle::ExistingLine, "o ")));
    }

    #[test]
    fn command_preview_highlights_turns_over_90_degrees_accurately() {
        use crate::types::DelayedCommand;

        // Clean interior map (no beacons/airports obstructing cells) for exhaustive 64-pair simulation parity.
        let clean_src = "\
            update = 5; newplane = 5; width = 13; height = 13;\n\
            exit: (0 6 d) (12 6 a) (6 0 x) (6 12 w);\n";
        let clean_map = parse_map("preview_turn_parity", clean_src).unwrap();
        let clean_cursor = BeaconCursor::new(&clean_map);
        let opts_on = UiOptions {
            highlight_commands: true,
        };

        // 1. Exhaustive 8x8 simulation parity: for every (entry_dir, target_dir) pair,
        //    every highlighted PreviewLine cell matches the exact interior cells visited by GameState::step().
        for start_idx in 0..8 {
            for target_idx in 0..8 {
                let start_dir = Direction::from_index(start_idx);
                let target_dir = Direction::from_index(target_idx);

                let mut sim = GameState::new_empty(clean_map.clone(), Rng::from_seed(1));
                let mut plane = make_plane(
                    0,
                    PlaneKind::Jet,
                    PlaneStatus::Marked,
                    Coord::new(6, 6),
                    7,
                    60,
                    Destination::Exit(0),
                    Destination::Exit(1),
                    false,
                );
                plane.dir = start_dir;
                sim.airborne.push(plane);

                let mut input = CommandInput::new();
                input.push_char('a');
                input.push_char('t');
                input.push_char(target_dir.to_key());

                let prev = command_preview(&sim, &input, clean_cursor, false, opts_on);
                let grid = build_radar_cells(&sim, Some('a'), &prev);
                let mut previewed: Vec<Coord> = Vec::new();
                for (y, row) in grid.iter().enumerate() {
                    for (x, cell) in row.iter().enumerate() {
                        if cell.style == CellStyle::PreviewLine {
                            previewed.push(Coord::new(x as i32, y as i32));
                        }
                    }
                }

                sim.apply_command(
                    'a',
                    PlaneCommand::TurnTo {
                        dir: target_dir,
                        at: None,
                    },
                )
                .unwrap();
                let mut visited: Vec<Coord> = Vec::new();
                loop {
                    sim.step();
                    if sim.is_over() {
                        break;
                    }
                    let pos = sim.find_plane('a').unwrap().pos;
                    assert!(clean_map.is_inside_strict(pos));
                    visited.push(pos);
                }

                previewed.sort_by_key(|c| (c.x, c.y));
                visited.sort_by_key(|c| (c.x, c.y));
                assert_eq!(
                    previewed, visited,
                    "Mismatch for start={:?} -> target={:?}",
                    start_dir, target_dir
                );
            }
        }

        // 2. Exact intermediate and final glyphs for 180°, 135° CW, 135° CCW, and diagonal 180° turns.
        let mut state = GameState::new_empty(clean_map.clone(), Rng::from_seed(2));
        let mut plane = make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(5, 5),
            7,
            60,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        );
        plane.dir = Direction::EAST;
        state.airborne.push(plane);

        // 180°: EAST -> WEST steps SOUTH to (5,6) with '| ', then WEST along row 6 with '--'.
        let mut input = CommandInput::new();
        for ch in ['a', 't', 'a'] {
            input.push_char(ch);
        }
        let prev_180 = command_preview(&state, &input, clean_cursor, false, opts_on);
        let grid_180 = build_radar_cells(&state, Some('a'), &prev_180);
        assert_eq!(grid_180[6][5].chars, ['|', ' ']);
        assert_eq!(grid_180[6][5].style, CellStyle::PreviewLine);
        for (row6, row5) in grid_180[6][1..=4].iter().zip(&grid_180[5][1..=4]) {
            assert_eq!(row6.chars, ['-', '-']);
            assert_eq!(row6.style, CellStyle::PreviewLine);
            // Row 5 straight behind the plane must NOT be highlighted.
            assert_eq!(row5.style, CellStyle::EmptyDot);
        }

        // 135° CW: EAST -> SOUTH_WEST steps SOUTH to (5,6) '| ', then SW (4,7), (3,8), (2,9), (1,10) '/ '.
        input.clear();
        for ch in ['a', 't', 'z'] {
            input.push_char(ch);
        }
        let prev_135_cw = command_preview(&state, &input, clean_cursor, false, opts_on);
        let grid_135_cw = build_radar_cells(&state, Some('a'), &prev_135_cw);
        assert_eq!(grid_135_cw[6][5].chars, ['|', ' ']);
        assert_eq!(grid_135_cw[6][5].style, CellStyle::PreviewLine);
        for (x, y) in [(4, 7), (3, 8), (2, 9), (1, 10)] {
            assert_eq!(grid_135_cw[y][x].chars, ['/', ' ']);
            assert_eq!(grid_135_cw[y][x].style, CellStyle::PreviewLine);
        }
        assert_eq!(grid_135_cw[6][4].style, CellStyle::EmptyDot);

        // 135° CCW: EAST -> NORTH_WEST steps NORTH to (5,4) '| ', then NW (4,3), (3,2), (2,1) '\ '.
        input.clear();
        for ch in ['a', 't', 'q'] {
            input.push_char(ch);
        }
        let prev_135_ccw = command_preview(&state, &input, clean_cursor, false, opts_on);
        let grid_135_ccw = build_radar_cells(&state, Some('a'), &prev_135_ccw);
        assert_eq!(grid_135_ccw[4][5].chars, ['|', ' ']);
        assert_eq!(grid_135_ccw[4][5].style, CellStyle::PreviewLine);
        for (x, y) in [(4, 3), (3, 2), (2, 1)] {
            assert_eq!(grid_135_ccw[y][x].chars, ['\\', ' ']);
            assert_eq!(grid_135_ccw[y][x].style, CellStyle::PreviewLine);
        }
        assert_eq!(grid_135_ccw[4][4].style, CellStyle::EmptyDot);

        // Diagonal 180°: NORTH_EAST -> SOUTH_WEST steps SOUTH_EAST to (6,6) '\ ', then SW (5,7)..(1,11) '/ '.
        state.airborne[0].dir = Direction::NORTH_EAST;
        input.clear();
        for ch in ['a', 't', 'z'] {
            input.push_char(ch);
        }
        let prev_diag_180 = command_preview(&state, &input, clean_cursor, false, opts_on);
        let grid_diag_180 = build_radar_cells(&state, Some('a'), &prev_diag_180);
        assert_eq!(grid_diag_180[6][6].chars, ['\\', ' ']);
        assert_eq!(grid_diag_180[6][6].style, CellStyle::PreviewLine);
        for (x, y) in [(5, 7), (4, 8), (3, 9), (2, 10), (1, 11)] {
            assert_eq!(grid_diag_180[y][x].chars, ['/', ' ']);
            assert_eq!(grid_diag_180[y][x].style, CellStyle::PreviewLine);
        }
        assert_eq!(grid_diag_180[6][4].style, CellStyle::EmptyDot);

        // 3. Existing immediate turn > 90° (Magenta) and relative turn > 90° from pending planned_heading (Red).
        state.airborne[0].dir = Direction::EAST;
        state.airborne[0].heading_cmd = HeadingCommand::TurnTo(Direction::WEST);
        input.clear();
        input.push_char('a');
        let prev_existing_180 = command_preview(&state, &input, clean_cursor, false, opts_on);
        let grid_existing_180 = build_radar_cells(&state, Some('a'), &prev_existing_180);
        assert_eq!(grid_existing_180[6][5].chars, ['|', ' ']);
        assert_eq!(grid_existing_180[6][5].style, CellStyle::ExistingLine);
        assert_eq!(grid_existing_180[6][4].chars, ['-', '-']);
        assert_eq!(grid_existing_180[6][4].style, CellStyle::ExistingLine);
        assert_eq!(grid_existing_180[5][4].style, CellStyle::EmptyDot);

        // Relative turn 'atrd' (right 90°) when plane.dir=EAST and planned_heading=SOUTH_EAST -> SOUTH_WEST (135° CW from EAST).
        state.airborne[0].heading_cmd = HeadingCommand::TurnTo(Direction::SOUTH_EAST);
        input.clear();
        for ch in ['a', 't', 'r', 'd'] {
            input.push_char(ch);
        }
        let prev_rel_135 = command_preview(&state, &input, clean_cursor, false, opts_on);
        let grid_rel_135 = build_radar_cells(&state, Some('a'), &prev_rel_135);
        assert_eq!(grid_rel_135[6][5].chars, ['|', ' ']);
        assert_eq!(grid_rel_135[6][5].style, CellStyle::PreviewLine);
        assert_eq!(grid_rel_135[7][4].chars, ['/', ' ']);
        assert_eq!(grid_rel_135[7][4].style, CellStyle::PreviewLine);

        // 4. Turn towards target behind plane ('atte0') and delayed > 90° turns (both active Red and existing Magenta).
        let bcn_src = "\
            update = 5; newplane = 5; width = 12; height = 10;\n\
            exit: (0 4 d) (11 4 a) (5 0 x) (5 9 w);\n\
            beacon: (6 4);\n";
        let bcn_map = parse_map("preview_turn_delayed", bcn_src).unwrap();
        let bcn_cursor = BeaconCursor::new(&bcn_map);
        let mut bcn_state = GameState::new_empty(bcn_map.clone(), Rng::from_seed(3));
        bcn_state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(2, 4),
            7,
            60,
            Destination::Exit(0),
            Destination::Exit(1),
            false,
        ));

        // Turn towards Exit 0 (0, 4) directly behind plane at (2, 4) heading EAST -> 180° turn via (2, 5) then (1, 5).
        input.clear();
        for ch in ['a', 't', 't', 'e', '0'] {
            input.push_char(ch);
        }
        let prev_tt = command_preview(&bcn_state, &input, bcn_cursor, false, opts_on);
        let grid_tt = build_radar_cells(&bcn_state, Some('a'), &prev_tt);
        assert_eq!(grid_tt[4][0].style, CellStyle::PreviewTarget);
        assert_eq!(grid_tt[5][2].chars, ['|', ' ']);
        assert_eq!(grid_tt[5][2].style, CellStyle::PreviewLine);
        assert_eq!(grid_tt[5][1].chars, ['-', '-']);
        assert_eq!(grid_tt[5][1].style, CellStyle::PreviewLine);
        assert_eq!(grid_tt[4][1].style, CellStyle::EmptyDot);

        // Active delayed 180° turn at beacon *0 ('ata@b0'): Magenta approach (3..=5, 4) stays intact,
        // Red intermediate step at (6, 5) '| ', Red return leg (5..=1, 5) '--', matching GameState::step().
        input.clear();
        for ch in ['a', 't', 'a', '@', 'b', '0'] {
            input.push_char(ch);
        }
        let prev_del_180 = command_preview(&bcn_state, &input, bcn_cursor, false, opts_on);
        let grid_del_180 = build_radar_cells(&bcn_state, Some('a'), &prev_del_180);
        for cell in &grid_del_180[4][3..=5] {
            assert_eq!(cell.chars, ['-', '-']);
            assert_eq!(cell.style, CellStyle::ExistingLine);
        }
        assert_eq!(grid_del_180[4][6].style, CellStyle::PreviewTarget);
        assert_eq!(grid_del_180[5][6].chars, ['|', ' ']);
        assert_eq!(grid_del_180[5][6].style, CellStyle::PreviewLine);
        for cell in &grid_del_180[5][1..=5] {
            assert_eq!(cell.chars, ['-', '-']);
            assert_eq!(cell.style, CellStyle::PreviewLine);
        }

        // Verify delayed 180° turn matches actual simulation step-for-step.
        let mut sim_del = GameState::new_empty(bcn_map.clone(), Rng::from_seed(4));
        sim_del.airborne.push(bcn_state.airborne[0].clone());
        sim_del
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::WEST,
                    at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
                },
            )
            .unwrap();
        let mut sim_visited = Vec::new();
        loop {
            sim_del.step();
            if sim_del.is_over() {
                break;
            }
            sim_visited.push(sim_del.find_plane('a').unwrap().pos);
        }
        let expected_del_path = vec![
            Coord::new(3, 4),
            Coord::new(4, 4),
            Coord::new(5, 4),
            Coord::new(6, 4),
            Coord::new(6, 5),
            Coord::new(5, 5),
            Coord::new(4, 5),
            Coord::new(3, 5),
            Coord::new(2, 5),
            Coord::new(1, 5),
        ];
        assert_eq!(sim_visited, expected_del_path);

        // Existing delayed 180° turn in Magenta.
        bcn_state.airborne[0].delayed = Some(DelayedCommand {
            trigger: DelayTrigger::at(DelayLocation::Beacon(0)),
            action: HeadingCommand::TurnTo(Direction::WEST),
        });
        input.clear();
        input.push_char('a');
        let prev_ex_del = command_preview(&bcn_state, &input, bcn_cursor, false, opts_on);
        let grid_ex_del = build_radar_cells(&bcn_state, Some('a'), &prev_ex_del);
        assert_eq!(grid_ex_del[4][4].style, CellStyle::ExistingLine);
        assert_eq!(grid_ex_del[4][6].style, CellStyle::ExistingTarget);
        assert_eq!(grid_ex_del[5][6].chars, ['|', ' ']);
        assert_eq!(grid_ex_del[5][6].style, CellStyle::ExistingLine);
        assert_eq!(grid_ex_del[5][5].chars, ['-', '-']);
        assert_eq!(grid_ex_del[5][5].style, CellStyle::ExistingLine);

        // 5. Border clipping on intermediate 90° step:
        //    (a) Plane at (5, 1) facing WEST commanded 'atd' (180°) steps NORTH into top border (5, 0) and stops.
        let mut clip_state = GameState::new_empty(clean_map.clone(), Rng::from_seed(5));
        let mut top_plane = make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(5, 1),
            7,
            40,
            Destination::Exit(1),
            Destination::Exit(0),
            false,
        );
        top_plane.dir = Direction::WEST;
        clip_state.airborne.push(top_plane);

        input.clear();
        for ch in ['a', 't', 'd'] {
            input.push_char(ch);
        }
        let prev_clip = command_preview(&clip_state, &input, clean_cursor, false, opts_on);
        let grid_clip = build_radar_cells(&clip_state, Some('a'), &prev_clip);
        assert_eq!(grid_clip[0][5].style, CellStyle::Border);
        assert!(grid_clip
            .iter()
            .flatten()
            .all(|cell| cell.style != CellStyle::PreviewLine));

        //    (b) Plane just spawned on Exit 0 at (0, 6) facing EAST commanded 'ata' (180°)
        //        steps SOUTH along left border (0, 7) and immediately leaves arena.
        clip_state.airborne[0].pos = Coord::new(0, 6);
        clip_state.airborne[0].dir = Direction::EAST;
        input.clear();
        for ch in ['a', 't', 'a'] {
            input.push_char(ch);
        }
        let prev_exit_clip = command_preview(&clip_state, &input, clean_cursor, false, opts_on);
        let grid_exit_clip = build_radar_cells(&clip_state, Some('a'), &prev_exit_clip);
        assert!(grid_exit_clip
            .iter()
            .flatten()
            .all(|cell| cell.style != CellStyle::PreviewLine));
    }

    #[test]
    fn command_preview_ends_direction_highlights_at_touchdown_and_updates_live_on_altitude_cmds() {
        let map_src = "\
            update = 5; newplane = 5; width = 12; height = 10;\n\
            exit: (0 4 d) (11 4 a) (5 0 x) (5 9 w);\n\
            beacon: (6 2);\n\
            airport: (6 4 d) (3 7 x);\n";
        let map = parse_map("preview_touchdown_straight", map_src).unwrap();
        let cursor = BeaconCursor::new(&map);
        let opts_on = UiOptions {
            highlight_commands: true,
        };

        // Plane 'a' at (3, 4) heading EAST toward Airport 0 at (6, 4) (distance = 3).
        let make_a = |alt: i32, target_alt: i32| {
            let mut p = make_plane(
                0,
                PlaneKind::Jet,
                PlaneStatus::Marked,
                Coord::new(3, 4),
                alt,
                30,
                Destination::Exit(0),
                Destination::Airport(0),
                false,
            );
            p.target_altitude = target_alt;
            p
        };

        // 1. Exact landing (alt = 3, target = 0): (4,4) and (5,4) '--', (6,4) Airport '>0' highlights
        //    in light brown Touchdown style, and (7,4) beyond airport is untouched EmptyDot.
        let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1));
        state.airborne.push(make_a(3, 0));
        let mut input = CommandInput::new();
        input.push_char('a');
        let prev_exact = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_exact.existing_rays[0].touchdown_steps, Some(3));
        let grid_exact = build_radar_cells(&state, Some('a'), &prev_exact);
        assert_eq!(grid_exact[4][4].chars, ['-', '-']);
        assert_eq!(grid_exact[4][4].style, CellStyle::ExistingLine);
        assert_eq!(grid_exact[4][5].chars, ['-', '-']);
        assert_eq!(grid_exact[4][5].style, CellStyle::ExistingLine);
        assert_eq!(grid_exact[4][6].chars, ['>', '0']);
        assert_eq!(grid_exact[4][6].style, CellStyle::Touchdown);
        assert_eq!(grid_exact[4][7].style, CellStyle::EmptyDot);

        // 2. One cell short (alt = 2, target = 0): (4,4) '--', (5,4) '><' right before Airport '>0'.
        state.airborne[0] = make_a(2, 0);
        let prev_short = command_preview(&state, &input, cursor, false, opts_on);
        let grid_short = build_radar_cells(&state, Some('a'), &prev_short);
        assert_eq!(grid_short[4][4].chars, ['-', '-']);
        assert_eq!(grid_short[4][4].style, CellStyle::ExistingLine);
        assert_eq!(grid_short[4][5].chars, ['>', '<']);
        assert_eq!(grid_short[4][5].style, CellStyle::Touchdown);
        assert_eq!(grid_short[4][6].chars, ['>', '0']);
        assert_eq!(grid_short[4][6].style, CellStyle::ExistingTarget);
        assert_eq!(grid_short[4][7].style, CellStyle::EmptyDot);

        // 3. One cell past (alt = 4, target = 0): passes under Airport '>0' and marks '><' at (7,4), (8,4) empty.
        state.airborne[0] = make_a(4, 0);
        let prev_past = command_preview(&state, &input, cursor, false, opts_on);
        let grid_past = build_radar_cells(&state, Some('a'), &prev_past);
        assert_eq!(grid_past[4][4].chars, ['-', '-']);
        assert_eq!(grid_past[4][5].chars, ['-', '-']);
        assert_eq!(grid_past[4][6].chars, ['>', '0']);
        assert_eq!(grid_past[4][6].style, CellStyle::ExistingTarget);
        assert_eq!(grid_past[4][7].chars, ['>', '<']);
        assert_eq!(grid_past[4][7].style, CellStyle::Touchdown);
        assert_eq!(grid_past[4][8].style, CellStyle::EmptyDot);

        // 4. Descending to a non-zero altitude (alt = 4, target = 1): full ray to border, no '><'.
        state.airborne[0] = make_a(4, 1);
        let prev_nonzero = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_nonzero.existing_rays[0].touchdown_steps, None);
        let grid_nonzero = build_radar_cells(&state, Some('a'), &prev_nonzero);
        assert_eq!(grid_nonzero[4][7].chars, ['-', '-']);
        assert_eq!(grid_nonzero[4][10].chars, ['-', '-']);
        assert_eq!(grid_nonzero[4][10].style, CellStyle::ExistingLine);

        // 5. Live altitude preview while typing:
        //    Level plane (alt = 2, target = 2) -> 'aa0' shortens to (5,4) '><'; Backspace restores full ray;
        //    'aad2' also shortens to (5,4) '><'; invalid 'aad3' leaves full ray untouched.
        state.airborne[0] = make_a(2, 2);
        input.clear();
        for ch in ['a', 'a', '0'] {
            input.push_char(ch);
        }
        let prev_aa0 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_aa0.existing_rays[0].touchdown_steps, Some(2));
        let grid_aa0 = build_radar_cells(&state, Some('a'), &prev_aa0);
        assert_eq!(grid_aa0[4][5].chars, ['>', '<']);
        assert_eq!(grid_aa0[4][5].style, CellStyle::Touchdown);
        assert_eq!(grid_aa0[4][7].style, CellStyle::EmptyDot);

        input.backspace(); // Back to 'aa' -> restores full ray.
        let prev_aa = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_aa.existing_rays[0].touchdown_steps, None);

        for ch in ['d', '2'] {
            input.push_char(ch);
        }
        let prev_aad2 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_aad2.existing_rays[0].touchdown_steps, Some(2));

        input.backspace();
        input.push_char('3'); // Invalid descend (2 - 3 < 0) falls back to plane.target_altitude (2).
        let prev_aad3 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_aad3.existing_rays[0].touchdown_steps, None);

        // 6. Aborting descent live: plane descending (alt = 2, target = 0) -> 'aa3' or 'aac1' extends ray to border.
        state.airborne[0] = make_a(2, 0);
        input.clear();
        for ch in ['a', 'a', '3'] {
            input.push_char(ch);
        }
        assert_eq!(
            command_preview(&state, &input, cursor, false, opts_on).existing_rays[0]
                .touchdown_steps,
            None
        );
        input.backspace();
        assert_eq!(
            command_preview(&state, &input, cursor, false, opts_on).existing_rays[0]
                .touchdown_steps,
            Some(2)
        );
        for ch in ['c', '1'] {
            input.push_char(ch);
        }
        assert_eq!(
            command_preview(&state, &input, cursor, false, opts_on).existing_rays[0]
                .touchdown_steps,
            None
        );

        // 7. Active turn commands while descending ('atx', 'atta1', and 180° 'ata') end bright Red ray at touchdown cell.
        state.airborne[0] = make_a(2, 0);
        input.clear();
        for ch in ['a', 't', 'x'] {
            input.push_char(ch);
        }
        let prev_turn = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_turn.active_ray.unwrap().touchdown_steps, Some(2));
        let grid_turn = build_radar_cells(&state, Some('a'), &prev_turn);
        assert_eq!(grid_turn[5][3].chars, ['|', ' ']);
        assert_eq!(grid_turn[5][3].style, CellStyle::PreviewLine);
        assert_eq!(grid_turn[6][3].chars, ['>', '<']);
        assert_eq!(grid_turn[6][3].style, CellStyle::Touchdown);
        assert_eq!(grid_turn[7][3].chars, ['v', '1']);
        assert_eq!(grid_turn[7][3].style, CellStyle::Airport);
        assert_eq!(grid_turn[8][3].style, CellStyle::EmptyDot);

        // At alt = 3 heading SOUTH toward Airport 1 at (3, 7), 'atta1' ends at Airport 1 in Touchdown style.
        state.airborne[0] = make_a(3, 0);
        input.clear();
        for ch in ['a', 't', 't', 'a', '1'] {
            input.push_char(ch);
        }
        let prev_tt = command_preview(&state, &input, cursor, false, opts_on);
        let grid_tt = build_radar_cells(&state, Some('a'), &prev_tt);
        assert_eq!(grid_tt[5][3].style, CellStyle::PreviewLine);
        assert_eq!(grid_tt[6][3].style, CellStyle::PreviewLine);
        assert_eq!(grid_tt[7][3].chars, ['v', '1']);
        assert_eq!(grid_tt[7][3].style, CellStyle::Touchdown);
        assert_eq!(grid_tt[8][3].style, CellStyle::EmptyDot);

        // 180° turn ('ata' WEST from EAST at (5, 4), alt = 3, target = 0):
        // step 1 = SOUTH (5, 5) '| ', step 2 = WEST (4, 5) '--', step 3 = WEST (3, 5) '><', (2, 5) empty.
        state.airborne[0] = make_a(3, 0);
        state.airborne[0].pos = Coord::new(5, 4);
        input.clear();
        for ch in ['a', 't', 'a'] {
            input.push_char(ch);
        }
        let prev_180 = command_preview(&state, &input, cursor, false, opts_on);
        let grid_180 = build_radar_cells(&state, Some('a'), &prev_180);
        assert_eq!(grid_180[5][5].chars, ['|', ' ']);
        assert_eq!(grid_180[5][5].style, CellStyle::PreviewLine);
        assert_eq!(grid_180[5][4].chars, ['-', '-']);
        assert_eq!(grid_180[5][4].style, CellStyle::PreviewLine);
        assert_eq!(grid_180[5][3].chars, ['>', '<']);
        assert_eq!(grid_180[5][3].style, CellStyle::Touchdown);
        assert_eq!(grid_180[5][2].style, CellStyle::EmptyDot);

        let mut sim_180 = GameState::new_empty(map.clone(), Rng::from_seed(9));
        sim_180.airborne.push(state.airborne[0].clone());
        sim_180
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::WEST,
                    at: None,
                },
            )
            .unwrap();
        for _ in 0..3 {
            sim_180.step();
        }
        assert!(sim_180.is_over());
        assert_eq!(sim_180.find_plane('a').unwrap().pos, Coord::new(3, 5));

        // 8. ANSI check: renders light brown '><' and landing airport '>0' when -H is enabled, omitted when off.
        let tick_interval = Duration::from_secs(5);
        let last_tick = Instant::now();
        let render = |st: &GameState, inp: &CommandInput, opts: UiOptions| -> String {
            let mut buf = Vec::new();
            draw_screen_with_size(
                &mut buf,
                80,
                24,
                st,
                inp,
                cursor,
                false,
                "Ready",
                tick_interval,
                last_tick,
                opts,
            )
            .unwrap();
            String::from_utf8(buf).unwrap()
        };

        state.airborne[0] = make_a(2, 0);
        input.clear();
        input.push_char('a');
        let out_short = render(&state, &input, opts_on);
        assert!(out_short.contains(&styled_radar_token(CellStyle::Touchdown, "><")));
        assert!(out_short.contains(&styled_radar_token(CellStyle::ExistingTarget, ">0")));
        let out_off = render(&state, &input, UiOptions::default());
        assert!(!out_off.contains(&styled_radar_token(CellStyle::Touchdown, "><")));

        for ch in ['t', 'x'] {
            input.push_char(ch);
        }
        let out_turn = render(&state, &input, opts_on);
        assert!(out_turn.contains(&styled_radar_token(CellStyle::Touchdown, "><")));

        // Exact landing on Airport 0 colors '>0' in light brown Touchdown style (and not when -H is off).
        state.airborne[0] = make_a(3, 0);
        input.clear();
        input.push_char('a');
        let out_land = render(&state, &input, opts_on);
        assert!(out_land.contains(&styled_radar_token(CellStyle::Touchdown, ">0")));
        assert!(!out_land.contains(&styled_radar_token(CellStyle::Touchdown, "><")));
        let out_land_off = render(&state, &input, UiOptions::default());
        assert!(!out_land_off.contains(&styled_radar_token(CellStyle::Touchdown, ">0")));
    }

    #[test]
    fn command_preview_touchdown_handles_delays_circles_and_matches_simulation() {
        use crate::types::DelayedCommand;

        let map_src = "\
            update = 5; newplane = 5; width = 12; height = 10;\n\
            exit: (0 4 d) (11 4 a) (5 0 x) (5 9 w);\n\
            beacon: (6 4);\n\
            airport: (6 2 w);\n";
        let map = parse_map("preview_touchdown_complex", map_src).unwrap();
        let cursor = BeaconCursor::new(&map);
        let opts_on = UiOptions {
            highlight_commands: true,
        };

        // 1. Delayed turn at beacon *0 (6,4) from plane at (2,4) heading EAST (dist = 4).
        //    a) alt = 6 (> dist): approach leg to *0 (4 steps), post-beacon NORTH ray (2 steps -> lands on Airport 0 at (6,2)).
        let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1));
        let mut p = make_plane(
            0,
            PlaneKind::Prop,
            PlaneStatus::Marked,
            Coord::new(2, 4),
            6,
            40,
            Destination::Exit(0),
            Destination::Airport(0),
            false,
        );
        p.target_altitude = 0;
        p.delayed = Some(DelayedCommand {
            trigger: DelayTrigger::at(DelayLocation::Beacon(0)),
            action: HeadingCommand::TurnTo(Direction::NORTH),
        });
        state.airborne.push(p);

        let mut input = CommandInput::new();
        input.push_char('a');
        let prev = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev.existing_rays.len(), 2);
        assert_eq!(prev.existing_rays[0].touchdown_steps, Some(6));
        assert_eq!(prev.existing_rays[1].touchdown_steps, Some(2));
        let grid = build_radar_cells(&state, Some('a'), &prev);
        assert_eq!(grid[4][3].chars, ['-', '-']);
        assert_eq!(grid[4][4].chars, ['-', '-']);
        assert_eq!(grid[4][5].chars, ['-', '-']);
        assert_eq!(grid[4][6].chars, ['*', '0']);
        assert_eq!(grid[3][6].chars, ['|', ' ']);
        assert_eq!(grid[3][6].style, CellStyle::ExistingLine);
        assert_eq!(grid[2][6].chars, ['^', '0']); // Exact landing highlights Airport 0 in light brown
        assert_eq!(grid[2][6].style, CellStyle::Touchdown);
        assert_eq!(grid[1][6].style, CellStyle::EmptyDot); // Does not extend past Airport 0

        // Verify simulation parity: prop plane takes 12 ticks (6 moves) and lands safely at Airport 0!
        let mut sim = GameState::new_empty(map.clone(), Rng::from_seed(1));
        sim.airborne.push(state.airborne[0].clone());
        for _ in 0..12 {
            sim.step();
        }
        assert_eq!(sim.safe_planes, 1);
        assert!(!sim.is_over());

        //    b) alt = 5 (1 step past beacon): post-beacon ray marks '><' at (6,3), not extending to (6,1).
        state.airborne[0].altitude = 5;
        let prev_5 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_5.existing_rays[1].touchdown_steps, Some(1));
        let grid_5 = build_radar_cells(&state, Some('a'), &prev_5);
        assert_eq!(grid_5[3][6].chars, ['>', '<']);
        assert_eq!(grid_5[3][6].style, CellStyle::Touchdown);
        assert_eq!(grid_5[1][6].style, CellStyle::EmptyDot);

        //    c) alt = 4 (== dist): touches down on beacon *0; no post-beacon ray.
        state.airborne[0].altitude = 4;
        let prev_4 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_4.existing_rays.len(), 1);
        let grid_4 = build_radar_cells(&state, Some('a'), &prev_4);
        assert_eq!(grid_4[4][5].chars, ['-', '-']);
        assert_eq!(grid_4[3][6].style, CellStyle::EmptyDot);

        //    d) alt = 2 (< dist): touches down at (4,4) before reaching beacon *0; no post-beacon ray.
        state.airborne[0].altitude = 2;
        let prev_2 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_2.existing_rays.len(), 1);
        let grid_2 = build_radar_cells(&state, Some('a'), &prev_2);
        assert_eq!(grid_2[4][3].chars, ['-', '-']);
        assert_eq!(grid_2[4][4].chars, ['>', '<']);
        assert_eq!(grid_2[4][4].style, CellStyle::Touchdown);
        assert_eq!(grid_2[4][5].style, CellStyle::EmptyDot);
        assert_eq!(grid_2[3][6].style, CellStyle::EmptyDot);

        //    e) Active typed delayed turn ('atw@b0') with alt = 2 (< dist) omits post-beacon active_ray
        //       and marks approach touchdown at (4,4).
        state.airborne[0].delayed = None;
        input.clear();
        for ch in ['a', 't', 'w', '@', 'b', '0'] {
            input.push_char(ch);
        }
        let prev_act_short = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(
            prev_act_short.active_delay_target,
            Some(NavTarget::Beacon(0))
        );
        assert!(prev_act_short.active_ray.is_none());
        let grid_act_short = build_radar_cells(&state, Some('a'), &prev_act_short);
        assert_eq!(grid_act_short[4][4].chars, ['>', '<']);
        assert_eq!(grid_act_short[4][4].style, CellStyle::Touchdown);
        assert_eq!(grid_act_short[3][6].style, CellStyle::EmptyDot);

        //    f) Active typed delayed turn ('atw@b0') with alt = 5 (> dist) draws 1-step '><' at (6,3).
        state.airborne[0].altitude = 5;
        let prev_act_5 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_act_5.active_ray.unwrap().touchdown_steps, Some(1));
        let grid_act_5 = build_radar_cells(&state, Some('a'), &prev_act_5);
        assert_eq!(grid_act_5[3][6].chars, ['>', '<']);
        assert_eq!(grid_act_5[3][6].style, CellStyle::Touchdown);

        //    g) Plane directly on top of beacon *0 (dist = 0) with existing delayed turn NORTH and alt = 1:
        //       touches down 1 step NORTH at (6,3).
        state.airborne[0].pos = Coord::new(6, 4);
        state.airborne[0].altitude = 1;
        state.airborne[0].delayed = Some(DelayedCommand {
            trigger: DelayTrigger::at(DelayLocation::Beacon(0)),
            action: HeadingCommand::TurnTo(Direction::NORTH),
        });
        input.clear();
        input.push_char('a');
        let prev_on_bcn = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_on_bcn.existing_rays.len(), 1);
        assert_eq!(prev_on_bcn.existing_rays[0].touchdown_steps, Some(1));
        let grid_on_bcn = build_radar_cells(&state, Some('a'), &prev_on_bcn);
        assert_eq!(grid_on_bcn[3][6].chars, ['>', '<']);
        assert_eq!(grid_on_bcn[3][6].style, CellStyle::Touchdown);

        // 2. Circling while descending to 0: verify exact touchdown cell for alt = 1, 2, 3, 4, 5
        //    from (4, 6) heading EAST circling Right: step 1=(4,7), step 2=(3,7), step 3=(3,6), step 4=(4,6), step 5=(4,7).
        for alt in 1..=5 {
            let mut cstate = GameState::new_empty(map.clone(), Rng::from_seed(2));
            let mut cp = make_plane(
                0,
                PlaneKind::Jet,
                PlaneStatus::Marked,
                Coord::new(4, 6),
                alt,
                40,
                Destination::Exit(0),
                Destination::Exit(1),
                false,
            );
            cp.target_altitude = 0;
            cp.heading_cmd = HeadingCommand::Circle(CircleDir::Right);
            cstate.airborne.push(cp);

            let mut ci = CommandInput::new();
            ci.push_char('a');
            let cprev = command_preview(&cstate, &ci, cursor, false, opts_on);
            let cgrid = build_radar_cells(&cstate, Some('a'), &cprev);

            // Simulate until crash/touchdown to verify exact coordinate.
            for _ in 0..alt {
                cstate.step();
            }
            assert!(cstate.is_over());
            let crash_pos = cstate.find_plane('a').unwrap().pos;

            match alt {
                1 => {
                    assert_eq!(crash_pos, Coord::new(4, 7));
                    assert_eq!(cgrid[7][4].chars, ['>', '<']);
                    assert_eq!(cgrid[7][4].style, CellStyle::Touchdown);
                    assert_eq!(cgrid[7][3].style, CellStyle::EmptyDot);
                    assert_eq!(cgrid[6][3].style, CellStyle::EmptyDot);
                }
                2 => {
                    assert_eq!(crash_pos, Coord::new(3, 7));
                    assert_eq!(cgrid[7][4].chars, ['o', ' ']);
                    assert_eq!(cgrid[7][4].style, CellStyle::ExistingLine);
                    assert_eq!(cgrid[7][3].chars, ['>', '<']);
                    assert_eq!(cgrid[7][3].style, CellStyle::Touchdown);
                    assert_eq!(cgrid[6][3].style, CellStyle::EmptyDot);
                }
                3 => {
                    assert_eq!(crash_pos, Coord::new(3, 6));
                    assert_eq!(cgrid[7][4].chars, ['o', ' ']);
                    assert_eq!(cgrid[7][3].chars, ['o', ' ']);
                    assert_eq!(cgrid[6][3].chars, ['>', '<']);
                    assert_eq!(cgrid[6][3].style, CellStyle::Touchdown);
                }
                4 => {
                    assert_eq!(crash_pos, Coord::new(4, 6));
                    assert_eq!(cgrid[7][4].chars, ['o', ' ']);
                    assert_eq!(cgrid[7][3].chars, ['o', ' ']);
                    assert_eq!(cgrid[6][3].chars, ['o', ' ']);
                }
                5 => {
                    assert_eq!(crash_pos, Coord::new(4, 7));
                    assert_eq!(cgrid[7][4].chars, ['>', '<']);
                    assert_eq!(cgrid[7][4].style, CellStyle::Touchdown);
                    assert_eq!(cgrid[7][3].chars, ['o', ' ']);
                    assert_eq!(cgrid[6][3].chars, ['o', ' ']);
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn command_preview_airport_holding_patterns_cover_all_entries_and_touchdowns() {
        use crate::types::DelayedCommand;

        let map_src = "\
            update = 5; newplane = 5; width = 14; height = 12;\n\
            exit: (0 5 d) (13 5 a) (6 0 x) (6 11 w);\n\
            airport: (6 5 w);\n";
        let map = parse_map("preview_ap_holding", map_src).unwrap();
        let cursor = BeaconCursor::new(&map);
        let opts_on = UiOptions {
            highlight_commands: true,
        };
        let ap = Coord::new(6, 5); // Airport 0 facing NORTH

        // 1. Check all 8 approach headings x both Left and Right active previews:
        //    every non-airport orbit cell is rendered in PreviewLine ('o ') and Airport 0 in PreviewTarget.
        for circle_dir in [CircleDir::Right, CircleDir::Left] {
            let expected_orbit = match circle_dir {
                CircleDir::Right => [Coord::new(7, 5), Coord::new(7, 6), Coord::new(6, 6)],
                CircleDir::Left => [Coord::new(5, 5), Coord::new(5, 6), Coord::new(6, 6)],
            };
            for dir_idx in 0..8u8 {
                let approach = Direction::from_index(dir_idx);
                let (dx, dy) = approach.delta();
                let start = Coord::new(ap.x - dx * 3, ap.y - dy * 3);

                let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1));
                let mut p = make_plane(
                    0,
                    PlaneKind::Jet,
                    PlaneStatus::Marked,
                    start,
                    6,
                    40,
                    Destination::Exit(0),
                    Destination::Airport(0),
                    false,
                );
                p.dir = approach;
                state.airborne.push(p);

                let mut ci = CommandInput::new();
                for ch in match circle_dir {
                    CircleDir::Right => ['a', 'c', 'r', '@', 'a', '0'],
                    CircleDir::Left => ['a', 'c', 'l', '@', 'a', '0'],
                } {
                    assert!(ci.push_char(ch));
                }

                let prev = command_preview(&state, &ci, cursor, false, opts_on);
                let grid = build_radar_cells(&state, Some('a'), &prev);
                assert_eq!(
                    grid[ap.y as usize][ap.x as usize].style,
                    CellStyle::PreviewTarget,
                    "Airport 0 should be PreviewTarget for dir={:?} circle={:?}",
                    approach,
                    circle_dir
                );
                for cell in expected_orbit {
                    assert_eq!(
                        grid[cell.y as usize][cell.x as usize].chars,
                        ['o', ' '],
                        "Missing orbit glyph at {:?} for dir={:?} circle={:?}",
                        cell,
                        approach,
                        circle_dir
                    );
                    assert_eq!(
                        grid[cell.y as usize][cell.x as usize].style,
                        CellStyle::PreviewLine
                    );
                }
            }
        }

        // 2. Existing delayed circle + touchdown landing on Airport 0 highlights Airport 0 in light brown Touchdown
        //    and matches simulation for delta=2 (EAST), delta=5 (SW), delta=6 (WEST), and delta=7 (NW).
        let cases = [
            // (start, approach, circle_dir, alt_to_land_on_first_pass)
            (Coord::new(4, 5), Direction::EAST, CircleDir::Right, 6), // 2 approach + 4 orbit = 6
            (Coord::new(9, 2), Direction::SOUTH_WEST, CircleDir::Right, 6), // 2 approach to (7,4) + 4 entry/orbit = 6
            (Coord::new(9, 5), Direction::WEST, CircleDir::Right, 5), // 2 approach to (7,5) + 3 orbit = 5
            (Coord::new(9, 8), Direction::NORTH_WEST, CircleDir::Right, 4), // 2 approach to (7,6) + 2 orbit = 4
            (Coord::new(3, 8), Direction::NORTH_EAST, CircleDir::Left, 4), // mirror delta=7 for Left
        ];
        for (start, approach, circle_dir, alt) in cases {
            let mut state = GameState::new_empty(map.clone(), Rng::from_seed(2));
            let mut p = make_plane(
                0,
                PlaneKind::Jet,
                PlaneStatus::Marked,
                start,
                alt,
                40,
                Destination::Exit(0),
                Destination::Airport(0),
                false,
            );
            p.dir = approach;
            p.target_altitude = 0;
            p.delayed = Some(DelayedCommand {
                trigger: DelayTrigger::at(DelayLocation::Airport(0)),
                action: HeadingCommand::Circle(circle_dir),
            });
            state.airborne.push(p);

            let mut ci = CommandInput::new();
            ci.push_char('a');
            let prev = command_preview(&state, &ci, cursor, false, opts_on);
            let grid = build_radar_cells(&state, Some('a'), &prev);
            assert_eq!(
                grid[ap.y as usize][ap.x as usize].style,
                CellStyle::Touchdown,
                "Airport 0 should highlight Touchdown for {:?} {:?}",
                approach,
                circle_dir
            );

            // Simulate `alt` ticks and verify safe landing on Airport 0!
            for _ in 0..alt {
                state.step();
            }
            assert_eq!(state.safe_planes, 1);
            assert!(!state.is_over());
        }

        // 3. Mid-EnterCircle (after step 1 of delta=5 entry, at (7,5) with EnterCircle { SOUTH, 1, Right })
        //    renders the remaining orbit and Touchdown on Airport 0 accurately.
        let mut mid_state = GameState::new_empty(map.clone(), Rng::from_seed(3));
        let mut mp = make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(7, 5),
            3,
            40,
            Destination::Exit(0),
            Destination::Airport(0),
            false,
        );
        mp.dir = Direction::SOUTH;
        mp.target_altitude = 0;
        mp.heading_cmd = HeadingCommand::EnterCircle {
            dir: Direction::SOUTH,
            steps: 1,
            circle_dir: CircleDir::Right,
        };
        mid_state.airborne.push(mp);
        let mut mid_ci = CommandInput::new();
        mid_ci.push_char('a');
        let mid_prev = command_preview(&mid_state, &mid_ci, cursor, false, opts_on);
        let mid_grid = build_radar_cells(&mid_state, Some('a'), &mid_prev);
        assert_eq!(mid_grid[6][7].chars, ['o', ' ']);
        assert_eq!(mid_grid[6][6].chars, ['o', ' ']);
        assert_eq!(mid_grid[5][6].style, CellStyle::Touchdown);
    }

    #[test]
    fn period_advances_time_while_entering_command_and_on_empty_prompt() {
        let map = load_builtin_map("default").unwrap().unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(7));
        state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(8, 7),
            5,
            40,
            Destination::Exit(0),
            Destination::Exit(2),
            false,
        ));

        let mut input = CommandInput::new();
        let mut cursor = BeaconCursor::new(&state.map);
        let mut confirm_quit = false;
        let mut last_status = String::from("init");
        let stale_tick = Instant::now() - Duration::from_secs(10);
        let mut last_tick = stale_tick;
        let mut buf: Vec<u8> = Vec::new();

        // 1. Empty prompt: '.' advances clock and resets last_tick.
        assert!(!handle_key(
            KeyEvent::new(KeyCode::Char('.'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut None,
            &mut buf,
        )
        .unwrap());
        assert_eq!(state.clock, 1);
        assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(9, 7));
        assert!(last_tick > stale_tick);
        assert!(input.is_empty());

        // 2. Partial command ('a: turn '): '.' advances time while preserving the buffer.
        for ch in ['a', 't'] {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut cursor,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut None,
                &mut buf,
            )
            .unwrap();
        }
        assert_eq!(input.display_text(), "a: turn ");
        handle_key(
            KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut None,
            &mut buf,
        )
        .unwrap();
        assert!(input.help_hint.is_some());

        handle_key(
            KeyEvent::new(KeyCode::Char('.'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut None,
            &mut buf,
        )
        .unwrap();
        assert_eq!(state.clock, 2);
        assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(10, 7));
        assert_eq!(input.display_text(), "a: turn ");
        assert_eq!(input.selected_plane(), Some('a'));
        assert!(input.help_hint.is_none());

        // 3. Complete staged command ('a: turn 180 '): '.' advances time, live-updates -H preview,
        //    and clears stale errors so Enter executes against the plane's new position.
        handle_key(
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut None,
            &mut buf,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: turn 180 ");
        let opts_on = UiOptions {
            highlight_commands: true,
        };
        let prev_before = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_before.active_ray.unwrap().origin, Coord::new(10, 7));

        input.set_error("stale error");
        // Shift + '.' (e.g. AZERTY layouts) also advances time and clears stale error.
        handle_key(
            KeyEvent::new(KeyCode::Char('.'), KeyModifiers::SHIFT),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut None,
            &mut buf,
        )
        .unwrap();
        assert_eq!(state.clock, 3);
        assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(11, 7));
        assert_eq!(input.display_text(), "a: turn 180 ");
        assert!(input.error_message.is_none());

        let prev_after = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_after.active_ray.unwrap().origin, Coord::new(11, 7));

        // Pressing Enter now executes the staged command rather than clearing the buffer.
        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut None,
            &mut buf,
        )
        .unwrap();
        assert!(input.is_empty());
        assert_eq!(
            state.find_plane('a').unwrap().heading_cmd,
            HeadingCommand::TurnTo(Direction::SOUTH)
        );
        assert_eq!(last_status, "Sent: a: turn 180 ");

        // 4. Works in classic mode (-c) as well.
        state.classic_mode = true;
        input = CommandInput::new().with_classic_mode(true);
        handle_key(
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut None,
            &mut buf,
        )
        .unwrap();
        handle_key(
            KeyEvent::new(KeyCode::Char('.'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut None,
            &mut buf,
        )
        .unwrap();
        assert_eq!(state.clock, 4);
        assert_eq!(input.display_text(), "a: ");
    }

    #[test]
    fn period_respects_modifiers_quit_prompt_and_beacon_mode() {
        let map = load_builtin_map("default").unwrap().unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(7));
        state.beacon_credits = 1;
        let mut input = CommandInput::new();
        let mut cursor = BeaconCursor::new(&state.map);
        let mut confirm_quit = false;
        let mut last_status = String::from("init");
        let mut last_tick = Instant::now();
        let mut buf: Vec<u8> = Vec::new();

        // Alt+. and Ctrl+. do not advance time.
        handle_key(
            KeyEvent::new(KeyCode::Char('.'), KeyModifiers::ALT),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut None,
            &mut buf,
        )
        .unwrap();
        handle_key(
            KeyEvent::new(KeyCode::Char('.'), KeyModifiers::CONTROL),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut None,
            &mut buf,
        )
        .unwrap();
        assert_eq!(state.clock, 0);

        // During quit confirmation, '.' cancels the prompt without advancing time.
        confirm_quit = true;
        assert!(!handle_key(
            KeyEvent::new(KeyCode::Char('.'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut None,
            &mut buf,
        )
        .unwrap());
        assert!(!confirm_quit);
        assert_eq!(state.clock, 0);

        // During beacon-placement mode, '.' does not advance time.
        cursor.activate(&mut buf).unwrap();
        handle_key(
            KeyEvent::new(KeyCode::Char('.'), KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut None,
            &mut buf,
        )
        .unwrap();
        assert!(cursor.active);
        assert_eq!(state.clock, 0);
    }

    #[test]
    fn status_bar_shows_contextual_tick_hint() {
        let map = load_builtin_map("default").unwrap().unwrap();
        let state = GameState::new_empty(map, Rng::from_seed(7));
        let mut input = CommandInput::new();
        let cursor = BeaconCursor::new(&state.map);
        let tick_interval = Duration::from_secs(5);
        let last_tick = Instant::now();

        let mut empty_out = Vec::new();
        draw_screen_with_size(
            &mut empty_out,
            100,
            30,
            &state,
            &input,
            cursor,
            false,
            "ok",
            tick_interval,
            last_tick,
            UiOptions::default(),
        )
        .unwrap();
        let empty_str = String::from_utf8(empty_out).unwrap();
        assert!(empty_str.contains("./Enter tick"));

        input.push_char('a');
        let mut typing_out = Vec::new();
        draw_screen_with_size(
            &mut typing_out,
            100,
            30,
            &state,
            &input,
            cursor,
            false,
            "ok",
            tick_interval,
            last_tick,
            UiOptions::default(),
        )
        .unwrap();
        let typing_str = String::from_utf8(typing_out).unwrap();
        assert!(typing_str.contains("| . tick"));
        assert!(!typing_str.contains("./Enter tick"));
    }

    #[test]
    fn status_bar_reports_auto_ignored_commands() {
        let submit = |keys: &str,
                      state: &mut GameState,
                      input: &mut CommandInput,
                      cursor: &mut BeaconCursor,
                      last_status: &mut String| {
            let mut confirm_quit = false;
            let mut last_tick = Instant::now();
            let mut buf = Vec::new();
            for ch in keys.chars() {
                handle_key(
                    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                    state,
                    input,
                    cursor,
                    &mut confirm_quit,
                    last_status,
                    &mut last_tick,
                    &mut None,
                    &mut buf,
                )
                .unwrap();
            }
            handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                state,
                input,
                cursor,
                &mut confirm_quit,
                last_status,
                &mut last_tick,
                &mut None,
                &mut buf,
            )
            .unwrap();
        };

        let map = load_builtin_map("default").unwrap().unwrap();

        // 0. Default mode (without -i) never auto-ignores, auto-unmarks, or shows tags.
        let mut default_state = GameState::new_empty(map.clone(), Rng::from_seed(7));
        default_state.airborne.push(make_plane(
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
        let mut default_input = CommandInput::new();
        let mut default_cursor = BeaconCursor::new(&default_state.map);
        let mut default_status = String::new();
        submit(
            "aa9",
            &mut default_state,
            &mut default_input,
            &mut default_cursor,
            &mut default_status,
        );
        assert_eq!(default_status, "Sent: a: altitude 9000 feet");
        assert_eq!(
            default_state.find_plane('a').unwrap().status,
            PlaneStatus::Marked
        );
        submit(
            "atx@b0",
            &mut default_state,
            &mut default_input,
            &mut default_cursor,
            &mut default_status,
        );
        assert_eq!(default_status, "Sent: a: turn 180 at beacon #0");
        assert_eq!(
            default_state.find_plane('a').unwrap().status,
            PlaneStatus::Marked
        );

        let mut state = GameState::new_empty(map.clone(), Rng::from_seed(7)).with_auto_ignore(true);
        // Plane 'a' heading EAST at (10, 7), alt 7 -> straight toward Exit 2 at (29, 7).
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
        let mut last_status = String::new();

        // 1. Off-course altitude change uses normal "Sent:" status.
        submit("aa8", &mut state, &mut input, &mut cursor, &mut last_status);
        assert_eq!(last_status, "Sent: a: altitude 8000 feet");

        // 2. Putting plane on safe exit course reports "Sent (auto-ignored):" and renders in bottom bar.
        submit("aa9", &mut state, &mut input, &mut cursor, &mut last_status);
        assert_eq!(last_status, "Sent (auto-ignored): a: altitude 9000 feet");
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Ignored);

        let mut rendered = Vec::new();
        draw_screen_with_size(
            &mut rendered,
            100,
            30,
            &state,
            &input,
            cursor,
            false,
            &last_status,
            Duration::from_secs(5),
            Instant::now(),
            UiOptions::default(),
        )
        .unwrap();
        let rendered_str = String::from_utf8(rendered).unwrap();
        assert!(rendered_str.contains("Sent (auto-ignored): a: altitude 9000 feet"));

        // 3. Re-submitting no-op "aa9" while already safe & Ignored uses normal "Sent:" status.
        submit("aa9", &mut state, &mut input, &mut cursor, &mut last_status);
        assert_eq!(last_status, "Sent: a: altitude 9000 feet");

        // 4. Explicit "ai" (Ignore) and "au" (Unmark) use normal "Sent:" status.
        submit("am", &mut state, &mut input, &mut cursor, &mut last_status);
        assert_eq!(last_status, "Sent: a: mark");
        submit("ai", &mut state, &mut input, &mut cursor, &mut last_status);
        assert_eq!(last_status, "Sent: a: ignore");
        submit("au", &mut state, &mut input, &mut cursor, &mut last_status);
        assert_eq!(last_status, "Sent: a: unmark");

        // 5. Off-course delayed command on a Marked plane reports "Sent (auto-unmarked):"
        //    and renders in bottom bar; re-issuing while already Unmarked uses normal "Sent:".
        //    Plane 'a' at (10, 7) heading EAST toward Beacon 0 at (12, 7), alt 7.
        submit("aa7", &mut state, &mut input, &mut cursor, &mut last_status);
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);
        submit(
            "atx@b0",
            &mut state,
            &mut input,
            &mut cursor,
            &mut last_status,
        );
        assert_eq!(
            last_status,
            "Sent (auto-unmarked): a: turn 180 at beacon #0"
        );
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Unmarked);

        let mut unmark_rendered = Vec::new();
        draw_screen_with_size(
            &mut unmark_rendered,
            100,
            30,
            &state,
            &input,
            cursor,
            false,
            &last_status,
            Duration::from_secs(5),
            Instant::now(),
            UiOptions::default(),
        )
        .unwrap();
        assert!(String::from_utf8(unmark_rendered)
            .unwrap()
            .contains("Sent (auto-unmarked): a: turn 180 at beacon #0"));

        // Changing delayed turn while already Unmarked does not re-report auto-unmarked.
        submit(
            "atw@b0",
            &mut state,
            &mut input,
            &mut cursor,
            &mut last_status,
        );
        assert_eq!(last_status, "Sent: a: turn 0 at beacon #0");

        // Off-course altitude change while Unmarked with pending delay stays Unmarked with normal "Sent:".
        submit("aa6", &mut state, &mut input, &mut cursor, &mut last_status);
        assert_eq!(last_status, "Sent: a: altitude 6000 feet");
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Unmarked);

        // 6. Classic mode overrides -i and never reports auto-ignored or auto-unmarked.
        let mut classic_state = GameState::new_empty(map, Rng::from_seed(7))
            .with_auto_ignore(true)
            .with_classic_mode(true);
        assert!(!classic_state.auto_ignore_enabled());
        classic_state.airborne.push(make_plane(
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
        let mut classic_input = CommandInput::new().with_classic_mode(true);
        let mut classic_cursor = BeaconCursor::new(&classic_state.map);
        let mut classic_status = String::new();
        submit(
            "aa9",
            &mut classic_state,
            &mut classic_input,
            &mut classic_cursor,
            &mut classic_status,
        );
        assert_eq!(classic_status, "Sent: a: altitude 9000 feet");
        assert_eq!(
            classic_state.find_plane('a').unwrap().status,
            PlaneStatus::Marked
        );
        submit(
            "atx@b0",
            &mut classic_state,
            &mut classic_input,
            &mut classic_cursor,
            &mut classic_status,
        );
        assert_eq!(classic_status, "Sent: a: turn 180 at beacon #0");
        assert_eq!(
            classic_state.find_plane('a').unwrap().status,
            PlaneStatus::Marked
        );
    }

    #[test]
    fn command_preview_handles_delayed_before_and_after_offsets() {
        use crate::types::DelayedCommand;

        // 12x10 map: beacon *0 at (6, 4), beacon *1 at (10, 4) (adjacent to east border),
        // airport ^0 at (6, 7), exit 0 at (0, 4) heading E, exit 1 at (11, 4) heading W,
        // exit 2 at (5, 0) heading S, exit 3 at (7, 9) heading N.
        let map_src = "\
update = 5;
newplane = 10;
width = 12;
height = 10;
exit: (0 4 d) (11 4 a) (5 0 x) (7 9 w);
beacon: (6 4) (10 4);
airport: (6 7 w);
";
        let map = crate::map::parse_map("offset_preview", map_src).unwrap();
        let mut state = GameState::new_empty(map, Rng::from_seed(11));
        state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(2, 4),
            5,
            40,
            Destination::Exit(0),
            Destination::Exit(2),
            false,
        ));
        let cursor = BeaconCursor::new(&state.map);
        let opts_on = UiOptions {
            highlight_commands: true,
        };
        let mut input = CommandInput::new();

        // 1. Active preview: turn NORTH 1 before beacon #0 (trigger at (5, 4)) and 2 before ((4, 4)).
        for ch in ['a', 't', 'w', '@', 'b', '0'] {
            assert!(input.push_char(ch));
        }
        assert!(!input.push_char('b'));
        assert!(!input.push_char('a'));
        assert!(input.adjust_delay_offset(-1));
        let prev_before = command_preview(&state, &input, cursor, false, opts_on);
        let grid_before = build_radar_cells(&state, Some('a'), &prev_before);
        // Referenced beacon *0 stays highlighted bold red.
        assert_eq!(grid_before[4][6].style, CellStyle::PreviewTarget);
        // Approach ray draws inclusively onto shifted trigger cell (5, 4) in magenta.
        assert_eq!(grid_before[4][3].style, CellStyle::ExistingLine);
        assert_eq!(grid_before[4][4].style, CellStyle::ExistingLine);
        assert_eq!(grid_before[4][5].style, CellStyle::ExistingLine);
        assert_eq!(grid_before[4][5].chars, ['-', '-']);
        // Outgoing turn ray starts NORTH from (5, 4) in bright red.
        assert_eq!(grid_before[3][5].style, CellStyle::PreviewLine);
        assert_eq!(grid_before[3][5].chars, ['|', ' ']);
        assert_eq!(grid_before[1][5].style, CellStyle::PreviewLine);
        // Cells north of beacon itself (6, 3) are untouched.
        assert_eq!(grid_before[3][6].style, CellStyle::EmptyDot);

        // Decrement again -> 2 before beacon #0 (trigger at (4, 4)).
        assert!(input.adjust_delay_offset(-1));
        let prev_before2 = command_preview(&state, &input, cursor, false, opts_on);
        let grid_before2 = build_radar_cells(&state, Some('a'), &prev_before2);
        assert_eq!(grid_before2[4][6].style, CellStyle::PreviewTarget);
        assert_eq!(grid_before2[4][4].style, CellStyle::ExistingLine);
        assert_eq!(grid_before2[3][4].style, CellStyle::PreviewLine);
        assert_eq!(grid_before2[3][4].chars, ['|', ' ']);
        assert_eq!(grid_before2[3][5].style, CellStyle::EmptyDot);

        // Scrubbing Down past the plane's current position (5 before -> (1, 4), behind plane at (2, 4))
        // suppresses the invalid outgoing red ray while keeping the beacon highlighted.
        assert!(input.adjust_delay_offset(-3));
        let prev_behind = command_preview(&state, &input, cursor, false, opts_on);
        assert!(prev_behind.active_ray.is_none());
        assert_eq!(prev_behind.active_delay_target, Some(NavTarget::Beacon(0)));

        // 2. Active preview: turn NORTH 1 after (7, 4) and 2 after (8, 4) beacon #0.
        input.backspace();
        assert!(input.adjust_delay_offset(1));
        let prev_after = command_preview(&state, &input, cursor, false, opts_on);
        let grid_after = build_radar_cells(&state, Some('a'), &prev_after);
        assert_eq!(grid_after[4][6].style, CellStyle::PreviewTarget);
        // Approach ray continues past beacon *0 onto trigger cell (7, 4).
        assert_eq!(grid_after[4][5].style, CellStyle::ExistingLine);
        assert_eq!(grid_after[4][7].style, CellStyle::ExistingLine);
        assert_eq!(grid_after[4][7].chars, ['-', '-']);
        // Outgoing turn ray starts NORTH from (7, 4).
        assert_eq!(grid_after[3][7].style, CellStyle::PreviewLine);
        assert_eq!(grid_after[3][7].chars, ['|', ' ']);

        assert!(input.adjust_delay_offset(1));
        let prev_after2 = command_preview(&state, &input, cursor, false, opts_on);
        let grid_after2 = build_radar_cells(&state, Some('a'), &prev_after2);
        assert_eq!(grid_after2[4][8].style, CellStyle::ExistingLine);
        assert_eq!(grid_after2[3][8].style, CellStyle::PreviewLine);
        assert_eq!(grid_after2[3][8].chars, ['|', ' ']);

        // 3. Active preview: TurnTowards exit #2 (5, 0) 1 before beacon #0 -> aims straight NORTH from (5, 4).
        input.clear();
        for ch in ['a', 't', 't', 'e', '2', '@', 'b', '0'] {
            assert!(input.push_char(ch));
        }
        assert!(input.adjust_delay_offset(-1));
        let prev_tt = command_preview(&state, &input, cursor, false, opts_on);
        let grid_tt = build_radar_cells(&state, Some('a'), &prev_tt);
        assert_eq!(grid_tt[4][6].style, CellStyle::PreviewTarget);
        assert_eq!(grid_tt[0][5].style, CellStyle::PreviewTarget);
        assert_eq!(grid_tt[4][5].style, CellStyle::ExistingLine);
        assert_eq!(grid_tt[3][5].style, CellStyle::PreviewLine);
        assert_eq!(grid_tt[3][5].chars, ['|', ' ']);

        // 4. Active preview: Circle right 1 before beacon #0 -> shifted trigger cell (5, 4) drawn as red 'o '.
        input.clear();
        for ch in ['a', 'c', 'r', '@', 'b', '0'] {
            assert!(input.push_char(ch));
        }
        assert!(input.adjust_delay_offset(-1));
        let prev_circ = command_preview(&state, &input, cursor, false, opts_on);
        let grid_circ = build_radar_cells(&state, Some('a'), &prev_circ);
        assert_eq!(grid_circ[4][6].style, CellStyle::PreviewTarget);
        assert_eq!(grid_circ[4][3].style, CellStyle::ExistingLine);
        // Heading East + Right circle: (5,4) -> S (5,5) -> W (4,5) -> N (4,4).
        assert_eq!(grid_circ[4][5].chars, ['o', ' ']);
        assert_eq!(grid_circ[4][5].style, CellStyle::PreviewLine);
        assert_eq!(grid_circ[5][5].chars, ['o', ' ']);
        assert_eq!(grid_circ[5][5].style, CellStyle::PreviewLine);
        assert_eq!(grid_circ[5][4].chars, ['o', ' ']);
        assert_eq!(grid_circ[5][4].style, CellStyle::PreviewLine);
        assert_eq!(grid_circ[4][4].chars, ['o', ' ']);
        assert_eq!(grid_circ[4][4].style, CellStyle::PreviewLine);

        // 5. Out-of-bounds trigger cell (1 after beacon *1 at (10, 4) = border (11, 4)):
        // suppresses outgoing red ray instead of drawing along the border.
        input.clear();
        for ch in ['a', 't', 'w', '@', 'b', '1'] {
            assert!(input.push_char(ch));
        }
        assert!(input.adjust_delay_offset(1));
        let prev_oob = command_preview(&state, &input, cursor, false, opts_on);
        assert!(prev_oob.active_ray.is_none());
        assert_eq!(prev_oob.active_delay_target, Some(NavTarget::Beacon(1)));

        // 6. Existing queued delayed before/after commands render in magenta.
        state.airborne[0].delayed = Some(DelayedCommand {
            trigger: DelayTrigger::new(DelayLocation::Beacon(0), DelayOffset::before(2)),
            action: HeadingCommand::TurnTo(Direction::NORTH),
        });
        input.clear();
        assert!(input.push_char('a'));
        let prev_existing = command_preview(&state, &input, cursor, false, opts_on);
        let grid_existing = build_radar_cells(&state, Some('a'), &prev_existing);
        assert_eq!(grid_existing[4][6].style, CellStyle::ExistingTarget);
        assert_eq!(grid_existing[4][4].style, CellStyle::ExistingLine);
        assert_eq!(grid_existing[3][4].style, CellStyle::ExistingLine);

        // Existing queued delayed circle with offset + touchdown right back on trigger cell (step 4).
        state.airborne[0].pos = Coord::new(3, 4);
        state.airborne[0].altitude = 6; // 2 steps to (5,4) + 4 circle steps back to (5,4)
        state.airborne[0].target_altitude = 0;
        state.airborne[0].delayed = Some(DelayedCommand {
            trigger: DelayTrigger::before(DelayLocation::Beacon(0)),
            action: HeadingCommand::Circle(CircleDir::Right),
        });
        let prev_circ_td = command_preview(&state, &input, cursor, false, opts_on);
        let grid_circ_td = build_radar_cells(&state, Some('a'), &prev_circ_td);
        assert_eq!(grid_circ_td[4][5].chars, ['>', '<']);
        assert_eq!(grid_circ_td[4][5].style, CellStyle::Touchdown);

        // 7. Interactive Up/Down arrow keys adjust location offsets by 1 space (including on props)
        //    and submit reports the rewritten multi-step preposition in status bar.
        state.airborne[0].pos = Coord::new(2, 4);
        state.airborne[0].altitude = 5;
        state.airborne[0].target_altitude = 5;
        state.airborne[0].delayed = None;
        input.clear();
        let mut cursor_mut = cursor;
        let mut confirm_quit = false;
        let mut last_status = String::new();
        let mut last_tick = Instant::now();
        let mut ff = None;
        let mut sink = Vec::new();
        for ch in ['a', 't', 'w', '@', 'b', '0'] {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut cursor_mut,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut ff,
                &mut sink,
            )
            .unwrap();
        }
        // Down x3 -> 3 before, then Up x1 -> 2 before; Alt+Down is ignored.
        for code in [KeyCode::Down, KeyCode::Down, KeyCode::Down, KeyCode::Up] {
            handle_key(
                KeyEvent::new(code, KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut cursor_mut,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut ff,
                &mut sink,
            )
            .unwrap();
        }
        handle_key(
            KeyEvent::new(KeyCode::Down, KeyModifiers::ALT),
            &mut state,
            &mut input,
            &mut cursor_mut,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor_mut,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(last_status, "Sent: a: turn 0 2 before beacon #0");
        assert_eq!(
            state.find_plane('a').unwrap().info_command_string(),
            "0 @ b0-2"
        );

        // Prop planes still step location offsets by 1 cell per Up/Down press (not 2).
        state.airborne[0].kind = PlaneKind::Prop;
        state.airborne[0].delayed = None;
        for ch in ['a', 't', 'w', '@', 'b', '0'] {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut cursor_mut,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut ff,
                &mut sink,
            )
            .unwrap();
        }
        handle_key(
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor_mut,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: turn 0 1 after beacon #0");
        handle_key(
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor_mut,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: turn 0 2 after beacon #0");
        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor_mut,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(last_status, "Sent: a: turn 0 2 after beacon #0");
        assert_eq!(
            state.find_plane('a').unwrap().info_command_string(),
            "0 @ b0+2"
        );
    }

    #[test]
    fn command_preview_and_ui_handle_tick_and_altitude_delays() {
        let map_src = "\
            update = 5; newplane = 10; width = 14; height = 10;\n\
            exit: (0 4 d) (13 4 a) (6 0 x) (6 9 w);\n\
            beacon: (7 4);\n\
            airport: (10 4 d);\n";
        let map = parse_map("tick_ui_preview", map_src).unwrap();
        let cursor = BeaconCursor::new(&map);
        let opts_on = UiOptions {
            highlight_commands: true,
        };

        let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1));
        state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(4, 4),
            3,
            40,
            Destination::Airport(0),
            Destination::Airport(0),
            false,
        ));
        let mut ground_plane = make_plane(
            1,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(10, 4),
            0,
            40,
            Destination::Airport(0),
            Destination::Exit(1),
            true,
        );
        ground_plane.origin = Destination::Airport(0);
        state.ground.push(ground_plane);

        // 1. Live `-H` touchdown preview on `aa0@3` lights up Airport 0 (10,4) in Touchdown style!
        //    (4,4) alt 3 heading East: 3 moves at alt 3 -> (7,4), then 3 moves descending -> (10,4) Airport 0!
        let mut input = CommandInput::new();
        for ch in ['a', 'a', '0', '@', '3'] {
            assert!(input.push_char(ch));
        }
        let prev_alt_tick = command_preview(&state, &input, cursor, false, opts_on);
        let grid_alt_tick = build_radar_cells(&state, Some('a'), &prev_alt_tick);
        assert_eq!(grid_alt_tick[4][10].chars, ['>', '0']);
        assert_eq!(grid_alt_tick[4][10].style, CellStyle::Touchdown);
        assert_eq!(grid_alt_tick[4][11].style, CellStyle::EmptyDot);

        // Changing to `aa0@4` slides the touchdown marker 1 space right to (11,4) `><`.
        input.backspace();
        assert!(input.push_char('4'));
        let prev_alt_4 = command_preview(&state, &input, cursor, false, opts_on);
        let grid_alt_4 = build_radar_cells(&state, Some('a'), &prev_alt_4);
        assert_eq!(grid_alt_4[4][11].chars, ['>', '<']);
        assert_eq!(grid_alt_4[4][11].style, CellStyle::Touchdown);

        // 2. Live `-H` preview on beacon-delayed altitude `aa0@b0`:
        //    highlights Beacon 0 (7,4) in bold reverse Red (`PreviewAltitude`) AND Airport 0 (10,4) in Touchdown style!
        input.clear();
        for ch in ['a', 'a', '0', '@', 'b', '0'] {
            assert!(input.push_char(ch));
        }
        let prev_alt_bcn = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_alt_bcn.active_delay_target, Some(NavTarget::Beacon(0)));
        let grid_alt_bcn = build_radar_cells(&state, Some('a'), &prev_alt_bcn);
        assert_eq!(grid_alt_bcn[4][7].chars, ['*', '0']);
        assert_eq!(grid_alt_bcn[4][7].style, CellStyle::PreviewAltitude);
        assert_eq!(grid_alt_bcn[4][10].style, CellStyle::Touchdown);

        // 3. Pending tick-delayed turn `atw@2` draws 2-step Magenta approach to (6,4) and Red NORTH ray from (6,4).
        input.clear();
        for ch in ['a', 't', 'w', '@', '2'] {
            assert!(input.push_char(ch));
        }
        let prev_turn_2 = command_preview(&state, &input, cursor, false, opts_on);
        let grid_turn_2 = build_radar_cells(&state, Some('a'), &prev_turn_2);
        assert_eq!(grid_turn_2[4][5].style, CellStyle::ExistingLine);
        assert_eq!(grid_turn_2[4][6].style, CellStyle::ExistingLine);
        assert_eq!(grid_turn_2[3][6].chars, ['|', ' ']);
        assert_eq!(grid_turn_2[3][6].style, CellStyle::PreviewLine);
        assert_eq!(grid_turn_2[4][7].style, CellStyle::Beacon); // Ray does not continue East past (6,4)

        // 4. Existing queued tick-delayed turn renders in Magenta; existing circling + tick-delayed exit renders both.
        state.airborne[0].heading_cmd = HeadingCommand::Circle(CircleDir::Right);
        state.airborne[0].delayed = Some(DelayedCommand {
            trigger: DelayTrigger::after_ticks(2),
            action: HeadingCommand::TurnTo(Direction::NORTH),
        });
        input.clear();
        assert!(input.push_char('a'));
        let prev_circ_exit = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_circ_exit.existing_circles.len(), 1);
        assert_eq!(prev_circ_exit.existing_circles[0].max_steps, Some(2));
        assert_eq!(prev_circ_exit.existing_rays.len(), 1);
        assert_eq!(prev_circ_exit.existing_rays[0].origin, Coord::new(3, 5));
        assert_eq!(prev_circ_exit.existing_rays[0].dir, Direction::NORTH);

        // 5. Prop plane parity in `-H`: at even clock 0, `atw@1` takes 0 moves during tick 1 -> red ray starts at (4,4).
        state.airborne[0].kind = PlaneKind::Prop;
        state.airborne[0].heading_cmd = HeadingCommand::Maintain;
        state.airborne[0].delayed = None;
        input.clear();
        for ch in ['a', 't', 'w', '@', '1'] {
            assert!(input.push_char(ch));
        }
        let prev_prop_even = command_preview(&state, &input, cursor, false, opts_on);
        assert!(prev_prop_even.existing_rays.is_empty());
        assert_eq!(prev_prop_even.active_ray.unwrap().origin, Coord::new(4, 4));
        // At odd clock 1, `atw@1` moves 1 step on even tick 2 -> red ray starts at (5,4).
        state.clock = 1;
        let prev_prop_odd = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(prev_prop_odd.existing_rays.len(), 1);
        assert_eq!(prev_prop_odd.active_ray.unwrap().origin, Coord::new(5, 4));

        // 6. Ground delayed takeoff renders `a7 @ 3t` in info pane, and `-i` status bar reports auto-ignored.
        state.clock = 0;
        state.airborne[0].kind = PlaneKind::Jet;
        state.auto_ignore = true;
        state
            .apply_command('b', CommandInput::parse_str("ba7@3").unwrap().1)
            .unwrap();
        let mut rendered = Vec::new();
        draw_screen_with_size(
            &mut rendered,
            80,
            24,
            &state,
            &CommandInput::new(),
            cursor,
            false,
            "Ready",
            Duration::from_secs(5),
            Instant::now(),
            opts_on,
        )
        .unwrap();
        let rendered_str = String::from_utf8(rendered).unwrap();
        assert!(rendered_str.contains("b0 E1: a7 @ 3t"));

        // Submit `aa0@3` interactively -> status bar reports `Sent (auto-ignored): a: altitude 0000 feet after 3 ticks`.
        input.clear();
        let mut cursor_mut = cursor;
        let mut confirm_quit = false;
        let mut last_status = String::new();
        let mut last_tick = Instant::now();
        let mut ff = None;
        let mut sink = Vec::new();
        for ch in ['a', 'a', '0', '@', '3'] {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut cursor_mut,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut ff,
                &mut sink,
            )
            .unwrap();
        }
        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor_mut,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(
            last_status,
            "Sent (auto-ignored): a: altitude 0000 feet after 3 ticks"
        );
    }

    #[test]
    fn command_preview_marks_delayed_altitude_start_cells_and_ansi_utf8() {
        let map_src = "\
            update = 5; newplane = 10; width = 14; height = 10;\n\
            exit: (0 4 d) (13 4 a) (6 0 x) (6 9 w);\n\
            beacon: (7 4);\n\
            airport: (10 4 d);\n";
        let map = parse_map("alt_start_marker", map_src).unwrap();
        let cursor = BeaconCursor::new(&map);
        let opts_on = UiOptions {
            highlight_commands: true,
        };

        let mut state = GameState::new_empty(map, Rng::from_seed(1));
        state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(4, 4),
            3,
            40,
            Destination::Airport(0),
            Destination::Airport(0),
            false,
        ));

        // 1. Pending tick-delayed descent to 0 (`aa0@4`): marks `(8,4)` with `↓0` in bold reverse Red
        //    and `(11,4)` with `><` in Touchdown style (no `=0` completion marker when landing!).
        let mut input = CommandInput::new();
        for ch in ['a', 'a', '0', '@', '4'] {
            assert!(input.push_char(ch));
        }
        let prev_desc = command_preview(&state, &input, cursor, false, opts_on);
        assert!(prev_desc.active_altitude_end.is_none());
        let grid_desc = build_radar_cells(&state, Some('a'), &prev_desc);
        assert_eq!(grid_desc[4][8].chars, ['↓', '0']);
        assert_eq!(grid_desc[4][8].style, CellStyle::PreviewAltitude);
        assert_eq!(grid_desc[4][11].chars, ['>', '<']);
        assert_eq!(grid_desc[4][11].style, CellStyle::Touchdown);

        // 2. Pending tick-delayed climb (`aac2@2`) marks `(6,4)` with `↑5` AND `(8,4)` with `=5`;
        //    unchanged (`aa3@2`) marks `→3` at `(6,4)` with no completion marker.
        input.clear();
        for ch in ['a', 'a', 'c', '2', '@', '2'] {
            assert!(input.push_char(ch));
        }
        let prev_climb = command_preview(&state, &input, cursor, false, opts_on);
        let grid_climb = build_radar_cells(&state, Some('a'), &prev_climb);
        assert_eq!(grid_climb[4][6].chars, ['↑', '5']);
        assert_eq!(grid_climb[4][6].style, CellStyle::PreviewAltitude);
        assert_eq!(grid_climb[4][8].chars, ['=', '5']);
        assert_eq!(grid_climb[4][8].style, CellStyle::PreviewAltitude);

        input.clear();
        for ch in ['a', 'a', '3', '@', '2'] {
            assert!(input.push_char(ch));
        }
        let prev_same = command_preview(&state, &input, cursor, false, opts_on);
        assert!(prev_same.active_altitude_end.is_none());
        let grid_same = build_radar_cells(&state, Some('a'), &prev_same);
        assert_eq!(grid_same[4][6].chars, ['→', '3']);
        assert_eq!(grid_same[4][6].style, CellStyle::PreviewAltitude);

        // 3. Pending beacon-offset delayed altitude (`aa0@b0` + Down) marks `(6,4)` with `↓0`
        //    (`PreviewAltitude`) while keeping Beacon 0 `(7,4)` highlighted as `PreviewTarget`
        //    (and no `=0` since landing).
        input.clear();
        for ch in ['a', 'a', '0', '@', 'b', '0'] {
            assert!(input.push_char(ch));
        }
        assert!(input.adjust_delay_offset(-1));
        let prev_b0b = command_preview(&state, &input, cursor, false, opts_on);
        assert!(prev_b0b.active_altitude_end.is_none());
        let grid_b0b = build_radar_cells(&state, Some('a'), &prev_b0b);
        assert_eq!(grid_b0b[4][6].chars, ['↓', '0']);
        assert_eq!(grid_b0b[4][6].style, CellStyle::PreviewAltitude);
        assert_eq!(grid_b0b[4][7].chars, ['*', '0']);
        assert_eq!(grid_b0b[4][7].style, CellStyle::PreviewTarget);

        // Decrement again -> 2 before Beacon 0 marks `(5,4)` with `↓0`.
        assert!(input.adjust_delay_offset(-1));
        let prev_b0b2 = command_preview(&state, &input, cursor, false, opts_on);
        let grid_b0b2 = build_radar_cells(&state, Some('a'), &prev_b0b2);
        assert_eq!(grid_b0b2[4][5].chars, ['↓', '0']);
        assert_eq!(grid_b0b2[4][5].style, CellStyle::PreviewAltitude);

        // 4. Queued delayed altitude renders BOTH start (`↑5`) and completion (`=5`) in Magenta
        //    (`ExistingAltitude`), tracks a pending turn live, and hides on immediate `aa0` / `aa3`.
        state
            .apply_command('a', CommandInput::parse_str("aac2@2").unwrap().1)
            .unwrap();
        input.clear();
        assert!(input.push_char('a'));
        let prev_queued = command_preview(&state, &input, cursor, false, opts_on);
        let grid_queued = build_radar_cells(&state, Some('a'), &prev_queued);
        assert_eq!(grid_queued[4][6].chars, ['↑', '5']);
        assert_eq!(grid_queued[4][6].style, CellStyle::ExistingAltitude);
        assert_eq!(grid_queued[4][8].chars, ['=', '5']);
        assert_eq!(grid_queued[4][8].style, CellStyle::ExistingAltitude);

        // Pending immediate turn SOUTH (`atx`) shifts the queued `@2` start to `(4,6)` and completion to `(4,8)`!
        assert!(input.push_char('t'));
        assert!(input.push_char('x'));
        let prev_turn = command_preview(&state, &input, cursor, false, opts_on);
        let grid_turn = build_radar_cells(&state, Some('a'), &prev_turn);
        assert_eq!(grid_turn[6][4].chars, ['↑', '5']);
        assert_eq!(grid_turn[6][4].style, CellStyle::ExistingAltitude);
        assert_eq!(grid_turn[8][4].chars, ['=', '5']);
        assert_eq!(grid_turn[8][4].style, CellStyle::ExistingAltitude);

        // Pending immediate landing (`aa0`) hides both old start and completion markers.
        input.clear();
        for ch in ['a', 'a', '0'] {
            assert!(input.push_char(ch));
        }
        let prev_imm_alt = command_preview(&state, &input, cursor, false, opts_on);
        assert!(prev_imm_alt.existing_altitude_start.is_none());
        assert!(prev_imm_alt.active_altitude_start.is_none());
        assert!(prev_imm_alt.existing_altitude_end.is_none());
        assert!(prev_imm_alt.active_altitude_end.is_none());

        // 5. Immediate climb (`aa5`) renders `=5` in bold reverse Red at `(6,4)`; immediate climb to 9
        //    from `(10,4)` alt 6 reaches 9 right on Exit 1 `(13,4)` and highlights Exit 1 in `PreviewAltitude`!
        input.clear();
        for ch in ['a', 'a', '5'] {
            assert!(input.push_char(ch));
        }
        let prev_imm_5 = command_preview(&state, &input, cursor, false, opts_on);
        let grid_imm_5 = build_radar_cells(&state, Some('a'), &prev_imm_5);
        assert_eq!(grid_imm_5[4][6].chars, ['=', '5']);
        assert_eq!(grid_imm_5[4][6].style, CellStyle::PreviewAltitude);

        // 6. ANSI UTF-8 rendering emits valid UTF-8 `↑5` + `=5` (ExistingAltitude) and `↓0` / `=5` (PreviewAltitude).
        input.clear();
        assert!(input.push_char('a'));
        let mut buf_existing = Vec::new();
        draw_screen_with_size(
            &mut buf_existing,
            80,
            24,
            &state,
            &input,
            cursor,
            false,
            "Ready",
            Duration::from_secs(5),
            Instant::now(),
            opts_on,
        )
        .unwrap();
        let out_existing = String::from_utf8(buf_existing).unwrap();
        assert!(out_existing.contains(&styled_radar_token(CellStyle::ExistingAltitude, "↑5")));
        assert!(out_existing.contains(&styled_radar_token(CellStyle::ExistingAltitude, "=5")));

        for ch in ['a', '0', '@', '4'] {
            assert!(input.push_char(ch));
        }
        let mut buf_active = Vec::new();
        draw_screen_with_size(
            &mut buf_active,
            80,
            24,
            &state,
            &input,
            cursor,
            false,
            "Ready",
            Duration::from_secs(5),
            Instant::now(),
            opts_on,
        )
        .unwrap();
        let out_active = String::from_utf8(buf_active).unwrap();
        assert!(out_active.contains(&styled_radar_token(CellStyle::PreviewAltitude, "↓0")));

        // 7. Reaching alt 9 right on Exit 1 `(13,4)` highlights Exit 1 in `PreviewAltitude` / `ExistingAltitude`.
        state.airborne[0].pos = Coord::new(10, 4);
        state.airborne[0].altitude = 6;
        state.airborne[0].target_altitude = 6;
        state.airborne[0].delayed_altitude = None;
        state.airborne[0].destination = Destination::Exit(1);
        input.clear();
        for ch in ['a', 'a', '9'] {
            assert!(input.push_char(ch));
        }
        let prev_exit = command_preview(&state, &input, cursor, false, opts_on);
        let grid_exit = build_radar_cells(&state, Some('a'), &prev_exit);
        assert_eq!(grid_exit[4][13].chars, ['1', ' ']);
        assert_eq!(grid_exit[4][13].style, CellStyle::PreviewAltitude);

        // Once committed, selecting `a` highlights Exit 1 in `ExistingAltitude`.
        state
            .apply_command('a', PlaneCommand::SetAltitude(9))
            .unwrap();
        input.clear();
        assert!(input.push_char('a'));
        let prev_exit_ex = command_preview(&state, &input, cursor, false, opts_on);
        let grid_exit_ex = build_radar_cells(&state, Some('a'), &prev_exit_ex);
        assert_eq!(grid_exit_ex[4][13].chars, ['1', ' ']);
        assert_eq!(grid_exit_ex[4][13].style, CellStyle::ExistingAltitude);
    }

    #[test]
    fn up_down_arrow_keys_adjust_tick_delay_and_slide_preview_live() {
        let map_src = "\
            update = 5; newplane = 10; width = 14; height = 9;\n\
            exit: (0 4 d) (13 4 a);\n\
            beacon: (7 4);\n\
            airport: (10 4 d);\n";
        let map = parse_map("arrow_delay", map_src).unwrap();
        let mut cursor = BeaconCursor::new(&map);
        let mut state = GameState::new_empty(map, Rng::from_seed(42));
        state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            PlaneStatus::Marked,
            Coord::new(4, 4),
            3,
            30,
            Destination::Exit(0),
            Destination::Airport(0),
            false,
        ));

        let opts_on = UiOptions {
            highlight_commands: true,
        };
        let mut input = CommandInput::new();
        let mut confirm_quit = false;
        let mut last_status = String::new();
        let mut last_tick = Instant::now();
        let mut ff = None;
        let mut sink = Vec::new();

        // Type immediate `aa0`, then press Up 3 times to scrub `aa0` -> `@1` -> `@2` -> `@3`.
        for ch in ['a', 'a', '0'] {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut cursor,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut ff,
                &mut sink,
            )
            .unwrap();
        }
        assert_eq!(input.display_text(), "a: altitude 0000 feet");

        // Down at immediate command is a no-op; Alt+Up is ignored.
        handle_key(
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: altitude 0000 feet");
        handle_key(
            KeyEvent::new(KeyCode::Up, KeyModifiers::ALT),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: altitude 0000 feet");

        // Up 1 -> after 1 tick: start marker `↓0` at (5,4), touchdown `><` at (8,4).
        handle_key(
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: altitude 0000 feet after 1 tick");
        let prev1 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(
            prev1.active_altitude_start.map(|m| m.pos),
            Some(Coord::new(5, 4))
        );
        let grid1 = build_radar_cells(&state, Some('a'), &prev1);
        assert_eq!(grid1[4][5].chars, ['↓', '0']);
        assert_eq!(grid1[4][8].chars, ['>', '<']);

        // Up 2 -> after 2 ticks: start at (6,4), touchdown `><` at (9,4).
        handle_key(
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: altitude 0000 feet after 2 ticks");
        let prev2 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(
            prev2.active_altitude_start.map(|m| m.pos),
            Some(Coord::new(6, 4))
        );
        let grid2 = build_radar_cells(&state, Some('a'), &prev2);
        assert_eq!(grid2[4][6].chars, ['↓', '0']);
        assert_eq!(grid2[4][9].chars, ['>', '<']);

        // Up 3 -> after 3 ticks: start at (7,4), touchdown right on Airport 0 (10,4).
        handle_key(
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: altitude 0000 feet after 3 ticks");
        let prev3 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(
            prev3.active_altitude_start.map(|m| m.pos),
            Some(Coord::new(7, 4))
        );
        let grid3 = build_radar_cells(&state, Some('a'), &prev3);
        assert_eq!(grid3[4][7].chars, ['*', '0']);
        assert_eq!(grid3[4][7].style, CellStyle::PreviewAltitude);
        assert_eq!(grid3[4][10].style, CellStyle::Touchdown);

        // Down slides back to 2 ticks, then Alt+Down is ignored, then Enter submits `@2`.
        handle_key(
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: altitude 0000 feet after 2 ticks");
        handle_key(
            KeyEvent::new(KeyCode::Down, KeyModifiers::ALT),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: altitude 0000 feet after 2 ticks");

        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(last_status, "Sent: a: altitude 0000 feet after 2 ticks");
        assert_eq!(
            state.airborne[0]
                .delayed_altitude
                .map(|d| (d.action, d.trigger)),
            Some((
                crate::types::AltitudeAction::Set(0),
                DelayTrigger::after_ticks(2)
            ))
        );

        // Down from 1 tick returns cleanly to immediate command.
        for ch in ['a', 't', 'd'] {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut cursor,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut ff,
                &mut sink,
            )
            .unwrap();
        }
        handle_key(
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: turn 90 after 1 tick");
        handle_key(
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: turn 90 ");

        // Classic mode ignores Up/Down on commands.
        let mut classic_input = CommandInput::new().with_classic_mode(true);
        for ch in ['a', 't', 'd'] {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut state,
                &mut classic_input,
                &mut cursor,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut ff,
                &mut sink,
            )
            .unwrap();
        }
        handle_key(
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            &mut state,
            &mut classic_input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(classic_input.display_text(), "a: turn 90 ");

        // Prop planes increment/decrement by 2 ticks so each press shifts their preview by 1 cell.
        state.airborne[0].kind = PlaneKind::Prop;
        state.airborne[0].delayed_altitude = None;
        state.clock = 0;
        input.clear();
        for ch in ['a', 'a', '0'] {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut cursor,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut ff,
                &mut sink,
            )
            .unwrap();
        }
        // Even clock (0): immediate -> 2 (start at (5,4)) -> 4 (start at (6,4)) -> Down -> 2 -> Down -> immediate.
        handle_key(
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: altitude 0000 feet after 2 ticks");
        let prop_prev1 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(
            prop_prev1.active_altitude_start.map(|m| m.pos),
            Some(Coord::new(5, 4))
        );

        handle_key(
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: altitude 0000 feet after 4 ticks");
        let prop_prev2 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(
            prop_prev2.active_altitude_start.map(|m| m.pos),
            Some(Coord::new(6, 4))
        );

        // Odd clock (1): `@4` still projects 2 movement steps -> start at (6,4), Down -> `@2` -> (5,4).
        state.clock = 1;
        let prop_prev_odd2 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(
            prop_prev_odd2.active_altitude_start.map(|m| m.pos),
            Some(Coord::new(6, 4))
        );
        handle_key(
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: altitude 0000 feet after 2 ticks");
        let prop_prev_odd1 = command_preview(&state, &input, cursor, false, opts_on);
        assert_eq!(
            prop_prev_odd1.active_altitude_start.map(|m| m.pos),
            Some(Coord::new(5, 4))
        );

        handle_key(
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "a: altitude 0000 feet");

        // Ground prop plane also increments by 2 ticks.
        state.ground.push(make_plane(
            1,
            PlaneKind::Prop,
            PlaneStatus::Marked,
            Coord::new(10, 4),
            0,
            30,
            Destination::Airport(0),
            Destination::Exit(1),
            true,
        ));
        input.clear();
        for ch in ['b', 'a', '7'] {
            handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut state,
                &mut input,
                &mut cursor,
                &mut confirm_quit,
                &mut last_status,
                &mut last_tick,
                &mut ff,
                &mut sink,
            )
            .unwrap();
        }
        handle_key(
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            &mut state,
            &mut input,
            &mut cursor,
            &mut confirm_quit,
            &mut last_status,
            &mut last_tick,
            &mut ff,
            &mut sink,
        )
        .unwrap();
        assert_eq!(input.display_text(), "b: altitude 7000 feet after 2 ticks");
    }
}
