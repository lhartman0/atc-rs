use std::fmt;

use crate::map::{AirspaceMap, Beacon, MAX_OBJECTS};
use crate::rng::Rng;
use crate::types::{
    AirportCircleEntry, CircleDir, Coord, DelayLocation, DelayOffset, DelayTrigger, DelayedCommand,
    Destination, Direction, HeadingCommand, NavTarget, PlaneKind, PlaneStatus, MAX_DIR,
};

pub const MAX_ALTITUDE: i32 = 9;
pub const ENTRY_ALTITUDE: i32 = 7;
pub const EXIT_ALTITUDE: i32 = 9;
/// Minimum clearance distance (in grid cells and 1000-ft altitude units) required around
/// an exit before spawning a new plane there (matches classic BSD `too_close(p1, &p, 4)`).
pub const SPAWN_CLEARANCE: i32 = 4;
pub const LOW_FUEL_THRESHOLD: i32 = 15;
pub const MAX_PLANES: usize = 26;
/// Upper bound on ticks a single fast-forward-to-next-plane (`>`) may advance, guarding against
/// states where no plane can ever spawn.
pub const FAST_FORWARD_MAX_TICKS: u32 = 1000;
pub const INITIAL_BEACON_COST: u32 = 3;

/// Cumulative safe planes required to earn the next beacon credit (`earned_count` already earned).
///
/// Doubling increment starting at 3 (+3, +6, +12, +24, ...), giving cumulative
/// milestones at 3, 9, 21, 45, 93, ... (`3 * (2^n - 1)` for `n = earned_count + 1`).
pub const fn beacon_milestone(earned_count: u32) -> u32 {
    let shift = earned_count.saturating_add(1);
    match 1u32.checked_shl(shift) {
        Some(pow) => INITIAL_BEACON_COST.saturating_mul(pow - 1),
        None => u32::MAX,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeaconPlacementError {
    Disabled,
    LimitReached,
    NoCredits { needed_safe_planes: u32 },
    OnBorder,
    OccupiedByBeacon(usize),
    OccupiedByAirport(usize),
}

impl fmt::Display for BeaconPlacementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => write!(f, "Earned live beacons are disabled in classic mode"),
            Self::LimitReached => {
                write!(f, "Beacon limit reached ({}/{})", MAX_OBJECTS, MAX_OBJECTS)
            }
            Self::NoCredits { needed_safe_planes } => {
                write!(f, "Need {} safe for next beacon", needed_safe_planes)
            }
            Self::OnBorder => write!(f, "Must be inside radar border"),
            Self::OccupiedByBeacon(idx) => write!(f, "Cell already has beacon #{}", idx),
            Self::OccupiedByAirport(idx) => write!(f, "Cannot place on airport #{}", idx),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    pub id: u8,
    pub kind: PlaneKind,
    pub status: PlaneStatus,
    pub pos: Coord,
    pub dir: Direction,
    pub heading_cmd: HeadingCommand,
    pub delayed: Option<DelayedCommand>,
    pub altitude: i32,
    pub target_altitude: i32,
    pub fuel: i32,
    pub origin: Destination,
    pub destination: Destination,
    pub on_ground: bool,
}

impl Plane {
    pub fn letter(&self) -> char {
        match self.kind {
            PlaneKind::Jet => (b'a' + self.id) as char,
            PlaneKind::Prop => (b'A' + self.id) as char,
        }
    }

    pub fn is_low_fuel(&self) -> bool {
        !self.on_ground && self.fuel <= LOW_FUEL_THRESHOLD
    }

    /// Effective heading the plane will have once any current immediate turn completes.
    pub fn planned_heading(&self) -> Direction {
        match self.heading_cmd {
            HeadingCommand::TurnTo(d) | HeadingCommand::EnterCircle { dir: d, .. } => d,
            _ => self.dir,
        }
    }

    /// Classic BSD `atc` information-panel command string.
    pub fn info_command_string(&self) -> String {
        if self.altitude == 0 {
            return format!("Holding @ {}", self.origin);
        }

        if let Some(delayed) = self.delayed {
            let act = match delayed.action {
                HeadingCommand::Circle(CircleDir::Left)
                | HeadingCommand::EnterCircle {
                    circle_dir: CircleDir::Left,
                    ..
                } => "Circle L".to_string(),
                HeadingCommand::Circle(CircleDir::Right)
                | HeadingCommand::EnterCircle {
                    circle_dir: CircleDir::Right,
                    ..
                } => "Circle".to_string(),
                HeadingCommand::TurnTo(d) => format!("{}", d.degrees()),
                HeadingCommand::Maintain => String::new(),
            };
            return format!("{} @ {}", act, delayed.trigger());
        }

        match self.heading_cmd {
            HeadingCommand::Circle(CircleDir::Left)
            | HeadingCommand::EnterCircle {
                circle_dir: CircleDir::Left,
                ..
            } => "Circle L".to_string(),
            HeadingCommand::Circle(CircleDir::Right)
            | HeadingCommand::EnterCircle {
                circle_dir: CircleDir::Right,
                ..
            } => "Circle".to_string(),
            HeadingCommand::TurnTo(d) => format!("{}", d.degrees()),
            HeadingCommand::Maintain => {
                if self.status == PlaneStatus::Marked {
                    String::new()
                } else {
                    "---------".to_string()
                }
            }
        }
    }

    /// Classic BSD `atc` information-panel line, e.g. `B4*A0: Circle @ b1`.
    pub fn info_line(&self) -> String {
        let fuel_mark = if self.is_low_fuel() { '*' } else { ' ' };
        let cmd = self.info_command_string();
        if cmd.is_empty() {
            format!(
                "{}{}{}{}:",
                self.letter(),
                self.altitude,
                fuel_mark,
                self.destination
            )
        } else {
            format!(
                "{}{}{}{}: {}",
                self.letter(),
                self.altitude,
                fuel_mark,
                self.destination,
                cmd
            )
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameOverReason {
    OutOfFuel {
        plane: char,
    },
    CrashGround {
        plane: char,
    },
    CrashAirportDir {
        plane: char,
        airport: usize,
    },
    WrongAirport {
        plane: char,
        airport: usize,
    },
    WrongExit {
        plane: char,
        exit: usize,
    },
    WrongExitAltitude {
        plane: char,
        exit: usize,
        altitude: i32,
    },
    LeftArena {
        plane: char,
    },
    Collision {
        plane1: char,
        plane2: char,
    },
}

impl fmt::Display for GameOverReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfFuel { plane } => write!(f, "Plane '{}' ran out of fuel.", plane),
            Self::CrashGround { plane } => write!(f, "Plane '{}' crashed into the ground.", plane),
            Self::CrashAirportDir { plane, airport } => write!(
                f,
                "Plane '{}' crashed attempting to land at airport #{} in the wrong direction.",
                plane, airport
            ),
            Self::WrongAirport { plane, airport } => write!(
                f,
                "Plane '{}' landed at the wrong airport (#{}).",
                plane, airport
            ),
            Self::WrongExit { plane, exit } => write!(
                f,
                "Plane '{}' left the arena through the wrong exit (#{}).",
                plane, exit
            ),
            Self::WrongExitAltitude {
                plane,
                exit,
                altitude,
            } => write!(
                f,
                "Plane '{}' left exit #{} at {}000 feet (must be 9000 feet).",
                plane, exit, altitude
            ),
            Self::LeftArena { plane } => {
                write!(f, "Plane '{}' flew out of the flight arena.", plane)
            }
            Self::Collision { plane1, plane2 } => {
                write!(f, "Plane '{}' and Plane '{}' collided.", plane1, plane2)
            }
        }
    }
}

/// High-level semantic command ready to be applied to a plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaneCommand {
    SetAltitude(i32),
    Climb(i32),
    Descend(i32),
    Mark,
    Ignore,
    Unmark,
    Circle {
        dir: CircleDir,
        at: Option<DelayTrigger>,
    },
    TurnTo {
        dir: Direction,
        at: Option<DelayTrigger>,
    },
    TurnRelative {
        clockwise: bool,
        steps: u8,
        at: Option<DelayTrigger>,
    },
    TurnTowards {
        target: NavTarget,
        at: Option<DelayTrigger>,
    },
}

impl PlaneCommand {
    /// Return the delayed trigger location and offset attached to this command, if any.
    pub const fn delay_trigger(&self) -> Option<DelayTrigger> {
        match *self {
            Self::Circle { at, .. }
            | Self::TurnTo { at, .. }
            | Self::TurnRelative { at, .. }
            | Self::TurnTowards { at, .. } => at,
            Self::SetAltitude(_)
            | Self::Climb(_)
            | Self::Descend(_)
            | Self::Mark
            | Self::Ignore
            | Self::Unmark => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandError {
    pub message: String,
}

impl CommandError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
        }
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

enum PlaneStepOutcome {
    InFlight,
    SafeExit,
    SafeLanding,
    Failed(GameOverReason),
}

pub struct GameState {
    pub map: AirspaceMap,
    pub rng: Rng,
    pub clock: u32,
    pub safe_planes: u32,
    pub classic_mode: bool,
    pub auto_ignore: bool,
    pub beacon_credits: usize,
    pub beacons_earned: u32,
    pub beacons_added: usize,
    pub next_plane_tick: u32,
    pub next_plane_id: u8,
    /// Total planes successfully spawned this game (used to detect new arrivals).
    pub planes_spawned: u32,
    /// Display letter of the most recently spawned plane, if any.
    pub last_spawned: Option<char>,
    pub airborne: Vec<Plane>,
    pub ground: Vec<Plane>,
    pub game_over: Option<GameOverReason>,
}

impl GameState {
    pub fn new(map: AirspaceMap, rng: Rng) -> Self {
        let mut state = Self {
            map,
            rng,
            clock: 0,
            safe_planes: 0,
            classic_mode: false,
            auto_ignore: false,
            beacon_credits: 0,
            beacons_earned: 0,
            beacons_added: 0,
            next_plane_tick: 0,
            next_plane_id: 0,
            planes_spawned: 0,
            last_spawned: None,
            airborne: Vec::new(),
            ground: Vec::new(),
            game_over: None,
        };
        // Spawn an initial aircraft so the radar is immediately active.
        state.try_spawn_plane();
        state.schedule_next_plane();
        state
    }

    /// Construct an empty game state without auto-spawning (useful for deterministic unit tests).
    pub fn new_empty(map: AirspaceMap, rng: Rng) -> Self {
        Self {
            map,
            rng,
            clock: 0,
            safe_planes: 0,
            classic_mode: false,
            auto_ignore: false,
            beacon_credits: 0,
            beacons_earned: 0,
            beacons_added: 0,
            next_plane_tick: u32::MAX,
            next_plane_id: 0,
            planes_spawned: 0,
            last_spawned: None,
            airborne: Vec::new(),
            ground: Vec::new(),
            game_over: None,
        }
    }

    /// Enable or disable classic BSD rules (disables earned live beacons, auto-marking/ignoring on
    /// flight commands, and delayed airport commands).
    pub fn with_classic_mode(mut self, classic: bool) -> Self {
        self.classic_mode = classic;
        self
    }

    /// Enable or disable opt-in auto-ignoring on safe exit/landing courses and auto-unmarking on
    /// off-course delayed commands (`-i` / `--auto-ignore`). Always inactive in `--classic` mode.
    pub fn with_auto_ignore(mut self, enabled: bool) -> Self {
        self.auto_ignore = enabled;
        self
    }

    /// Returns `true` when opt-in auto-ignore/auto-unmark is active (`-i` without `-c`).
    pub const fn auto_ignore_enabled(&self) -> bool {
        self.auto_ignore && !self.classic_mode
    }

    pub fn is_over(&self) -> bool {
        self.game_over.is_some()
    }

    /// Remaining open beacon slots after accounting for both placed beacons and held credits.
    pub fn remaining_earnable_beacons(&self) -> usize {
        if self.classic_mode {
            0
        } else {
            MAX_OBJECTS.saturating_sub(self.map.beacons.len() + self.beacon_credits)
        }
    }

    /// Safe-plane milestone for earning the next beacon credit, or `None` if disabled or at max capacity.
    pub fn next_beacon_milestone(&self) -> Option<u32> {
        if self.remaining_earnable_beacons() == 0 {
            None
        } else {
            Some(beacon_milestone(self.beacons_earned))
        }
    }

    /// Check whether the player can currently enter beacon-placement mode.
    pub fn can_enter_beacon_mode(&self) -> Result<(), BeaconPlacementError> {
        if self.classic_mode {
            return Err(BeaconPlacementError::Disabled);
        }
        if self.map.beacons.len() >= MAX_OBJECTS {
            return Err(BeaconPlacementError::LimitReached);
        }
        if self.beacon_credits == 0 {
            let needed = self
                .next_beacon_milestone()
                .map(|m| m.saturating_sub(self.safe_planes))
                .unwrap_or(0);
            return Err(BeaconPlacementError::NoCredits {
                needed_safe_planes: needed,
            });
        }
        Ok(())
    }

    /// Validate whether `pos` is a legal cell for a new beacon.
    pub fn validate_beacon_pos(&self, pos: Coord) -> Result<(), BeaconPlacementError> {
        if !self.map.is_inside_strict(pos) {
            return Err(BeaconPlacementError::OnBorder);
        }
        if let Some(idx) = self.map.beacon_at(pos) {
            return Err(BeaconPlacementError::OccupiedByBeacon(idx));
        }
        if let Some(idx) = self.map.airport_at(pos) {
            return Err(BeaconPlacementError::OccupiedByAirport(idx));
        }
        Ok(())
    }

    /// Spend one earned beacon credit and place a new beacon at `pos`. Returns the new beacon index.
    pub fn place_beacon(&mut self, pos: Coord) -> Result<usize, BeaconPlacementError> {
        self.can_enter_beacon_mode()?;
        self.validate_beacon_pos(pos)?;
        let idx = self.map.beacons.len();
        self.map.beacons.push(Beacon { pos });
        self.beacon_credits -= 1;
        self.beacons_added += 1;
        Ok(idx)
    }

    /// Game name recorded in the high-score table (tagged with `+Nb` if beacons were added).
    pub fn score_game_name(&self) -> String {
        if self.beacons_added == 0 {
            self.map.name.clone()
        } else {
            format!("{}+{}b", self.map.name, self.beacons_added)
        }
    }

    fn record_safe_plane(&mut self) {
        self.safe_planes += 1;
        while let Some(milestone) = self.next_beacon_milestone() {
            if self.safe_planes >= milestone {
                self.beacon_credits += 1;
                self.beacons_earned += 1;
            } else {
                break;
            }
        }
    }

    pub fn find_plane(&self, letter: char) -> Option<&Plane> {
        let lower = letter.to_ascii_lowercase();
        if !lower.is_ascii_lowercase() {
            return None;
        }
        let id = (lower as u8) - b'a';
        self.airborne
            .iter()
            .chain(self.ground.iter())
            .find(|p| p.id == id)
    }

    fn find_plane_mut(&mut self, letter: char) -> Option<&mut Plane> {
        let lower = letter.to_ascii_lowercase();
        if !lower.is_ascii_lowercase() {
            return None;
        }
        let id = (lower as u8) - b'a';
        self.airborne
            .iter_mut()
            .chain(self.ground.iter_mut())
            .find(|p| p.id == id)
    }

    fn is_id_in_use(&self, id: u8) -> bool {
        self.airborne
            .iter()
            .chain(self.ground.iter())
            .any(|p| p.id == id)
    }

    fn allocate_plane_id(&mut self) -> Option<u8> {
        for offset in 0..MAX_PLANES {
            let candidate = ((self.next_plane_id as usize + offset) % MAX_PLANES) as u8;
            if !self.is_id_in_use(candidate) {
                self.next_plane_id = ((candidate as usize + 1) % MAX_PLANES) as u8;
                return Some(candidate);
            }
        }
        None
    }

    fn schedule_next_plane(&mut self) {
        let span = (self.map.newplane_interval as usize)
            .saturating_mul(2)
            .max(1);
        let delay = 1 + self.rng.gen_range(span) as u32;
        self.next_plane_tick = self.clock.saturating_add(delay);
    }

    pub fn too_close(p1: &Plane, p2: &Plane) -> bool {
        (p1.pos.x - p2.pos.x).abs() <= 1
            && (p1.pos.y - p2.pos.y).abs() <= 1
            && (p1.altitude - p2.altitude).abs() <= 1
    }

    fn too_close_to_point(&self, pos: Coord, altitude: i32, dist: i32) -> bool {
        self.airborne.iter().any(|p| {
            (p.pos.x - pos.x).abs() <= dist
                && (p.pos.y - pos.y).abs() <= dist
                && (p.altitude - altitude).abs() <= dist
        })
    }

    fn portal_by_index(&self, idx: usize) -> Destination {
        if idx < self.map.exits.len() {
            Destination::Exit(idx)
        } else {
            Destination::Airport(idx - self.map.exits.len())
        }
    }

    pub fn try_spawn_plane(&mut self) -> bool {
        let total_portals = self.map.exits.len() + self.map.airports.len();
        if total_portals < 2 {
            return false;
        }
        let Some(id) = self.allocate_plane_id() else {
            return false;
        };

        let start_choice = self.rng.gen_range(total_portals);
        let mut chosen_origin: Option<usize> = None;

        for attempt in 0..total_portals {
            let idx = (start_choice + attempt) % total_portals;
            match self.portal_by_index(idx) {
                Destination::Exit(e_idx) => {
                    let exit = &self.map.exits[e_idx];
                    if !self.too_close_to_point(exit.pos, ENTRY_ALTITUDE, SPAWN_CLEARANCE) {
                        chosen_origin = Some(idx);
                        break;
                    }
                }
                Destination::Airport(a_idx) => {
                    let busy = self
                        .ground
                        .iter()
                        .any(|p| p.origin == Destination::Airport(a_idx));
                    if !busy {
                        chosen_origin = Some(idx);
                        break;
                    }
                }
            }
        }

        let Some(origin_idx) = chosen_origin else {
            // Reclaim ID on failed spawn so numbering does not skip needlessly.
            self.next_plane_id = id;
            return false;
        };

        let mut dest_idx = self.rng.gen_range(total_portals - 1);
        if dest_idx >= origin_idx {
            dest_idx += 1;
        }

        let origin = self.portal_by_index(origin_idx);
        let destination = self.portal_by_index(dest_idx);
        let kind = if self.rng.gen_bool() {
            PlaneKind::Jet
        } else {
            PlaneKind::Prop
        };
        let fuel = self.map.initial_fuel();

        match origin {
            Destination::Exit(e_idx) => {
                let exit = &self.map.exits[e_idx];
                self.airborne.push(Plane {
                    id,
                    kind,
                    status: PlaneStatus::Marked,
                    pos: exit.pos,
                    dir: exit.dir,
                    heading_cmd: HeadingCommand::Maintain,
                    delayed: None,
                    altitude: ENTRY_ALTITUDE,
                    target_altitude: ENTRY_ALTITUDE,
                    fuel,
                    origin,
                    destination,
                    on_ground: false,
                });
            }
            Destination::Airport(a_idx) => {
                let airport = &self.map.airports[a_idx];
                self.ground.push(Plane {
                    id,
                    kind,
                    status: PlaneStatus::Marked,
                    pos: airport.pos,
                    dir: airport.dir,
                    heading_cmd: HeadingCommand::Maintain,
                    delayed: None,
                    altitude: 0,
                    target_altitude: 0,
                    fuel,
                    origin,
                    destination,
                    on_ground: true,
                });
            }
        }

        self.planes_spawned = self.planes_spawned.saturating_add(1);
        self.last_spawned = Some(match kind {
            PlaneKind::Jet => (b'a' + id) as char,
            PlaneKind::Prop => (b'A' + id) as char,
        });
        true
    }

    pub fn resolve_nav_target(&self, target: NavTarget) -> Result<Coord, CommandError> {
        match target {
            NavTarget::Beacon(idx) => self
                .map
                .beacons
                .get(idx)
                .map(|b| b.pos)
                .ok_or_else(|| CommandError::new(format!("No beacon #{}", idx))),
            NavTarget::Airport(idx) => self
                .map
                .airports
                .get(idx)
                .map(|a| a.pos)
                .ok_or_else(|| CommandError::new(format!("No airport #{}", idx))),
            NavTarget::Exit(idx) => self
                .map
                .exits
                .get(idx)
                .map(|e| e.pos)
                .ok_or_else(|| CommandError::new(format!("No exit #{}", idx))),
        }
    }

    /// Compute the holding-pattern entry plan for a delayed circle command at `airport_idx`.
    ///
    /// Returns the trigger cell along the plane's flight path and the 1- or 2-step straight entry
    /// leg (`<= 90°` turn) that joins the unique 4-cell `circle_dir` holding pattern lined up to
    /// pass over the airport in `airport.dir` (the safe landing heading).
    pub fn airport_circle_entry(
        &self,
        airport_idx: usize,
        approach_dir: Direction,
        circle_dir: CircleDir,
    ) -> Option<AirportCircleEntry> {
        Self::airport_circle_entry_for_map(&self.map, airport_idx, approach_dir, circle_dir)
    }

    fn airport_circle_entry_for_map(
        map: &AirspaceMap,
        airport_idx: usize,
        approach_dir: Direction,
        circle_dir: CircleDir,
    ) -> Option<AirportCircleEntry> {
        let airport = map.airports.get(airport_idx)?;
        let r = airport.dir;
        let r_out = match circle_dir {
            CircleDir::Right => r.turn_cw(2),
            CircleDir::Left => r.turn_ccw(2),
        };
        let r_back = r.turn_cw(4);
        let r_in = r_out.turn_cw(4);

        let (rx, ry) = r.delta();
        let (ox, oy) = r_out.delta();
        let a = airport.pos;

        let delta = match circle_dir {
            CircleDir::Right => (approach_dir.index() + MAX_DIR - r.index()) % MAX_DIR,
            CircleDir::Left => (r.index() + MAX_DIR - approach_dir.index()) % MAX_DIR,
        };

        let (trigger_pos, entry_dir, entry_steps) = match delta {
            0..=4 => (a, r_out, 1),
            5 => (Coord::new(a.x + ox + rx, a.y + oy + ry), r_back, 2),
            6 => (Coord::new(a.x + ox, a.y + oy), r_back, 1),
            7 => (Coord::new(a.x + ox - rx, a.y + oy - ry), r_in, 1),
            _ => unreachable!(),
        };

        Some(AirportCircleEntry {
            trigger_pos,
            entry_dir,
            entry_steps,
        })
    }

    /// Simulate one movement step for `plane` against `map`, mutating `plane` in place.
    fn advance_plane_one_move(map: &AirspaceMap, plane: &mut Plane) -> PlaneStepOutcome {
        // Consume fuel.
        plane.fuel -= 1;
        if plane.fuel < 0 {
            return PlaneStepOutcome::Failed(GameOverReason::OutOfFuel {
                plane: plane.letter(),
            });
        }

        // Change altitude by at most 1000 feet per movement.
        if plane.altitude < plane.target_altitude {
            plane.altitude += 1;
        } else if plane.altitude > plane.target_altitude {
            plane.altitude -= 1;
        }

        // Trigger delayed command when reaching its trigger cell (over, 1 before, or 1 after
        // the beacon/airport, or at the holding-pattern entry cell for delayed airport circles).
        if let Some(delayed) = plane.delayed {
            let triggered = match (delayed.location, delayed.offset, delayed.action) {
                (
                    DelayLocation::Airport(idx),
                    DelayOffset::At,
                    HeadingCommand::Circle(circle_dir),
                ) => Self::airport_circle_entry_for_map(map, idx, plane.dir, circle_dir)
                    .filter(|entry| entry.trigger_pos == plane.pos)
                    .map(|entry| HeadingCommand::EnterCircle {
                        dir: entry.entry_dir,
                        steps: entry.entry_steps,
                        circle_dir,
                    }),
                (DelayLocation::Beacon(idx), offset, action) => map
                    .beacons
                    .get(idx)
                    .filter(|b| offset.apply(b.pos, plane.dir) == plane.pos)
                    .map(|_| action),
                (DelayLocation::Airport(idx), offset, action) => map
                    .airports
                    .get(idx)
                    .filter(|a| offset.apply(a.pos, plane.dir) == plane.pos)
                    .map(|_| action),
            };
            if let Some(next_cmd) = triggered {
                plane.heading_cmd = next_cmd;
                plane.delayed = None;
                if plane.status == PlaneStatus::Unmarked {
                    plane.status = PlaneStatus::Marked;
                }
            }
        }

        // Update heading (max 90 degrees per movement).
        match plane.heading_cmd {
            HeadingCommand::Maintain => {}
            HeadingCommand::TurnTo(target) => {
                plane.dir = plane.dir.step_toward(target);
                if plane.dir == target {
                    plane.heading_cmd = HeadingCommand::Maintain;
                }
            }
            HeadingCommand::Circle(CircleDir::Left) => {
                plane.dir = plane.dir.turn_ccw(2);
            }
            HeadingCommand::Circle(CircleDir::Right) => {
                plane.dir = plane.dir.turn_cw(2);
            }
            HeadingCommand::EnterCircle {
                dir,
                steps,
                circle_dir,
            } => {
                plane.dir = plane.dir.step_toward(dir);
                if steps <= 1 {
                    plane.heading_cmd = HeadingCommand::Circle(circle_dir);
                } else {
                    plane.heading_cmd = HeadingCommand::EnterCircle {
                        dir,
                        steps: steps - 1,
                        circle_dir,
                    };
                }
            }
        }

        // Advance position.
        let (dx, dy) = plane.dir.delta();
        plane.pos.x += dx;
        plane.pos.y += dy;

        // Check landing / ground crash.
        if plane.altitude == 0 {
            if let Some(airport_idx) = map.airport_at(plane.pos) {
                let airport = &map.airports[airport_idx];
                if plane.destination != Destination::Airport(airport_idx) {
                    return PlaneStepOutcome::Failed(GameOverReason::WrongAirport {
                        plane: plane.letter(),
                        airport: airport_idx,
                    });
                }
                if plane.dir != airport.dir {
                    return PlaneStepOutcome::Failed(GameOverReason::CrashAirportDir {
                        plane: plane.letter(),
                        airport: airport_idx,
                    });
                }
                return PlaneStepOutcome::SafeLanding;
            } else {
                return PlaneStepOutcome::Failed(GameOverReason::CrashGround {
                    plane: plane.letter(),
                });
            }
        }

        // Check arena border / exit.
        if !map.is_inside_strict(plane.pos) {
            if let Some(exit_idx) = map.exit_at(plane.pos) {
                if plane.destination != Destination::Exit(exit_idx) {
                    return PlaneStepOutcome::Failed(GameOverReason::WrongExit {
                        plane: plane.letter(),
                        exit: exit_idx,
                    });
                }
                if plane.altitude != EXIT_ALTITUDE {
                    return PlaneStepOutcome::Failed(GameOverReason::WrongExitAltitude {
                        plane: plane.letter(),
                        exit: exit_idx,
                        altitude: plane.altitude,
                    });
                }
                return PlaneStepOutcome::SafeExit;
            } else {
                return PlaneStepOutcome::Failed(GameOverReason::LeftArena {
                    plane: plane.letter(),
                });
            }
        }

        PlaneStepOutcome::InFlight
    }

    /// Returns `true` if `plane`'s current deterministic flight plan (including climbs/descents,
    /// active turns, circling maneuvers, and any queued delayed beacon/airport command) will
    /// safely land at its destination airport or leave through its destination exit at altitude 9
    /// without running out of fuel (ignoring collisions with other planes).
    pub fn is_plane_on_safe_course(&self, plane: &Plane) -> bool {
        if (plane.on_ground || plane.altitude == 0) && plane.target_altitude <= 0 {
            return false;
        }
        let mut sim = plane.clone();
        sim.on_ground = false;
        loop {
            match Self::advance_plane_one_move(&self.map, &mut sim) {
                PlaneStepOutcome::InFlight => {}
                PlaneStepOutcome::SafeExit | PlaneStepOutcome::SafeLanding => return true,
                PlaneStepOutcome::Failed(_) => return false,
            }
        }
    }

    /// Apply a validated command to the specified plane.
    ///
    /// Outside `--classic` mode:
    /// - Non-delayed altitude, turn, or circle changes automatically re-mark `Unmarked` and
    ///   `Ignored` planes.
    /// - When opt-in `--auto-ignore` (`-i`) is also enabled (`auto_ignore_enabled()`):
    ///   - Any flight-plan-changing command (immediate or delayed, including ground takeoff
    ///     clearance) that puts the plane on a deterministic safe course to land or exit at the
    ///     required altitude with sufficient fuel automatically sets `PlaneStatus::Ignored`.
    ///   - A delayed `@bN`/`@aN` command that does not result in a safe exit or landing
    ///     automatically sets a `Marked` or previously safe plane to `PlaneStatus::Unmarked` so it
    ///     stays dimmed until the delayed command triggers and re-marks it (explicitly `Ignored`
    ///     off-course planes remain `Ignored`). Subsequent off-course altitude changes on an
    ///     `Unmarked` plane with a pending delayed command keep it `Unmarked` (while an altitude
    ///     change that completes a safe exit or landing course promotes it to `Ignored`).
    /// - Explicit `Mark`/`Unmark`/`Ignore` commands are always honored as-is.
    pub fn apply_command(
        &mut self,
        plane_letter: char,
        cmd: PlaneCommand,
    ) -> Result<(), CommandError> {
        let Some(plane_snapshot) = self.find_plane(plane_letter).cloned() else {
            return Err(CommandError::new(format!(
                "No plane '{}'",
                plane_letter.to_ascii_lowercase()
            )));
        };

        let auto_mark = !self.classic_mode;
        let auto_ignore = self.auto_ignore_enabled();

        // Classic BSD `input.c` checks `p.altitude == 0` so a prop launched on an odd tick
        // (holding in `airborne` at altitude 0 until the next even tick) cannot turn, circle,
        // or change mark status before lifting off.
        if plane_snapshot.on_ground || plane_snapshot.altitude == 0 {
            let new_target = match cmd {
                PlaneCommand::SetAltitude(alt) => {
                    if !(0..=MAX_ALTITUDE).contains(&alt) {
                        return Err(CommandError::new("Altitude must be between 0 and 9"));
                    }
                    alt
                }
                PlaneCommand::Climb(delta) => {
                    if !(0..=MAX_ALTITUDE).contains(&delta) {
                        return Err(CommandError::new("Invalid takeoff climb altitude"));
                    }
                    delta.min(MAX_ALTITUDE)
                }
                _ => {
                    return Err(CommandError::new(
                        "Plane is waiting at airport; can only be told to take off (a0-a9)",
                    ));
                }
            };
            let changed = new_target != plane_snapshot.target_altitude;
            self.find_plane_mut(plane_letter).unwrap().target_altitude = new_target;
            if auto_ignore && changed {
                let safe = {
                    let p = self.find_plane(plane_letter).unwrap();
                    self.is_plane_on_safe_course(p)
                };
                self.find_plane_mut(plane_letter).unwrap().status = if safe {
                    PlaneStatus::Ignored
                } else {
                    PlaneStatus::Marked
                };
            }
            return Ok(());
        }

        // Validate optional delay location (beacon or airport), offset, and flight path first.
        let delay_pos = match &cmd {
            PlaneCommand::Circle { at: Some(trig), .. }
            | PlaneCommand::TurnTo { at: Some(trig), .. }
            | PlaneCommand::TurnRelative { at: Some(trig), .. }
            | PlaneCommand::TurnTowards { at: Some(trig), .. } => {
                if self.classic_mode {
                    if matches!(trig.location, DelayLocation::Airport(_)) {
                        return Err(CommandError::new(
                            "Delayed airport commands are disabled in classic mode",
                        ));
                    }
                    if trig.offset != DelayOffset::At {
                        return Err(CommandError::new(
                            "Before/after delayed commands are disabled in classic mode",
                        ));
                    }
                }
                if matches!(
                    cmd,
                    PlaneCommand::Circle {
                        at: Some(DelayTrigger {
                            location: DelayLocation::Airport(_),
                            offset: DelayOffset::Before | DelayOffset::After,
                        }),
                        ..
                    }
                ) {
                    return Err(CommandError::new(
                        "Before/after offset is not supported for delayed airport circles",
                    ));
                }
                let anchor_pos = self.resolve_nav_target(trig.to_nav_target())?;
                let label = match trig.location {
                    DelayLocation::Beacon(_) => "Beacon",
                    DelayLocation::Airport(_) => "Airport",
                };
                let anchor_on_path = match trig.offset {
                    DelayOffset::At | DelayOffset::Before => plane_snapshot
                        .dir
                        .is_in_flight_path(plane_snapshot.pos, anchor_pos),
                    DelayOffset::After => {
                        plane_snapshot.pos == anchor_pos
                            || plane_snapshot
                                .dir
                                .is_in_flight_path(plane_snapshot.pos, anchor_pos)
                    }
                };
                if !anchor_on_path {
                    return Err(CommandError::new(format!(
                        "{} is not in flight path",
                        label
                    )));
                }
                let trigger_pos = trig.trigger_pos(anchor_pos, plane_snapshot.dir);
                if !self.map.is_inside_strict(trigger_pos) {
                    let rel = match trig.offset {
                        DelayOffset::Before => "before",
                        DelayOffset::At => "at",
                        DelayOffset::After => "after",
                    };
                    return Err(CommandError::new(format!(
                        "Trigger cell {} {} is outside the arena",
                        rel,
                        label.to_ascii_lowercase()
                    )));
                }
                if let PlaneCommand::Circle {
                    dir,
                    at:
                        Some(DelayTrigger {
                            location: DelayLocation::Airport(idx),
                            offset: DelayOffset::At,
                        }),
                } = &cmd
                {
                    if let Some(entry) = self.airport_circle_entry(*idx, plane_snapshot.dir, *dir) {
                        if plane_snapshot.pos != entry.trigger_pos
                            && !plane_snapshot
                                .dir
                                .is_in_flight_path(plane_snapshot.pos, entry.trigger_pos)
                        {
                            return Err(CommandError::new(
                                "Too close to airport to enter holding pattern",
                            ));
                        }
                    }
                }
                Some((*trig, trigger_pos))
            }
            _ => None,
        };

        // Precompute geometric target before mutating plane.
        let resolved_heading: Option<HeadingCommand> = match &cmd {
            PlaneCommand::Circle { dir, .. } => Some(HeadingCommand::Circle(*dir)),
            PlaneCommand::TurnTo { dir, .. } => Some(HeadingCommand::TurnTo(*dir)),
            PlaneCommand::TurnRelative {
                clockwise, steps, ..
            } => {
                let base = plane_snapshot.planned_heading();
                let new_dir = if *clockwise {
                    base.turn_cw(*steps)
                } else {
                    base.turn_ccw(*steps)
                };
                Some(HeadingCommand::TurnTo(new_dir))
            }
            PlaneCommand::TurnTowards { target, .. } => {
                let target_pos = self.resolve_nav_target(*target)?;
                let origin_pos = delay_pos.map(|(_, pos)| pos).unwrap_or(plane_snapshot.pos);
                let dir = Direction::towards(origin_pos, target_pos)
                    .ok_or_else(|| CommandError::new("Plane is already at the target location"))?;
                Some(HeadingCommand::TurnTo(dir))
            }
            _ => None,
        };

        let was_safe = if auto_ignore && delay_pos.is_some() {
            self.is_plane_on_safe_course(&plane_snapshot)
        } else {
            false
        };

        enum StatusUpdate {
            None,
            ImmediateChanged { is_altitude: bool },
            DelayedChanged { was_safe: bool },
        }

        let status_update = {
            let p = self.find_plane_mut(plane_letter).unwrap();
            match cmd {
                PlaneCommand::SetAltitude(alt) => {
                    if !(0..=MAX_ALTITUDE).contains(&alt) {
                        return Err(CommandError::new("Altitude must be between 0 and 9"));
                    }
                    let changed = alt != p.target_altitude;
                    p.target_altitude = alt;
                    if changed {
                        StatusUpdate::ImmediateChanged { is_altitude: true }
                    } else {
                        StatusUpdate::None
                    }
                }
                PlaneCommand::Climb(delta) => {
                    let next = p.altitude + delta;
                    if next > MAX_ALTITUDE {
                        return Err(CommandError::new("Cannot climb above 9000 feet"));
                    }
                    let changed = next != p.target_altitude;
                    p.target_altitude = next;
                    if changed {
                        StatusUpdate::ImmediateChanged { is_altitude: true }
                    } else {
                        StatusUpdate::None
                    }
                }
                PlaneCommand::Descend(delta) => {
                    let next = p.altitude - delta;
                    if next < 0 {
                        return Err(CommandError::new("Cannot descend below 0 feet"));
                    }
                    let changed = next != p.target_altitude;
                    p.target_altitude = next;
                    if changed {
                        StatusUpdate::ImmediateChanged { is_altitude: true }
                    } else {
                        StatusUpdate::None
                    }
                }
                PlaneCommand::Mark => {
                    p.status = PlaneStatus::Marked;
                    StatusUpdate::None
                }
                PlaneCommand::Ignore => {
                    p.status = PlaneStatus::Ignored;
                    StatusUpdate::None
                }
                PlaneCommand::Unmark => {
                    p.status = PlaneStatus::Unmarked;
                    StatusUpdate::None
                }
                PlaneCommand::Circle { .. }
                | PlaneCommand::TurnTo { .. }
                | PlaneCommand::TurnRelative { .. }
                | PlaneCommand::TurnTowards { .. } => {
                    let action = resolved_heading.unwrap();
                    if let Some((trigger, _)) = delay_pos {
                        let new_delayed = DelayedCommand {
                            location: trigger.location,
                            offset: trigger.offset,
                            action,
                        };
                        let changed = p.heading_cmd != HeadingCommand::Maintain
                            || p.delayed != Some(new_delayed);
                        p.heading_cmd = HeadingCommand::Maintain;
                        p.delayed = Some(new_delayed);
                        if changed {
                            StatusUpdate::DelayedChanged { was_safe }
                        } else {
                            StatusUpdate::None
                        }
                    } else {
                        let current_heading = match p.heading_cmd {
                            HeadingCommand::Circle(dir)
                            | HeadingCommand::EnterCircle {
                                circle_dir: dir, ..
                            } => HeadingCommand::Circle(dir),
                            _ => HeadingCommand::TurnTo(p.planned_heading()),
                        };
                        let heading_changed = p.delayed.is_some() || action != current_heading;
                        p.delayed = None;
                        p.heading_cmd = action;
                        if heading_changed {
                            StatusUpdate::ImmediateChanged { is_altitude: false }
                        } else {
                            StatusUpdate::None
                        }
                    }
                }
            }
        };

        match status_update {
            StatusUpdate::None => {}
            StatusUpdate::ImmediateChanged { is_altitude } => {
                if auto_ignore {
                    let safe = {
                        let p = self.find_plane(plane_letter).unwrap();
                        self.is_plane_on_safe_course(p)
                    };
                    let p = self.find_plane_mut(plane_letter).unwrap();
                    if safe {
                        p.status = PlaneStatus::Ignored;
                    } else if !(is_altitude
                        && p.status == PlaneStatus::Unmarked
                        && p.delayed.is_some())
                    {
                        p.status = PlaneStatus::Marked;
                    }
                } else if auto_mark {
                    self.find_plane_mut(plane_letter).unwrap().status = PlaneStatus::Marked;
                }
            }
            StatusUpdate::DelayedChanged { was_safe } => {
                if auto_ignore {
                    let now_safe = {
                        let p = self.find_plane(plane_letter).unwrap();
                        self.is_plane_on_safe_course(p)
                    };
                    let p = self.find_plane_mut(plane_letter).unwrap();
                    if now_safe {
                        p.status = PlaneStatus::Ignored;
                    } else if p.status == PlaneStatus::Marked || was_safe {
                        p.status = PlaneStatus::Unmarked;
                    }
                }
            }
        }

        Ok(())
    }

    /// Advance the airspace simulation by one tick.
    pub fn step(&mut self) {
        if self.game_over.is_some() {
            return;
        }

        self.clock = self.clock.saturating_add(1);

        // 1. Launch waiting planes that have been cleared for takeoff before moving airborne planes.
        let mut remaining_ground = Vec::with_capacity(self.ground.len());
        for mut plane in self.ground.drain(..) {
            if plane.target_altitude > 0 {
                plane.on_ground = false;
                self.airborne.push(plane);
            } else {
                remaining_ground.push(plane);
            }
        }
        self.ground = remaining_ground;

        // 2. Move airborne planes.
        let mut next_airborne = Vec::with_capacity(self.airborne.len());
        let mut airborne_iter = std::mem::take(&mut self.airborne).into_iter();
        let mut abort_reason: Option<GameOverReason> = None;

        for mut plane in &mut airborne_iter {
            let should_move = match plane.kind {
                PlaneKind::Jet => true,
                // Classic BSD atc (`update.c`): all prop planes move in lockstep on even ticks.
                PlaneKind::Prop => self.clock.is_multiple_of(2),
            };

            if !should_move {
                next_airborne.push(plane);
                continue;
            }

            match Self::advance_plane_one_move(&self.map, &mut plane) {
                PlaneStepOutcome::InFlight => {
                    next_airborne.push(plane);
                }
                PlaneStepOutcome::SafeLanding | PlaneStepOutcome::SafeExit => {
                    self.record_safe_plane();
                }
                PlaneStepOutcome::Failed(reason) => {
                    next_airborne.push(plane);
                    abort_reason = Some(reason);
                    break;
                }
            }
        }

        next_airborne.extend(airborne_iter);
        self.airborne = next_airborne;

        if let Some(reason) = abort_reason {
            self.game_over = Some(reason);
            return;
        }

        // 3. Check mid-air collisions (adjacency in all 3 dimensions).
        for i in 0..self.airborne.len() {
            for j in (i + 1)..self.airborne.len() {
                if Self::too_close(&self.airborne[i], &self.airborne[j]) {
                    self.game_over = Some(GameOverReason::Collision {
                        plane1: self.airborne[i].letter(),
                        plane2: self.airborne[j].letter(),
                    });
                    return;
                }
            }
        }

        // 4. Spawn new plane when timer elapses.
        if self.clock >= self.next_plane_tick {
            if self.try_spawn_plane() {
                self.schedule_next_plane();
            } else {
                // Retry on the next tick if all entry points are currently busy.
                self.next_plane_tick = self.clock.saturating_add(1);
            }
        }
    }

    /// Letters of all airborne planes currently showing the low-fuel `*` alert.
    pub fn low_fuel_letters(&self) -> Vec<char> {
        self.airborne
            .iter()
            .filter(|p| p.is_low_fuel())
            .map(Plane::letter)
            .collect()
    }

    /// Advance exactly one tick of a fast-forward session started when `planes_spawned` was
    /// `start_spawned`. Returns why the session should stop, if it should: the game ended, a plane
    /// newly reported low fuel during this tick, an unmarked plane newly became marked (e.g., when
    /// a delayed `@bN`/`@aN` command triggered), or a new plane spawned. Planes already low on fuel
    /// or already marked before the tick do not stop it.
    pub fn fast_forward_tick(&mut self, start_spawned: u32) -> Option<FastForwardStop> {
        let low_before = self.low_fuel_letters();
        let non_marked_before: Vec<char> = self
            .airborne
            .iter()
            .filter(|p| p.status != PlaneStatus::Marked)
            .map(Plane::letter)
            .collect();
        let spawned_before = self.planes_spawned;
        self.step();
        if self.is_over() {
            return Some(FastForwardStop::GameOver);
        }
        if let Some(letter) = self
            .low_fuel_letters()
            .into_iter()
            .find(|l| !low_before.contains(l))
        {
            return Some(FastForwardStop::LowFuel(letter));
        }
        // Exclude a plane newly appended to `airborne` by spawning on this tick (which spawns
        // Marked and is reported as `NewPlane`, even if its letter was just freed on the same tick).
        let existing_airborne_len = if self.planes_spawned != spawned_before
            && self
                .airborne
                .last()
                .is_some_and(|p| Some(p.letter()) == self.last_spawned)
        {
            self.airborne.len().saturating_sub(1)
        } else {
            self.airborne.len()
        };
        if let Some(letter) = self.airborne[..existing_airborne_len]
            .iter()
            .filter(|p| p.status == PlaneStatus::Marked)
            .map(Plane::letter)
            .find(|l| non_marked_before.contains(l))
        {
            return Some(FastForwardStop::Marked(letter));
        }
        if self.planes_spawned != start_spawned {
            return Some(FastForwardStop::NewPlane(self.last_spawned));
        }
        None
    }

    /// Advance the clock tick-by-tick until a new plane spawns, a plane newly reports low fuel,
    /// an unmarked plane becomes marked, the game ends, or `max_ticks` ticks have elapsed. Returns
    /// the number of ticks advanced and the stop reason. Non-classic enhancement backing the
    /// interactive `>` command.
    pub fn step_until_next_plane(&mut self, max_ticks: u32) -> (u32, FastForwardStop) {
        if self.is_over() {
            return (0, FastForwardStop::GameOver);
        }
        let start_spawned = self.planes_spawned;
        let mut ticks = 0;
        while ticks < max_ticks {
            ticks += 1;
            if let Some(stop) = self.fast_forward_tick(start_spawned) {
                return (ticks, stop);
            }
        }
        (ticks, FastForwardStop::Limit)
    }
}

/// Why a fast-forward-to-next-plane session (`>`) stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FastForwardStop {
    /// A new plane spawned (its letter, when known).
    NewPlane(Option<char>),
    /// An airborne plane newly dropped to the low-fuel threshold.
    LowFuel(char),
    /// An unmarked airborne plane newly became marked (e.g., delayed command triggered).
    Marked(char),
    /// The game ended (collision, fuel exhaustion, illegal exit, ...).
    GameOver,
    /// The tick cap was reached without any other stop condition.
    Limit,
}
