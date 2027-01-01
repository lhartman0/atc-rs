use std::fmt;

/// Maximum number of compass directions (45-degree increments).
pub const MAX_DIR: u8 = 8;

/// Grid coordinates within the radar airspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Coord {
    pub x: i32,
    pub y: i32,
}

impl Coord {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// 8-way compass direction following the BSD `atc` key ring `wedcxzaq`.
///
/// 0 = North (`w`, 0 deg)
/// 1 = North-East (`e`, 45 deg)
/// 2 = East (`d`, 90 deg)
/// 3 = South-East (`c`, 135 deg)
/// 4 = South (`x`, 180 deg)
/// 5 = South-West (`z`, 225 deg)
/// 6 = West (`a`, 270 deg)
/// 7 = North-West (`q`, 315 deg)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Direction(u8);

impl Direction {
    pub const NORTH: Self = Self(0);
    pub const NORTH_EAST: Self = Self(1);
    pub const EAST: Self = Self(2);
    pub const SOUTH_EAST: Self = Self(3);
    pub const SOUTH: Self = Self(4);
    pub const SOUTH_WEST: Self = Self(5);
    pub const WEST: Self = Self(6);
    pub const NORTH_WEST: Self = Self(7);

    pub const KEYS: [char; 8] = ['w', 'e', 'd', 'c', 'x', 'z', 'a', 'q'];

    pub const fn from_index(idx: u8) -> Self {
        Self(idx % MAX_DIR)
    }

    pub const fn index(self) -> u8 {
        self.0
    }

    pub fn from_key(ch: char) -> Option<Self> {
        match ch.to_ascii_lowercase() {
            'w' => Some(Self::NORTH),
            'e' => Some(Self::NORTH_EAST),
            'd' => Some(Self::EAST),
            'c' => Some(Self::SOUTH_EAST),
            'x' => Some(Self::SOUTH),
            'z' => Some(Self::SOUTH_WEST),
            'a' => Some(Self::WEST),
            'q' => Some(Self::NORTH_WEST),
            _ => None,
        }
    }

    pub const fn to_key(self) -> char {
        Self::KEYS[self.0 as usize]
    }

    pub const fn degrees(self) -> u16 {
        (self.0 as u16) * 45
    }

    pub const fn delta(self) -> (i32, i32) {
        match self.0 {
            0 => (0, -1),
            1 => (1, -1),
            2 => (1, 0),
            3 => (1, 1),
            4 => (0, 1),
            5 => (-1, 1),
            6 => (-1, 0),
            7 => (-1, -1),
            _ => (0, 0),
        }
    }

    pub const fn airport_char(self) -> char {
        match self.0 {
            0 => '^',
            2 => '>',
            4 => 'v',
            6 => '<',
            1 | 5 => '/',
            3 | 7 => '\\',
            _ => '^',
        }
    }

    pub const fn turn_cw(self, steps: u8) -> Self {
        Self((self.0 + (steps % MAX_DIR)) % MAX_DIR)
    }

    pub const fn turn_ccw(self, steps: u8) -> Self {
        Self((self.0 + MAX_DIR - (steps % MAX_DIR)) % MAX_DIR)
    }

    /// Turn at most 90 degrees (2 compass units) along the shortest arc toward `target`.
    pub const fn step_toward(self, target: Self) -> Self {
        let diff = (target.0 + MAX_DIR - self.0) % MAX_DIR;
        if diff == 0 {
            self
        } else if diff <= 4 {
            let step = if diff < 2 { diff } else { 2 };
            Self((self.0 + step) % MAX_DIR)
        } else {
            let ccw = MAX_DIR - diff;
            let step = if ccw < 2 { ccw } else { 2 };
            Self((self.0 + MAX_DIR - step) % MAX_DIR)
        }
    }

    /// Estimate the closest compass direction from `from` toward `to`.
    pub fn towards(from: Coord, to: Coord) -> Option<Self> {
        let dx = (to.x - from.x) as f64;
        let dy = (to.y - from.y) as f64;
        if dx == 0.0 && dy == 0.0 {
            return None;
        }
        let angle = dx.atan2(-dy).rem_euclid(std::f64::consts::TAU);
        let sector = ((angle / (std::f64::consts::TAU / 8.0)).round() as u8) % MAX_DIR;
        Some(Self(sector))
    }

    /// Returns `true` if `target` lies strictly ahead of `from` along this exact compass ray,
    /// matching classic BSD `atc` (`delayb` in `input.c`).
    pub const fn is_in_flight_path(self, from: Coord, target: Coord) -> bool {
        let dx = target.x - from.x;
        let dy = target.y - from.y;
        let (step_x, step_y) = self.delta();
        if dx.signum() != step_x || dy.signum() != step_y {
            return false;
        }
        if dx != 0 && dy != 0 && dx.abs() != dy.abs() {
            return false;
        }
        true
    }
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:03}", self.degrees())
    }
}

/// Aircraft type: jets move every tick, prop planes move every other tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaneKind {
    Jet,
    Prop,
}

/// Display/attention status of a plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaneStatus {
    Marked,
    Unmarked,
    Ignored,
}

/// Either an arena border exit or an airport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Exit(usize),
    Airport(usize),
}

impl fmt::Display for Destination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Destination::Exit(n) => write!(f, "E{}", n),
            Destination::Airport(n) => write!(f, "A{}", n),
        }
    }
}

/// Direction of a circling holding pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircleDir {
    Left,
    Right,
}

/// Active heading maneuver for a plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadingCommand {
    Maintain,
    TurnTo(Direction),
    Circle(CircleDir),
    /// Straight entry leg of `steps` moves along `dir` before transitioning to `Circle(circle_dir)`.
    EnterCircle {
        dir: Direction,
        steps: u8,
        circle_dir: CircleDir,
    },
}

/// Entry plan for joining a runway-aligned 4-cell holding pattern at an airport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AirportCircleEntry {
    /// Grid cell along the plane's flight path where the holding-pattern entry begins.
    pub trigger_pos: Coord,
    /// Heading flown for the entry leg (always within 90 degrees of the approach heading).
    pub entry_dir: Direction,
    /// Number of straight moves in `entry_dir` (1 or 2) before engaging `HeadingCommand::Circle`.
    pub entry_steps: u8,
}

/// Navigation target referenced by `tt` (turn towards) commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTarget {
    Beacon(usize),
    Airport(usize),
    Exit(usize),
}

/// Location at which a delayed maneuver (`@b<n>` / `@a<n>`) triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DelayLocation {
    Beacon(usize),
    Airport(usize),
}

impl DelayLocation {
    pub const fn to_nav_target(self) -> NavTarget {
        match self {
            Self::Beacon(idx) => NavTarget::Beacon(idx),
            Self::Airport(idx) => NavTarget::Airport(idx),
        }
    }
}

impl fmt::Display for DelayLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Beacon(n) => write!(f, "b{}", n),
            Self::Airport(n) => write!(f, "a{}", n),
        }
    }
}

/// Offset along the plane's flight path relative to a delayed beacon or airport, in grid cells
/// (negative = before reaching the anchor, `0` = directly over it, positive = after passing it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DelayOffset(i32);

impl DelayOffset {
    /// Directly over the beacon or airport (`0`).
    pub const AT: Self = Self(0);
    /// One grid cell before reaching the beacon or airport (`-1`).
    pub const BEFORE: Self = Self(-1);
    /// One grid cell after passing the beacon or airport (`+1`).
    pub const AFTER: Self = Self(1);

    /// Construct a signed step offset (`< 0` before, `0` at, `> 0` after).
    pub const fn new(steps: i32) -> Self {
        Self(steps)
    }

    /// Construct an offset of `steps` grid cells before the anchor (`-steps`).
    pub const fn before(steps: u32) -> Self {
        Self(-(steps as i32))
    }

    /// Construct an offset of `steps` grid cells after the anchor (`+steps`).
    pub const fn after(steps: u32) -> Self {
        Self(steps as i32)
    }

    /// Signed step offset along the plane's flight heading (`< 0` before, `0` at, `> 0` after).
    pub const fn steps(self) -> i32 {
        self.0
    }

    /// Returns `true` if the offset is `0` (directly over the anchor).
    pub const fn is_at(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if the offset triggers strictly before the anchor (`< 0`).
    pub const fn is_before(self) -> bool {
        self.0 < 0
    }

    /// Returns `true` if the offset triggers strictly after the anchor (`> 0`).
    pub const fn is_after(self) -> bool {
        self.0 > 0
    }

    /// Shift `anchor` by this offset along `dir`.
    pub const fn apply(self, anchor: Coord, dir: Direction) -> Coord {
        let step = self.0;
        if step == 0 {
            anchor
        } else {
            let (dx, dy) = dir.delta();
            Coord::new(anchor.x + step * dx, anchor.y + step * dy)
        }
    }

    /// Compact suffix for info-panel formatting (`"-2"`, `"-1"`, `""`, `"+1"`, `"+2"`, ...).
    pub fn info_suffix(self) -> String {
        if self.0 < 0 {
            format!("{}", self.0)
        } else if self.0 > 0 {
            format!("+{}", self.0)
        } else {
            String::new()
        }
    }
}

/// Trigger condition at which a delayed maneuver executes: either upon reaching (or `n` spaces
/// before/after) a beacon or airport along the flight path, or after `n` game clock ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DelayTrigger {
    Location {
        location: DelayLocation,
        offset: DelayOffset,
    },
    AfterTicks(u32),
}

impl DelayTrigger {
    pub const fn new(location: DelayLocation, offset: DelayOffset) -> Self {
        Self::Location { location, offset }
    }

    pub const fn at(location: DelayLocation) -> Self {
        Self::new(location, DelayOffset::AT)
    }

    pub const fn before(location: DelayLocation) -> Self {
        Self::new(location, DelayOffset::BEFORE)
    }

    pub const fn after(location: DelayLocation) -> Self {
        Self::new(location, DelayOffset::AFTER)
    }

    pub const fn after_ticks(ticks: u32) -> Self {
        Self::AfterTicks(ticks)
    }

    pub const fn with_offset(self, offset: DelayOffset) -> Self {
        match self {
            Self::Location { location, .. } => Self::Location { location, offset },
            Self::AfterTicks(ticks) => Self::AfterTicks(ticks),
        }
    }

    pub const fn location_and_offset(self) -> Option<(DelayLocation, DelayOffset)> {
        match self {
            Self::Location { location, offset } => Some((location, offset)),
            Self::AfterTicks(_) => None,
        }
    }

    pub const fn to_nav_target(self) -> Option<NavTarget> {
        match self {
            Self::Location { location, .. } => Some(location.to_nav_target()),
            Self::AfterTicks(_) => None,
        }
    }

    pub const fn trigger_pos(self, anchor: Coord, dir: Direction) -> Option<Coord> {
        match self {
            Self::Location { offset, .. } => Some(offset.apply(anchor, dir)),
            Self::AfterTicks(_) => None,
        }
    }
}

impl From<DelayLocation> for DelayTrigger {
    fn from(location: DelayLocation) -> Self {
        Self::at(location)
    }
}

impl fmt::Display for DelayTrigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Location { location, offset } => {
                write!(f, "{}{}", location, offset.info_suffix())
            }
            Self::AfterTicks(ticks) => write!(f, "{}t", ticks),
        }
    }
}

/// A heading maneuver queued to trigger at a beacon/airport or after `n` clock ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DelayedCommand {
    pub trigger: DelayTrigger,
    pub action: HeadingCommand,
}

impl DelayedCommand {
    pub const fn trigger(&self) -> DelayTrigger {
        self.trigger
    }
}

/// Altitude adjustment queued to trigger via a delayed command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AltitudeAction {
    Set(i32),
    Climb(i32),
    Descend(i32),
}

impl AltitudeAction {
    /// Compact label for info-panel formatting (`a0`, `a+2`, `a-3`).
    pub fn short_label(self) -> String {
        match self {
            Self::Set(alt) => format!("a{}", alt),
            Self::Climb(delta) => format!("a+{}", delta),
            Self::Descend(delta) => format!("a-{}", delta),
        }
    }
}

/// An altitude maneuver (or ground takeoff clearance) queued to trigger at a beacon/airport or
/// after `n` game clock ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DelayedAltitude {
    pub trigger: DelayTrigger,
    pub action: AltitudeAction,
}

/// Grid cell and altitude transition where a delayed airborne altitude command activates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DelayedAltitudeStart {
    pub pos: Coord,
    pub current_alt: i32,
    pub target_alt: i32,
}

/// Grid cell and final altitude where a non-landing airborne altitude change completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AltitudeLevelOff {
    pub pos: Coord,
    pub altitude: i32,
}
