use std::fmt;
use std::fs;
use std::path::Path;

use crate::types::{Coord, Direction};

pub const MAX_OBJECTS: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitPoint {
    pub pos: Coord,
    pub dir: Direction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Airport {
    pub pos: Coord,
    pub dir: Direction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Beacon {
    pub pos: Coord,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineSegment {
    pub start: Coord,
    pub end: Coord,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AirspaceMap {
    pub name: String,
    pub update_secs: u64,
    pub newplane_interval: u32,
    pub width: i32,
    pub height: i32,
    pub exits: Vec<ExitPoint>,
    pub beacons: Vec<Beacon>,
    pub airports: Vec<Airport>,
    pub lines: Vec<LineSegment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapParseError {
    pub message: String,
}

impl MapParseError {
    fn new(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
        }
    }
}

impl fmt::Display for MapParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Map parse error: {}", self.message)
    }
}

impl std::error::Error for MapParseError {}

/// Built-in classic BSD Games airspace definitions (order matches `Game_List`).
pub const BUILTIN_GAMES: &[(&str, &str)] = &[
    ("default", include_str!("../games/default")),
    ("easy", include_str!("../games/easy")),
    ("crossover", include_str!("../games/crossover")),
    ("Killer", include_str!("../games/Killer")),
    ("game_2", include_str!("../games/game_2")),
    ("Atlantis", include_str!("../games/Atlantis")),
    ("OHare", include_str!("../games/OHare")),
    ("Tic-Tac-Toe", include_str!("../games/Tic-Tac-Toe")),
    ("airports", include_str!("../games/airports")),
    ("box", include_str!("../games/box")),
    ("crosshatch", include_str!("../games/crosshatch")),
    ("game_3", include_str!("../games/game_3")),
    ("game_4", include_str!("../games/game_4")),
    ("novice", include_str!("../games/novice")),
    ("two-corners", include_str!("../games/two-corners")),
];

pub fn builtin_game_names() -> Vec<&'static str> {
    BUILTIN_GAMES.iter().map(|(name, _)| *name).collect()
}

pub fn load_builtin_map(name: &str) -> Option<Result<AirspaceMap, MapParseError>> {
    BUILTIN_GAMES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(n, src)| parse_map(n, src))
}

/// Resolve a game by name or filesystem path.
///
/// Follows classic BSD `atc` behavior:
/// 1. Check built-in games by exact name.
/// 2. Check optional custom games directory (`./games/<name>` or explicit path).
/// 3. If not found, falls back to the `default` map (and reports `is_official = false` if custom file).
pub fn resolve_map(name: Option<&str>) -> Result<(AirspaceMap, bool), MapParseError> {
    let requested = match name {
        Some(n) if !n.is_empty() => n,
        _ => {
            let map = load_builtin_map("default").expect("default map exists")?;
            return Ok((map, true));
        }
    };

    if let Some(res) = load_builtin_map(requested) {
        return res.map(|m| (m, true));
    }

    let path = Path::new(requested);
    if path.is_file() {
        let content = fs::read_to_string(path)
            .map_err(|e| MapParseError::new(format!("Cannot read '{}': {}", requested, e)))?;
        let display_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(requested);
        return parse_map(display_name, &content).map(|m| (m, false));
    }

    // Classic BSD behavior: unknown game name falls back to default.
    let map = load_builtin_map("default").expect("default map exists")?;
    Ok((map, true))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Ident(String),
    Number(i32),
    Equals,
    Colon,
    Semicolon,
    LParen,
    RParen,
    LBracket,
    RBracket,
}

fn tokenize(input: &str) -> Result<Vec<Token>, MapParseError> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        match c {
            '=' => {
                tokens.push(Token::Equals);
                i += 1;
            }
            ':' => {
                tokens.push(Token::Colon);
                i += 1;
            }
            ';' => {
                tokens.push(Token::Semicolon);
                i += 1;
            }
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            '[' => {
                tokens.push(Token::LBracket);
                i += 1;
            }
            ']' => {
                tokens.push(Token::RBracket);
                i += 1;
            }
            c if c.is_ascii_digit() => {
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                let s: String = chars[start..i].iter().collect();
                let n = s
                    .parse::<i32>()
                    .map_err(|_| MapParseError::new(format!("Invalid number '{}'", s)))?;
                tokens.push(Token::Number(n));
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let s: String = chars[start..i].iter().collect();
                tokens.push(Token::Ident(s));
            }
            other => {
                return Err(MapParseError::new(format!(
                    "Unexpected character '{}'",
                    other
                )));
            }
        }
    }

    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        if self.pos < self.tokens.len() {
            let tok = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(tok)
        } else {
            None
        }
    }

    fn expect(&mut self, expected: Token) -> Result<(), MapParseError> {
        match self.next() {
            Some(t) if t == expected => Ok(()),
            Some(t) => Err(MapParseError::new(format!(
                "Expected {:?}, got {:?}",
                expected, t
            ))),
            None => Err(MapParseError::new(format!(
                "Unexpected EOF; expected {:?}",
                expected
            ))),
        }
    }

    fn expect_number(&mut self) -> Result<i32, MapParseError> {
        match self.next() {
            Some(Token::Number(n)) => Ok(n),
            other => Err(MapParseError::new(format!(
                "Expected number, got {:?}",
                other
            ))),
        }
    }

    fn expect_dir(&mut self) -> Result<Direction, MapParseError> {
        match self.next() {
            Some(Token::Ident(s)) if s.len() == 1 => {
                let ch = s.chars().next().unwrap();
                Direction::from_key(ch).ok_or_else(|| {
                    MapParseError::new(format!("Invalid direction key '{}'", ch))
                })
            }
            other => Err(MapParseError::new(format!(
                "Expected direction key (wedcxzaq), got {:?}",
                other
            ))),
        }
    }

    fn parse_coord(&mut self) -> Result<Coord, MapParseError> {
        self.expect(Token::LParen)?;
        let x = self.expect_number()?;
        let y = self.expect_number()?;
        self.expect(Token::RParen)?;
        Ok(Coord::new(x, y))
    }

    fn parse_coord_dir(&mut self) -> Result<(Coord, Direction), MapParseError> {
        self.expect(Token::LParen)?;
        let x = self.expect_number()?;
        let y = self.expect_number()?;
        let dir = self.expect_dir()?;
        self.expect(Token::RParen)?;
        Ok((Coord::new(x, y), dir))
    }
}

pub fn parse_map(name: &str, input: &str) -> Result<AirspaceMap, MapParseError> {
    let tokens = tokenize(input)?;
    let mut p = Parser::new(tokens);

    let mut update_secs: Option<u64> = None;
    let mut newplane_interval: Option<u32> = None;
    let mut width: Option<i32> = None;
    let mut height: Option<i32> = None;

    let mut exits = Vec::new();
    let mut beacons = Vec::new();
    let mut airports = Vec::new();
    let mut lines = Vec::new();
    let mut seen_items = false;

    while let Some(tok) = p.next() {
        let ident = match tok {
            Token::Ident(s) => s,
            other => {
                return Err(MapParseError::new(format!(
                    "Expected keyword, got {:?}",
                    other
                )));
            }
        };

        match ident.as_str() {
            "update" | "newplane" | "width" | "height" => {
                if seen_items {
                    return Err(MapParseError::new(format!(
                        "Definition '{}' must appear before item statements",
                        ident
                    )));
                }
                p.expect(Token::Equals)?;
                let val = p.expect_number()?;
                p.expect(Token::Semicolon)?;
                if val <= 0 {
                    return Err(MapParseError::new(format!(
                        "'{}' must be positive, got {}",
                        ident, val
                    )));
                }
                match ident.as_str() {
                    "update" => {
                        if update_secs.replace(val as u64).is_some() {
                            return Err(MapParseError::new("Duplicate 'update' definition"));
                        }
                    }
                    "newplane" => {
                        if newplane_interval.replace(val as u32).is_some() {
                            return Err(MapParseError::new("Duplicate 'newplane' definition"));
                        }
                    }
                    "width" => {
                        if width.replace(val).is_some() {
                            return Err(MapParseError::new("Duplicate 'width' definition"));
                        }
                    }
                    "height" => {
                        if height.replace(val).is_some() {
                            return Err(MapParseError::new("Duplicate 'height' definition"));
                        }
                    }
                    _ => unreachable!(),
                }
            }
            "exit" => {
                seen_items = true;
                p.expect(Token::Colon)?;
                while p.peek() != Some(&Token::Semicolon) {
                    let (pos, dir) = p.parse_coord_dir()?;
                    exits.push(ExitPoint { pos, dir });
                }
                p.expect(Token::Semicolon)?;
            }
            "beacon" => {
                seen_items = true;
                p.expect(Token::Colon)?;
                while p.peek() != Some(&Token::Semicolon) {
                    let pos = p.parse_coord()?;
                    beacons.push(Beacon { pos });
                }
                p.expect(Token::Semicolon)?;
            }
            "airport" => {
                seen_items = true;
                p.expect(Token::Colon)?;
                while p.peek() != Some(&Token::Semicolon) {
                    let (pos, dir) = p.parse_coord_dir()?;
                    airports.push(Airport { pos, dir });
                }
                p.expect(Token::Semicolon)?;
            }
            "line" => {
                seen_items = true;
                p.expect(Token::Colon)?;
                while p.peek() != Some(&Token::Semicolon) {
                    p.expect(Token::LBracket)?;
                    let start = p.parse_coord()?;
                    let end = p.parse_coord()?;
                    p.expect(Token::RBracket)?;
                    lines.push(LineSegment { start, end });
                }
                p.expect(Token::Semicolon)?;
            }
            other => {
                return Err(MapParseError::new(format!("Unknown keyword '{}'", other)));
            }
        }
    }

    let update_secs = update_secs.ok_or_else(|| MapParseError::new("Missing 'update'"))?;
    let newplane_interval =
        newplane_interval.ok_or_else(|| MapParseError::new("Missing 'newplane'"))?;
    let width = width.ok_or_else(|| MapParseError::new("Missing 'width'"))?;
    let height = height.ok_or_else(|| MapParseError::new("Missing 'height'"))?;

    let map = AirspaceMap {
        name: name.to_string(),
        update_secs,
        newplane_interval,
        width,
        height,
        exits,
        beacons,
        airports,
        lines,
    };

    map.validate()?;
    Ok(map)
}

impl AirspaceMap {
    pub fn validate(&self) -> Result<(), MapParseError> {
        if self.width < 3 || self.height < 3 {
            return Err(MapParseError::new("Map dimensions must be at least 3x3"));
        }
        if self.exits.len() > MAX_OBJECTS {
            return Err(MapParseError::new("At most 10 exits are supported"));
        }
        if self.beacons.len() > MAX_OBJECTS {
            return Err(MapParseError::new("At most 10 beacons are supported"));
        }
        if self.airports.len() > MAX_OBJECTS {
            return Err(MapParseError::new("At most 10 airports are supported"));
        }
        if self.exits.len() + self.airports.len() < 2 {
            return Err(MapParseError::new(
                "Map must have at least 2 exits/airports combined",
            ));
        }

        for (idx, exit) in self.exits.iter().enumerate() {
            if !self.is_on_border(exit.pos) {
                return Err(MapParseError::new(format!(
                    "Exit {} at ({}, {}) must lie on border",
                    idx, exit.pos.x, exit.pos.y
                )));
            }
            let (dx, dy) = exit.dir.delta();
            let next = Coord::new(exit.pos.x + dx, exit.pos.y + dy);
            if !self.is_inside_strict(next) {
                return Err(MapParseError::new(format!(
                    "Exit {} direction '{}' does not point inside arena",
                    idx,
                    exit.dir.to_key()
                )));
            }
        }

        for (idx, beacon) in self.beacons.iter().enumerate() {
            if !self.is_inside_strict(beacon.pos) {
                return Err(MapParseError::new(format!(
                    "Beacon {} at ({}, {}) must lie strictly inside border",
                    idx, beacon.pos.x, beacon.pos.y
                )));
            }
        }

        for (idx, airport) in self.airports.iter().enumerate() {
            if !self.is_inside_strict(airport.pos) {
                return Err(MapParseError::new(format!(
                    "Airport {} at ({}, {}) must lie strictly inside border",
                    idx, airport.pos.x, airport.pos.y
                )));
            }
        }

        for (idx, line) in self.lines.iter().enumerate() {
            if !self.is_in_bounds(line.start) || !self.is_in_bounds(line.end) {
                return Err(MapParseError::new(format!(
                    "Line {} has out-of-bounds endpoint",
                    idx
                )));
            }
            let dx = (line.end.x - line.start.x).abs();
            let dy = (line.end.y - line.start.y).abs();
            if dx != 0 && dy != 0 && dx != dy {
                return Err(MapParseError::new(format!(
                    "Line {} must be horizontal, vertical, or 45-degree diagonal",
                    idx
                )));
            }
        }

        Ok(())
    }

    pub fn is_in_bounds(&self, pos: Coord) -> bool {
        pos.x >= 0 && pos.x < self.width && pos.y >= 0 && pos.y < self.height
    }

    pub fn is_on_border(&self, pos: Coord) -> bool {
        self.is_in_bounds(pos)
            && (pos.x == 0 || pos.x == self.width - 1 || pos.y == 0 || pos.y == self.height - 1)
    }

    pub fn is_inside_strict(&self, pos: Coord) -> bool {
        pos.x > 0 && pos.x < self.width - 1 && pos.y > 0 && pos.y < self.height - 1
    }

    pub fn exit_at(&self, pos: Coord) -> Option<usize> {
        self.exits.iter().position(|e| e.pos == pos)
    }

    pub fn airport_at(&self, pos: Coord) -> Option<usize> {
        self.airports.iter().position(|a| a.pos == pos)
    }

    pub fn beacon_at(&self, pos: Coord) -> Option<usize> {
        self.beacons.iter().position(|b| b.pos == pos)
    }

    /// Initial fuel for a plane in this airspace (`width + height`).
    pub fn initial_fuel(&self) -> i32 {
        self.width + self.height
    }
}
