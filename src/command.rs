use crate::engine::PlaneCommand;
use crate::types::{
    AltitudeAction, CircleDir, DelayLocation, DelayOffset, DelayTrigger, Direction, NavTarget,
};

/// Maximum number of clock ticks accepted by tick-delayed commands (`1..=999`).
pub const MAX_DELAY_TICKS: u32 = 999;
/// Maximum absolute grid-cell offset before or after a delayed beacon/airport (`-999..=999`).
pub const MAX_DELAY_OFFSET: i32 = 999;
const MAX_DELAY_TICK_DIGITS: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavKind {
    Beacon,
    Airport,
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DelayKind {
    Beacon,
    Airport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParserState {
    Plane,
    Action,
    AltMode,
    AltRel { climb: bool },
    CircleDir,
    TurnMode,
    TurnRelDir { clockwise: bool },
    TurnTowardsKind,
    TurnTowardsNum { kind: NavKind },
    DelayOpt,
    DelayObj,
    DelayNum { kind: DelayKind },
    DelayOffset { shifted: bool },
    DelayTicksFirst,
    DelayTicks { ticks: u32, digits: u8 },
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Frame {
    state: ParserState,
    display: String,
    plane: Option<char>,
    command: Option<PlaneCommand>,
}

/// Interactive BSD `atc` command completion state machine.
///
/// Mirrors the classic single-key completion interface:
/// - Typing valid keys advances the state machine and expands readable text.
/// - Typing `?` surfaces context-sensitive valid next keys.
/// - Backspace pops the last semantic token cleanly.
/// - Pressing Enter on an empty buffer signals a clock fast-forward tick.
/// - Pressing Enter while an error is displayed clears the error and buffer.
#[derive(Debug, Clone)]
pub struct CommandInput {
    stack: Vec<Frame>,
    pub classic_mode: bool,
    pub help_hint: Option<String>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// Empty Enter: advance game clock immediately.
    FastForward,
    /// Enter while an error is displayed: clear the error and command buffer.
    Cleared,
    /// Valid syntactically complete command ready for semantic execution.
    Command { plane: char, command: PlaneCommand },
    /// Command is incomplete and cannot yet be submitted.
    Incomplete(String),
}

impl Default for CommandInput {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandInput {
    pub fn new() -> Self {
        Self {
            stack: vec![Frame {
                state: ParserState::Plane,
                display: String::new(),
                plane: None,
                command: None,
            }],
            classic_mode: false,
            help_hint: None,
            error_message: None,
        }
    }

    pub fn with_classic_mode(mut self, classic: bool) -> Self {
        self.classic_mode = classic;
        self
    }

    pub fn clear(&mut self) {
        self.stack.truncate(1);
        self.help_hint = None;
        self.error_message = None;
    }

    pub fn is_empty(&self) -> bool {
        self.stack.len() == 1
    }

    /// Lowercase letter (`a`–`z`) of the plane targeted by the current command buffer, if any.
    pub fn selected_plane(&self) -> Option<char> {
        self.current().plane
    }

    /// Partially or fully parsed command currently in the input buffer, if any.
    pub fn pending_command(&self) -> Option<&PlaneCommand> {
        self.current().command.as_ref()
    }

    fn current(&self) -> &Frame {
        self.stack.last().expect("stack never empty")
    }

    pub fn display_text(&self) -> String {
        let cur_state = self.current().state;
        let delay_preposition = if matches!(
            cur_state,
            ParserState::DelayTicksFirst | ParserState::DelayTicks { .. }
        ) {
            Some("after ".to_string())
        } else {
            self.current()
                .command
                .as_ref()
                .and_then(PlaneCommand::delay_trigger)
                .and_then(DelayTrigger::location_and_offset)
                .map(|(_, offset)| match offset.steps() {
                    n if n < 0 => format!("{} before ", -n),
                    0 => "at ".to_string(),
                    n => format!("{} after ", n),
                })
        };
        let mut out = String::new();
        for f in &self.stack {
            if f.state == ParserState::DelayObj {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                if let Some(prep) = delay_preposition.as_deref() {
                    out.push_str(prep);
                    continue;
                }
            }
            out.push_str(&f.display);
        }
        if let ParserState::DelayTicks { ticks, .. } = cur_state {
            if ticks == 1 {
                out.push_str("1 tick");
            } else {
                out.push_str(&format!("{} ticks", ticks));
            }
        }
        out
    }

    pub fn backspace(&mut self) {
        if self.stack.len() > 1 {
            self.stack.pop();
        }
        self.help_hint = None;
        self.error_message = None;
    }

    pub fn set_error(&mut self, msg: impl Into<String>) {
        self.error_message = Some(msg.into());
        self.help_hint = None;
    }

    /// Context-sensitive `?` completion string for the current state.
    pub fn available_help(&self) -> &'static str {
        match self.current().state {
            ParserState::Plane => {
                if self.classic_mode {
                    "a-z (plane) | ./<Enter> tick | Ctrl-C quit"
                } else {
                    "a-z (plane) | */Tab place beacon | ./<Enter> tick | > next plane | Ctrl-C quit"
                }
            }
            ParserState::Action => "a(ltitude) c(ircle) t(urn) m(ark) i(gnore) u(nmark)",
            ParserState::AltMode => "0-9 (feet x1000) c/+ (climb) d/- (descend)",
            ParserState::AltRel { .. } => "0-9 (relative feet x1000)",
            ParserState::CircleDir => {
                if self.classic_mode {
                    "l(eft) r(ight) a/@ (at beacon) <Enter>"
                } else {
                    "l(eft) r(ight) a/@ (at beacon/airport or ticks) <Enter>"
                }
            }
            ParserState::TurnMode => {
                "wedcxzaq (heading) l/-(left) r/+(right) L/R(90 deg) t(owards)"
            }
            ParserState::TurnRelDir { .. } => {
                if self.classic_mode {
                    "wedcxzq (angle) a/@ (at beacon) <Enter>"
                } else {
                    "wedcxzq (angle) a/@ (at beacon/airport or ticks) <Enter>"
                }
            }
            ParserState::TurnTowardsKind => "a(irport) b/*(beacon) e(xit)",
            ParserState::TurnTowardsNum { .. } => "0-9 (target number)",
            ParserState::DelayOpt => {
                if self.classic_mode {
                    "a/@ (at beacon) <Enter>"
                } else {
                    "a/@ (at beacon/airport or ticks) <Enter>"
                }
            }
            ParserState::DelayObj => {
                if self.classic_mode {
                    "b/* (beacon)"
                } else {
                    "a(irport) b/*(beacon) 1-9/t(icks)"
                }
            }
            ParserState::DelayNum { kind } => match kind {
                DelayKind::Beacon => "0-9 (beacon number)",
                DelayKind::Airport => "0-9 (airport number)",
            },
            ParserState::DelayOffset { .. } => {
                "Up/Down (before/after) | <Enter> to execute | . tick | <Backspace> to edit"
            }
            ParserState::DelayTicksFirst => "1-9 (ticks)",
            ParserState::DelayTicks { digits, .. } => {
                if digits < MAX_DELAY_TICK_DIGITS {
                    "0-9/Up/Down (ticks) <Enter>"
                } else {
                    "Up/Down (ticks) | <Enter> to execute | . tick | <Backspace> to edit"
                }
            }
            ParserState::Done => "<Enter> to execute | . tick | <Backspace> to edit",
        }
    }

    /// Process a single typed character. Returns `true` if accepted or `?` help requested.
    pub fn push_char(&mut self, ch: char) -> bool {
        if ch == '?' {
            self.help_hint = Some(self.available_help().to_string());
            self.error_message = None;
            return true;
        }

        self.help_hint = None;
        self.error_message = None;

        let cur = self.current().clone();
        let next_frame = match cur.state {
            ParserState::Plane => {
                if ch.is_ascii_alphabetic() {
                    let letter = ch.to_ascii_lowercase();
                    Some(Frame {
                        state: ParserState::Action,
                        display: format!("{}: ", letter),
                        plane: Some(letter),
                        command: None,
                    })
                } else {
                    None
                }
            }
            ParserState::Action => match ch.to_ascii_lowercase() {
                'a' => Some(Frame {
                    state: ParserState::AltMode,
                    display: "altitude ".to_string(),
                    plane: cur.plane,
                    command: None,
                }),
                'c' => Some(Frame {
                    state: ParserState::CircleDir,
                    display: "circle ".to_string(),
                    plane: cur.plane,
                    command: Some(PlaneCommand::Circle {
                        dir: CircleDir::Right,
                        at: None,
                    }),
                }),
                't' => Some(Frame {
                    state: ParserState::TurnMode,
                    display: "turn ".to_string(),
                    plane: cur.plane,
                    command: None,
                }),
                'm' => Some(Frame {
                    state: ParserState::Done,
                    display: "mark".to_string(),
                    plane: cur.plane,
                    command: Some(PlaneCommand::Mark),
                }),
                'i' => Some(Frame {
                    state: ParserState::Done,
                    display: "ignore".to_string(),
                    plane: cur.plane,
                    command: Some(PlaneCommand::Ignore),
                }),
                'u' => Some(Frame {
                    state: ParserState::Done,
                    display: "unmark".to_string(),
                    plane: cur.plane,
                    command: Some(PlaneCommand::Unmark),
                }),
                _ => None,
            },
            ParserState::AltMode => match ch {
                '0'..='9' => {
                    let n = (ch as u8 - b'0') as i32;
                    Some(Frame {
                        state: if self.classic_mode {
                            ParserState::Done
                        } else {
                            ParserState::DelayOpt
                        },
                        display: format!("{}000 feet", n),
                        plane: cur.plane,
                        command: Some(PlaneCommand::SetAltitude(n)),
                    })
                }
                'c' | 'C' | '+' => Some(Frame {
                    state: ParserState::AltRel { climb: true },
                    display: "climb ".to_string(),
                    plane: cur.plane,
                    command: None,
                }),
                'd' | 'D' | '-' => Some(Frame {
                    state: ParserState::AltRel { climb: false },
                    display: "descend ".to_string(),
                    plane: cur.plane,
                    command: None,
                }),
                _ => None,
            },
            ParserState::AltRel { climb } => match ch {
                '0'..='9' => {
                    let n = (ch as u8 - b'0') as i32;
                    let cmd = if climb {
                        PlaneCommand::Climb(n)
                    } else {
                        PlaneCommand::Descend(n)
                    };
                    Some(Frame {
                        state: if self.classic_mode {
                            ParserState::Done
                        } else {
                            ParserState::DelayOpt
                        },
                        display: format!("{}000 feet", n),
                        plane: cur.plane,
                        command: Some(cmd),
                    })
                }
                _ => None,
            },
            ParserState::CircleDir => match ch.to_ascii_lowercase() {
                'l' => Some(Frame {
                    state: ParserState::DelayOpt,
                    display: "left ".to_string(),
                    plane: cur.plane,
                    command: Some(PlaneCommand::Circle {
                        dir: CircleDir::Left,
                        at: None,
                    }),
                }),
                'r' => Some(Frame {
                    state: ParserState::DelayOpt,
                    display: "right ".to_string(),
                    plane: cur.plane,
                    command: Some(PlaneCommand::Circle {
                        dir: CircleDir::Right,
                        at: None,
                    }),
                }),
                'a' | '@' => Some(Frame {
                    state: ParserState::DelayObj,
                    display: "at ".to_string(),
                    plane: cur.plane,
                    command: cur.command,
                }),
                _ => None,
            },
            ParserState::TurnMode => match ch {
                'L' => Some(Frame {
                    state: ParserState::DelayOpt,
                    display: "hard left ".to_string(),
                    plane: cur.plane,
                    command: Some(PlaneCommand::TurnRelative {
                        clockwise: false,
                        steps: 2,
                        at: None,
                    }),
                }),
                'R' => Some(Frame {
                    state: ParserState::DelayOpt,
                    display: "hard right ".to_string(),
                    plane: cur.plane,
                    command: Some(PlaneCommand::TurnRelative {
                        clockwise: true,
                        steps: 2,
                        at: None,
                    }),
                }),
                'l' | '-' => Some(Frame {
                    state: ParserState::TurnRelDir { clockwise: false },
                    display: "left ".to_string(),
                    plane: cur.plane,
                    command: Some(PlaneCommand::TurnRelative {
                        clockwise: false,
                        steps: 1,
                        at: None,
                    }),
                }),
                'r' | '+' => Some(Frame {
                    state: ParserState::TurnRelDir { clockwise: true },
                    display: "right ".to_string(),
                    plane: cur.plane,
                    command: Some(PlaneCommand::TurnRelative {
                        clockwise: true,
                        steps: 1,
                        at: None,
                    }),
                }),
                't' | 'T' => Some(Frame {
                    state: ParserState::TurnTowardsKind,
                    display: "towards ".to_string(),
                    plane: cur.plane,
                    command: None,
                }),
                other => Direction::from_key(other).map(|dir| Frame {
                    state: ParserState::DelayOpt,
                    display: format!("{} ", dir.degrees()),
                    plane: cur.plane,
                    command: Some(PlaneCommand::TurnTo { dir, at: None }),
                }),
            },
            ParserState::TurnRelDir { clockwise } => match ch.to_ascii_lowercase() {
                // Classic BSD `atc` disambiguates `a` as "at" here (e.g., `atlab1`).
                'a' | '@' => Some(Frame {
                    state: ParserState::DelayObj,
                    display: "at ".to_string(),
                    plane: cur.plane,
                    command: cur.command,
                }),
                other => Direction::from_key(other).map(|dir| {
                    let steps = dir.index();
                    Frame {
                        state: ParserState::DelayOpt,
                        display: format!("{} deg ", dir.degrees()),
                        plane: cur.plane,
                        command: Some(PlaneCommand::TurnRelative {
                            clockwise,
                            steps,
                            at: None,
                        }),
                    }
                }),
            },
            ParserState::TurnTowardsKind => match ch.to_ascii_lowercase() {
                'a' => Some(Frame {
                    state: ParserState::TurnTowardsNum {
                        kind: NavKind::Airport,
                    },
                    display: "airport ".to_string(),
                    plane: cur.plane,
                    command: None,
                }),
                'b' | '*' => Some(Frame {
                    state: ParserState::TurnTowardsNum {
                        kind: NavKind::Beacon,
                    },
                    display: "beacon ".to_string(),
                    plane: cur.plane,
                    command: None,
                }),
                'e' => Some(Frame {
                    state: ParserState::TurnTowardsNum {
                        kind: NavKind::Exit,
                    },
                    display: "exit ".to_string(),
                    plane: cur.plane,
                    command: None,
                }),
                _ => None,
            },
            ParserState::TurnTowardsNum { kind } => match ch {
                '0'..='9' => {
                    let idx = (ch as u8 - b'0') as usize;
                    let target = match kind {
                        NavKind::Beacon => NavTarget::Beacon(idx),
                        NavKind::Airport => NavTarget::Airport(idx),
                        NavKind::Exit => NavTarget::Exit(idx),
                    };
                    Some(Frame {
                        state: ParserState::DelayOpt,
                        display: format!("#{} ", idx),
                        plane: cur.plane,
                        command: Some(PlaneCommand::TurnTowards { target, at: None }),
                    })
                }
                _ => None,
            },
            ParserState::DelayOpt => match ch.to_ascii_lowercase() {
                'a' | '@' => Some(Frame {
                    state: ParserState::DelayObj,
                    display: "at ".to_string(),
                    plane: cur.plane,
                    command: cur.command,
                }),
                _ => None,
            },
            ParserState::DelayObj => match ch.to_ascii_lowercase() {
                'b' | '*' => Some(Frame {
                    state: ParserState::DelayNum {
                        kind: DelayKind::Beacon,
                    },
                    display: "beacon ".to_string(),
                    plane: cur.plane,
                    command: cur.command,
                }),
                'a' if !self.classic_mode => Some(Frame {
                    state: ParserState::DelayNum {
                        kind: DelayKind::Airport,
                    },
                    display: "airport ".to_string(),
                    plane: cur.plane,
                    command: cur.command,
                }),
                't' if !self.classic_mode => Some(Frame {
                    state: ParserState::DelayTicksFirst,
                    display: String::new(),
                    plane: cur.plane,
                    command: cur.command,
                }),
                '1'..='9' if !self.classic_mode => {
                    let ticks = (ch as u8 - b'0') as u32;
                    let updated_cmd = cur
                        .command
                        .map(|cmd| attach_delay(cmd, DelayTrigger::after_ticks(ticks)));
                    Some(Frame {
                        state: ParserState::DelayTicks { ticks, digits: 1 },
                        display: String::new(),
                        plane: cur.plane,
                        command: updated_cmd,
                    })
                }
                _ => None,
            },
            ParserState::DelayNum { kind } => match ch {
                '0'..='9' => {
                    let idx = (ch as u8 - b'0') as usize;
                    let location = match kind {
                        DelayKind::Beacon => DelayLocation::Beacon(idx),
                        DelayKind::Airport => DelayLocation::Airport(idx),
                    };
                    let allow_offset = !self.classic_mode
                        && !(kind == DelayKind::Airport
                            && matches!(cur.command, Some(PlaneCommand::Circle { .. })));
                    let updated_cmd = cur
                        .command
                        .map(|cmd| attach_delay(cmd, DelayTrigger::at(location)));
                    Some(Frame {
                        state: if allow_offset {
                            ParserState::DelayOffset { shifted: false }
                        } else {
                            ParserState::Done
                        },
                        display: format!("#{}", idx),
                        plane: cur.plane,
                        command: updated_cmd,
                    })
                }
                _ => None,
            },
            ParserState::DelayOffset { .. } => None,
            ParserState::DelayTicksFirst => match ch {
                '1'..='9' => {
                    let ticks = (ch as u8 - b'0') as u32;
                    let updated_cmd = cur
                        .command
                        .map(|cmd| attach_delay(cmd, DelayTrigger::after_ticks(ticks)));
                    Some(Frame {
                        state: ParserState::DelayTicks { ticks, digits: 1 },
                        display: String::new(),
                        plane: cur.plane,
                        command: updated_cmd,
                    })
                }
                _ => None,
            },
            ParserState::DelayTicks { ticks, digits } => match ch {
                '0'..='9' if digits < MAX_DELAY_TICK_DIGITS => {
                    let next_ticks = ticks * 10 + (ch as u8 - b'0') as u32;
                    if next_ticks > MAX_DELAY_TICKS {
                        None
                    } else {
                        let updated_cmd = cur
                            .command
                            .map(|cmd| attach_delay(cmd, DelayTrigger::after_ticks(next_ticks)));
                        Some(Frame {
                            state: ParserState::DelayTicks {
                                ticks: next_ticks,
                                digits: digits + 1,
                            },
                            display: String::new(),
                            plane: cur.plane,
                            command: updated_cmd,
                        })
                    }
                }
                _ => None,
            },
            ParserState::Done => None,
        };

        if let Some(frame) = next_frame {
            self.stack.push(frame);
            true
        } else {
            false
        }
    }

    fn push_delay_tick_frames(&mut self, ticks: u32) {
        let base = self.current().clone();
        let text = ticks.to_string();
        let mut accum = 0u32;
        for (i, byte) in text.bytes().enumerate() {
            accum = accum * 10 + (byte - b'0') as u32;
            let updated_cmd = base
                .command
                .clone()
                .map(|cmd| attach_delay(cmd, DelayTrigger::after_ticks(accum)));
            self.stack.push(Frame {
                state: ParserState::DelayTicks {
                    ticks: accum,
                    digits: (i + 1) as u8,
                },
                display: String::new(),
                plane: base.plane,
                command: updated_cmd,
            });
        }
    }

    fn pop_delay_clause(&mut self) {
        while matches!(
            self.current().state,
            ParserState::DelayTicks { .. } | ParserState::DelayTicksFirst
        ) {
            self.stack.pop();
        }
        if self.current().state == ParserState::DelayObj {
            self.stack.pop();
        }
    }

    /// Adjust the location delay offset (before/after a beacon or airport) by `delta` grid cells
    /// (e.g., `+1` for Up arrow = further after, `-1` for Down arrow = further before) in
    /// non-classic mode.
    ///
    /// - Active only in `ParserState::DelayOffset` (e.g., after `atd@b0`, `aa0@a1`, `ac@b0`).
    /// - Clamps the offset to `-MAX_DELAY_OFFSET..=MAX_DELAY_OFFSET`.
    /// - Returning to `0` pops back to the unshifted `at` frame so a subsequent `Backspace` edits
    ///   the beacon/airport number cleanly, while a single `Backspace` from any non-zero offset
    ///   reverts cleanly to `at`.
    /// - Returns `true` if the command buffer was in a location-offset state and handled the event.
    pub fn adjust_delay_offset(&mut self, delta: i32) -> bool {
        if self.classic_mode || delta == 0 {
            return false;
        }
        let ParserState::DelayOffset { shifted } = self.current().state else {
            return false;
        };

        self.help_hint = None;
        self.error_message = None;

        let current_steps = self
            .current()
            .command
            .as_ref()
            .and_then(PlaneCommand::delay_trigger)
            .and_then(DelayTrigger::location_and_offset)
            .map(|(_, offset)| offset.steps())
            .unwrap_or(0);
        let next = ((current_steps as i64) + (delta as i64))
            .clamp(-(MAX_DELAY_OFFSET as i64), MAX_DELAY_OFFSET as i64) as i32;

        if next == 0 {
            if shifted {
                self.stack.pop();
            }
        } else {
            let next_offset = DelayOffset::new(next);
            if shifted {
                if let Some(top) = self.stack.last_mut() {
                    top.command = top
                        .command
                        .take()
                        .map(|cmd| attach_delay_offset(cmd, next_offset));
                }
            } else {
                let cur = self.current().clone();
                self.stack.push(Frame {
                    state: ParserState::DelayOffset { shifted: true },
                    display: String::new(),
                    plane: cur.plane,
                    command: cur.command.map(|cmd| attach_delay_offset(cmd, next_offset)),
                });
            }
        }
        true
    }

    /// Adjust the tick-delay count by `delta` (e.g., `+1` for Up arrow, `-1` for Down arrow) in
    /// non-classic mode.
    ///
    /// - From a delayable immediate command (`aa0`, `atd`, `ac`, `atl`, etc.) or `DelayObj` /
    ///   `DelayTicksFirst` (`aa0@`, `aa0@t`), positive `delta` enters tick-delay mode starting at
    ///   `delta.clamp(1, MAX_DELAY_TICKS)`.
    /// - From `DelayTicks { ticks, .. }`, increments/decrements `ticks` within `1..=MAX_DELAY_TICKS`,
    ///   or returns cleanly to the immediate command when adjusted to `<= 0`.
    /// - Returns `true` if the command buffer was updated.
    pub fn adjust_delay_ticks(&mut self, delta: i32) -> bool {
        if self.classic_mode || delta == 0 {
            return false;
        }
        let cur = self.current().clone();
        match cur.state {
            ParserState::DelayOpt | ParserState::CircleDir | ParserState::TurnRelDir { .. } => {
                if delta <= 0 {
                    return false;
                }
                self.help_hint = None;
                self.error_message = None;
                self.stack.push(Frame {
                    state: ParserState::DelayObj,
                    display: "at ".to_string(),
                    plane: cur.plane,
                    command: cur.command,
                });
                let next = (delta as u32).clamp(1, MAX_DELAY_TICKS);
                self.push_delay_tick_frames(next);
                true
            }
            ParserState::DelayObj | ParserState::DelayTicksFirst => {
                self.help_hint = None;
                self.error_message = None;
                if delta > 0 {
                    let next = (delta as u32).clamp(1, MAX_DELAY_TICKS);
                    self.push_delay_tick_frames(next);
                } else {
                    self.pop_delay_clause();
                }
                true
            }
            ParserState::DelayTicks { ticks, .. } => {
                self.help_hint = None;
                self.error_message = None;
                let next = (ticks as i64) + (delta as i64);
                if next <= 0 {
                    self.pop_delay_clause();
                } else {
                    let clamped = (next as u32).min(MAX_DELAY_TICKS);
                    while matches!(self.current().state, ParserState::DelayTicks { .. }) {
                        self.stack.pop();
                    }
                    self.push_delay_tick_frames(clamped);
                }
                true
            }
            _ => false,
        }
    }

    /// Submit the current command buffer (Enter key).
    pub fn submit(&mut self) -> SubmitOutcome {
        if self.error_message.is_some() {
            self.clear();
            return SubmitOutcome::Cleared;
        }

        if self.is_empty() {
            self.help_hint = None;
            return SubmitOutcome::FastForward;
        }

        let cur = self.current();
        let can_submit = matches!(
            cur.state,
            ParserState::CircleDir
                | ParserState::TurnRelDir { .. }
                | ParserState::DelayOpt
                | ParserState::DelayOffset { .. }
                | ParserState::DelayTicks { .. }
                | ParserState::Done
        );

        if can_submit {
            if let (Some(plane), Some(command)) = (cur.plane, cur.command.clone()) {
                return SubmitOutcome::Command { plane, command };
            }
        }

        let msg = format!("Incomplete command (expected: {})", self.available_help());
        self.error_message = Some(msg.clone());
        SubmitOutcome::Incomplete(msg)
    }

    /// Convenience helper for tests: feed a string of keystrokes and submit.
    pub fn parse_str(input: &str) -> Result<(char, PlaneCommand), String> {
        let mut ci = Self::new();
        for ch in input.chars() {
            if !ci.push_char(ch) {
                return Err(format!("Unexpected character '{}' in '{}'", ch, input));
            }
        }
        match ci.submit() {
            SubmitOutcome::Command { plane, command } => Ok((plane, command)),
            SubmitOutcome::FastForward | SubmitOutcome::Cleared => Err("Empty command".to_string()),
            SubmitOutcome::Incomplete(msg) => Err(msg),
        }
    }
}

fn attach_delay(cmd: PlaneCommand, trigger: DelayTrigger) -> PlaneCommand {
    match cmd {
        PlaneCommand::SetAltitude(alt) => PlaneCommand::DelayedAltitude {
            action: AltitudeAction::Set(alt),
            trigger,
        },
        PlaneCommand::Climb(delta) => PlaneCommand::DelayedAltitude {
            action: AltitudeAction::Climb(delta),
            trigger,
        },
        PlaneCommand::Descend(delta) => PlaneCommand::DelayedAltitude {
            action: AltitudeAction::Descend(delta),
            trigger,
        },
        PlaneCommand::DelayedAltitude { action, .. } => {
            PlaneCommand::DelayedAltitude { action, trigger }
        }
        PlaneCommand::Circle { dir, .. } => PlaneCommand::Circle {
            dir,
            at: Some(trigger),
        },
        PlaneCommand::TurnTo { dir, .. } => PlaneCommand::TurnTo {
            dir,
            at: Some(trigger),
        },
        PlaneCommand::TurnRelative {
            clockwise, steps, ..
        } => PlaneCommand::TurnRelative {
            clockwise,
            steps,
            at: Some(trigger),
        },
        PlaneCommand::TurnTowards { target, .. } => PlaneCommand::TurnTowards {
            target,
            at: Some(trigger),
        },
        other => other,
    }
}

fn attach_delay_offset(cmd: PlaneCommand, offset: DelayOffset) -> PlaneCommand {
    match cmd {
        PlaneCommand::DelayedAltitude { action, trigger } => PlaneCommand::DelayedAltitude {
            action,
            trigger: trigger.with_offset(offset),
        },
        PlaneCommand::Circle { dir, at } => PlaneCommand::Circle {
            dir,
            at: at.map(|t| t.with_offset(offset)),
        },
        PlaneCommand::TurnTo { dir, at } => PlaneCommand::TurnTo {
            dir,
            at: at.map(|t| t.with_offset(offset)),
        },
        PlaneCommand::TurnRelative {
            clockwise,
            steps,
            at,
        } => PlaneCommand::TurnRelative {
            clockwise,
            steps,
            at: at.map(|t| t.with_offset(offset)),
        },
        PlaneCommand::TurnTowards { target, at } => PlaneCommand::TurnTowards {
            target,
            at: at.map(|t| t.with_offset(offset)),
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_plane_tracks_typed_plane_across_edits_help_and_errors() {
        let mut ci = CommandInput::new();
        assert_eq!(ci.selected_plane(), None);

        // Uppercase plane letters are normalized to lowercase.
        assert!(ci.push_char('A'));
        assert_eq!(ci.selected_plane(), Some('a'));

        // Subsequent tokens and '?' help preserve the selected plane.
        assert!(ci.push_char('t'));
        assert!(ci.push_char('l'));
        assert!(ci.push_char('?'));
        assert_eq!(ci.selected_plane(), Some('a'));

        // Backspacing intermediate tokens keeps the plane; backspacing the plane clears it.
        ci.backspace();
        assert_eq!(ci.selected_plane(), Some('a'));
        ci.backspace();
        assert_eq!(ci.selected_plane(), Some('a'));
        ci.backspace();
        assert_eq!(ci.selected_plane(), None);

        // Incomplete submit sets an error while keeping the plane selected for editing;
        // submitting again clears the error and the selected plane.
        assert!(ci.push_char('c'));
        assert_eq!(ci.selected_plane(), Some('c'));
        assert!(matches!(ci.submit(), SubmitOutcome::Incomplete(_)));
        assert!(ci.error_message.is_some());
        assert_eq!(ci.selected_plane(), Some('c'));
        assert_eq!(ci.submit(), SubmitOutcome::Cleared);
        assert_eq!(ci.selected_plane(), None);

        // Explicit clear drops the selected plane.
        assert!(ci.push_char('z'));
        assert_eq!(ci.selected_plane(), Some('z'));
        ci.clear();
        assert_eq!(ci.selected_plane(), None);
    }

    #[test]
    fn pending_command_tracks_turns_targets_delays_and_edits() {
        let mut ci = CommandInput::new();
        assert_eq!(ci.pending_command(), None);

        // Plane + 't' has no concrete command yet.
        assert!(ci.push_char('a'));
        assert_eq!(ci.pending_command(), None);
        assert!(ci.push_char('t'));
        assert_eq!(ci.pending_command(), None);

        // Relative turn: 'l' yields 1 step CCW; adding 'd' refines to 2 steps CCW; backspace reverts.
        assert!(ci.push_char('l'));
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnRelative {
                clockwise: false,
                steps: 1,
                at: None,
            })
        );
        assert!(ci.push_char('d'));
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnRelative {
                clockwise: false,
                steps: 2,
                at: None,
            })
        );
        ci.backspace();
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnRelative {
                clockwise: false,
                steps: 1,
                at: None,
            })
        );
        ci.backspace();
        assert_eq!(ci.pending_command(), None);

        // Turn towards exit with delayed beacon and '?' help.
        assert!(ci.push_char('t'));
        assert_eq!(ci.pending_command(), None);
        assert!(ci.push_char('e'));
        assert_eq!(ci.pending_command(), None);
        assert!(ci.push_char('2'));
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnTowards {
                target: NavTarget::Exit(2),
                at: None,
            })
        );
        assert!(ci.push_char('?'));
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnTowards {
                target: NavTarget::Exit(2),
                at: None,
            })
        );
        assert!(ci.push_char('@'));
        assert!(ci.push_char('b'));
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnTowards {
                target: NavTarget::Exit(2),
                at: None,
            })
        );
        assert!(ci.push_char('1'));
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnTowards {
                target: NavTarget::Exit(2),
                at: Some(DelayTrigger::at(DelayLocation::Beacon(1))),
            })
        );

        // Error preserves pending command for backspace editing; clear drops it.
        ci.set_error("Beacon is not in flight path");
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnTowards {
                target: NavTarget::Exit(2),
                at: Some(DelayTrigger::at(DelayLocation::Beacon(1))),
            })
        );
        ci.backspace();
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnTowards {
                target: NavTarget::Exit(2),
                at: None,
            })
        );
        // Backspace past 'b', switch to delayed airport 'a0', verify display and pending command.
        ci.backspace();
        assert_eq!(ci.display_text(), "a: turn towards exit #2 at ");
        assert!(ci.push_char('a'));
        assert_eq!(ci.display_text(), "a: turn towards exit #2 at airport ");
        assert_eq!(ci.available_help(), "0-9 (airport number)");
        assert!(ci.push_char('0'));
        assert_eq!(ci.display_text(), "a: turn towards exit #2 at airport #0");
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnTowards {
                target: NavTarget::Exit(2),
                at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
            })
        );
        ci.clear();
        assert_eq!(ci.pending_command(), None);

        // Circle with delayed beacon and delayed airport.
        for ch in ['b', 'c', '@', 'b', '0'] {
            assert!(ci.push_char(ch));
        }
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::Circle {
                dir: CircleDir::Right,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            })
        );
        ci.clear();
        for ch in ['b', 'c', 'a', 'a', '2'] {
            assert!(ci.push_char(ch));
        }
        assert_eq!(ci.display_text(), "b: circle at airport #2");
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::Circle {
                dir: CircleDir::Right,
                at: Some(DelayTrigger::at(DelayLocation::Airport(2))),
            })
        );
    }

    #[test]
    fn classic_mode_restricts_delayed_commands_to_beacons() {
        let mut ci = CommandInput::new().with_classic_mode(true);
        assert!(ci.push_char('a'));
        assert!(ci.push_char('c'));
        assert_eq!(
            ci.available_help(),
            "l(eft) r(ight) a/@ (at beacon) <Enter>"
        );
        assert!(ci.push_char('@'));
        assert_eq!(ci.available_help(), "b/* (beacon)");
        assert!(!ci.push_char('a'));
        assert!(!ci.push_char('A'));
        assert!(ci.push_char('b'));
        assert_eq!(ci.available_help(), "0-9 (beacon number)");
        assert!(ci.push_char('0'));
        // Classic mode does not allow before/after modifiers.
        assert_eq!(
            ci.available_help(),
            "<Enter> to execute | . tick | <Backspace> to edit"
        );
        assert!(!ci.push_char('b'));
        assert!(!ci.push_char('a'));
        assert_eq!(
            ci.submit(),
            SubmitOutcome::Command {
                plane: 'a',
                command: PlaneCommand::Circle {
                    dir: CircleDir::Right,
                    at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
                },
            }
        );

        ci.clear();
        assert!(ci.push_char('a'));
        assert!(ci.push_char('t'));
        assert!(ci.push_char('l'));
        assert_eq!(
            ci.available_help(),
            "wedcxzq (angle) a/@ (at beacon) <Enter>"
        );
        assert!(ci.push_char('d'));
        assert_eq!(ci.available_help(), "a/@ (at beacon) <Enter>");
    }

    #[test]
    fn delayed_before_and_after_modifiers_parse_display_backspace_and_restrictions() {
        // Turn at beacon: Up/Down adjust multi-step after/before offsets; a/b/+- are rejected.
        let mut ci = CommandInput::new();
        assert!(!ci.adjust_delay_offset(1)); // Plane
        for ch in ['a', 't', 'd', '@', 'b', '0'] {
            assert!(ci.push_char(ch));
        }
        assert_eq!(ci.display_text(), "a: turn 90 at beacon #0");
        assert_eq!(
            ci.available_help(),
            "Up/Down (before/after) | <Enter> to execute | . tick | <Backspace> to edit"
        );
        assert!(!ci.push_char('b'));
        assert!(!ci.push_char('a'));
        assert!(!ci.push_char('B'));
        assert!(!ci.push_char('A'));
        assert!(!ci.push_char('-'));
        assert!(!ci.push_char('+'));
        assert!(!ci.adjust_delay_offset(0));

        // Down steps into before (-1, -2, -3).
        assert!(ci.adjust_delay_offset(-1));
        assert_eq!(ci.display_text(), "a: turn 90 1 before beacon #0");
        assert_eq!(
            ci.available_help(),
            "Up/Down (before/after) | <Enter> to execute | . tick | <Backspace> to edit"
        );
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: Some(DelayTrigger::before(DelayLocation::Beacon(0))),
            })
        );
        assert!(ci.adjust_delay_offset(-1));
        assert_eq!(ci.display_text(), "a: turn 90 2 before beacon #0");
        assert!(ci.adjust_delay_offset(-1));
        assert_eq!(ci.display_text(), "a: turn 90 3 before beacon #0");
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: Some(DelayTrigger::new(
                    DelayLocation::Beacon(0),
                    DelayOffset::before(3),
                )),
            })
        );
        assert!(!ci.push_char('a'));
        assert!(!ci.push_char('b'));

        // A single Backspace reverts from any shifted offset cleanly back to "at beacon #0".
        ci.backspace();
        assert_eq!(ci.display_text(), "a: turn 90 at beacon #0");
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            })
        );

        // Up steps into after (+1, +2), Down steps back through 0 cleanly, and another Backspace edits #0.
        assert!(ci.adjust_delay_offset(1));
        assert_eq!(ci.display_text(), "a: turn 90 1 after beacon #0");
        assert!(ci.adjust_delay_offset(1));
        assert_eq!(ci.display_text(), "a: turn 90 2 after beacon #0");
        assert_eq!(
            ci.submit(),
            SubmitOutcome::Command {
                plane: 'a',
                command: PlaneCommand::TurnTo {
                    dir: Direction::EAST,
                    at: Some(DelayTrigger::new(
                        DelayLocation::Beacon(0),
                        DelayOffset::after(2),
                    )),
                },
            }
        );
        assert!(ci.adjust_delay_offset(-2));
        assert_eq!(ci.display_text(), "a: turn 90 at beacon #0");
        // Returning to 0 via Down popped the shifted frame, so Backspace now removes `#0`.
        ci.backspace();
        assert_eq!(ci.display_text(), "a: turn 90 at beacon ");
        assert!(ci.push_char('0'));

        // Clamps to -MAX_DELAY_OFFSET..=MAX_DELAY_OFFSET.
        assert!(ci.adjust_delay_offset(10_000));
        assert_eq!(
            ci.display_text(),
            format!("a: turn 90 {} after beacon #0", MAX_DELAY_OFFSET)
        );
        assert!(ci.adjust_delay_offset(1));
        assert_eq!(
            ci.display_text(),
            format!("a: turn 90 {} after beacon #0", MAX_DELAY_OFFSET)
        );
        assert!(ci.adjust_delay_offset(-10_000));
        assert_eq!(
            ci.display_text(),
            format!("a: turn 90 {} before beacon #0", MAX_DELAY_OFFSET)
        );
        assert!(ci.adjust_delay_offset(-1));
        assert_eq!(
            ci.display_text(),
            format!("a: turn 90 {} before beacon #0", MAX_DELAY_OFFSET)
        );

        // Turn towards at airport supports multi-step offsets.
        ci.clear();
        for ch in ['a', 't', 't', 'e', '2', '@', 'a', '1'] {
            assert!(ci.push_char(ch));
        }
        assert!(ci.adjust_delay_offset(-2));
        assert_eq!(
            ci.display_text(),
            "a: turn towards exit #2 2 before airport #1"
        );
        assert_eq!(
            ci.submit(),
            SubmitOutcome::Command {
                plane: 'a',
                command: PlaneCommand::TurnTowards {
                    target: NavTarget::Exit(2),
                    at: Some(DelayTrigger::new(
                        DelayLocation::Airport(1),
                        DelayOffset::before(2),
                    )),
                },
            }
        );

        // Circle at beacon supports multi-step offsets.
        ci.clear();
        for ch in ['c', 'c', 'l', '@', 'b', '2'] {
            assert!(ci.push_char(ch));
        }
        assert!(ci.adjust_delay_offset(3));
        assert_eq!(ci.display_text(), "c: circle left 3 after beacon #2");
        assert_eq!(
            ci.submit(),
            SubmitOutcome::Command {
                plane: 'c',
                command: PlaneCommand::Circle {
                    dir: CircleDir::Left,
                    at: Some(DelayTrigger::new(
                        DelayLocation::Beacon(2),
                        DelayOffset::after(3),
                    )),
                },
            }
        );

        // Relative turn supports arrow offsets and Enter directly submits exact 'at'.
        ci.clear();
        for ch in ['a', 't', 'l', '@', 'b', '0'] {
            assert!(ci.push_char(ch));
        }
        assert!(ci.adjust_delay_offset(-1));
        assert_eq!(
            ci.submit(),
            SubmitOutcome::Command {
                plane: 'a',
                command: PlaneCommand::TurnRelative {
                    clockwise: false,
                    steps: 1,
                    at: Some(DelayTrigger::before(DelayLocation::Beacon(0))),
                },
            }
        );
        assert_eq!(
            CommandInput::parse_str("atl@b0").unwrap(),
            (
                'a',
                PlaneCommand::TurnRelative {
                    clockwise: false,
                    steps: 1,
                    at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
                }
            )
        );

        // Delayed airport circles disallow offsets (go straight to Done).
        ci.clear();
        for ch in ['b', 'c', '@', 'a', '0'] {
            assert!(ci.push_char(ch));
        }
        assert_eq!(ci.display_text(), "b: circle at airport #0");
        assert_eq!(
            ci.available_help(),
            "<Enter> to execute | . tick | <Backspace> to edit"
        );
        assert!(!ci.adjust_delay_offset(1));
        assert!(!ci.adjust_delay_offset(-1));
        assert!(!ci.push_char('b'));
        assert!(!ci.push_char('a'));
        assert_eq!(
            ci.submit(),
            SubmitOutcome::Command {
                plane: 'b',
                command: PlaneCommand::Circle {
                    dir: CircleDir::Right,
                    at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
                },
            }
        );

        // Classic mode disables adjust_delay_offset everywhere.
        let mut classic = CommandInput::new().with_classic_mode(true);
        for ch in ['a', 't', 'd', '@', 'b', '0'] {
            assert!(classic.push_char(ch));
        }
        assert!(!classic.adjust_delay_offset(1));
        assert!(!classic.adjust_delay_offset(-1));
    }

    #[test]
    fn period_is_not_command_syntax_and_help_mentions_tick() {
        let mut ci = CommandInput::new();
        assert!(ci.available_help().contains("./<Enter> tick"));
        assert!(!ci.push_char('.'));
        assert!(ci.is_empty());

        let classic = CommandInput::new().with_classic_mode(true);
        assert!(classic.available_help().contains("./<Enter> tick"));

        assert!(ci.push_char('a'));
        assert!(!ci.push_char('.'));
        assert_eq!(ci.display_text(), "a: ");

        assert!(ci.push_char('m'));
        assert!(ci.available_help().contains(". tick"));
        assert!(!ci.push_char('.'));
        assert_eq!(ci.display_text(), "a: mark");

        assert!(CommandInput::parse_str("a.m").is_err());
    }

    #[test]
    fn tick_delayed_heading_and_altitude_commands_parse_display_backspace_and_help() {
        // Direct digit syntax (`@3`, `a3`) and optional `t` prefix (`@t12`, `at12`).
        let mut ci = CommandInput::new();
        for ch in ['a', 't', 'd', '@'] {
            assert!(ci.push_char(ch));
        }
        assert_eq!(ci.display_text(), "a: turn 90 at ");
        assert_eq!(ci.available_help(), "a(irport) b/*(beacon) 1-9/t(icks)");
        // Leading zero is rejected.
        assert!(!ci.push_char('0'));

        // Singular 1 tick -> multi-digit 12 ticks -> max 3 digits (125) -> 4th digit rejected.
        assert!(ci.push_char('1'));
        assert_eq!(ci.display_text(), "a: turn 90 after 1 tick");
        assert_eq!(ci.available_help(), "0-9/Up/Down (ticks) <Enter>");
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: Some(DelayTrigger::after_ticks(1)),
            })
        );
        assert!(ci.push_char('2'));
        assert_eq!(ci.display_text(), "a: turn 90 after 12 ticks");
        assert!(ci.push_char('5'));
        assert_eq!(ci.display_text(), "a: turn 90 after 125 ticks");
        assert_eq!(
            ci.available_help(),
            "Up/Down (ticks) | <Enter> to execute | . tick | <Backspace> to edit"
        );
        assert!(!ci.push_char('0')); // 4th digit rejected.

        // Backspace unwinds digit by digit back to DelayObj.
        ci.backspace();
        assert_eq!(ci.display_text(), "a: turn 90 after 12 ticks");
        ci.backspace();
        assert_eq!(ci.display_text(), "a: turn 90 after 1 tick");
        ci.backspace();
        assert_eq!(ci.display_text(), "a: turn 90 at ");

        // Optional 't' prefix (`@t...`): incomplete without digit, rejects leading '0'.
        assert!(ci.push_char('t'));
        assert_eq!(ci.display_text(), "a: turn 90 after ");
        assert_eq!(ci.available_help(), "1-9 (ticks)");
        assert!(!ci.push_char('0'));
        assert!(matches!(ci.submit(), SubmitOutcome::Incomplete(_)));
        // Clear error via backspace back to DelayObj and re-enter with `t3`.
        ci.backspace();
        assert_eq!(ci.display_text(), "a: turn 90 at ");
        assert!(ci.push_char('T'));
        assert!(ci.push_char('3'));
        assert_eq!(ci.display_text(), "a: turn 90 after 3 ticks");
        assert_eq!(
            ci.submit(),
            SubmitOutcome::Command {
                plane: 'a',
                command: PlaneCommand::TurnTo {
                    dir: Direction::EAST,
                    at: Some(DelayTrigger::after_ticks(3)),
                },
            }
        );

        // Heading variants: circle, relative turn, turn towards, `a<n>` prefix.
        assert_eq!(
            CommandInput::parse_str("ac@2").unwrap(),
            (
                'a',
                PlaneCommand::Circle {
                    dir: CircleDir::Right,
                    at: Some(DelayTrigger::after_ticks(2)),
                }
            )
        );
        assert_eq!(
            CommandInput::parse_str("acl@t4").unwrap(),
            (
                'a',
                PlaneCommand::Circle {
                    dir: CircleDir::Left,
                    at: Some(DelayTrigger::after_ticks(4)),
                }
            )
        );
        assert_eq!(
            CommandInput::parse_str("atla5").unwrap(),
            (
                'a',
                PlaneCommand::TurnRelative {
                    clockwise: false,
                    steps: 1,
                    at: Some(DelayTrigger::after_ticks(5)),
                }
            )
        );
        assert_eq!(
            CommandInput::parse_str("attb0@10").unwrap(),
            (
                'a',
                PlaneCommand::TurnTowards {
                    target: NavTarget::Beacon(0),
                    at: Some(DelayTrigger::after_ticks(10)),
                }
            )
        );

        // Altitude commands: immediate, tick-delayed, and beacon/airport-delayed with arrow offsets.
        ci.clear();
        for ch in ['a', 'a', '0'] {
            assert!(ci.push_char(ch));
        }
        assert_eq!(ci.display_text(), "a: altitude 0000 feet");
        assert_eq!(ci.pending_command(), Some(&PlaneCommand::SetAltitude(0)));
        assert!(ci.push_char('@'));
        assert_eq!(ci.display_text(), "a: altitude 0000 feet at ");
        assert!(ci.push_char('3'));
        assert_eq!(ci.display_text(), "a: altitude 0000 feet after 3 ticks");
        assert_eq!(
            ci.submit(),
            SubmitOutcome::Command {
                plane: 'a',
                command: PlaneCommand::DelayedAltitude {
                    action: AltitudeAction::Set(0),
                    trigger: DelayTrigger::after_ticks(3),
                },
            }
        );

        // Altitude delayed at beacon with arrow before/after offsets and backspace unwinding.
        ci.clear();
        for ch in ['a', 'a', '0', '@', 'b', '1'] {
            assert!(ci.push_char(ch));
        }
        assert!(ci.adjust_delay_offset(-2));
        assert_eq!(
            ci.display_text(),
            "a: altitude 0000 feet 2 before beacon #1"
        );
        assert_eq!(
            ci.submit(),
            SubmitOutcome::Command {
                plane: 'a',
                command: PlaneCommand::DelayedAltitude {
                    action: AltitudeAction::Set(0),
                    trigger: DelayTrigger::new(DelayLocation::Beacon(1), DelayOffset::before(2)),
                },
            }
        );
        ci.backspace();
        assert_eq!(ci.display_text(), "a: altitude 0000 feet at beacon #1");
        assert!(ci.adjust_delay_offset(1));
        assert_eq!(ci.display_text(), "a: altitude 0000 feet 1 after beacon #1");

        // Relative climb/descend delayed by ticks and at airport with arrow offset.
        assert_eq!(
            CommandInput::parse_str("aac2@t7").unwrap(),
            (
                'a',
                PlaneCommand::DelayedAltitude {
                    action: AltitudeAction::Climb(2),
                    trigger: DelayTrigger::after_ticks(7),
                }
            )
        );
        ci.clear();
        for ch in ['a', 'a', 'd', '3', '@', 'a', '0'] {
            assert!(ci.push_char(ch));
        }
        assert!(ci.adjust_delay_offset(2));
        assert_eq!(
            ci.submit(),
            SubmitOutcome::Command {
                plane: 'a',
                command: PlaneCommand::DelayedAltitude {
                    action: AltitudeAction::Descend(3),
                    trigger: DelayTrigger::new(DelayLocation::Airport(0), DelayOffset::after(2)),
                },
            }
        );

        // Classic mode rejects tick delays on heading commands and all delays on altitude commands.
        let mut classic = CommandInput::new().with_classic_mode(true);
        for ch in ['a', 't', 'd', '@'] {
            assert!(classic.push_char(ch));
        }
        assert!(!classic.push_char('3'));
        assert!(!classic.push_char('t'));

        classic.clear();
        for ch in ['a', 'a', '5'] {
            assert!(classic.push_char(ch));
        }
        assert!(!classic.push_char('@'));
        assert!(!classic.push_char('a'));
        assert_eq!(
            classic.submit(),
            SubmitOutcome::Command {
                plane: 'a',
                command: PlaneCommand::SetAltitude(5),
            }
        );

        classic.clear();
        for ch in ['a', 'a', 'd', '2'] {
            assert!(classic.push_char(ch));
        }
        assert!(!classic.push_char('@'));
        assert_eq!(
            classic.submit(),
            SubmitOutcome::Command {
                plane: 'a',
                command: PlaneCommand::Descend(2),
            }
        );
    }

    #[test]
    fn up_down_adjust_delay_ticks_scrubs_counts_and_respects_bounds_and_classic_mode() {
        // Non-delayable states ignore adjust_delay_ticks.
        let mut ci = CommandInput::new();
        assert!(!ci.adjust_delay_ticks(1)); // Plane
        assert!(ci.push_char('a'));
        assert!(!ci.adjust_delay_ticks(1)); // Action
        assert!(ci.push_char('m'));
        assert!(!ci.adjust_delay_ticks(1)); // Done

        // Immediate altitude (`aa0`): Down is a no-op; Up steps 0 -> 1 -> 2 -> ... -> 10 -> 9 -> ... -> 0.
        ci.clear();
        for ch in ['a', 'a', '0'] {
            assert!(ci.push_char(ch));
        }
        assert!(!ci.adjust_delay_ticks(0));
        assert!(!ci.adjust_delay_ticks(-1));
        assert_eq!(ci.display_text(), "a: altitude 0000 feet");

        assert!(ci.adjust_delay_ticks(1));
        assert_eq!(ci.display_text(), "a: altitude 0000 feet after 1 tick");
        assert_eq!(
            ci.pending_command(),
            Some(&PlaneCommand::DelayedAltitude {
                action: AltitudeAction::Set(0),
                trigger: DelayTrigger::after_ticks(1),
            })
        );

        // Increment across 1-digit -> 2-digit boundary (9 -> 10) and verify backspace + digit typing stay consistent.
        assert!(ci.adjust_delay_ticks(8));
        assert_eq!(ci.display_text(), "a: altitude 0000 feet after 9 ticks");
        assert!(ci.adjust_delay_ticks(1));
        assert_eq!(ci.display_text(), "a: altitude 0000 feet after 10 ticks");
        assert!(ci.push_char('5'));
        assert_eq!(ci.display_text(), "a: altitude 0000 feet after 105 ticks");
        ci.backspace();
        assert_eq!(ci.display_text(), "a: altitude 0000 feet after 10 ticks");
        ci.backspace();
        assert_eq!(ci.display_text(), "a: altitude 0000 feet after 1 tick");

        // Clamps at MAX_DELAY_TICKS (999).
        assert!(ci.adjust_delay_ticks(10_000));
        assert_eq!(ci.display_text(), "a: altitude 0000 feet after 999 ticks");
        assert!(ci.adjust_delay_ticks(1));
        assert_eq!(ci.display_text(), "a: altitude 0000 feet after 999 ticks");
        assert!(ci.adjust_delay_ticks(-998));
        assert_eq!(ci.display_text(), "a: altitude 0000 feet after 1 tick");

        // Decrementing from 1 returns cleanly to immediate SetAltitude(0).
        assert!(ci.adjust_delay_ticks(-1));
        assert_eq!(ci.display_text(), "a: altitude 0000 feet");
        assert_eq!(ci.pending_command(), Some(&PlaneCommand::SetAltitude(0)));
        assert!(!ci.adjust_delay_ticks(-1));

        // Works from CircleDir (`ac`) and TurnRelDir (`atl`), plus DelayObj (`atd@`) and DelayTicksFirst (`atd@t`).
        ci.clear();
        for ch in ['a', 'c'] {
            assert!(ci.push_char(ch));
        }
        assert!(ci.adjust_delay_ticks(1));
        assert_eq!(ci.display_text(), "a: circle after 1 tick");
        assert!(ci.adjust_delay_ticks(-1));
        assert_eq!(ci.display_text(), "a: circle ");

        ci.clear();
        for ch in ['a', 't', 'l'] {
            assert!(ci.push_char(ch));
        }
        assert!(ci.adjust_delay_ticks(2));
        assert_eq!(ci.display_text(), "a: turn left after 2 ticks");
        assert!(ci.adjust_delay_ticks(-2));
        assert_eq!(ci.display_text(), "a: turn left ");

        ci.clear();
        for ch in ['a', 't', 'd', '@'] {
            assert!(ci.push_char(ch));
        }
        assert!(ci.adjust_delay_ticks(1));
        assert_eq!(ci.display_text(), "a: turn 90 after 1 tick");
        ci.backspace(); // Back to DelayObj
        assert_eq!(ci.display_text(), "a: turn 90 at ");
        assert!(ci.adjust_delay_ticks(-1)); // Down from DelayObj pops back to immediate
        assert_eq!(ci.display_text(), "a: turn 90 ");

        for ch in ['@', 't'] {
            assert!(ci.push_char(ch));
        }
        assert_eq!(ci.display_text(), "a: turn 90 after ");
        assert!(ci.adjust_delay_ticks(1));
        assert_eq!(ci.display_text(), "a: turn 90 after 1 tick");
        ci.backspace(); // Back to DelayTicksFirst (`atd@t`)
        assert_eq!(ci.display_text(), "a: turn 90 after ");
        assert!(ci.adjust_delay_ticks(-1)); // Down from DelayTicksFirst pops back to immediate
        assert_eq!(ci.display_text(), "a: turn 90 ");

        // DelayNum / DelayOffset (`atd@b0`) ignore adjust_delay_ticks.
        for ch in ['@', 'b'] {
            assert!(ci.push_char(ch));
        }
        assert!(!ci.adjust_delay_ticks(1));
        assert!(ci.push_char('0'));
        assert!(!ci.adjust_delay_ticks(1));

        // Classic mode disables adjust_delay_ticks everywhere.
        let mut classic = CommandInput::new().with_classic_mode(true);
        for ch in ['a', 't', 'd'] {
            assert!(classic.push_char(ch));
        }
        assert!(!classic.adjust_delay_ticks(1));
        assert!(classic.push_char('@'));
        assert!(!classic.adjust_delay_ticks(1));
        assert!(!classic.adjust_delay_ticks(-1));
    }
}
