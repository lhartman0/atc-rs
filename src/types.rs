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

/// Offset along the plane's flight path relative to a delayed beacon or airport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DelayOffset {
    /// One grid cell before reaching the beacon or airport (`-1`).
    Before,
    /// Directly over the beacon or airport (`0`).
    #[default]
    At,
    /// One grid cell after passing the beacon or airport (`+1`).
    After,
}

impl DelayOffset {
    /// Signed step offset (`-1`, `0`, or `+1`) along the plane's flight heading.
    pub const fn steps(self) -> i32 {
        match self {
            Self::Before => -1,
            Self::At => 0,
            Self::After => 1,
        }
    }

    /// Shift `anchor` by this offset along `dir`.
    pub const fn apply(self, anchor: Coord, dir: Direction) -> Coord {
        let step = self.steps();
        if step == 0 {
            anchor
        } else {
            let (dx, dy) = dir.delta();
            Coord::new(anchor.x + step * dx, anchor.y + step * dy)
        }
    }

    /// Compact suffix for info-panel formatting (`"-1"`, `""`, or `"+1"`).
    pub const fn info_suffix(self) -> &'static str {
        match self {
            Self::Before => "-1",
            Self::At => "",
            Self::After => "+1",
        }
    }
}

/// Location and optional ±1-cell flight-path offset at which a delayed maneuver triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DelayTrigger {
    pub location: DelayLocation,
    pub offset: DelayOffset,
}

impl DelayTrigger {
    pub const fn new(location: DelayLocation, offset: DelayOffset) -> Self {
        Self { location, offset }
    }

    pub const fn at(location: DelayLocation) -> Self {
        Self::new(location, DelayOffset::At)
    }

    pub const fn before(location: DelayLocation) -> Self {
        Self::new(location, DelayOffset::Before)
    }

    pub const fn after(location: DelayLocation) -> Self {
        Self::new(location, DelayOffset::After)
    }

    pub const fn with_offset(self, offset: DelayOffset) -> Self {
        Self {
            location: self.location,
            offset,
        }
    }

    pub const fn to_nav_target(self) -> NavTarget {
        self.location.to_nav_target()
    }

    pub const fn trigger_pos(self, anchor: Coord, dir: Direction) -> Coord {
        self.offset.apply(anchor, dir)
    }
}

impl From<DelayLocation> for DelayTrigger {
    fn from(location: DelayLocation) -> Self {
        Self::at(location)
    }
}

impl fmt::Display for DelayTrigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.location, self.offset.info_suffix())
    }
}

/// A maneuver queued to trigger when the plane passes over (or 1 space before/after) a beacon or airport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DelayedCommand {
    pub location: DelayLocation,
    pub offset: DelayOffset,
    pub action: HeadingCommand,
}

impl DelayedCommand {
    pub const fn trigger(&self) -> DelayTrigger {
        DelayTrigger::new(self.location, self.offset)
    }
}
