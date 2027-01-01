use std::time::{SystemTime, UNIX_EPOCH};

use atc_rs::command::{CommandInput, SubmitOutcome};
use atc_rs::engine::{
    beacon_milestone, BeaconPlacementError, FastForwardStop, GameOverReason, GameState, Plane,
    PlaneCommand, ENTRY_ALTITUDE, FAST_FORWARD_MAX_TICKS, LOW_FUEL_THRESHOLD, SPAWN_CLEARANCE,
};
use atc_rs::map::{builtin_game_names, load_builtin_map, parse_map, BUILTIN_GAMES};
use atc_rs::rng::Rng;
use atc_rs::score::{finish_game, format_score_table, load_scores, record_score, ScoreEntry};
use atc_rs::types::{
    CircleDir, Coord, DelayLocation, DelayOffset, DelayTrigger, Destination, Direction,
    HeadingCommand, NavTarget, PlaneKind, PlaneStatus,
};
use atc_rs::ui::{render_radar_plain, screen_to_radar_coord, RunResult};

#[test]
fn all_15_classic_bsd_maps_parse_and_validate() {
    assert_eq!(BUILTIN_GAMES.len(), 15);
    assert_eq!(builtin_game_names()[0], "default");

    for (name, _) in BUILTIN_GAMES {
        let map = load_builtin_map(name)
            .expect("built-in map should exist")
            .unwrap_or_else(|e| panic!("Map '{}' failed to parse: {}", name, e));
        assert_eq!(map.name, *name);
        assert!(map.width >= 15);
        assert!(map.height >= 15);
        assert!(map.exits.len() + map.airports.len() >= 2);
    }
}

#[test]
fn map_parser_rejects_invalid_definitions_and_geometry() {
    let bad_line = "\
        # comment\n\
        update = 5; newplane = 5; width = 10; height = 10;\n\
        exit: (0 5 d) (9 5 a);\n\
        line: [ (1 1) (4 2) ];\n";
    assert!(parse_map("bad_line", bad_line).is_err());

    let non_border_exit = "\
        update = 5; newplane = 5; width = 10; height = 10;\n\
        exit: (5 5 d) (9 5 a);\n";
    assert!(parse_map("bad_exit", non_border_exit).is_err());

    let border_beacon = "\
        update = 5; newplane = 5; width = 10; height = 10;\n\
        exit: (0 5 d) (9 5 a);\n\
        beacon: (0 3);\n";
    assert!(parse_map("bad_beacon", border_beacon).is_err());
}

#[test]
fn direction_arithmetic_and_towards_all_8_sectors() {
    assert_eq!(
        Direction::NORTH.step_toward(Direction::SOUTH),
        Direction::EAST
    );
    assert_eq!(
        Direction::NORTH.step_toward(Direction::WEST),
        Direction::WEST
    );
    assert_eq!(
        Direction::NORTH.step_toward(Direction::SOUTH_WEST),
        Direction::WEST
    );
    assert_eq!(
        Direction::NORTH.step_toward(Direction::NORTH_EAST),
        Direction::NORTH_EAST
    );

    let origin = Coord::new(10, 10);
    assert_eq!(
        Direction::towards(origin, Coord::new(10, 5)),
        Some(Direction::NORTH)
    );
    assert_eq!(
        Direction::towards(origin, Coord::new(15, 5)),
        Some(Direction::NORTH_EAST)
    );
    assert_eq!(
        Direction::towards(origin, Coord::new(15, 10)),
        Some(Direction::EAST)
    );
    assert_eq!(
        Direction::towards(origin, Coord::new(15, 15)),
        Some(Direction::SOUTH_EAST)
    );
    assert_eq!(
        Direction::towards(origin, Coord::new(10, 15)),
        Some(Direction::SOUTH)
    );
    assert_eq!(
        Direction::towards(origin, Coord::new(5, 15)),
        Some(Direction::SOUTH_WEST)
    );
    assert_eq!(
        Direction::towards(origin, Coord::new(5, 10)),
        Some(Direction::WEST)
    );
    assert_eq!(
        Direction::towards(origin, Coord::new(5, 5)),
        Some(Direction::NORTH_WEST)
    );
    assert_eq!(Direction::towards(origin, origin), None);
}

#[test]
fn command_parser_matches_all_bsd_manpage_examples() {
    // 1. atlab1 -> Plane A: turn left at beacon #1
    assert_eq!(
        CommandInput::parse_str("atlab1"),
        Ok((
            'a',
            PlaneCommand::TurnRelative {
                clockwise: false,
                steps: 1,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(1))),
            }
        ))
    );

    // 2. cc -> Plane C: circle (default right)
    assert_eq!(
        CommandInput::parse_str("cc"),
        Ok((
            'c',
            PlaneCommand::Circle {
                dir: CircleDir::Right,
                at: None,
            }
        ))
    );

    // 3. gtte4ab2 -> Plane G: turn towards exit #4 at beacon #2
    assert_eq!(
        CommandInput::parse_str("gtte4ab2"),
        Ok((
            'g',
            PlaneCommand::TurnTowards {
                target: NavTarget::Exit(4),
                at: Some(DelayTrigger::at(DelayLocation::Beacon(2))),
            }
        ))
    );

    // 4. ma+2 -> Plane M: climb 2000 feet
    assert_eq!(
        CommandInput::parse_str("ma+2"),
        Ok(('m', PlaneCommand::Climb(2)))
    );

    // 5. stq -> Plane S: turn to 315 (North-West)
    assert_eq!(
        CommandInput::parse_str("stq"),
        Ok((
            's',
            PlaneCommand::TurnTo {
                dir: Direction::NORTH_WEST,
                at: None,
            }
        ))
    );

    // 6. xi -> Plane X: ignore
    assert_eq!(
        CommandInput::parse_str("xi"),
        Ok(('x', PlaneCommand::Ignore))
    );

    // Extra forms: @ alias, hard turns, circle left @ beacon, tt* alias
    assert_eq!(
        CommandInput::parse_str("bcl@b0"),
        Ok((
            'b',
            PlaneCommand::Circle {
                dir: CircleDir::Left,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("dtL"),
        Ok((
            'd',
            PlaneCommand::TurnRelative {
                clockwise: false,
                steps: 2,
                at: None,
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("ett*1"),
        Ok((
            'e',
            PlaneCommand::TurnTowards {
                target: NavTarget::Beacon(1),
                at: None,
            }
        ))
    );
}

#[test]
fn command_input_supports_backspace_help_and_fast_forward() {
    let mut ci = CommandInput::new();
    assert_eq!(ci.submit(), SubmitOutcome::FastForward);

    assert!(ci.push_char('a'));
    assert!(ci.push_char('?'));
    assert!(ci.help_hint.is_some());

    assert!(ci.push_char('t'));
    assert!(ci.push_char('l'));
    assert_eq!(ci.display_text(), "a: turn left ");

    ci.backspace();
    assert_eq!(ci.display_text(), "a: turn ");
    assert!(ci.push_char('R'));
    assert_eq!(ci.display_text(), "a: turn hard right ");
    assert_eq!(
        ci.submit(),
        SubmitOutcome::Command {
            plane: 'a',
            command: PlaneCommand::TurnRelative {
                clockwise: true,
                steps: 2,
                at: None,
            }
        }
    );

    // Setting an error on a populated buffer causes Enter to clear both error and buffer.
    ci.set_error("No plane 'a'");
    assert_eq!(ci.submit(), SubmitOutcome::Cleared);
    assert!(ci.error_message.is_none());
    assert!(ci.is_empty());

    // Incomplete command error is also cleared on the next Enter.
    assert!(ci.push_char('a'));
    assert!(ci.push_char('a'));
    assert!(matches!(ci.submit(), SubmitOutcome::Incomplete(_)));
    assert!(ci.error_message.is_some());
    assert_eq!(ci.submit(), SubmitOutcome::Cleared);
    assert!(ci.error_message.is_none());
    assert!(ci.is_empty());

    // Error on an empty buffer clears without fast-forwarding; the next Enter fast-forwards.
    ci.set_error("Need 3 safe for next beacon");
    assert_eq!(ci.submit(), SubmitOutcome::Cleared);
    assert!(ci.error_message.is_none());
    assert_eq!(ci.submit(), SubmitOutcome::FastForward);
}

fn make_plane(
    id: u8,
    kind: PlaneKind,
    pos: Coord,
    dir: Direction,
    altitude: i32,
    destination: Destination,
    on_ground: bool,
) -> Plane {
    Plane {
        id,
        kind,
        status: PlaneStatus::Marked,
        pos,
        dir,
        heading_cmd: HeadingCommand::Maintain,
        delayed: None,
        delayed_altitude: None,
        altitude,
        target_altitude: altitude,
        fuel: 40,
        origin: Destination::Exit(0),
        destination,
        on_ground,
    }
}

#[test]
fn jet_vs_prop_speed_and_safe_exit_at_9000_feet() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let mut state = GameState::new_empty(map, Rng::from_seed(1));

    // Default map has Exit 2 at (29, 7)
    // Place Jet 'a' at (26, 7) heading East at alt 7, destined for Exit 2.
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(26, 7),
        Direction::EAST,
        ENTRY_ALTITUDE,
        Destination::Exit(2),
        false,
    ));

    // Place Prop 'B' at (5, 13) heading East at alt 7, destined for Exit 2.
    state.airborne.push(make_plane(
        1,
        PlaneKind::Prop,
        Coord::new(5, 13),
        Direction::EAST,
        ENTRY_ALTITUDE,
        Destination::Exit(2),
        false,
    ));

    // Climb jet 'a' to 9000 feet so it can safely exit at (29, 7) in 3 moves.
    state
        .apply_command('a', PlaneCommand::SetAltitude(9))
        .unwrap();

    state.step(); // tick 1: jet (27,7) alt 8; prop stays (5,13)
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(27, 7));
    assert_eq!(state.find_plane('a').unwrap().altitude, 8);
    assert_eq!(state.find_plane('b').unwrap().pos, Coord::new(5, 13));

    state.step(); // tick 2: jet (28,7) alt 9; prop moves to (6,13)
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(28, 7));
    assert_eq!(state.find_plane('a').unwrap().altitude, 9);
    assert_eq!(state.find_plane('b').unwrap().pos, Coord::new(6, 13));

    state.step(); // tick 3: jet reaches (29,7) at alt 9 -> SAFE!
    assert!(!state.is_over());
    assert_eq!(state.safe_planes, 1);
    assert!(state.find_plane('a').is_none());
}

#[test]
fn exiting_at_wrong_altitude_causes_game_over() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let mut state = GameState::new_empty(map, Rng::from_seed(1));

    // Exit 2 is (29, 7). Jet at (28, 7) alt 7 heading East -> fails on next tick.
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(28, 7),
        Direction::EAST,
        7,
        Destination::Exit(2),
        false,
    ));

    state.step();
    assert_eq!(
        state.game_over,
        Some(GameOverReason::WrongExitAltitude {
            plane: 'a',
            exit: 2,
            altitude: 7,
        })
    );
}

#[test]
fn airport_takeoff_and_landing_rules() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let mut state = GameState::new_empty(map, Rng::from_seed(1));

    // Default map Airport 0 is at (20, 15) facing North ('w').
    let mut waiting = make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(20, 15),
        Direction::NORTH,
        0,
        Destination::Exit(0),
        true,
    );
    waiting.origin = Destination::Airport(0);
    state.ground.push(waiting);

    // Waiting plane rejects turn commands.
    assert!(state
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: None
            }
        )
        .is_err());

    // Instruct takeoff to 3000 feet, then cancel with a0 before next tick.
    state
        .apply_command('a', PlaneCommand::SetAltitude(3))
        .unwrap();
    state
        .apply_command('a', PlaneCommand::SetAltitude(0))
        .unwrap();
    state.step();
    assert_eq!(state.ground.len(), 1);
    assert!(state.airborne.is_empty());

    // Now clear for takeoff to 3000 feet: climbs to 1000 ft and leaves runway on tick 1.
    state
        .apply_command('a', PlaneCommand::SetAltitude(3))
        .unwrap();
    state.step();
    assert!(state.ground.is_empty());
    let launched = state.find_plane('a').unwrap();
    assert!(!launched.on_ground);
    assert_eq!(launched.altitude, 1);
    assert_eq!(launched.pos, Coord::new(20, 14));

    state.step();
    let climbing = state.find_plane('a').unwrap();
    assert_eq!(climbing.altitude, 2);
    assert_eq!(climbing.pos, Coord::new(20, 13));

    // Prop plane takeoff on an even tick (clock == 4): immediately leaves runway at alt 1,
    // holds on odd tick 5, then climbs to alt 2 on even tick 6.
    state.airborne.clear();
    let mut prop_waiting = make_plane(
        1,
        PlaneKind::Prop,
        Coord::new(20, 15),
        Direction::NORTH,
        0,
        Destination::Exit(0),
        true,
    );
    prop_waiting.origin = Destination::Airport(0);
    state.ground.push(prop_waiting);
    state
        .apply_command('b', PlaneCommand::SetAltitude(4))
        .unwrap();

    state.step(); // tick 4 (even): moves immediately off runway to (20, 14) alt 1
    let p1 = state.find_plane('b').unwrap();
    assert!(!p1.on_ground);
    assert_eq!(p1.pos, Coord::new(20, 14));
    assert_eq!(p1.altitude, 1);

    state.step(); // tick 5 (odd): holds at (20, 14) alt 1
    let p2 = state.find_plane('b').unwrap();
    assert_eq!(p2.pos, Coord::new(20, 14));
    assert_eq!(p2.altitude, 1);

    state.step(); // tick 6 (even): advances to (20, 13) alt 2
    let p3 = state.find_plane('b').unwrap();
    assert_eq!(p3.pos, Coord::new(20, 13));
    assert_eq!(p3.altitude, 2);

    // Now test safe landing at Airport 0 ((20, 15), North).
    state.airborne.clear();
    state.airborne.push(make_plane(
        2,
        PlaneKind::Jet,
        Coord::new(20, 17),
        Direction::NORTH,
        2,
        Destination::Airport(0),
        false,
    ));
    state
        .apply_command('c', PlaneCommand::SetAltitude(0))
        .unwrap();
    state.step(); // (20, 16) alt 1
    assert!(!state.is_over());
    state.step(); // (20, 15) alt 0 heading North -> SAFE!
    assert!(!state.is_over());
    assert_eq!(state.safe_planes, 1);
    assert!(state.find_plane('c').is_none());
}

#[test]
fn delayed_beacon_command_executes_and_remarks_unmarked_plane() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let mut state = GameState::new_empty(map, Rng::from_seed(1));

    // Beacon 0 is at (12, 7). Place Jet 'a' at (11, 7) heading East.
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(11, 7),
        Direction::EAST,
        5,
        Destination::Exit(4),
        false,
    ));

    state.apply_command('a', PlaneCommand::Unmark).unwrap();
    state
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::SOUTH,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();

    assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Unmarked);
    assert_eq!(
        state.find_plane('a').unwrap().info_line(),
        "a5 E4: 180 @ b0"
    );

    state.step(); // reaches (12, 7)
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(12, 7));

    state.step(); // triggers delayed turn South at (12, 7), moves to (12, 8), re-marks!
    let p = state.find_plane('a').unwrap();
    assert_eq!(p.pos, Coord::new(12, 8));
    assert_eq!(p.dir, Direction::SOUTH);
    assert_eq!(p.status, PlaneStatus::Marked);
    assert!(p.delayed.is_none());
}

#[test]
fn delayed_beacon_flight_path_validation_matches_bsd_atc() {
    let map = load_builtin_map("default").unwrap().unwrap();
    // Beacon 0 is at (12, 7); Beacon 1 is at (12, 17).
    let b0 = Coord::new(12, 7);

    // Geometry helper checks: cardinal, diagonal, behind, off-axis, same cell.
    assert!(Direction::EAST.is_in_flight_path(Coord::new(5, 7), b0));
    assert!(!Direction::WEST.is_in_flight_path(Coord::new(5, 7), b0));
    assert!(!Direction::EAST.is_in_flight_path(Coord::new(5, 6), b0));
    assert!(!Direction::EAST.is_in_flight_path(b0, b0)); // already on beacon
    assert!(Direction::NORTH_WEST.is_in_flight_path(Coord::new(15, 10), b0));
    assert!(!Direction::NORTH_WEST.is_in_flight_path(Coord::new(15, 9), b0)); // same quadrant, off 45 deg
    assert!(!Direction::SOUTH_EAST.is_in_flight_path(Coord::new(15, 10), b0)); // opposite ray

    let mut state = GameState::new_empty(map, Rng::from_seed(1));
    // Place Jet 'a' at (15, 9) heading North-West (off diagonal from b0 at (12, 7)).
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(15, 9),
        Direction::NORTH_WEST,
        5,
        Destination::Exit(0),
        false,
    ));

    // All delayable command variants reject off-path beacons and leave plane unchanged.
    for cmd in [
        PlaneCommand::TurnTo {
            dir: Direction::NORTH,
            at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
        },
        PlaneCommand::TurnRelative {
            clockwise: true,
            steps: 1,
            at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
        },
        PlaneCommand::TurnTowards {
            target: NavTarget::Exit(0),
            at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
        },
        PlaneCommand::Circle {
            dir: CircleDir::Left,
            at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
        },
    ] {
        let err = state.apply_command('a', cmd).unwrap_err();
        assert_eq!(err.message, "Beacon is not in flight path");
        assert!(state.find_plane('a').unwrap().delayed.is_none());
    }

    // Move 'a' onto the exact 45-degree diagonal (15, 10) -> (12, 7): now accepted.
    state.airborne[0].pos = Coord::new(15, 10);
    state
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::NORTH,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();
    assert!(state.find_plane('a').unwrap().delayed.is_some());

    // Rejected off-path command (beacon 1 at (12, 17)) preserves the existing delayed command.
    let err = state
        .apply_command(
            'a',
            PlaneCommand::Circle {
                dir: CircleDir::Right,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(1))),
            },
        )
        .unwrap_err();
    assert_eq!(err.message, "Beacon is not in flight path");
    assert_eq!(
        state.find_plane('a').unwrap().delayed.unwrap().trigger,
        DelayTrigger::at(DelayLocation::Beacon(0))
    );

    // Already standing on beacon 0 is rejected (strictly ahead required).
    state.airborne[0].pos = b0;
    let err = state
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::SOUTH,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap_err();
    assert_eq!(err.message, "Beacon is not in flight path");

    // Queueing a delayed command cancels an active immediate circle so the plane stays on path.
    state.airborne[0].pos = Coord::new(10, 7);
    state.airborne[0].dir = Direction::EAST;
    state
        .apply_command(
            'a',
            PlaneCommand::Circle {
                dir: CircleDir::Right,
                at: None,
            },
        )
        .unwrap();
    state
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::SOUTH,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();
    state.step(); // (11, 7) still East
    state.step(); // (12, 7) reaches beacon 0
    state.step(); // triggers turn South -> (12, 8)
    let p = state.find_plane('a').unwrap();
    assert_eq!(p.pos, Coord::new(12, 8));
    assert_eq!(p.dir, Direction::SOUTH);
}

#[test]
fn circling_orbits_in_four_move_loop() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let mut state = GameState::new_empty(map, Rng::from_seed(1));

    let start = Coord::new(15, 10);
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        start,
        Direction::NORTH,
        5,
        Destination::Exit(0),
        false,
    ));
    state
        .apply_command(
            'a',
            PlaneCommand::Circle {
                dir: CircleDir::Right,
                at: None,
            },
        )
        .unwrap();

    for _ in 0..4 {
        state.step();
    }
    let p = state.find_plane('a').unwrap();
    assert_eq!(p.pos, start);
    assert_eq!(p.dir, Direction::NORTH);
}

#[test]
fn collision_and_fuel_exhaustion() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1));

    // Two planes 2 units apart vertically (safe), then converging to 1 unit apart (collision).
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(10, 10),
        Direction::EAST,
        5,
        Destination::Exit(2),
        false,
    ));
    state.airborne.push(make_plane(
        1,
        PlaneKind::Jet,
        Coord::new(13, 10),
        Direction::WEST,
        6,
        Destination::Exit(6),
        false,
    ));

    state.step(); // (11,10) alt 5 and (12,10) alt 6 -> dx=1, dy=0, dz=1 -> COLLISION!
    assert_eq!(
        state.game_over,
        Some(GameOverReason::Collision {
            plane1: 'a',
            plane2: 'b'
        })
    );

    // Fuel exhaustion check
    let mut fuel_state = GameState::new_empty(map, Rng::from_seed(1));
    let mut low = make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(10, 10),
        Direction::EAST,
        5,
        Destination::Exit(2),
        false,
    );
    low.fuel = 1;
    assert!(low.is_low_fuel());
    assert!(low.fuel <= LOW_FUEL_THRESHOLD);
    fuel_state.airborne.push(low);

    fuel_state.step(); // fuel -> 0 (still alive)
    assert!(!fuel_state.is_over());
    fuel_state.step(); // fuel -> -1 -> OutOfFuel!
    assert_eq!(
        fuel_state.game_over,
        Some(GameOverReason::OutOfFuel { plane: 'a' })
    );
}

#[test]
fn radar_plain_render_and_score_persistence() {
    let map = load_builtin_map("easy").unwrap().unwrap();
    let state = GameState::new(map, Rng::from_seed(42));
    let lines = render_radar_plain(&state);
    assert_eq!(lines.len(), 15);
    assert_eq!(lines[0].len(), 30);
    // Beacon 0 in `easy` is at (12, 7) -> col 24..26 on row 7.
    assert_eq!(&lines[7][24..26], "*0");
    // Airport 0 in `easy` is at (7, 8, w) -> col 14..16 on row 8.
    assert_eq!(&lines[8][14..16], "^0");

    // Score sorting & round-trip persistence
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_path = std::env::temp_dir().join(format!("atc_rs_test_{}.tsv", nanos));

    record_score(
        &tmp_path,
        ScoreEntry {
            user: "alice".into(),
            game: "default".into(),
            safe_planes: 4,
            time_ticks: 90,
            real_secs: 120,
        },
    )
    .unwrap();
    record_score(
        &tmp_path,
        ScoreEntry {
            user: "bob".into(),
            game: "default".into(),
            safe_planes: 4,
            time_ticks: 70,
            real_secs: 100,
        },
    )
    .unwrap();
    record_score(
        &tmp_path,
        ScoreEntry {
            user: "carol".into(),
            game: "Killer".into(),
            safe_planes: 7,
            time_ticks: 150,
            real_secs: 180,
        },
    )
    .unwrap();

    let loaded = load_scores(&tmp_path);
    assert_eq!(loaded.len(), 3);
    assert_eq!(loaded[0].user, "carol"); // highest safe_planes
    assert_eq!(loaded[1].user, "bob"); // tie-breaker: lower time_ticks
    assert_eq!(loaded[2].user, "alice");

    let table = format_score_table(&loaded);
    assert!(table.contains("carol"));
    assert!(table.contains("Killer"));

    let _ = std::fs::remove_file(&tmp_path);
}

fn exit_one_plane_safely(state: &mut GameState, exit_idx: usize, pos: Coord, dir: Direction) {
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        pos,
        dir,
        9,
        Destination::Exit(exit_idx),
        false,
    ));
    state.step();
    assert!(!state.is_over(), "plane should exit cleanly");
}

#[test]
fn beacon_milestones_follow_exponential_curve() {
    assert_eq!(beacon_milestone(0), 3);
    assert_eq!(beacon_milestone(1), 9);
    assert_eq!(beacon_milestone(2), 21);
    assert_eq!(beacon_milestone(3), 45);
    assert_eq!(beacon_milestone(4), 93);
}

#[test]
fn earning_and_stacking_beacon_credits_via_safe_planes() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let mut state = GameState::new_empty(map, Rng::from_seed(7));

    assert_eq!(state.beacon_credits, 0);
    assert_eq!(state.next_beacon_milestone(), Some(3));
    assert_eq!(
        state.can_enter_beacon_mode(),
        Err(BeaconPlacementError::NoCredits {
            needed_safe_planes: 3
        })
    );

    // Exit 2 in `default` is (29, 7); place plane at (28, 7) heading East at alt 9.
    for _ in 0..2 {
        exit_one_plane_safely(&mut state, 2, Coord::new(28, 7), Direction::EAST);
    }
    assert_eq!(state.safe_planes, 2);
    assert_eq!(state.beacon_credits, 0);
    assert_eq!(
        state.can_enter_beacon_mode(),
        Err(BeaconPlacementError::NoCredits {
            needed_safe_planes: 1
        })
    );

    // 3rd safe plane awards 1st beacon credit; next milestone jumps to 9 (+6).
    exit_one_plane_safely(&mut state, 2, Coord::new(28, 7), Direction::EAST);
    assert_eq!(state.safe_planes, 3);
    assert_eq!(state.beacon_credits, 1);
    assert_eq!(state.next_beacon_milestone(), Some(9));
    assert!(state.can_enter_beacon_mode().is_ok());

    // Without spending the 1st credit, guide 6 more planes -> credits stack to 2 at 9 safe planes.
    for _ in 0..6 {
        exit_one_plane_safely(&mut state, 2, Coord::new(28, 7), Direction::EAST);
    }
    assert_eq!(state.safe_planes, 9);
    assert_eq!(state.beacon_credits, 2);
    assert_eq!(state.next_beacon_milestone(), Some(21));
}

#[test]
fn beacon_placement_rules_and_immediate_command_usability() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let mut state = GameState::new_empty(map, Rng::from_seed(7));
    assert_eq!(state.score_game_name(), "default");

    // Earn 2 credits (9 safe planes).
    for _ in 0..9 {
        exit_one_plane_safely(&mut state, 2, Coord::new(28, 7), Direction::EAST);
    }
    assert_eq!(state.beacon_credits, 2);

    // Disallowed cells: border, existing beacon 0 (12, 7), airport 0 (20, 15).
    assert_eq!(
        state.place_beacon(Coord::new(0, 5)),
        Err(BeaconPlacementError::OnBorder)
    );
    assert_eq!(
        state.place_beacon(Coord::new(12, 7)),
        Err(BeaconPlacementError::OccupiedByBeacon(0))
    );
    assert_eq!(
        state.place_beacon(Coord::new(20, 15)),
        Err(BeaconPlacementError::OccupiedByAirport(0))
    );
    assert_eq!(state.beacon_credits, 2);

    // Allowed on a guide line even with an airborne plane overhead!
    // Default map has a horizontal line [ (13, 7) (28, 7) ].
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(18, 7),
        Direction::EAST,
        5,
        Destination::Exit(4),
        false,
    ));
    let new_idx = state.place_beacon(Coord::new(18, 7)).unwrap();
    assert_eq!(new_idx, 2);
    assert_eq!(state.beacon_credits, 1);
    assert_eq!(state.beacons_added, 1);
    assert_eq!(state.score_game_name(), "default+1b");

    // Delayed command on beacon #2 cannot target a plane already standing on it,
    // but works immediately for an approaching plane on its flight path.
    assert!(state
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::SOUTH,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(2))),
            },
        )
        .is_err());

    state.step(); // 'a' moves off (18, 7) to (19, 7); radar now renders `*2` at col 36..38 on row 7.
    let radar = render_radar_plain(&state);
    assert_eq!(&radar[7][36..38], "*2");

    state.airborne.push(make_plane(
        1,
        PlaneKind::Jet,
        Coord::new(17, 7),
        Direction::EAST,
        5,
        Destination::Exit(4),
        false,
    ));
    state
        .apply_command(
            'b',
            PlaneCommand::TurnTo {
                dir: Direction::SOUTH,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(2))),
            },
        )
        .unwrap();
    state.step(); // 'b' reaches (18, 7)
    state.step(); // triggers turn South at (18, 7) and moves to (18, 8)
    let p = state.find_plane('b').unwrap();
    assert_eq!(p.pos, Coord::new(18, 8));
    assert_eq!(p.dir, Direction::SOUTH);

    // Placing a second beacon updates score tag to `default+2b`.
    assert_eq!(state.place_beacon(Coord::new(5, 5)), Ok(3));
    assert_eq!(state.beacon_credits, 0);
    assert_eq!(state.score_game_name(), "default+2b");
}

#[test]
fn full_ten_beacon_map_caps_credits_and_placement() {
    // `box` starts with 10 beacons (0..9).
    let box_map = load_builtin_map("box").unwrap().unwrap();
    assert_eq!(box_map.beacons.len(), 10);
    let mut box_state = GameState::new_empty(box_map, Rng::from_seed(3));

    assert_eq!(box_state.remaining_earnable_beacons(), 0);
    assert_eq!(box_state.next_beacon_milestone(), None);
    assert_eq!(
        box_state.can_enter_beacon_mode(),
        Err(BeaconPlacementError::LimitReached)
    );

    // Exit 3 in `box` is (28, 10). Guiding 3 planes should NOT award unusable credits.
    for _ in 0..3 {
        exit_one_plane_safely(&mut box_state, 3, Coord::new(27, 10), Direction::EAST);
    }
    assert_eq!(box_state.safe_planes, 3);
    assert_eq!(box_state.beacon_credits, 0);

    // `airports` starts with 9 beacons -> can earn at most 1 credit.
    let airports_map = load_builtin_map("airports").unwrap().unwrap();
    assert_eq!(airports_map.beacons.len(), 9);
    let mut ap_state = GameState::new_empty(airports_map, Rng::from_seed(3));
    assert_eq!(ap_state.next_beacon_milestone(), Some(3));

    // Exit 0 in `airports` is (13, 0). Guide 9 planes -> earns only 1 credit, then caps out.
    for _ in 0..9 {
        exit_one_plane_safely(&mut ap_state, 0, Coord::new(13, 1), Direction::NORTH);
    }
    assert_eq!(ap_state.safe_planes, 9);
    assert_eq!(ap_state.beacon_credits, 1);
    assert_eq!(ap_state.next_beacon_milestone(), None);
}

#[test]
fn classic_mode_disables_earned_live_beacons() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let initial_beacons = map.beacons.len();
    let mut state = GameState::new_empty(map, Rng::from_seed(7)).with_classic_mode(true);

    assert!(state.classic_mode);
    assert_eq!(state.remaining_earnable_beacons(), 0);
    assert_eq!(state.next_beacon_milestone(), None);
    assert_eq!(
        state.can_enter_beacon_mode(),
        Err(BeaconPlacementError::Disabled)
    );
    assert!(format!("{}", BeaconPlacementError::Disabled).contains("classic mode"));

    // Guiding 10 safe planes awards no live beacon credits.
    for _ in 0..10 {
        exit_one_plane_safely(&mut state, 2, Coord::new(28, 7), Direction::EAST);
    }
    assert_eq!(state.safe_planes, 10);
    assert_eq!(state.beacon_credits, 0);
    assert_eq!(state.beacons_earned, 0);
    assert_eq!(state.beacons_added, 0);
    assert_eq!(state.map.beacons.len(), initial_beacons);
    assert_eq!(state.score_game_name(), "default");

    // Placement stays blocked even if credits were nonzero.
    state.beacon_credits = 1;
    assert_eq!(
        state.place_beacon(Coord::new(5, 5)),
        Err(BeaconPlacementError::Disabled)
    );
    assert_eq!(state.map.beacons.len(), initial_beacons);

    // Pre-existing map beacons (e.g. beacon #0 at (12, 7)) still work for delayed commands.
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(11, 7),
        Direction::EAST,
        5,
        Destination::Exit(4),
        false,
    ));
    state
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::SOUTH,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();
    state.step(); // arrives at (12, 7)
    state.step(); // executes delayed turn South
    let p = state.find_plane('a').unwrap();
    assert_eq!(p.pos, Coord::new(12, 8));
    assert_eq!(p.dir, Direction::SOUTH);

    // CommandInput in classic mode omits live-beacon placement from `?` help.
    let classic_input = CommandInput::new().with_classic_mode(true);
    assert!(!classic_input.available_help().contains("*/Tab"));
}

#[test]
fn screen_to_radar_coord_maps_clicks_accurately() {
    let map = load_builtin_map("easy").unwrap().unwrap(); // 15x15 -> 30 cols x 15 rows
    assert_eq!(screen_to_radar_coord(&map, 0, 0), Some(Coord::new(0, 0)));
    assert_eq!(screen_to_radar_coord(&map, 14, 8), Some(Coord::new(7, 8)));
    assert_eq!(screen_to_radar_coord(&map, 15, 8), Some(Coord::new(7, 8)));
    assert_eq!(
        screen_to_radar_coord(&map, 29, 14),
        Some(Coord::new(14, 14))
    );
    assert_eq!(screen_to_radar_coord(&map, 30, 14), None);
    assert_eq!(screen_to_radar_coord(&map, 10, 15), None);
}

#[test]
fn cli_binary_non_interactive_flags_and_errors() {
    use std::process::Command;

    let bin = env!("CARGO_BIN_EXE_atc");

    let help = Command::new(bin).arg("--help").output().unwrap();
    assert!(help.status.success());
    let help_err = String::from_utf8_lossy(&help.stderr);
    assert!(help_err.contains("usage:"));
    assert!(help_err.contains("-c, --classic"));
    assert!(help_err.contains("-i, --auto-ignore"));

    let version = Command::new(bin).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).contains("atc-rs"));

    let list = Command::new(bin).arg("-l").output().unwrap();
    assert!(list.status.success());
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(list_out.starts_with("default\n"));
    assert!(list_out.lines().count() == 15);

    let path = Command::new(bin).arg("-p").output().unwrap();
    assert!(path.status.success());
    assert!(String::from_utf8_lossy(&path.stdout).contains("atc-rs"));

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let xdg_tmp = std::env::temp_dir().join(format!("atc_rs_cli_xdg_{}", nanos));
    let scores = Command::new(bin)
        .arg("-s")
        .env("XDG_DATA_HOME", &xdg_tmp)
        .output()
        .unwrap();
    assert!(scores.status.success());
    assert!(String::from_utf8_lossy(&scores.stdout).contains("No scores recorded yet."));

    let bad_flag = Command::new(bin).arg("-z").output().unwrap();
    assert!(!bad_flag.status.success());
    assert!(String::from_utf8_lossy(&bad_flag.stderr).contains("Unknown option"));

    let bad_map_path = std::env::temp_dir().join(format!("atc_rs_bad_map_{}.atc", nanos));
    std::fs::write(&bad_map_path, "update = 0;").unwrap();
    let bad_map = Command::new(bin)
        .arg("-g")
        .arg(&bad_map_path)
        .output()
        .unwrap();
    assert!(!bad_map.status.success());
    assert!(String::from_utf8_lossy(&bad_map.stderr).contains("Map parse error"));
    let _ = std::fs::remove_file(&bad_map_path);
}

#[test]
fn types_rng_and_score_helpers_cover_all_variants() {
    use atc_rs::score::{current_username, data_dir, default_score_path, format_real_time};

    // Direction helpers across all 8 compass points.
    for idx in 0..8u8 {
        let dir = Direction::from_index(idx + 8);
        assert_eq!(dir.index(), idx);
        let key = dir.to_key();
        assert_eq!(Direction::from_key(key), Some(dir));
        let (dx, dy) = dir.delta();
        assert!(dx != 0 || dy != 0);
        let ch = dir.airport_char();
        assert!("^>v</\\".contains(ch));
        assert_eq!(format!("{}", dir), format!("{:03}", idx as u16 * 45));
    }
    assert_eq!(Direction::from_key('!'), None);
    assert_eq!(
        Direction::NORTH.step_toward(Direction::NORTH),
        Direction::NORTH
    );
    assert_eq!(
        Direction::NORTH.step_toward(Direction::NORTH_WEST),
        Direction::NORTH_WEST
    );
    assert_eq!(format!("{}", Destination::Exit(3)), "E3");
    assert_eq!(format!("{}", Destination::Airport(2)), "A2");

    // Rng edge cases.
    let mut rng = Rng::from_entropy();
    assert_eq!(rng.gen_range(0), 0);
    assert_eq!(rng.gen_range(1), 0);
    let _ = rng.gen_bool();
    let _ = rng.gen_range(10);

    // Score helpers & edge cases.
    assert!(!current_username().is_empty());
    assert!(default_score_path().starts_with(data_dir()));
    assert_eq!(format_real_time(65), "1:05");
    assert_eq!(format_score_table(&[]), "No scores recorded yet.\n");

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let missing = std::env::temp_dir().join(format!("atc_rs_missing_{}.tsv", nanos));
    assert!(load_scores(&missing).is_empty());

    let corrupt = std::env::temp_dir().join(format!("atc_rs_corrupt_{}.tsv", nanos));
    std::fs::write(
        &corrupt,
        "bad_line\na\tb\tnotnum\t1\t1\nalice\tdefault\t3\t50\t90\nbob\tdefault\t3\t50\t60\n",
    )
    .unwrap();
    let loaded = load_scores(&corrupt);
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded[0].user, "bob"); // tie-break on real_secs
    assert_eq!(loaded[1].user, "alice");
    let _ = std::fs::remove_file(&corrupt);
}

#[test]
fn map_resolution_and_parser_error_branches() {
    use atc_rs::map::resolve_map;

    // resolve_map: None, empty, built-in, unknown fallback, and custom file.
    let (def_map, official) = resolve_map(None).unwrap();
    assert_eq!(def_map.name, "default");
    assert!(official);
    assert!(def_map.beacon_at(Coord::new(12, 7)).is_some());

    let (empty_map, official) = resolve_map(Some("")).unwrap();
    assert_eq!(empty_map.name, "default");
    assert!(official);

    let (easy_map, official) = resolve_map(Some("easy")).unwrap();
    assert_eq!(easy_map.name, "easy");
    assert!(official);

    let (fallback_map, official) = resolve_map(Some("nonexistent_game_xyz")).unwrap();
    assert_eq!(fallback_map.name, "default");
    assert!(official);

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let custom_path = std::env::temp_dir().join(format!("custom_{}.atc", nanos));
    std::fs::write(
        &custom_path,
        "update = 5; newplane = 5; width = 8; height = 8; exit: (0 4 d) (7 4 a);",
    )
    .unwrap();
    let (custom_map, official) = resolve_map(custom_path.to_str()).unwrap();
    assert!(!official);
    assert_eq!(custom_map.width, 8);
    let _ = std::fs::remove_file(&custom_path);

    // Tokenizer, parser, and validator error coverage.
    let invalid_cases = [
        "update = 5; $",
        "update = 999999999999999999999999;",
        "= 5;",
        "update 5;",
        "update = ;",
        "update = foo;",
        "update = 0; newplane = 5; width = 10; height = 10; exit: (0 5 d) (9 5 a);",
        "update = 5; update = 6; newplane = 5; width = 10; height = 10; exit: (0 5 d) (9 5 a);",
        "update = 5; newplane = 5; newplane = 6; width = 10; height = 10; exit: (0 5 d) (9 5 a);",
        "update = 5; newplane = 5; width = 10; width = 11; height = 10; exit: (0 5 d) (9 5 a);",
        "update = 5; newplane = 5; width = 10; height = 10; height = 11; exit: (0 5 d) (9 5 a);",
        "update = 5; newplane = 5; width = 10; height = 10; exit: (0 5 d) (9 5 a); update = 5;",
        "update = 5; newplane = 5; width = 10; height = 10; bogus: ;",
        "newplane = 5; width = 10; height = 10; exit: (0 5 d) (9 5 a);",
        "update = 5; width = 10; height = 10; exit: (0 5 d) (9 5 a);",
        "update = 5; newplane = 5; height = 10; exit: (0 5 d) (9 5 a);",
        "update = 5; newplane = 5; width = 10; exit: (0 5 d) (9 5 a);",
        "update = 5; newplane = 5; width = 10; height = 10; exit: (0 5 k) (9 5 a);",
        "update = 5; newplane = 5; width = 10; height = 10; exit: (0 5 ab) (9 5 a);",
        "update = 5; newplane = 5; width = 2; height = 10; exit: (0 5 d) (1 5 a);",
        "update = 5; newplane = 5; width = 10; height = 10; exit: (0 5 d);",
        "update = 5; newplane = 5; width = 10; height = 10; exit: (0 5 a) (9 5 a);",
        "update = 5; newplane = 5; width = 10; height = 10; exit: (0 5 d) (9 5 a); airport: (0 2 d);",
        "update = 5; newplane = 5; width = 10; height = 10; exit: (0 5 d) (9 5 a); line: [(0 0) (20 0)];",
        "update = 5; newplane = 5; width = 15; height = 15; exit: (0 1 d) (0 2 d) (0 3 d) (0 4 d) (0 5 d) (0 6 d) (0 7 d) (0 8 d) (0 9 d) (0 10 d) (0 11 d);",
        "update = 5; newplane = 5; width = 15; height = 15; exit: (0 5 d) (14 5 a); beacon: (2 2) (3 2) (4 2) (5 2) (6 2) (7 2) (8 2) (9 2) (10 2) (11 2) (12 2);",
        "update = 5; newplane = 5; width = 15; height = 15; exit: (0 5 d) (14 5 a); airport: (2 2 d) (3 2 d) (4 2 d) (5 2 d) (6 2 d) (7 2 d) (8 2 d) (9 2 d) (10 2 d) (11 2 d) (12 2 d);",
    ];

    for (idx, src) in invalid_cases.iter().enumerate() {
        let err = parse_map("bad", src).expect_err(&format!("case {} should fail", idx));
        assert!(format!("{}", err).contains("Map parse error:"));
    }
}

#[test]
fn command_input_covers_all_states_help_hints_and_rejections() {
    // Exercise Default, clear, set_error, empty backspace.
    let mut ci = CommandInput::default();
    ci.backspace();
    assert!(ci.is_empty());
    ci.set_error("err");
    assert_eq!(ci.error_message.as_deref(), Some("err"));
    ci.clear();
    assert!(ci.error_message.is_none());

    // Valid commands covering all remaining branches.
    assert_eq!(CommandInput::parse_str("am"), Ok(('a', PlaneCommand::Mark)));
    assert_eq!(
        CommandInput::parse_str("au"),
        Ok(('a', PlaneCommand::Unmark))
    );
    assert_eq!(
        CommandInput::parse_str("aa5"),
        Ok(('a', PlaneCommand::SetAltitude(5)))
    );
    assert_eq!(
        CommandInput::parse_str("aac3"),
        Ok(('a', PlaneCommand::Climb(3)))
    );
    assert_eq!(
        CommandInput::parse_str("aad2"),
        Ok(('a', PlaneCommand::Descend(2)))
    );
    assert_eq!(
        CommandInput::parse_str("aa-4"),
        Ok(('a', PlaneCommand::Descend(4)))
    );
    assert_eq!(
        CommandInput::parse_str("ac@b1"),
        Ok((
            'a',
            PlaneCommand::Circle {
                dir: CircleDir::Right,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(1))),
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("acr"),
        Ok((
            'a',
            PlaneCommand::Circle {
                dir: CircleDir::Right,
                at: None,
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("atr"),
        Ok((
            'a',
            PlaneCommand::TurnRelative {
                clockwise: true,
                steps: 1,
                at: None,
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("at+d"),
        Ok((
            'a',
            PlaneCommand::TurnRelative {
                clockwise: true,
                steps: 2,
                at: None,
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("atta0"),
        Ok((
            'a',
            PlaneCommand::TurnTowards {
                target: NavTarget::Airport(0),
                at: None,
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("atw@*2"),
        Ok((
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::NORTH,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(2))),
            }
        ))
    );

    // Incomplete / invalid parse_str cases.
    assert!(CommandInput::parse_str("").is_err());
    assert!(CommandInput::parse_str("1").is_err());
    assert!(CommandInput::parse_str("a").is_err());
    assert!(CommandInput::parse_str("az").is_err());
    assert!(CommandInput::parse_str("aax").is_err());
    assert!(CommandInput::parse_str("aacx").is_err());
    assert!(CommandInput::parse_str("acx").is_err());
    assert!(CommandInput::parse_str("at1").is_err());
    assert!(CommandInput::parse_str("atl1").is_err());
    assert!(CommandInput::parse_str("attz").is_err());
    assert!(CommandInput::parse_str("attax").is_err());
    assert!(CommandInput::parse_str("atwx").is_err());
    assert!(CommandInput::parse_str("atwax").is_err());
    assert!(CommandInput::parse_str("atwabx").is_err());
    assert!(CommandInput::parse_str("amx").is_err());

    // Step through every ParserState and verify available_help() via `?`.
    let prefixes = [
        "", "a", "aa", "aac", "ac", "at", "atl", "att", "atta", "atw", "atwa", "atwab", "am",
    ];
    for prefix in prefixes {
        let mut c = CommandInput::new();
        for ch in prefix.chars() {
            assert!(c.push_char(ch), "failed pushing '{}' in '{}'", ch, prefix);
        }
        assert!(c.push_char('?'));
        assert!(c.help_hint.is_some());
    }
}

#[test]
fn engine_covers_commands_info_lines_spawning_and_all_game_over_reasons() {
    use atc_rs::engine::CommandError;
    use atc_rs::types::DelayedCommand;

    let map = load_builtin_map("default").unwrap().unwrap();
    let mut state = GameState::new_empty(map.clone(), Rng::from_seed(9));

    // CommandError Display and invalid plane lookup.
    assert_eq!(format!("{}", CommandError::new("boom")), "boom");
    assert!(state.find_plane('1').is_none());
    assert!(state.apply_command('z', PlaneCommand::Mark).is_err());

    // Ground plane Climb & validation errors.
    let mut grounded = make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(20, 15),
        Direction::NORTH,
        0,
        Destination::Exit(0),
        true,
    );
    grounded.origin = Destination::Airport(0);
    state.ground.push(grounded);
    assert!(state
        .apply_command('a', PlaneCommand::SetAltitude(10))
        .is_err());
    assert!(state.apply_command('a', PlaneCommand::Climb(10)).is_err());
    state.apply_command('a', PlaneCommand::Climb(4)).unwrap();
    assert_eq!(state.find_plane('a').unwrap().target_altitude, 4);

    // Airborne plane commands: Climb/Descend bounds, Mark/Ignore/Unmark, TurnRelative, TurnTowards, info_line.
    // Place 'b' at (12, 10) heading North so beacon 0 at (12, 7) lies directly in its flight path.
    state.airborne.push(make_plane(
        1,
        PlaneKind::Jet,
        Coord::new(12, 10),
        Direction::NORTH,
        5,
        Destination::Exit(0),
        false,
    ));
    assert!(state
        .apply_command('b', PlaneCommand::SetAltitude(10))
        .is_err());
    assert!(state.apply_command('b', PlaneCommand::Climb(5)).is_err());
    assert!(state.apply_command('b', PlaneCommand::Descend(6)).is_err());
    state.apply_command('b', PlaneCommand::Climb(2)).unwrap();
    assert_eq!(state.find_plane('b').unwrap().target_altitude, 7);
    state.apply_command('b', PlaneCommand::Descend(2)).unwrap();
    assert_eq!(state.find_plane('b').unwrap().target_altitude, 3);
    state.apply_command('b', PlaneCommand::Ignore).unwrap();
    assert_eq!(
        state.find_plane('b').unwrap().info_command_string(),
        "---------"
    );
    state.apply_command('b', PlaneCommand::Mark).unwrap();
    assert_eq!(state.find_plane('b').unwrap().info_line(), "b5 E0:");

    // TurnRelative CW & CCW, immediate and delayed.
    state
        .apply_command(
            'b',
            PlaneCommand::TurnRelative {
                clockwise: true,
                steps: 2,
                at: None,
            },
        )
        .unwrap();
    assert_eq!(state.find_plane('b').unwrap().info_command_string(), "90");
    state
        .apply_command(
            'b',
            PlaneCommand::TurnRelative {
                clockwise: false,
                steps: 1,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();
    assert_eq!(
        state.find_plane('b').unwrap().info_command_string(),
        "45 @ b0"
    );

    // Invalid beacon delay index.
    assert!(state
        .apply_command(
            'b',
            PlaneCommand::Circle {
                dir: CircleDir::Left,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(9))),
            }
        )
        .is_err());

    // TurnTowards Airport, Beacon, Exit + error cases (missing index, already at location).
    state
        .apply_command(
            'b',
            PlaneCommand::TurnTowards {
                target: NavTarget::Airport(0),
                at: None,
            },
        )
        .unwrap();
    state
        .apply_command(
            'b',
            PlaneCommand::TurnTowards {
                target: NavTarget::Beacon(0),
                at: None,
            },
        )
        .unwrap();
    state
        .apply_command(
            'b',
            PlaneCommand::TurnTowards {
                target: NavTarget::Exit(0),
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();
    assert!(state
        .apply_command(
            'b',
            PlaneCommand::TurnTowards {
                target: NavTarget::Airport(9),
                at: None,
            }
        )
        .is_err());
    assert!(state
        .apply_command(
            'b',
            PlaneCommand::TurnTowards {
                target: NavTarget::Beacon(9),
                at: None,
            }
        )
        .is_err());
    assert!(state
        .apply_command(
            'b',
            PlaneCommand::TurnTowards {
                target: NavTarget::Exit(9),
                at: None,
            }
        )
        .is_err());
    assert!(state
        .apply_command(
            'b',
            PlaneCommand::TurnTowards {
                target: NavTarget::Beacon(0),
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            }
        )
        .is_err());

    // Plane::info_command_string for Circle L/R immediate & delayed + Maintain delayed.
    {
        let p = state.airborne.first_mut().unwrap();
        p.delayed = None;
        p.heading_cmd = HeadingCommand::Circle(CircleDir::Left);
        assert_eq!(p.info_command_string(), "Circle L");
        p.heading_cmd = HeadingCommand::Circle(CircleDir::Right);
        assert_eq!(p.info_command_string(), "Circle");
        p.delayed = Some(DelayedCommand {
            trigger: DelayTrigger::at(DelayLocation::Beacon(1)),
            action: HeadingCommand::Circle(CircleDir::Left),
        });
        assert_eq!(p.info_command_string(), "Circle L @ b1");
        p.delayed = Some(DelayedCommand {
            trigger: DelayTrigger::at(DelayLocation::Beacon(1)),
            action: HeadingCommand::Circle(CircleDir::Right),
        });
        assert_eq!(p.info_command_string(), "Circle @ b1");
        p.delayed = Some(DelayedCommand {
            trigger: DelayTrigger::at(DelayLocation::Beacon(1)),
            action: HeadingCommand::Maintain,
        });
        assert_eq!(p.info_command_string(), " @ b1");
        p.delayed = Some(DelayedCommand {
            trigger: DelayTrigger::at(DelayLocation::Airport(0)),
            action: HeadingCommand::Circle(CircleDir::Right),
        });
        assert_eq!(p.info_command_string(), "Circle @ a0");
    }

    // CircleDir::Left 4-move orbit.
    let mut left_state = GameState::new_empty(map.clone(), Rng::from_seed(1));
    let start = Coord::new(15, 10);
    left_state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        start,
        Direction::NORTH,
        5,
        Destination::Exit(0),
        false,
    ));
    left_state
        .apply_command(
            'a',
            PlaneCommand::Circle {
                dir: CircleDir::Left,
                at: None,
            },
        )
        .unwrap();
    for _ in 0..4 {
        left_state.step();
    }
    assert_eq!(left_state.find_plane('a').unwrap().pos, start);
    assert_eq!(left_state.find_plane('a').unwrap().dir, Direction::NORTH);

    // GameOverReason scenarios + Display formatting.
    // 1. CrashGround
    let mut s = GameState::new_empty(map.clone(), Rng::from_seed(1));
    s.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(10, 10),
        Direction::EAST,
        1,
        Destination::Exit(0),
        false,
    ));
    s.apply_command('a', PlaneCommand::SetAltitude(0)).unwrap();
    s.step();
    assert_eq!(
        s.game_over,
        Some(GameOverReason::CrashGround { plane: 'a' })
    );
    let clock_at_over = s.clock;
    s.step(); // No-op after game over
    assert_eq!(s.clock, clock_at_over);

    // 2. WrongAirport (Airport 0 is at (20,15) facing North)
    let mut s = GameState::new_empty(map.clone(), Rng::from_seed(1));
    s.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(20, 16),
        Direction::NORTH,
        1,
        Destination::Exit(0),
        false,
    ));
    s.apply_command('a', PlaneCommand::SetAltitude(0)).unwrap();
    s.step();
    assert_eq!(
        s.game_over,
        Some(GameOverReason::WrongAirport {
            plane: 'a',
            airport: 0
        })
    );

    // 3. CrashAirportDir (approach Airport 0 from North heading South)
    let mut s = GameState::new_empty(map.clone(), Rng::from_seed(1));
    s.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(20, 14),
        Direction::SOUTH,
        1,
        Destination::Airport(0),
        false,
    ));
    s.apply_command('a', PlaneCommand::SetAltitude(0)).unwrap();
    s.step();
    assert_eq!(
        s.game_over,
        Some(GameOverReason::CrashAirportDir {
            plane: 'a',
            airport: 0
        })
    );

    // 4. WrongExit (Exit 2 is (29,7))
    let mut s = GameState::new_empty(map.clone(), Rng::from_seed(1));
    s.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(28, 7),
        Direction::EAST,
        9,
        Destination::Exit(0),
        false,
    ));
    s.step();
    assert_eq!(
        s.game_over,
        Some(GameOverReason::WrongExit {
            plane: 'a',
            exit: 2
        })
    );

    // 5. LeftArena (border cell without an exit)
    let mut s = GameState::new_empty(map.clone(), Rng::from_seed(1));
    s.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(28, 3),
        Direction::EAST,
        9,
        Destination::Exit(2),
        false,
    ));
    s.step();
    assert_eq!(s.game_over, Some(GameOverReason::LeftArena { plane: 'a' }));

    // Verify Display on all 8 GameOverReason variants.
    let reasons = [
        GameOverReason::OutOfFuel { plane: 'a' },
        GameOverReason::CrashGround { plane: 'a' },
        GameOverReason::CrashAirportDir {
            plane: 'a',
            airport: 0,
        },
        GameOverReason::WrongAirport {
            plane: 'a',
            airport: 0,
        },
        GameOverReason::WrongExit {
            plane: 'a',
            exit: 1,
        },
        GameOverReason::WrongExitAltitude {
            plane: 'a',
            exit: 1,
            altitude: 5,
        },
        GameOverReason::LeftArena { plane: 'a' },
        GameOverReason::Collision {
            plane1: 'a',
            plane2: 'b',
        },
    ];
    for r in &reasons {
        assert!(!format!("{}", r).is_empty());
    }

    // Spawning: scheduled spawns, busy portals retry, and max-plane saturation.
    let tiny_map = parse_map(
        "tiny",
        "update = 5; newplane = 1; width = 10; height = 10; exit: (0 5 d); airport: (5 5 w);",
    )
    .unwrap();
    let mut spawn_state = GameState::new(tiny_map.clone(), Rng::from_seed(3));
    assert!(spawn_state.try_spawn_plane()); // fills the other portal
    assert!(!spawn_state.try_spawn_plane()); // both portals busy -> reclaims id & returns false
    spawn_state.next_plane_tick = spawn_state.clock + 1;
    spawn_state.step(); // retries spawn on tick

    // 26 planes -> allocate_plane_id returns None.
    let mut full = GameState::new_empty(map, Rng::from_seed(1));
    for id in 0..26u8 {
        full.ground.push(make_plane(
            id,
            PlaneKind::Jet,
            Coord::new(20, 15),
            Direction::NORTH,
            0,
            Destination::Exit(0),
            true,
        ));
    }
    assert!(!full.try_spawn_plane());
}

#[test]
fn default_mode_auto_marks_unmarked_and_ignored_on_altitude_turn_and_circle_changes() {
    let map = load_builtin_map("default").unwrap().unwrap();

    for (status_cmd, expected_dimmed) in [
        (PlaneCommand::Unmark, PlaneStatus::Unmarked),
        (PlaneCommand::Ignore, PlaneStatus::Ignored),
    ] {
        let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1));
        state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            Coord::new(12, 10),
            Direction::NORTH,
            5,
            Destination::Exit(0),
            false,
        ));

        // SetAltitude to a different altitude marks the plane.
        state.apply_command('a', status_cmd.clone()).unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);
        state
            .apply_command('a', PlaneCommand::SetAltitude(6))
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);

        // Aborting an active climb (altitude=5, target=6 -> Climb(0) sets target=5) marks the plane.
        state.apply_command('a', status_cmd.clone()).unwrap();
        state.apply_command('a', PlaneCommand::Climb(0)).unwrap();
        assert_eq!(state.find_plane('a').unwrap().target_altitude, 5);
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);

        // Climb to a new altitude marks the plane.
        state.apply_command('a', status_cmd.clone()).unwrap();
        state.apply_command('a', PlaneCommand::Climb(2)).unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);

        // Descend to a new altitude marks the plane.
        state.apply_command('a', status_cmd.clone()).unwrap();
        state.apply_command('a', PlaneCommand::Descend(1)).unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);

        // Immediate TurnTo to a new heading marks the plane.
        state.apply_command('a', status_cmd.clone()).unwrap();
        state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::EAST,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);

        // Aborting an active turn (dir=NORTH, heading_cmd=TurnTo(EAST)) back to NORTH marks the plane.
        state.apply_command('a', status_cmd.clone()).unwrap();
        state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::NORTH,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);

        // Immediate TurnRelative marks the plane.
        state.apply_command('a', status_cmd.clone()).unwrap();
        state
            .apply_command(
                'a',
                PlaneCommand::TurnRelative {
                    clockwise: true,
                    steps: 2,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);

        // Immediate TurnTowards (plane at (12, 10) planned EAST, beacon 0 at (12, 7) is NORTH) marks.
        state.apply_command('a', status_cmd.clone()).unwrap();
        state
            .apply_command(
                'a',
                PlaneCommand::TurnTowards {
                    target: NavTarget::Beacon(0),
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);

        // Immediate Circle(Right) from straight/turn flight marks the plane.
        state.apply_command('a', status_cmd.clone()).unwrap();
        state
            .apply_command(
                'a',
                PlaneCommand::Circle {
                    dir: CircleDir::Right,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);

        // Reversing an active Circle(Right) to Circle(Left) marks the plane.
        state.apply_command('a', status_cmd.clone()).unwrap();
        state
            .apply_command(
                'a',
                PlaneCommand::Circle {
                    dir: CircleDir::Left,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);

        // Stopping a Circle with a same-heading TurnTo marks the plane.
        state.apply_command('a', status_cmd.clone()).unwrap();
        state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::NORTH,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);

        // Cancelling a pending delayed @b0 command with a same-heading immediate turn marks the plane.
        state.airborne[0].heading_cmd = HeadingCommand::Maintain;
        state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::SOUTH,
                    at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
                },
            )
            .unwrap();
        state.apply_command('a', status_cmd.clone()).unwrap();
        state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::NORTH,
                    at: None,
                },
            )
            .unwrap();
        assert!(state.find_plane('a').unwrap().delayed.is_none());
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);

        // Cancelling a pending delayed @b0 command with an immediate Circle marks the plane.
        state.airborne[0].heading_cmd = HeadingCommand::Maintain;
        state
            .apply_command(
                'a',
                PlaneCommand::Circle {
                    dir: CircleDir::Right,
                    at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
                },
            )
            .unwrap();
        state.apply_command('a', status_cmd.clone()).unwrap();
        state
            .apply_command(
                'a',
                PlaneCommand::Circle {
                    dir: CircleDir::Right,
                    at: None,
                },
            )
            .unwrap();
        assert!(state.find_plane('a').unwrap().delayed.is_none());
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);
    }
}

#[test]
fn default_mode_does_not_auto_mark_on_noops_delayed_or_errors() {
    let map = load_builtin_map("default").unwrap().unwrap();

    for (status_cmd, expected_dimmed) in [
        (PlaneCommand::Unmark, PlaneStatus::Unmarked),
        (PlaneCommand::Ignore, PlaneStatus::Ignored),
    ] {
        // Beacon 0 is at (12, 7). Place Jet 'a' at (12, 10) heading NORTH (straight toward beacon 0).
        let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1));
        state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            Coord::new(12, 10),
            Direction::NORTH,
            5,
            Destination::Exit(0),
            false,
        ));
        state.apply_command('a', status_cmd.clone()).unwrap();

        // Redundant altitude commands (already at and targeting 5).
        state
            .apply_command('a', PlaneCommand::SetAltitude(5))
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);
        state.apply_command('a', PlaneCommand::Climb(0)).unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);
        state.apply_command('a', PlaneCommand::Descend(0)).unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);

        // Same-heading TurnTo while Maintain with no delayed command.
        state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::NORTH,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);

        // Same-heading TurnTowards while already planned NORTH with no delayed command.
        state
            .apply_command(
                'a',
                PlaneCommand::TurnTowards {
                    target: NavTarget::Beacon(0),
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);

        // Redundant TurnTo matching an already-active TurnTo target.
        state.airborne[0].heading_cmd = HeadingCommand::TurnTo(Direction::EAST);
        state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::EAST,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);

        // Redundant same-direction Circle while already circling that direction with no delay.
        state.airborne[0].heading_cmd = HeadingCommand::Circle(CircleDir::Right);
        state
            .apply_command(
                'a',
                PlaneCommand::Circle {
                    dir: CircleDir::Right,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);
        state.airborne[0].heading_cmd = HeadingCommand::Circle(CircleDir::Left);
        state
            .apply_command(
                'a',
                PlaneCommand::Circle {
                    dir: CircleDir::Left,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);

        // Delayed @bN commands (Turn and Circle) never auto-mark when queued.
        state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::SOUTH,
                    at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);
        state
            .apply_command(
                'a',
                PlaneCommand::TurnRelative {
                    clockwise: true,
                    steps: 2,
                    at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);
        state
            .apply_command(
                'a',
                PlaneCommand::TurnTowards {
                    target: NavTarget::Exit(0),
                    at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);
        state
            .apply_command(
                'a',
                PlaneCommand::Circle {
                    dir: CircleDir::Right,
                    at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);

        // Rejected/invalid commands leave status unchanged.
        assert!(state
            .apply_command('a', PlaneCommand::SetAltitude(10))
            .is_err());
        assert!(state.apply_command('a', PlaneCommand::Climb(5)).is_err());
        assert!(state.apply_command('a', PlaneCommand::Descend(6)).is_err());
        assert!(state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::SOUTH,
                    at: Some(DelayTrigger::at(DelayLocation::Beacon(9))),
                },
            )
            .is_err());
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);
    }
}

#[test]
fn delayed_beacon_command_keeps_ignored_plane_ignored_on_execution() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let mut state = GameState::new_empty(map, Rng::from_seed(1));

    // Beacon 0 is at (12, 7). Place Jet 'a' at (11, 7) heading East.
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(11, 7),
        Direction::EAST,
        5,
        Destination::Exit(4),
        false,
    ));

    state.apply_command('a', PlaneCommand::Ignore).unwrap();
    state
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::SOUTH,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();
    assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Ignored);

    state.step(); // reaches (12, 7)
    state.step(); // triggers delayed turn South at (12, 7), moves to (12, 8), stays Ignored!
    let p = state.find_plane('a').unwrap();
    assert_eq!(p.pos, Coord::new(12, 8));
    assert_eq!(p.dir, Direction::SOUTH);
    assert!(p.delayed.is_none());
    assert_eq!(p.status, PlaneStatus::Ignored);
}

#[test]
fn classic_mode_does_not_auto_mark_on_altitude_turn_or_circle_commands() {
    let map = load_builtin_map("default").unwrap().unwrap();

    for (status_cmd, expected_dimmed) in [
        (PlaneCommand::Unmark, PlaneStatus::Unmarked),
        (PlaneCommand::Ignore, PlaneStatus::Ignored),
    ] {
        let mut state =
            GameState::new_empty(map.clone(), Rng::from_seed(1)).with_classic_mode(true);
        state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            Coord::new(12, 10),
            Direction::NORTH,
            5,
            Destination::Exit(0),
            false,
        ));
        state.apply_command('a', status_cmd.clone()).unwrap();

        state
            .apply_command('a', PlaneCommand::SetAltitude(7))
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);

        state.apply_command('a', PlaneCommand::Climb(1)).unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);

        state.apply_command('a', PlaneCommand::Descend(2)).unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);

        state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::EAST,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);

        state
            .apply_command(
                'a',
                PlaneCommand::TurnRelative {
                    clockwise: false,
                    steps: 2,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);

        state
            .apply_command(
                'a',
                PlaneCommand::TurnTowards {
                    target: NavTarget::Exit(0),
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);

        state
            .apply_command(
                'a',
                PlaneCommand::Circle {
                    dir: CircleDir::Right,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);

        state
            .apply_command(
                'a',
                PlaneCommand::Circle {
                    dir: CircleDir::Left,
                    at: None,
                },
            )
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, expected_dimmed);
    }
}

fn temp_score_path(label: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let mut p = std::env::temp_dir();
    p.push(format!(
        "atc_rs_exit_test_{}_{}_{}.tsv",
        label,
        std::process::id(),
        nanos
    ));
    let _ = std::fs::remove_file(&p);
    p
}

#[test]
fn finish_game_records_score_and_prints_regular_scoreboard() {
    let path = temp_score_path("official");
    let mut out = Vec::new();
    let mut err = Vec::new();

    finish_game(
        "default",
        true,
        RunResult {
            safe_planes: 7,
            time_ticks: 140,
            real_secs: 95,
            beacons_added: 0,
            score_game_name: "default".to_string(),
            quit_early: false,
            reason: Some("Plane 'a' ran out of fuel.".to_string()),
        },
        &path,
        "alice".to_string(),
        &mut out,
        &mut err,
    )
    .unwrap();

    let stdout = String::from_utf8(out).unwrap();
    let stderr = String::from_utf8(err).unwrap();
    assert!(stderr.is_empty());

    let expected_table = format_score_table(&load_scores(&path));
    assert_eq!(
        stdout,
        format!(
            "Plane 'a' ran out of fuel.\nGame 'default': 7 plane(s) safe in 140 ticks.\n\n{}",
            expected_table
        )
    );
    assert!(stdout.contains("Name"));
    assert!(stdout.contains("alice"));
    assert!(stdout.contains("1:35"));

    // Second run with beacons added prints beacon summary and both ranked entries.
    let mut out2 = Vec::new();
    let mut err2 = Vec::new();
    finish_game(
        "default",
        true,
        RunResult {
            safe_planes: 12,
            time_ticks: 210,
            real_secs: 185,
            beacons_added: 2,
            score_game_name: "default+2b".to_string(),
            quit_early: false,
            reason: None,
        },
        &path,
        "bob".to_string(),
        &mut out2,
        &mut err2,
    )
    .unwrap();

    let stdout2 = String::from_utf8(out2).unwrap();
    assert!(err2.is_empty());
    assert!(stdout2
        .starts_with("Game 'default': 12 plane(s) safe in 210 ticks (2 beacon(s) added).\n\n"));
    assert!(stdout2.ends_with(&format_score_table(&load_scores(&path))));
    assert!(stdout2.contains("default+2b"));
    assert!(stdout2.find("bob").unwrap() < stdout2.find("alice").unwrap());

    let _ = std::fs::remove_file(&path);
}

#[test]
fn finish_game_records_early_quit_on_official_map_and_skips_custom_map() {
    let path = temp_score_path("early_quit_and_custom");

    // Custom map with no prior scores does not record and prints empty scoreboard message.
    let mut out_empty = Vec::new();
    let mut err_empty = Vec::new();
    finish_game(
        "custom",
        false,
        RunResult {
            safe_planes: 99,
            time_ticks: 10,
            real_secs: 5,
            beacons_added: 0,
            score_game_name: "custom".to_string(),
            quit_early: false,
            reason: None,
        },
        &path,
        "tester".to_string(),
        &mut out_empty,
        &mut err_empty,
    )
    .unwrap();

    let stdout_empty = String::from_utf8(out_empty).unwrap();
    assert!(err_empty.is_empty());
    assert_eq!(
        stdout_empty,
        "Game 'custom': 99 plane(s) safe in 10 ticks.\n\nNo scores recorded yet.\n"
    );
    assert!(load_scores(&path).is_empty());

    // Early quit on an official map records the score and prints it on the scoreboard.
    let mut out_quit = Vec::new();
    let mut err_quit = Vec::new();
    finish_game(
        "default",
        true,
        RunResult {
            safe_planes: 3,
            time_ticks: 50,
            real_secs: 30,
            beacons_added: 0,
            score_game_name: "default".to_string(),
            quit_early: true,
            reason: None,
        },
        &path,
        "quitter".to_string(),
        &mut out_quit,
        &mut err_quit,
    )
    .unwrap();

    let stdout_quit = String::from_utf8(out_quit).unwrap();
    assert!(err_quit.is_empty());
    let expected_table = format_score_table(&load_scores(&path));
    assert_eq!(
        stdout_quit,
        format!(
            "Game 'default': 3 plane(s) safe in 50 ticks.\n\n{}",
            expected_table
        )
    );
    assert!(stdout_quit.contains("quitter"));
    assert_eq!(load_scores(&path).len(), 1);

    // Exiting a custom map still prints existing official scores without adding the custom run.
    let mut out_custom = Vec::new();
    let mut err_custom = Vec::new();
    finish_game(
        "custom",
        false,
        RunResult {
            safe_planes: 99,
            time_ticks: 10,
            real_secs: 5,
            beacons_added: 0,
            score_game_name: "custom".to_string(),
            quit_early: false,
            reason: None,
        },
        &path,
        "tester".to_string(),
        &mut out_custom,
        &mut err_custom,
    )
    .unwrap();

    let stdout_custom = String::from_utf8(out_custom).unwrap();
    assert!(err_custom.is_empty());
    assert!(stdout_custom.contains("quitter"));
    assert!(!stdout_custom.contains("tester"));
    assert_eq!(load_scores(&path).len(), 1);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn finish_game_warns_and_still_prints_scoreboard_if_save_fails() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir_path = std::env::temp_dir().join(format!(
        "atc_rs_exit_test_dir_{}_{}",
        std::process::id(),
        nanos
    ));
    std::fs::create_dir_all(&dir_path).unwrap();

    let mut out = Vec::new();
    let mut err = Vec::new();
    finish_game(
        "default",
        true,
        RunResult {
            safe_planes: 4,
            time_ticks: 80,
            real_secs: 45,
            beacons_added: 0,
            score_game_name: "default".to_string(),
            quit_early: false,
            reason: None,
        },
        &dir_path,
        "alice".to_string(),
        &mut out,
        &mut err,
    )
    .unwrap();

    let stdout = String::from_utf8(out).unwrap();
    let stderr = String::from_utf8(err).unwrap();
    assert!(stderr.contains("Warning: could not save score:"));
    assert!(stdout.ends_with("No scores recorded yet.\n"));

    let _ = std::fs::remove_dir(&dir_path);
}

#[test]
fn prop_planes_move_in_global_even_tick_lockstep() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let mut state = GameState::new_empty(map, Rng::from_seed(1));

    // Prop 'A' starts airborne at tick 0 heading East from (5, 7).
    state.airborne.push(make_plane(
        0,
        PlaneKind::Prop,
        Coord::new(5, 7),
        Direction::EAST,
        ENTRY_ALTITUDE,
        Destination::Exit(2),
        false,
    ));

    // Tick 1 (odd): Prop 'A' holds. Now add Prop 'B' on an odd tick at (5, 13).
    state.step();
    assert_eq!(state.clock, 1);
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(5, 7));

    state.airborne.push(make_plane(
        1,
        PlaneKind::Prop,
        Coord::new(5, 13),
        Direction::EAST,
        ENTRY_ALTITUDE,
        Destination::Exit(2),
        false,
    ));

    // Tick 2 (even): BOTH props move together in lockstep.
    state.step();
    assert_eq!(state.clock, 2);
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(6, 7));
    assert_eq!(state.find_plane('b').unwrap().pos, Coord::new(6, 13));

    // Tick 3 (odd): BOTH props hold together.
    state.step();
    assert_eq!(state.clock, 3);
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(6, 7));
    assert_eq!(state.find_plane('b').unwrap().pos, Coord::new(6, 13));

    // Tick 4 (even): BOTH props move together again.
    state.step();
    assert_eq!(state.clock, 4);
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(7, 7));
    assert_eq!(state.find_plane('b').unwrap().pos, Coord::new(7, 13));
}

#[test]
fn prop_takeoff_on_odd_tick_holds_at_altitude_zero_until_even_tick() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let mut state = GameState::new_empty(map, Rng::from_seed(1));

    // Airport 0 is at (20, 15) facing North.
    let mut prop_waiting = make_plane(
        1,
        PlaneKind::Prop,
        Coord::new(20, 15),
        Direction::NORTH,
        0,
        Destination::Exit(0),
        true,
    );
    prop_waiting.origin = Destination::Airport(0);
    state.ground.push(prop_waiting);

    state
        .apply_command('b', PlaneCommand::SetAltitude(4))
        .unwrap();

    // Tick 1 (odd): moved from ground to airborne, but skipped by even-tick prop rule.
    state.step();
    assert_eq!(state.clock, 1);
    assert!(state.ground.is_empty());
    let holding = state.find_plane('b').unwrap();
    assert!(!holding.on_ground);
    assert_eq!(holding.pos, Coord::new(20, 15));
    assert_eq!(holding.altitude, 0);
    assert_eq!(holding.fuel, 40);
    assert_eq!(holding.info_line(), "B0 E0: Holding @ A0");

    // While still at altitude 0 on the runway, non-altitude commands are rejected (matching BSD input.c),
    // while altitude updates remain allowed.
    assert!(state
        .apply_command(
            'b',
            PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: None
            }
        )
        .is_err());
    assert!(state
        .apply_command(
            'b',
            PlaneCommand::Circle {
                dir: CircleDir::Right,
                at: None
            }
        )
        .is_err());
    assert!(state.apply_command('b', PlaneCommand::Unmark).is_err());
    assert!(state.apply_command('b', PlaneCommand::Ignore).is_err());
    state
        .apply_command('b', PlaneCommand::SetAltitude(5))
        .unwrap();
    assert_eq!(state.find_plane('b').unwrap().target_altitude, 5);

    // Tick 2 (even): now climbs to alt 1, burns 1 fuel, and clears the runway.
    state.step();
    assert_eq!(state.clock, 2);
    let lifted = state.find_plane('b').unwrap();
    assert_eq!(lifted.pos, Coord::new(20, 14));
    assert_eq!(lifted.altitude, 1);
    assert_eq!(lifted.fuel, 39);
    assert_eq!(lifted.info_line(), "B1 E0:");

    // Tick 3 (odd): holds at (20, 14) alt 1.
    state.step();
    assert_eq!(state.clock, 3);
    assert_eq!(state.find_plane('b').unwrap().pos, Coord::new(20, 14));
    assert_eq!(state.find_plane('b').unwrap().altitude, 1);

    // Tick 4 (even): climbs to (20, 13) alt 2.
    state.step();
    assert_eq!(state.clock, 4);
    assert_eq!(state.find_plane('b').unwrap().pos, Coord::new(20, 13));
    assert_eq!(state.find_plane('b').unwrap().altitude, 2);
}

#[test]
fn prop_border_exit_spawn_steps_inward_on_next_even_tick() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let exit5 = map.exits[5].clone(); // (0, 13) heading East
    let exit6 = map.exits[6].clone(); // (0, 7) heading East
    let mut state = GameState::new_empty(map, Rng::from_seed(1));

    // Spawn Prop 'A' at Exit 5 on even clock (0).
    state.airborne.push(make_plane(
        0,
        PlaneKind::Prop,
        exit5.pos,
        exit5.dir,
        ENTRY_ALTITUDE,
        Destination::Exit(2),
        false,
    ));

    // Tick 1 (odd): Prop 'A' stays on the border exit cell.
    state.step();
    assert_eq!(state.clock, 1);
    assert_eq!(state.find_plane('a').unwrap().pos, exit5.pos);

    // Spawn Prop 'B' at Exit 6 on odd clock (1).
    state.airborne.push(make_plane(
        1,
        PlaneKind::Prop,
        exit6.pos,
        exit6.dir,
        ENTRY_ALTITUDE,
        Destination::Exit(2),
        false,
    ));

    // Tick 2 (even): BOTH props step 1 cell into the arena on the even tick.
    state.step();
    assert_eq!(state.clock, 2);
    assert_eq!(
        state.find_plane('a').unwrap().pos,
        Coord::new(exit5.pos.x + 1, exit5.pos.y)
    );
    assert_eq!(
        state.find_plane('b').unwrap().pos,
        Coord::new(exit6.pos.x + 1, exit6.pos.y)
    );
}

#[test]
fn exit_spawn_enforces_bsd_four_unit_clearance() {
    assert_eq!(SPAWN_CLEARANCE, 4);

    // Single exit at (0, 7) heading East and single airport at (15, 7) heading West.
    // Occupying the airport ground slot isolates all spawn attempts to exit #0.
    let map = parse_map(
        "clearance",
        "update = 5; newplane = 5; width = 20; height = 15; exit: (0 7 d); airport: (15 7 a);",
    )
    .unwrap();
    let mut state = GameState::new_empty(map, Rng::from_seed(42));

    let mut ground_blocker = make_plane(
        0,
        PlaneKind::Prop,
        Coord::new(15, 7),
        Direction::WEST,
        0,
        Destination::Exit(0),
        true,
    );
    ground_blocker.origin = Destination::Airport(0);
    state.ground.push(ground_blocker);

    // Any airborne plane within 4 cells in x and y and within 4000 ft of altitude 7 blocks exit #0.
    for x in 0..=SPAWN_CLEARANCE {
        state.airborne = vec![make_plane(
            1,
            PlaneKind::Prop,
            Coord::new(x, 7),
            Direction::EAST,
            ENTRY_ALTITUDE,
            Destination::Airport(0),
            false,
        )];
        assert!(
            !state.try_spawn_plane(),
            "exit should stay blocked while plane is at distance {}",
            x
        );
    }

    // Diagonal + altitude boundary: |dx| == 4, |dy| == 4, |dalt| == 4 still blocks.
    state.airborne = vec![make_plane(
        1,
        PlaneKind::Prop,
        Coord::new(SPAWN_CLEARANCE, 7 + SPAWN_CLEARANCE),
        Direction::EAST,
        ENTRY_ALTITUDE - SPAWN_CLEARANCE,
        Destination::Airport(0),
        false,
    )];
    assert!(!state.try_spawn_plane());

    // Once the plane moves to distance 5 from the exit, a new plane can enter there.
    state.airborne = vec![make_plane(
        1,
        PlaneKind::Prop,
        Coord::new(SPAWN_CLEARANCE + 1, 7),
        Direction::EAST,
        ENTRY_ALTITUDE,
        Destination::Airport(0),
        false,
    )];
    assert!(state.try_spawn_plane());
    assert_eq!(state.airborne.len(), 2);
    assert_eq!(state.airborne[1].pos, Coord::new(0, 7));
    assert_eq!(state.airborne[1].altitude, ENTRY_ALTITUDE);

    // Likewise, > 4000 ft altitude separation (alt 2 vs entry alt 7) unblocks the exit.
    state.airborne = vec![make_plane(
        1,
        PlaneKind::Prop,
        Coord::new(1, 7),
        Direction::EAST,
        ENTRY_ALTITUDE - SPAWN_CLEARANCE - 1,
        Destination::Airport(0),
        false,
    )];
    assert!(state.try_spawn_plane());
    assert_eq!(state.airborne.len(), 2);
    assert_eq!(state.airborne[1].pos, Coord::new(0, 7));
}

#[test]
fn command_parser_supports_delayed_airport_commands() {
    assert_eq!(
        CommandInput::parse_str("atlaa0"),
        Ok((
            'a',
            PlaneCommand::TurnRelative {
                clockwise: false,
                steps: 1,
                at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("atl@a1"),
        Ok((
            'a',
            PlaneCommand::TurnRelative {
                clockwise: false,
                steps: 1,
                at: Some(DelayTrigger::at(DelayLocation::Airport(1))),
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("atd@a0"),
        Ok((
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("gtte4@a1"),
        Ok((
            'g',
            PlaneCommand::TurnTowards {
                target: NavTarget::Exit(4),
                at: Some(DelayTrigger::at(DelayLocation::Airport(1))),
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("gtte4aa1"),
        Ok((
            'g',
            PlaneCommand::TurnTowards {
                target: NavTarget::Exit(4),
                at: Some(DelayTrigger::at(DelayLocation::Airport(1))),
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("bcl@a0"),
        Ok((
            'b',
            PlaneCommand::Circle {
                dir: CircleDir::Left,
                at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("bcaa0"),
        Ok((
            'b',
            PlaneCommand::Circle {
                dir: CircleDir::Right,
                at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("dtL@A0"),
        Ok((
            'd',
            PlaneCommand::TurnRelative {
                clockwise: false,
                steps: 2,
                at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
            }
        ))
    );
    // Incomplete or invalid delayed airport forms fail.
    assert!(CommandInput::parse_str("atw@a").is_err());
    assert!(CommandInput::parse_str("atw@ax").is_err());
}

#[test]
fn delayed_airport_command_executes_validates_and_matches_beacon_semantics() {
    let map = load_builtin_map("default").unwrap().unwrap();
    // Default map Airport 0 is at (20, 15) facing North; Airport 1 is at (20, 18) facing East.
    let ap0 = Coord::new(20, 15);

    // 1. Overflying Airport 0 triggers delayed turn, formats `@ a0`, re-marks Unmarked planes.
    let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1));
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(19, 15),
        Direction::EAST,
        5,
        Destination::Exit(4),
        false,
    ));
    state.apply_command('a', PlaneCommand::Unmark).unwrap();
    state
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::SOUTH,
                at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
            },
        )
        .unwrap();

    // Queuing a delayed airport command does not auto-mark.
    assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Unmarked);
    assert_eq!(
        state.find_plane('a').unwrap().info_line(),
        "a5 E4: 180 @ a0"
    );

    state.step(); // arrives over Airport 0 at (20, 15) alt 5 (overflies, does not land)
    assert!(!state.is_over());
    assert_eq!(state.find_plane('a').unwrap().pos, ap0);

    state.step(); // triggers delayed turn South at (20, 15), moves to (20, 16), re-marks!
    let p = state.find_plane('a').unwrap();
    assert_eq!(p.pos, Coord::new(20, 16));
    assert_eq!(p.dir, Direction::SOUTH);
    assert_eq!(p.status, PlaneStatus::Marked);
    assert!(p.delayed.is_none());

    // 2. Ignored planes stay Ignored when a delayed airport holding pattern triggers.
    //    Airport 0 is at (20, 15) facing NORTH. Plane at (19, 15) heading EAST is already at the
    //    CCW holding corner P1=(19,15), so on tick 1 it turns SOUTH into P2=(19,16) and loops via
    //    P3=(20,16) -> P0=(20,15) heading NORTH (lined up with the runway), staying Ignored.
    let mut ign_state = GameState::new_empty(map.clone(), Rng::from_seed(1));
    ign_state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(19, 15),
        Direction::EAST,
        5,
        Destination::Exit(4),
        false,
    ));
    ign_state.apply_command('a', PlaneCommand::Ignore).unwrap();
    ign_state
        .apply_command(
            'a',
            PlaneCommand::Circle {
                dir: CircleDir::Left,
                at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
            },
        )
        .unwrap();
    assert_eq!(
        ign_state.find_plane('a').unwrap().info_line(),
        "a5 E4: Circle L @ a0"
    );
    ign_state.step(); // triggers at P1=(19,15) -> SOUTH -> (19,16), stays Ignored
    let p_ign = ign_state.find_plane('a').unwrap();
    assert_eq!(p_ign.pos, Coord::new(19, 16));
    assert_eq!(p_ign.dir, Direction::SOUTH);
    assert_eq!(p_ign.status, PlaneStatus::Ignored);
    assert_eq!(p_ign.heading_cmd, HeadingCommand::Circle(CircleDir::Left));
    ign_state.step(); // EAST -> (20,16)
    ign_state.step(); // NORTH -> (20,15) (Airport 0 on runway heading!)
    assert_eq!(ign_state.find_plane('a').unwrap().pos, Coord::new(20, 15));
    assert_eq!(ign_state.find_plane('a').unwrap().dir, Direction::NORTH);

    // 3. TurnTowards with delayed airport computes heading from the airport's coordinates.
    let mut tt_state = GameState::new_empty(map.clone(), Rng::from_seed(1));
    tt_state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(18, 13),
        Direction::SOUTH_EAST, // exact 45-deg diagonal into Airport 0 (20, 15)
        5,
        Destination::Airport(1),
        false,
    ));
    // TurnTowards Airport 0 at Airport 0 is rejected (already at target location).
    assert_eq!(
        tt_state
            .apply_command(
                'a',
                PlaneCommand::TurnTowards {
                    target: NavTarget::Airport(0),
                    at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
                },
            )
            .unwrap_err()
            .message,
        "Plane is already at the target location"
    );
    // TurnTowards Airport 1 (20, 18) at Airport 0 (20, 15) -> due SOUTH (180 deg).
    tt_state
        .apply_command(
            'a',
            PlaneCommand::TurnTowards {
                target: NavTarget::Airport(1),
                at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
            },
        )
        .unwrap();
    assert_eq!(
        tt_state.find_plane('a').unwrap().info_command_string(),
        "180 @ a0"
    );

    // 4. Flight-path & missing-index validation matches beacon rules.
    let mut val_state = GameState::new_empty(map.clone(), Rng::from_seed(1));
    val_state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(19, 14), // off-axis from (20, 15) when heading EAST
        Direction::EAST,
        5,
        Destination::Exit(0),
        false,
    ));
    assert_eq!(
        val_state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::SOUTH,
                    at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
                },
            )
            .unwrap_err()
            .message,
        "Airport is not in flight path"
    );
    assert_eq!(
        val_state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::SOUTH,
                    at: Some(DelayTrigger::at(DelayLocation::Airport(9))),
                },
            )
            .unwrap_err()
            .message,
        "No airport #9"
    );
    // Already standing on Airport 0 is rejected (strictly ahead required).
    val_state.airborne[0].pos = ap0;
    assert_eq!(
        val_state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::SOUTH,
                    at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
                },
            )
            .unwrap_err()
            .message,
        "Airport is not in flight path"
    );

    // 5. Classic mode disables delayed airport commands while keeping delayed beacons working.
    let mut classic = GameState::new_empty(map, Rng::from_seed(1)).with_classic_mode(true);
    classic.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(19, 15),
        Direction::EAST,
        5,
        Destination::Exit(4),
        false,
    ));
    assert!(classic
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::SOUTH,
                at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
            },
        )
        .unwrap_err()
        .message
        .contains("classic mode"));
}

#[test]
fn delayed_airport_circle_enters_runway_aligned_holding_pattern_from_all_directions() {
    // Test both a cardinal runway (NORTH) and a diagonal runway (NORTH_EAST)
    // across all 8 approach headings and both CircleDir::Right and CircleDir::Left.
    let maps = [
        (
            "cardinal",
            "update = 5; newplane = 5; width = 20; height = 20; exit: (0 10 d) (19 10 a); airport: (10 10 w);",
        ),
        (
            "diagonal",
            "update = 5; newplane = 5; width = 20; height = 20; exit: (0 10 d) (19 10 a); airport: (10 10 e);",
        ),
    ];

    for (label, src) in maps {
        let map = parse_map(label, src).unwrap();
        let ap = &map.airports[0];
        let r = ap.dir;

        for circle_dir in [CircleDir::Right, CircleDir::Left] {
            let r_out = match circle_dir {
                CircleDir::Right => r.turn_cw(2),
                CircleDir::Left => r.turn_ccw(2),
            };
            let r_back = r.turn_cw(4);
            let (ox, oy) = r_out.delta();
            let (bx, by) = r_back.delta();
            let expected_orbit = [
                ap.pos,
                Coord::new(ap.pos.x + ox, ap.pos.y + oy),
                Coord::new(ap.pos.x + ox + bx, ap.pos.y + oy + by),
                Coord::new(ap.pos.x + bx, ap.pos.y + by),
            ];

            for dir_idx in 0..8u8 {
                let approach = Direction::from_index(dir_idx);
                let (dx, dy) = approach.delta();
                let start = Coord::new(ap.pos.x - dx * 4, ap.pos.y - dy * 4);

                // A. Level flight at alt 5: enters exact 4-cell orbit and passes over airport on runway heading every 4 ticks.
                let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1));
                state.airborne.push(make_plane(
                    0,
                    PlaneKind::Jet,
                    start,
                    approach,
                    5,
                    Destination::Airport(0),
                    false,
                ));
                state
                    .apply_command(
                        'a',
                        PlaneCommand::Circle {
                            dir: circle_dir,
                            at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
                        },
                    )
                    .unwrap();

                let mut prev_dir = approach;
                let mut aligned_passes = 0usize;
                let mut first_aligned_tick: Option<usize> = None;

                for tick in 1..=16usize {
                    state.step();
                    assert!(
                        !state.is_over(),
                        "{label} {circle_dir:?} {approach:?} failed on tick {tick}: {:?}",
                        state.game_over
                    );
                    let p = state.find_plane('a').unwrap();

                    // Every heading transition must respect BSD 90° max turn per tick.
                    let turn_steps = (p.dir.index() + 8 - prev_dir.index()) % 8;
                    assert!(
                        turn_steps <= 2 || turn_steps >= 6,
                        "{label} {circle_dir:?} {approach:?} exceeded 90 deg turn ({prev_dir:?} -> {:?})",
                        p.dir
                    );
                    prev_dir = p.dir;

                    // Once inside the holding pattern (delayed cleared and Circle engaged), every cell must be in expected_orbit.
                    if p.delayed.is_none() && p.heading_cmd == HeadingCommand::Circle(circle_dir) {
                        assert!(
                            expected_orbit.contains(&p.pos),
                            "{label} {circle_dir:?} {approach:?} strayed to {:?} outside {:?}",
                            p.pos,
                            expected_orbit
                        );
                        if p.pos == ap.pos {
                            assert_eq!(
                                p.dir, r,
                                "{label} {circle_dir:?} {approach:?} passed airport heading {:?}, expected {:?}",
                                p.dir, r
                            );
                            aligned_passes += 1;
                            first_aligned_tick.get_or_insert(tick);
                        }
                    }
                }
                assert!(
                    aligned_passes >= 2,
                    "{label} {circle_dir:?} {approach:?} expected >= 2 aligned runway passes, got {aligned_passes}"
                );

                // B. Descending to altitude 0 timed to `first_aligned_tick`: lands safely on Airport 0!
                let land_ticks = first_aligned_tick.unwrap();
                if land_ticks <= 9 {
                    let mut land_state = GameState::new_empty(map.clone(), Rng::from_seed(2));
                    land_state.airborne.push(make_plane(
                        0,
                        PlaneKind::Jet,
                        start,
                        approach,
                        land_ticks as i32,
                        Destination::Airport(0),
                        false,
                    ));
                    land_state
                        .apply_command(
                            'a',
                            PlaneCommand::Circle {
                                dir: circle_dir,
                                at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
                            },
                        )
                        .unwrap();
                    land_state
                        .apply_command('a', PlaneCommand::SetAltitude(0))
                        .unwrap();
                    for _ in 0..land_ticks {
                        land_state.step();
                    }
                    assert!(
                        !land_state.is_over(),
                        "{label} {circle_dir:?} {approach:?} crashed instead of landing: {:?}",
                        land_state.game_over
                    );
                    assert_eq!(land_state.safe_planes, 1);
                }
            }
        }
    }

    // Diagonal runway too-close check: for NE runway at (10,10), NORTH approach (delta=7, Right)
    // has entry trigger P2=(10,12). A plane already at (10,11) (past P2) is cleanly rejected.
    let diag_map = parse_map(
        "diag_close",
        "update = 5; newplane = 5; width = 20; height = 20; exit: (0 10 d) (19 10 a); airport: (10 10 e);",
    )
    .unwrap();
    let mut close_state = GameState::new_empty(diag_map, Rng::from_seed(1));
    close_state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(10, 11),
        Direction::NORTH,
        5,
        Destination::Airport(0),
        false,
    ));
    assert_eq!(
        close_state
            .apply_command(
                'a',
                PlaneCommand::Circle {
                    dir: CircleDir::Right,
                    at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
                },
            )
            .unwrap_err()
            .message,
        "Too close to airport to enter holding pattern"
    );
}

#[test]
fn auto_ignore_flag_auto_ignores_planes_on_safe_exit_course() {
    let map = load_builtin_map("default").unwrap().unwrap();
    // Default map: Exit 0 is at (12, 0), Exit 2 is at (29, 7).

    // 1. Climbing to exit altitude 9 with enough distance auto-ignores (Jet and Prop).
    for (kind, ticks_to_exit) in [(PlaneKind::Jet, 3), (PlaneKind::Prop, 6)] {
        let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1)).with_auto_ignore(true);
        state.airborne.push(make_plane(
            0,
            kind,
            Coord::new(12, 3),
            Direction::NORTH,
            7,
            Destination::Exit(0),
            false,
        ));
        state
            .apply_command('a', PlaneCommand::SetAltitude(9))
            .unwrap();
        assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Ignored);
        assert!(state.is_plane_on_safe_course(state.find_plane('a').unwrap()));

        for _ in 0..ticks_to_exit {
            state.step();
        }
        assert!(!state.is_over());
        assert_eq!(state.safe_planes, 1);
    }

    // 2. Climbing to 9 too close to exit (arrives at alt 8 -> WrongExitAltitude) stays Marked.
    let mut too_close = GameState::new_empty(map.clone(), Rng::from_seed(1)).with_auto_ignore(true);
    too_close.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(12, 1),
        Direction::NORTH,
        7,
        Destination::Exit(0),
        false,
    ));
    too_close
        .apply_command('a', PlaneCommand::SetAltitude(9))
        .unwrap();
    assert_eq!(
        too_close.find_plane('a').unwrap().status,
        PlaneStatus::Marked
    );
    assert!(!too_close.is_plane_on_safe_course(too_close.find_plane('a').unwrap()));

    // 3. Single-step 90° turn onto destination exit at altitude 9 auto-ignores.
    let mut turn_90 = GameState::new_empty(map.clone(), Rng::from_seed(1)).with_auto_ignore(true);
    turn_90.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(12, 5),
        Direction::EAST,
        9,
        Destination::Exit(0),
        false,
    ));
    turn_90
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::NORTH,
                at: None,
            },
        )
        .unwrap();
    assert_eq!(
        turn_90.find_plane('a').unwrap().status,
        PlaneStatus::Ignored
    );

    // 4. Multi-step 180° turn (SOUTH -> WEST -> NORTH) accounts for intermediate cell shift:
    //    from (13, 5) heading SOUTH, TurnTo(NORTH) steps WEST to (12, 5), then NORTH into E0 (12, 0).
    let mut turn_180_hit =
        GameState::new_empty(map.clone(), Rng::from_seed(1)).with_auto_ignore(true);
    turn_180_hit.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(13, 5),
        Direction::SOUTH,
        9,
        Destination::Exit(0),
        false,
    ));
    turn_180_hit
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::NORTH,
                at: None,
            },
        )
        .unwrap();
    assert_eq!(
        turn_180_hit.find_plane('a').unwrap().status,
        PlaneStatus::Ignored
    );
    for _ in 0..6 {
        turn_180_hit.step();
    }
    assert!(!turn_180_hit.is_over());
    assert_eq!(turn_180_hit.safe_planes, 1);

    //    from (12, 5) heading SOUTH, TurnTo(NORTH) shifts WEST to (11, 5) and misses E0 -> stays Marked.
    let mut turn_180_miss =
        GameState::new_empty(map.clone(), Rng::from_seed(1)).with_auto_ignore(true);
    turn_180_miss.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(12, 5),
        Direction::SOUTH,
        9,
        Destination::Exit(0),
        false,
    ));
    turn_180_miss
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::NORTH,
                at: None,
            },
        )
        .unwrap();
    assert_eq!(
        turn_180_miss.find_plane('a').unwrap().status,
        PlaneStatus::Marked
    );

    // 5. Heading straight to the wrong exit at altitude 9 stays Marked.
    let mut wrong_exit = GameState::new_empty(map, Rng::from_seed(1)).with_auto_ignore(true);
    wrong_exit.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(12, 5),
        Direction::NORTH,
        7,
        Destination::Exit(2),
        false,
    ));
    wrong_exit
        .apply_command('a', PlaneCommand::SetAltitude(9))
        .unwrap();
    assert_eq!(
        wrong_exit.find_plane('a').unwrap().status,
        PlaneStatus::Marked
    );
}

#[test]
fn auto_ignore_flag_auto_ignores_planes_on_safe_landing_and_holding_course() {
    let map = load_builtin_map("default").unwrap().unwrap();
    // Default map: Airport 0 is at (20, 15) facing NORTH.

    // 1. Exact descent to destination airport on runway heading auto-ignores and lands safely.
    let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1)).with_auto_ignore(true);
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(20, 19),
        Direction::NORTH,
        4,
        Destination::Airport(0),
        false,
    ));
    state
        .apply_command('a', PlaneCommand::SetAltitude(0))
        .unwrap();
    assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Ignored);
    for _ in 0..4 {
        state.step();
    }
    assert!(!state.is_over());
    assert_eq!(state.safe_planes, 1);

    // 2. Descending too early (ground crash), too late (overflight), wrong heading, or wrong airport stay Marked.
    for (pos, dir, alt, dest) in [
        (
            Coord::new(20, 19),
            Direction::NORTH,
            3,
            Destination::Airport(0),
        ),
        (
            Coord::new(20, 19),
            Direction::NORTH,
            5,
            Destination::Airport(0),
        ),
        (
            Coord::new(16, 15),
            Direction::EAST,
            4,
            Destination::Airport(0),
        ),
        (
            Coord::new(20, 19),
            Direction::NORTH,
            4,
            Destination::Airport(1),
        ),
    ] {
        let mut s = GameState::new_empty(map.clone(), Rng::from_seed(1)).with_auto_ignore(true);
        s.airborne
            .push(make_plane(0, PlaneKind::Jet, pos, dir, alt, dest, false));
        s.apply_command('a', PlaneCommand::SetAltitude(0)).unwrap();
        assert_eq!(s.find_plane('a').unwrap().status, PlaneStatus::Marked);
    }

    // 3. Delayed airport holding pattern (`Circle L @ a0`) combined with timed `a0` auto-ignores
    //    and stays Ignored through trigger and landing.
    //    Plane at (19, 15) heading EAST, alt 3:
    //    tick 1 -> triggers P1=(19,15), SOUTH to (19,16) alt 2
    //    tick 2 -> EAST to (20,16) alt 1
    //    tick 3 -> NORTH to (20,15) (Airport 0 on runway heading) alt 0 -> safe landing!
    let mut hold = GameState::new_empty(map, Rng::from_seed(1)).with_auto_ignore(true);
    hold.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(19, 15),
        Direction::EAST,
        3,
        Destination::Airport(0),
        false,
    ));
    hold.apply_command(
        'a',
        PlaneCommand::Circle {
            dir: CircleDir::Left,
            at: Some(DelayTrigger::at(DelayLocation::Airport(0))),
        },
    )
    .unwrap();
    // Not descending to 0 yet, so delayed airport hold auto-unmarks until triggered.
    assert_eq!(hold.find_plane('a').unwrap().status, PlaneStatus::Unmarked);

    hold.apply_command('a', PlaneCommand::SetAltitude(0))
        .unwrap();
    assert_eq!(hold.find_plane('a').unwrap().status, PlaneStatus::Ignored);

    hold.step();
    assert_eq!(hold.find_plane('a').unwrap().status, PlaneStatus::Ignored);
    hold.step();
    assert_eq!(hold.find_plane('a').unwrap().status, PlaneStatus::Ignored);
    hold.step();
    assert!(!hold.is_over());
    assert_eq!(hold.safe_planes, 1);
}

#[test]
fn auto_ignore_flag_auto_ignores_delayed_safe_courses_and_unmarks_off_course_delays() {
    let map = load_builtin_map("default").unwrap().unwrap();
    // Beacon 0 is at (12, 7); Exit 0 is at (12, 0); Exit 2 is at (29, 7).

    // 1. Queuing a delayed turn @b0 that sends a plane straight into E2 at alt 9 auto-ignores
    //    and keeps it Ignored across the beacon trigger until exit.
    let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1)).with_auto_ignore(true);
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(12, 10),
        Direction::NORTH,
        9,
        Destination::Exit(2),
        false,
    ));
    state
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();
    assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Ignored);

    // Explicitly marking and re-issuing the exact same delayed command (no-op) keeps it Marked.
    state.apply_command('a', PlaneCommand::Mark).unwrap();
    state
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();
    assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Marked);
    state.apply_command('a', PlaneCommand::Ignore).unwrap();

    for _ in 0..4 {
        state.step();
    }
    // Passed Beacon 0 and turned East toward E2 — still Ignored!
    let p = state.find_plane('a').unwrap();
    assert_eq!(p.pos, Coord::new(13, 7));
    assert_eq!(p.dir, Direction::EAST);
    assert!(p.delayed.is_none());
    assert_eq!(p.status, PlaneStatus::Ignored);

    for _ in 0..16 {
        state.step();
    }
    assert!(!state.is_over());
    assert_eq!(state.safe_planes, 1);

    // 2. Queuing a delayed command on a Marked plane that does not safely land/exit auto-unmarks
    //    it; subsequent off-course altitude changes keep it Unmarked until Beacon 0 triggers and
    //    re-marks it automatically.
    let mut off_course =
        GameState::new_empty(map.clone(), Rng::from_seed(1)).with_auto_ignore(true);
    off_course.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(12, 9),
        Direction::NORTH,
        5,
        Destination::Exit(2),
        false,
    ));
    off_course
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();
    assert_eq!(
        off_course.find_plane('a').unwrap().status,
        PlaneStatus::Unmarked
    );

    // Off-course SetAltitude, Climb, and Descend keep the unmarked delayed plane Unmarked.
    off_course
        .apply_command('a', PlaneCommand::SetAltitude(6))
        .unwrap();
    assert_eq!(
        off_course.find_plane('a').unwrap().status,
        PlaneStatus::Unmarked
    );
    off_course
        .apply_command('a', PlaneCommand::Climb(2))
        .unwrap();
    assert_eq!(
        off_course.find_plane('a').unwrap().status,
        PlaneStatus::Unmarked
    );
    off_course
        .apply_command('a', PlaneCommand::Descend(1))
        .unwrap();
    assert_eq!(
        off_course.find_plane('a').unwrap().status,
        PlaneStatus::Unmarked
    );

    off_course.step(); // (12, 8)
    off_course.step(); // (12, 7) Beacon 0
    assert_eq!(
        off_course.find_plane('a').unwrap().status,
        PlaneStatus::Unmarked
    );
    off_course.step(); // triggers turn EAST at (12, 7) -> (13, 7) and re-marks!
    let p_off = off_course.find_plane('a').unwrap();
    assert_eq!(p_off.pos, Coord::new(13, 7));
    assert_eq!(p_off.dir, Direction::EAST);
    assert_eq!(p_off.status, PlaneStatus::Marked);

    // 2b. An altitude change that makes an unmarked delayed plane safely exit promotes it to Ignored,
    //     while cancelling the delayed command with an immediate off-course turn re-marks it.
    let mut promote = GameState::new_empty(map.clone(), Rng::from_seed(1)).with_auto_ignore(true);
    promote.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(12, 10),
        Direction::NORTH,
        7,
        Destination::Exit(2),
        false,
    ));
    promote
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();
    assert_eq!(
        promote.find_plane('a').unwrap().status,
        PlaneStatus::Unmarked
    );
    // Climbing to 8 is still off-course -> stays Unmarked.
    promote
        .apply_command('a', PlaneCommand::SetAltitude(8))
        .unwrap();
    assert_eq!(
        promote.find_plane('a').unwrap().status,
        PlaneStatus::Unmarked
    );
    // Climbing to 9 completes the safe exit course to E2 -> promotes to Ignored.
    promote
        .apply_command('a', PlaneCommand::SetAltitude(9))
        .unwrap();
    assert_eq!(
        promote.find_plane('a').unwrap().status,
        PlaneStatus::Ignored
    );

    // Cancelling an unmarked delayed command with an immediate off-course turn re-marks it.
    let mut cancel_delay =
        GameState::new_empty(map.clone(), Rng::from_seed(1)).with_auto_ignore(true);
    cancel_delay.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(12, 10),
        Direction::NORTH,
        5,
        Destination::Exit(2),
        false,
    ));
    cancel_delay
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();
    assert_eq!(
        cancel_delay.find_plane('a').unwrap().status,
        PlaneStatus::Unmarked
    );
    cancel_delay
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::WEST,
                at: None,
            },
        )
        .unwrap();
    assert_eq!(
        cancel_delay.find_plane('a').unwrap().status,
        PlaneStatus::Marked
    );

    // Without -i (default mode), an Unmarked plane with a delayed command still re-marks on altitude change.
    let mut default_delay = GameState::new_empty(map.clone(), Rng::from_seed(1));
    default_delay.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(12, 10),
        Direction::NORTH,
        5,
        Destination::Exit(2),
        false,
    ));
    default_delay
        .apply_command('a', PlaneCommand::Unmark)
        .unwrap();
    default_delay
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();
    assert_eq!(
        default_delay.find_plane('a').unwrap().status,
        PlaneStatus::Unmarked
    );
    default_delay
        .apply_command('a', PlaneCommand::SetAltitude(6))
        .unwrap();
    assert_eq!(
        default_delay.find_plane('a').unwrap().status,
        PlaneStatus::Marked
    );

    // 3. Diverting a previously safe auto-ignored plane off course with a delayed command sets it
    //    to Unmarked so it stays dimmed until Beacon 0 and re-marks when the diversion executes.
    let mut divert = GameState::new_empty(map, Rng::from_seed(1)).with_auto_ignore(true);
    divert.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(12, 9),
        Direction::NORTH,
        8,
        Destination::Exit(0),
        false,
    ));
    divert
        .apply_command('a', PlaneCommand::SetAltitude(9))
        .unwrap();
    assert_eq!(divert.find_plane('a').unwrap().status, PlaneStatus::Ignored);

    // Diverting East at Beacon 0 breaks the safe course to E0 -> Unmarked until Beacon 0 triggers.
    divert
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
            },
        )
        .unwrap();
    assert_eq!(
        divert.find_plane('a').unwrap().status,
        PlaneStatus::Unmarked
    );
    divert.step(); // (12, 8)
    divert.step(); // (12, 7)
    divert.step(); // triggers turn EAST -> (13, 7), re-marks!
    assert_eq!(divert.find_plane('a').unwrap().status, PlaneStatus::Marked);
}

#[test]
fn auto_ignore_flag_respects_fuel_ground_takeoff_and_manual_override() {
    let map = load_builtin_map("default").unwrap().unwrap();

    // 1. Fuel boundary: 3 moves from (12, 3) to E0 (12, 0).
    //    fuel == 3 succeeds -> auto-ignores; fuel == 2 runs out of fuel -> stays Marked.
    for (fuel, expected_status) in [(3, PlaneStatus::Ignored), (2, PlaneStatus::Marked)] {
        let mut s = GameState::new_empty(map.clone(), Rng::from_seed(1)).with_auto_ignore(true);
        let mut p = make_plane(
            0,
            PlaneKind::Jet,
            Coord::new(12, 3),
            Direction::NORTH,
            8,
            Destination::Exit(0),
            false,
        );
        p.fuel = fuel;
        s.airborne.push(p);
        s.apply_command('a', PlaneCommand::SetAltitude(9)).unwrap();
        assert_eq!(s.find_plane('a').unwrap().status, expected_status);
    }

    // 2. Manual Mark override stays Marked across subsequent ticks and no-op commands,
    //    while immediate off-course commands re-mark an auto-ignored plane.
    let mut manual = GameState::new_empty(map, Rng::from_seed(1)).with_auto_ignore(true);
    manual.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(12, 10),
        Direction::NORTH,
        8,
        Destination::Exit(0),
        false,
    ));
    manual
        .apply_command('a', PlaneCommand::SetAltitude(9))
        .unwrap();
    assert_eq!(manual.find_plane('a').unwrap().status, PlaneStatus::Ignored);

    // Explicit Mark overrides auto-ignore and persists across ticks and no-ops.
    manual.apply_command('a', PlaneCommand::Mark).unwrap();
    assert_eq!(manual.find_plane('a').unwrap().status, PlaneStatus::Marked);
    manual.step();
    assert_eq!(manual.find_plane('a').unwrap().status, PlaneStatus::Marked);
    manual
        .apply_command('a', PlaneCommand::SetAltitude(9))
        .unwrap();
    assert_eq!(manual.find_plane('a').unwrap().status, PlaneStatus::Marked);
    manual
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::NORTH,
                at: None,
            },
        )
        .unwrap();
    assert_eq!(manual.find_plane('a').unwrap().status, PlaneStatus::Marked);

    // Re-engaging safe course via an actual change auto-ignores, then turning off course re-marks.
    manual
        .apply_command('a', PlaneCommand::SetAltitude(8))
        .unwrap();
    assert_eq!(manual.find_plane('a').unwrap().status, PlaneStatus::Marked);
    manual
        .apply_command('a', PlaneCommand::SetAltitude(9))
        .unwrap();
    assert_eq!(manual.find_plane('a').unwrap().status, PlaneStatus::Ignored);
    manual
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::EAST,
                at: None,
            },
        )
        .unwrap();
    assert_eq!(manual.find_plane('a').unwrap().status, PlaneStatus::Marked);

    // 3. Ground takeoff aligned straight into destination exit (>= 9 cells away) auto-ignores,
    //    and lowering/cancelling takeoff clearance re-marks.
    let runway_map = parse_map(
        "runway_exit",
        "update = 5; newplane = 5; width = 20; height = 20; exit: (10 0 x) (19 10 a); airport: (10 15 w);",
    )
    .unwrap();
    let mut takeoff = GameState::new_empty(runway_map, Rng::from_seed(1)).with_auto_ignore(true);
    takeoff.ground.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(10, 15),
        Direction::NORTH,
        0,
        Destination::Exit(0),
        true,
    ));
    takeoff
        .apply_command('a', PlaneCommand::SetAltitude(9))
        .unwrap();
    assert_eq!(
        takeoff.find_plane('a').unwrap().status,
        PlaneStatus::Ignored
    );
    takeoff
        .apply_command('a', PlaneCommand::SetAltitude(5))
        .unwrap();
    assert_eq!(takeoff.find_plane('a').unwrap().status, PlaneStatus::Marked);
    takeoff.apply_command('a', PlaneCommand::Climb(9)).unwrap();
    assert_eq!(
        takeoff.find_plane('a').unwrap().status,
        PlaneStatus::Ignored
    );
    takeoff
        .apply_command('a', PlaneCommand::SetAltitude(0))
        .unwrap();
    assert_eq!(takeoff.find_plane('a').unwrap().status, PlaneStatus::Marked);
    takeoff
        .apply_command('a', PlaneCommand::SetAltitude(9))
        .unwrap();
    assert_eq!(
        takeoff.find_plane('a').unwrap().status,
        PlaneStatus::Ignored
    );
    for _ in 0..15 {
        takeoff.step();
    }
    assert!(!takeoff.is_over());
    assert_eq!(takeoff.safe_planes, 1);

    // Ground takeoff too close to exit (< 9 cells) cannot reach alt 9 in time -> stays Marked.
    let short_runway_map = parse_map(
        "short_runway_exit",
        "update = 5; newplane = 5; width = 20; height = 20; exit: (10 0 x) (19 10 a); airport: (10 5 w);",
    )
    .unwrap();
    let mut short_takeoff =
        GameState::new_empty(short_runway_map, Rng::from_seed(1)).with_auto_ignore(true);
    short_takeoff.ground.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(10, 5),
        Direction::NORTH,
        0,
        Destination::Exit(0),
        true,
    ));
    short_takeoff
        .apply_command('a', PlaneCommand::SetAltitude(9))
        .unwrap();
    assert_eq!(
        short_takeoff.find_plane('a').unwrap().status,
        PlaneStatus::Marked
    );
}

#[test]
fn auto_ignore_is_off_by_default_and_disabled_when_combined_with_classic_mode() {
    let map = load_builtin_map("default").unwrap().unwrap();
    let runway_map = parse_map(
        "disabled_runway_exit",
        "update = 5; newplane = 5; width = 20; height = 20; exit: (10 0 x) (19 10 a); airport: (10 15 w);",
    )
    .unwrap();

    // Verify all three inactive configurations:
    // - default mode without -i (`auto_ignore = false`)
    // - `-i` overridden by `-c` (`with_auto_ignore(true).with_classic_mode(true)`)
    // - `-c` overridden order (`with_classic_mode(true).with_auto_ignore(true)`)
    let modes: [(&str, bool, bool); 3] = [
        ("default (no -i)", false, false),
        ("-i + -c", true, true),
        ("-c + -i", true, true),
    ];

    for (idx, (label, auto_ignore, classic)) in modes.into_iter().enumerate() {
        let build = |m: atc_rs::map::AirspaceMap| {
            let s = GameState::new_empty(m, Rng::from_seed(1));
            if idx == 2 {
                s.with_classic_mode(classic).with_auto_ignore(auto_ignore)
            } else {
                s.with_auto_ignore(auto_ignore).with_classic_mode(classic)
            }
        };

        // 1. Safe exit climb stays Marked.
        let mut exit_state = build(map.clone());
        assert!(!exit_state.auto_ignore_enabled(), "{label}");
        exit_state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            Coord::new(12, 3),
            Direction::NORTH,
            7,
            Destination::Exit(0),
            false,
        ));
        exit_state
            .apply_command('a', PlaneCommand::SetAltitude(9))
            .unwrap();
        assert_eq!(
            exit_state.find_plane('a').unwrap().status,
            PlaneStatus::Marked,
            "{label}"
        );

        // 2. Safe landing descent stays Marked.
        let mut land_state = build(map.clone());
        land_state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            Coord::new(20, 19),
            Direction::NORTH,
            4,
            Destination::Airport(0),
            false,
        ));
        land_state
            .apply_command('a', PlaneCommand::SetAltitude(0))
            .unwrap();
        assert_eq!(
            land_state.find_plane('a').unwrap().status,
            PlaneStatus::Marked,
            "{label}"
        );

        // 3. Delayed beacon turns (both safe and off-course) stay Marked.
        let mut delay_state = build(map.clone());
        delay_state.airborne.push(make_plane(
            0,
            PlaneKind::Jet,
            Coord::new(12, 10),
            Direction::NORTH,
            9,
            Destination::Exit(2),
            false,
        ));
        delay_state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::EAST,
                    at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
                },
            )
            .unwrap();
        assert_eq!(
            delay_state.find_plane('a').unwrap().status,
            PlaneStatus::Marked,
            "{label}"
        );
        delay_state
            .apply_command(
                'a',
                PlaneCommand::TurnTo {
                    dir: Direction::WEST,
                    at: Some(DelayTrigger::at(DelayLocation::Beacon(0))),
                },
            )
            .unwrap();
        assert_eq!(
            delay_state.find_plane('a').unwrap().status,
            PlaneStatus::Marked,
            "{label}"
        );

        // 4. Safe ground takeoff stays Marked.
        let mut takeoff_state = build(runway_map.clone());
        takeoff_state.ground.push(make_plane(
            0,
            PlaneKind::Jet,
            Coord::new(10, 15),
            Direction::NORTH,
            0,
            Destination::Exit(0),
            true,
        ));
        takeoff_state
            .apply_command('a', PlaneCommand::SetAltitude(9))
            .unwrap();
        assert_eq!(
            takeoff_state.find_plane('a').unwrap().status,
            PlaneStatus::Marked,
            "{label}"
        );
    }
}

#[test]
fn step_until_next_plane_matches_manual_stepping_and_respects_limits() {
    let map = load_builtin_map("default").unwrap().unwrap();

    // Matches manual stepping on a seeded game: stops on the exact spawn tick.
    let mut ff = GameState::new(map.clone(), Rng::from_seed(42));
    let mut manual = GameState::new(map.clone(), Rng::from_seed(42));
    assert_eq!(ff.planes_spawned, 1);
    assert!(ff.last_spawned.is_some());
    let (ticks, stop) = ff.step_until_next_plane(FAST_FORWARD_MAX_TICKS);
    assert!(ticks >= 1);
    assert_eq!(ff.planes_spawned, 2);
    let mut manual_ticks = 0;
    while manual.planes_spawned == 1 {
        manual.step();
        manual_ticks += 1;
    }
    assert_eq!(ticks, manual_ticks);
    assert_eq!(stop, FastForwardStop::NewPlane(manual.last_spawned));
    assert_eq!(ff.clock, manual.clock);
    assert_eq!(ff.last_spawned, manual.last_spawned);

    // Stops on the exact tick a plane newly reports low fuel, ignoring planes already low on fuel.
    let mut low_fuel = GameState::new_empty(map.clone(), Rng::from_seed(1));
    low_fuel.next_plane_tick = 10;
    low_fuel.airborne.push(Plane {
        id: 0,
        kind: PlaneKind::Jet,
        status: PlaneStatus::Marked,
        pos: Coord::new(10, 7),
        dir: Direction::EAST,
        heading_cmd: HeadingCommand::Maintain,
        delayed: None,
        delayed_altitude: None,
        altitude: 7,
        target_altitude: 7,
        fuel: LOW_FUEL_THRESHOLD, // Already low on fuel before fast-forward begins.
        origin: Destination::Exit(0),
        destination: Destination::Exit(2),
        on_ground: false,
    });
    low_fuel.airborne.push(Plane {
        id: 1,
        kind: PlaneKind::Jet,
        status: PlaneStatus::Marked,
        pos: Coord::new(10, 12),
        dir: Direction::EAST,
        heading_cmd: HeadingCommand::Maintain,
        delayed: None,
        delayed_altitude: None,
        altitude: 7,
        target_altitude: 7,
        fuel: LOW_FUEL_THRESHOLD + 2, // Hits LOW_FUEL_THRESHOLD after 2 ticks.
        origin: Destination::Exit(0),
        destination: Destination::Exit(2),
        on_ground: false,
    });
    let (low_ticks, low_stop) = low_fuel.step_until_next_plane(FAST_FORWARD_MAX_TICKS);
    assert_eq!(low_ticks, 2);
    assert_eq!(low_stop, FastForwardStop::LowFuel('b'));
    assert_eq!(low_fuel.find_plane('b').unwrap().fuel, LOW_FUEL_THRESHOLD);
    // Resuming fast-forward does not stop again for already low-fuel planes; runs until spawn.
    let (more_ticks, next_stop) = low_fuel.step_until_next_plane(FAST_FORWARD_MAX_TICKS);
    assert_eq!(more_ticks, 8);
    assert!(matches!(next_stop, FastForwardStop::NewPlane(Some(_))));

    // Stops when an unmarked plane executes a delayed command and becomes marked, while ignoring
    // already-marked planes and ignored planes whose delayed command keeps them ignored.
    let mut marked_test = GameState::new_empty(map.clone(), Rng::from_seed(1));
    marked_test.next_plane_tick = 10;
    marked_test.airborne.push(Plane {
        id: 0,
        kind: PlaneKind::Jet,
        status: PlaneStatus::Marked, // Already marked: should not stop fast-forward.
        pos: Coord::new(10, 3),
        dir: Direction::EAST,
        heading_cmd: HeadingCommand::Maintain,
        delayed: None,
        delayed_altitude: None,
        altitude: 7,
        target_altitude: 7,
        fuel: 40,
        origin: Destination::Exit(6),
        destination: Destination::Exit(2),
        on_ground: false,
    });
    marked_test.airborne.push(Plane {
        id: 1,
        kind: PlaneKind::Jet,
        status: PlaneStatus::Ignored, // Stays ignored when delayed command triggers at (12, 17) on tick 1.
        pos: Coord::new(12, 17),
        dir: Direction::EAST,
        heading_cmd: HeadingCommand::Maintain,
        delayed: Some(atc_rs::types::DelayedCommand {
            trigger: DelayTrigger::at(DelayLocation::Beacon(1)),
            action: HeadingCommand::TurnTo(Direction::NORTH),
        }),
        delayed_altitude: None,
        altitude: 5,
        target_altitude: 5,
        fuel: 40,
        origin: Destination::Exit(5),
        destination: Destination::Exit(0),
        on_ground: false,
    });
    marked_test.airborne.push(Plane {
        id: 2,
        kind: PlaneKind::Jet,
        status: PlaneStatus::Unmarked, // Reaches Beacon 0 (12, 7) on tick 1, triggers & marks on tick 2.
        pos: Coord::new(11, 7),
        dir: Direction::EAST,
        heading_cmd: HeadingCommand::Maintain,
        delayed: Some(atc_rs::types::DelayedCommand {
            trigger: DelayTrigger::at(DelayLocation::Beacon(0)),
            action: HeadingCommand::TurnTo(Direction::SOUTH),
        }),
        delayed_altitude: None,
        altitude: 7,
        target_altitude: 7,
        fuel: 40,
        origin: Destination::Exit(6),
        destination: Destination::Exit(4),
        on_ground: false,
    });
    let (mark_ticks, mark_stop) = marked_test.step_until_next_plane(FAST_FORWARD_MAX_TICKS);
    assert_eq!(mark_ticks, 2);
    assert_eq!(mark_stop, FastForwardStop::Marked('c'));
    assert_eq!(
        marked_test.find_plane('c').unwrap().status,
        PlaneStatus::Marked
    );
    assert_eq!(
        marked_test.find_plane('b').unwrap().status,
        PlaneStatus::Ignored
    );
    // Resuming fast-forward does not re-stop on already-marked planes; runs to spawn on tick 10.
    let (after_mark_ticks, after_mark_stop) =
        marked_test.step_until_next_plane(FAST_FORWARD_MAX_TICKS);
    assert_eq!(after_mark_ticks, 8);
    assert!(matches!(
        after_mark_stop,
        FastForwardStop::NewPlane(Some(_))
    ));

    // Never spawns on an empty deterministic state: the cap bounds the loop.
    let mut empty = GameState::new_empty(map.clone(), Rng::from_seed(1));
    assert_eq!(
        empty.step_until_next_plane(25),
        (25, FastForwardStop::Limit)
    );
    assert_eq!(empty.clock, 25);
    assert_eq!(empty.planes_spawned, 0);

    // Stops as soon as the game ends.
    let mut doomed = GameState::new_empty(map, Rng::from_seed(1));
    for (id, x, dir) in [(0u8, 10, Direction::EAST), (1u8, 13, Direction::WEST)] {
        doomed.airborne.push(Plane {
            id,
            kind: PlaneKind::Jet,
            status: PlaneStatus::Marked,
            pos: Coord::new(x, 7),
            dir,
            heading_cmd: HeadingCommand::Maintain,
            delayed: None,
            delayed_altitude: None,
            altitude: 7,
            target_altitude: 7,
            fuel: 40,
            origin: Destination::Exit(0),
            destination: Destination::Exit(1),
            on_ground: false,
        });
    }
    assert_eq!(
        doomed.step_until_next_plane(FAST_FORWARD_MAX_TICKS),
        (1, FastForwardStop::GameOver)
    );
    assert!(matches!(
        doomed.game_over,
        Some(GameOverReason::Collision { .. })
    ));
    // Further calls are no-ops once the game is over.
    assert_eq!(
        doomed.step_until_next_plane(FAST_FORWARD_MAX_TICKS),
        (0, FastForwardStop::GameOver)
    );
}

#[test]
fn delayed_before_and_after_commands_execute_validate_and_integrate_with_modes() {
    // Custom 14x12 map:
    // - Exit 0 at (0, 5) E, Exit 1 at (13, 5) W, Exit 2 at (5, 0) S, Exit 3 at (7, 11) N
    // - Beacon 0 at (6, 5), Beacon 1 at (1, 5) (1 cell east of Exit 0), Beacon 2 at (12, 5) (1 cell west of Exit 1)
    // - Airport 0 at (6, 8) facing NORTH
    let map_src = "\
update = 5;
newplane = 10;
width = 14;
height = 12;
exit: (0 5 d) (13 5 a) (5 0 x) (7 11 w);
beacon: (6 5) (1 5) (12 5);
airport: (6 8 w);
";
    let map = parse_map("offset_test", map_src).unwrap();

    let make_jet = |id: u8, pos: Coord, dir: Direction, alt: i32, dest: Destination| Plane {
        id,
        kind: PlaneKind::Jet,
        status: PlaneStatus::Marked,
        pos,
        dir,
        heading_cmd: HeadingCommand::Maintain,
        delayed: None,
        delayed_altitude: None,
        altitude: alt,
        target_altitude: alt,
        fuel: 40,
        origin: Destination::Exit(0),
        destination: dest,
        on_ground: false,
    };

    let parse_with_offset = |input: &str, offset: i32| -> (char, PlaneCommand) {
        let mut ci = CommandInput::new();
        for ch in input.chars() {
            assert!(ci.push_char(ch), "unexpected char '{}' in '{}'", ch, input);
        }
        if offset != 0 {
            assert!(ci.adjust_delay_offset(offset));
        }
        match ci.submit() {
            SubmitOutcome::Command { plane, command } => (plane, command),
            other => panic!("expected command for '{}', got {:?}", input, other),
        }
    };

    // 1. Delayed turn 1 space BEFORE beacon #0 (6, 5) -> triggers at (5, 5), heading NORTH into Exit 2 (5, 0).
    let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1));
    state.airborne.push(make_jet(
        0,
        Coord::new(3, 5),
        Direction::EAST,
        9,
        Destination::Exit(2),
    ));
    let (pl, cmd) = parse_with_offset("atw@b0", -1);
    state.apply_command(pl, cmd).unwrap();
    assert_eq!(
        state.find_plane('a').unwrap().info_command_string(),
        "0 @ b0-1"
    );

    state.step(); // (3,5) -> (4,5)
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(4, 5));
    assert!(state.find_plane('a').unwrap().delayed.is_some());
    state.step(); // (4,5) -> (5,5)
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(5, 5));
    assert!(state.find_plane('a').unwrap().delayed.is_some());
    state.step(); // triggers at (5,5), turns NORTH, moves to (5,4)
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(5, 4));
    assert_eq!(state.find_plane('a').unwrap().dir, Direction::NORTH);
    assert!(state.find_plane('a').unwrap().delayed.is_none());
    for _ in 0..4 {
        state.step();
    }
    assert!(!state.is_over());
    assert_eq!(state.safe_planes, 1);

    // 1b. Multi-step BEFORE (2 before beacon #0 (6, 5) -> triggers at (4, 5)) and
    //     multi-step AFTER (3 after beacon #0 (6, 5) -> triggers at (9, 5)).
    let mut multi = GameState::new_empty(map.clone(), Rng::from_seed(11));
    multi.airborne.push(make_jet(
        0,
        Coord::new(2, 5),
        Direction::EAST,
        5,
        Destination::Exit(2),
    ));
    let (pl, cmd) = parse_with_offset("atw@b0", -2);
    multi.apply_command(pl, cmd).unwrap();
    assert_eq!(
        multi.find_plane('a').unwrap().info_command_string(),
        "0 @ b0-2"
    );
    multi.step(); // (2,5) -> (3,5)
    multi.step(); // (3,5) -> (4,5)
    assert!(multi.find_plane('a').unwrap().delayed.is_some());
    multi.step(); // triggers at (4,5), turns NORTH -> (4,4)
    assert_eq!(multi.find_plane('a').unwrap().pos, Coord::new(4, 4));
    assert_eq!(multi.find_plane('a').unwrap().dir, Direction::NORTH);
    assert!(multi.find_plane('a').unwrap().delayed.is_none());

    multi.airborne[0].pos = Coord::new(5, 5);
    multi.airborne[0].dir = Direction::EAST;
    let (pl, cmd) = parse_with_offset("atx@b0", 3);
    multi.apply_command(pl, cmd).unwrap();
    assert_eq!(
        multi.find_plane('a').unwrap().info_command_string(),
        "180 @ b0+3"
    );
    for expected in [
        Coord::new(6, 5),
        Coord::new(7, 5),
        Coord::new(8, 5),
        Coord::new(9, 5),
    ] {
        multi.step();
        assert_eq!(multi.find_plane('a').unwrap().pos, expected);
        assert!(multi.find_plane('a').unwrap().delayed.is_some());
    }
    multi.step(); // triggers at (9,5), turns SOUTH -> (9,6)
    assert_eq!(multi.find_plane('a').unwrap().pos, Coord::new(9, 6));
    assert_eq!(multi.find_plane('a').unwrap().dir, Direction::SOUTH);
    assert!(multi.find_plane('a').unwrap().delayed.is_none());

    // 2. Delayed turn 1 space AFTER beacon #0 (6, 5) -> triggers at (7, 5), heading SOUTH into Exit 3 (7, 11).
    let mut state = GameState::new_empty(map.clone(), Rng::from_seed(2));
    state.airborne.push(make_jet(
        0,
        Coord::new(4, 5),
        Direction::EAST,
        9,
        Destination::Exit(3),
    ));
    let (pl, cmd) = parse_with_offset("atx@b0", 1);
    state.apply_command(pl, cmd).unwrap();
    assert_eq!(
        state.find_plane('a').unwrap().info_command_string(),
        "180 @ b0+1"
    );

    for expected in [Coord::new(5, 5), Coord::new(6, 5), Coord::new(7, 5)] {
        state.step();
        assert_eq!(state.find_plane('a').unwrap().pos, expected);
        assert!(state.find_plane('a').unwrap().delayed.is_some());
    }
    state.step(); // triggers at (7,5), turns SOUTH, moves to (7,6)
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(7, 6));
    assert_eq!(state.find_plane('a').unwrap().dir, Direction::SOUTH);
    assert!(state.find_plane('a').unwrap().delayed.is_none());

    // 3. Diagonal flight path: plane flying NE toward beacon #0 (6, 5) from (3, 8).
    // 1 before = (5, 6); 2 before = (4, 7).
    let mut diag = GameState::new_empty(map.clone(), Rng::from_seed(3));
    diag.airborne.push(make_jet(
        0,
        Coord::new(3, 8),
        Direction::NORTH_EAST,
        6,
        Destination::Exit(1),
    ));
    let (pl, cmd) = parse_with_offset("atd@b0", -1);
    diag.apply_command(pl, cmd).unwrap();
    diag.step(); // (4, 7)
    diag.step(); // (5, 6)
    assert!(diag.find_plane('a').unwrap().delayed.is_some());
    diag.step(); // triggers at (5, 6), turns EAST -> (6, 6)
    assert_eq!(diag.find_plane('a').unwrap().pos, Coord::new(6, 6));
    assert_eq!(diag.find_plane('a').unwrap().dir, Direction::EAST);

    // 4. Delayed turn 1 before / 1 after airport #0 (6, 8).
    let mut apt = GameState::new_empty(map.clone(), Rng::from_seed(4));
    apt.airborne.push(make_jet(
        0,
        Coord::new(3, 8),
        Direction::EAST,
        5,
        Destination::Exit(2),
    ));
    let (pl, cmd) = parse_with_offset("atw@a0", -1);
    apt.apply_command(pl, cmd).unwrap();
    assert_eq!(
        apt.find_plane('a').unwrap().info_command_string(),
        "0 @ a0-1"
    );
    apt.step(); // (4, 8)
    apt.step(); // (5, 8)
    apt.step(); // triggers at (5, 8), turns NORTH -> (5, 7)
    assert_eq!(apt.find_plane('a').unwrap().pos, Coord::new(5, 7));
    assert_eq!(apt.find_plane('a').unwrap().dir, Direction::NORTH);

    // 5. Proximity edge cases:
    // 5a. "Before" when already |offset| cells before beacon #0 (at (5, 5)): accepted, triggers on next move.
    let mut prox = GameState::new_empty(map.clone(), Rng::from_seed(5));
    prox.airborne.push(make_jet(
        0,
        Coord::new(5, 5),
        Direction::EAST,
        5,
        Destination::Exit(2),
    ));
    let (pl, cmd) = parse_with_offset("atw@b0", -1);
    prox.apply_command(pl, cmd).unwrap();
    prox.step();
    assert_eq!(prox.find_plane('a').unwrap().pos, Coord::new(5, 4));
    assert_eq!(prox.find_plane('a').unwrap().dir, Direction::NORTH);

    // 5a2. Multi-step "Before" whose trigger cell lies behind the plane (plane at (4, 5), 3 before b0 = (3, 5)): rejected.
    prox.airborne[0].pos = Coord::new(4, 5);
    prox.airborne[0].dir = Direction::EAST;
    let err = prox
        .apply_command('a', parse_with_offset("atw@b0", -3).1)
        .unwrap_err();
    assert_eq!(err.message, "Trigger cell before beacon is behind plane");

    // 5b. "Before" when already ON beacon #0 (at (6, 5)): rejected (beacon not strictly ahead).
    prox.airborne[0].pos = Coord::new(6, 5);
    prox.airborne[0].dir = Direction::EAST;
    let err = prox
        .apply_command('a', parse_with_offset("atw@b0", -1).1)
        .unwrap_err();
    assert_eq!(err.message, "Beacon is not in flight path");

    // 5c. "After" when currently ON beacon #0 (at (6, 5)): accepted, triggers at (7, 5).
    prox.apply_command('a', parse_with_offset("atx@b0", 1).1)
        .unwrap();
    prox.step(); // (6,5) -> (7,5)
    assert_eq!(prox.find_plane('a').unwrap().pos, Coord::new(7, 5));
    assert!(prox.find_plane('a').unwrap().delayed.is_some());
    prox.step(); // triggers at (7,5) -> (7,6)
    assert_eq!(prox.find_plane('a').unwrap().pos, Coord::new(7, 6));
    assert_eq!(prox.find_plane('a').unwrap().dir, Direction::SOUTH);

    // 5d. "After" when 1 or more cells past beacon #2 (12, 5) is on/beyond border (13, 5): rejected.
    prox.airborne[0].pos = Coord::new(10, 5);
    prox.airborne[0].dir = Direction::EAST;
    let err = prox
        .apply_command('a', parse_with_offset("atw@b2", 1).1)
        .unwrap_err();
    assert_eq!(
        err.message,
        "Trigger cell after beacon is outside the arena"
    );
    let err = prox
        .apply_command('a', parse_with_offset("atw@b2", 3).1)
        .unwrap_err();
    assert_eq!(
        err.message,
        "Trigger cell after beacon is outside the arena"
    );

    // 5e. "Before" when plane just spawned on border exit (0, 5) and beacon #1 is at (1, 5):
    // trigger cell is (0, 5) on the border -> rejected.
    prox.airborne[0].pos = Coord::new(0, 5);
    prox.airborne[0].dir = Direction::EAST;
    let err = prox
        .apply_command('a', parse_with_offset("atw@b1", -1).1)
        .unwrap_err();
    assert_eq!(
        err.message,
        "Trigger cell before beacon is outside the arena"
    );

    // 6. TurnTowards computes direction from the shifted trigger cell.
    // From (5, 5) (1 before beacon #0 at (6, 5)), Exit #2 at (5, 0) is due NORTH (0°).
    // From (6, 5) itself, Exit #2 would be slightly NW instead.
    let mut tt_state = GameState::new_empty(map.clone(), Rng::from_seed(6));
    tt_state.airborne.push(make_jet(
        0,
        Coord::new(2, 5),
        Direction::EAST,
        9,
        Destination::Exit(2),
    ));
    let (pl, cmd) = parse_with_offset("atte2@b0", -1);
    tt_state.apply_command(pl, cmd).unwrap();
    assert_eq!(
        tt_state.find_plane('a').unwrap().delayed.unwrap().action,
        HeadingCommand::TurnTo(Direction::NORTH)
    );

    // 7. Delayed beacon circle with before/after triggers at shifted cell and formats info line.
    let mut circ = GameState::new_empty(map.clone(), Rng::from_seed(7));
    circ.airborne.push(make_jet(
        0,
        Coord::new(3, 5),
        Direction::EAST,
        5,
        Destination::Exit(1),
    ));
    let (pl, cmd) = parse_with_offset("acl@b0", -1);
    circ.apply_command(pl, cmd).unwrap();
    assert_eq!(
        circ.find_plane('a').unwrap().info_command_string(),
        "Circle L @ b0-1"
    );
    circ.step(); // (4, 5)
    circ.step(); // (5, 5)
    circ.step(); // triggers left circle at (5, 5), turns NORTH -> (5, 4)
    assert_eq!(circ.find_plane('a').unwrap().pos, Coord::new(5, 4));
    assert_eq!(circ.find_plane('a').unwrap().dir, Direction::NORTH);
    assert_eq!(
        circ.find_plane('a').unwrap().heading_cmd,
        HeadingCommand::Circle(CircleDir::Left)
    );

    // 8. Restrictions: classic mode and delayed airport circles reject before/after offsets.
    let mut classic = GameState::new_empty(map.clone(), Rng::from_seed(8)).with_classic_mode(true);
    classic.airborne.push(make_jet(
        0,
        Coord::new(3, 5),
        Direction::EAST,
        5,
        Destination::Exit(2),
    ));
    let err = classic
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::NORTH,
                at: Some(DelayTrigger::before(DelayLocation::Beacon(0))),
            },
        )
        .unwrap_err();
    assert_eq!(
        err.message,
        "Before/after delayed commands are disabled in classic mode"
    );

    let mut apt_circ = GameState::new_empty(map.clone(), Rng::from_seed(9));
    apt_circ.airborne.push(make_jet(
        0,
        Coord::new(3, 8),
        Direction::EAST,
        5,
        Destination::Airport(0),
    ));
    for offset in [
        DelayOffset::BEFORE,
        DelayOffset::AFTER,
        DelayOffset::before(2),
        DelayOffset::after(3),
    ] {
        let err = apt_circ
            .apply_command(
                'a',
                PlaneCommand::Circle {
                    dir: CircleDir::Right,
                    at: Some(DelayTrigger::new(DelayLocation::Airport(0), offset)),
                },
            )
            .unwrap_err();
        assert_eq!(
            err.message,
            "Before/after offset is not supported for delayed airport circles"
        );
    }

    // 9. Auto-ignore (-i) and fast-forward (>) integrate with before/after delayed commands.
    let mut auto = GameState::new_empty(map, Rng::from_seed(10)).with_auto_ignore(true);
    // Safe course via 1-before turn into Exit 2 (5, 0) at alt 9 -> auto-ignored.
    auto.airborne.push(make_jet(
        0,
        Coord::new(3, 5),
        Direction::EAST,
        9,
        Destination::Exit(2),
    ));
    auto.apply_command('a', parse_with_offset("atw@b0", -1).1)
        .unwrap();
    assert_eq!(auto.find_plane('a').unwrap().status, PlaneStatus::Ignored);

    // Off-course 1-before turn (alt 5 != 9) -> auto-unmarked, and > fast-forward stops when triggered at (5, 5).
    auto.airborne.clear();
    auto.airborne.push(make_jet(
        0,
        Coord::new(3, 5),
        Direction::EAST,
        5,
        Destination::Exit(2),
    ));
    auto.apply_command('a', parse_with_offset("atw@b0", -1).1)
        .unwrap();
    assert_eq!(auto.find_plane('a').unwrap().status, PlaneStatus::Unmarked);
    // Tick 1: (3,5)->(4,5), Tick 2: (4,5)->(5,5), Tick 3: triggers at (5,5) and re-marks!
    let (ticks, stop) = auto.step_until_next_plane(FAST_FORWARD_MAX_TICKS);
    assert_eq!(ticks, 3);
    assert_eq!(stop, FastForwardStop::Marked('a'));
    assert_eq!(auto.find_plane('a').unwrap().pos, Coord::new(5, 4));
    assert_eq!(auto.find_plane('a').unwrap().status, PlaneStatus::Marked);
}

#[test]
fn tick_delayed_heading_altitude_and_takeoff_execute_validate_and_integrate() {
    use atc_rs::types::AltitudeAction;

    // Custom 16x12 map:
    // - Exit 0 at (0, 5) E, Exit 1 at (15, 5) W, Exit 2 at (6, 0) S, Exit 3 at (6, 11) N
    // - Beacon 0 at (6, 5)
    // - Airport 0 at (10, 5) facing EAST (approach from west along y=5)
    let map_src = "\
update = 5;
newplane = 10;
width = 16;
height = 12;
exit: (0 5 d) (15 5 a) (6 0 x) (6 11 w);
beacon: (6 5);
airport: (10 5 d);
";
    let map = parse_map("tick_delay_test", map_src).unwrap();

    // 1. Jet tick-delayed turn (`n = 1` and `n = 3`) matches waiting `n` ticks and typing immediately.
    let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1));
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(3, 5),
        Direction::EAST,
        9,
        Destination::Exit(2),
        false,
    ));
    let (pl, cmd) = CommandInput::parse_str("atw@3").unwrap();
    state.apply_command(pl, cmd).unwrap();
    assert_eq!(
        state.find_plane('a').unwrap().info_command_string(),
        "0 @ 3t"
    );

    // Tick 1: flies East to (4,5); countdown 3 -> 2.
    state.step();
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(4, 5));
    assert_eq!(state.find_plane('a').unwrap().dir, Direction::EAST);
    assert_eq!(
        state.find_plane('a').unwrap().info_command_string(),
        "0 @ 2t"
    );

    // Tick 2: flies East to (5,5); countdown 2 -> 1.
    state.step();
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(5, 5));
    assert_eq!(
        state.find_plane('a').unwrap().info_command_string(),
        "0 @ 1t"
    );

    // Tick 3: flies East to (6,5); countdown 1 -> 0 -> activates TurnTo(NORTH) for tick 4.
    state.step();
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(6, 5));
    assert_eq!(state.find_plane('a').unwrap().dir, Direction::EAST);
    assert_eq!(state.find_plane('a').unwrap().delayed, None);
    assert_eq!(
        state.find_plane('a').unwrap().heading_cmd,
        HeadingCommand::TurnTo(Direction::NORTH)
    );
    assert_eq!(state.find_plane('a').unwrap().info_command_string(), "0");

    // Tick 4: turns NORTH and steps to (6,4), then safely exits through Exit 2 (6,0).
    state.step();
    assert_eq!(state.find_plane('a').unwrap().pos, Coord::new(6, 4));
    assert_eq!(state.find_plane('a').unwrap().dir, Direction::NORTH);
    for _ in 0..4 {
        state.step();
    }
    assert_eq!(state.safe_planes, 1);
    assert!(!state.is_over());

    // 2. Prop plane clock-tick parity: even start clock vs odd start clock.
    // Even clock (0) + `n = 1`: tick 1 is odd (prop idle, countdown hits 0); tick 2 is even (prop turns!).
    let mut prop_even = GameState::new_empty(map.clone(), Rng::from_seed(2));
    prop_even.airborne.push(make_plane(
        0,
        PlaneKind::Prop,
        Coord::new(6, 5),
        Direction::EAST,
        9,
        Destination::Exit(2),
        false,
    ));
    prop_even
        .apply_command('a', CommandInput::parse_str("atw@1").unwrap().1)
        .unwrap();
    prop_even.step(); // clock = 1 (odd): idle, delay fires at end of tick 1.
    assert_eq!(prop_even.find_plane('a').unwrap().pos, Coord::new(6, 5));
    assert_eq!(
        prop_even.find_plane('a').unwrap().heading_cmd,
        HeadingCommand::TurnTo(Direction::NORTH)
    );
    prop_even.step(); // clock = 2 (even): turns NORTH to (6, 4).
    assert_eq!(prop_even.find_plane('a').unwrap().pos, Coord::new(6, 4));
    assert_eq!(prop_even.find_plane('a').unwrap().dir, Direction::NORTH);

    // Odd clock (1) + `n = 1`: tick 2 is even (prop moves straight East first, delay fires at end of tick 2);
    // tick 3 is odd (idle); tick 4 is even (prop turns NORTH from (6,5) to (6,4)).
    let mut prop_odd = GameState::new_empty(map.clone(), Rng::from_seed(2));
    prop_odd.clock = 1;
    prop_odd.airborne.push(make_plane(
        0,
        PlaneKind::Prop,
        Coord::new(5, 5),
        Direction::EAST,
        9,
        Destination::Exit(2),
        false,
    ));
    prop_odd
        .apply_command('a', CommandInput::parse_str("atw@1").unwrap().1)
        .unwrap();
    prop_odd.step(); // clock = 2 (even): moves East to (6,5), delay fires.
    assert_eq!(prop_odd.find_plane('a').unwrap().pos, Coord::new(6, 5));
    assert_eq!(prop_odd.find_plane('a').unwrap().dir, Direction::EAST);
    assert_eq!(prop_odd.find_plane('a').unwrap().delayed, None);
    prop_odd.step(); // clock = 3 (odd): idle.
    assert_eq!(prop_odd.find_plane('a').unwrap().pos, Coord::new(6, 5));
    prop_odd.step(); // clock = 4 (even): turns NORTH to (6,4).
    assert_eq!(prop_odd.find_plane('a').unwrap().pos, Coord::new(6, 4));
    assert_eq!(prop_odd.find_plane('a').unwrap().dir, Direction::NORTH);

    // 3. Circling plane keeps circling during the tick countdown, then exits on new heading;
    //    TurnRelative and TurnTowards resolve against projected heading/position after `n` ticks.
    let mut circ = GameState::new_empty(map.clone(), Rng::from_seed(3));
    let mut p = make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(6, 5),
        Direction::EAST,
        7,
        Destination::Exit(1),
        false,
    );
    p.heading_cmd = HeadingCommand::Circle(CircleDir::Right);
    circ.airborne.push(p);
    // After 2 ticks of CW circle from (6,5) facing E:
    // tick 1: turns S -> (6,6); tick 2: turns W -> (5,6). Heading after 2 ticks is WEST!
    // TurnRelative right 90° (`tR@2`) from WEST -> NORTH!
    circ.apply_command('a', CommandInput::parse_str("atR@2").unwrap().1)
        .unwrap();
    assert_eq!(
        circ.find_plane('a').unwrap().heading_cmd,
        HeadingCommand::Circle(CircleDir::Right)
    );
    assert_eq!(
        circ.find_plane('a').unwrap().delayed.unwrap().action,
        HeadingCommand::TurnTo(Direction::NORTH)
    );
    circ.step(); // (6,6) facing S
    assert_eq!(circ.find_plane('a').unwrap().pos, Coord::new(6, 6));
    assert_eq!(circ.find_plane('a').unwrap().dir, Direction::SOUTH);
    circ.step(); // (5,6) facing W; delay fires -> TurnTo(NORTH)
    assert_eq!(circ.find_plane('a').unwrap().pos, Coord::new(5, 6));
    assert_eq!(circ.find_plane('a').unwrap().dir, Direction::WEST);
    assert_eq!(
        circ.find_plane('a').unwrap().heading_cmd,
        HeadingCommand::TurnTo(Direction::NORTH)
    );
    circ.step(); // Turns NORTH to (5,5)
    assert_eq!(circ.find_plane('a').unwrap().pos, Coord::new(5, 5));
    assert_eq!(circ.find_plane('a').unwrap().dir, Direction::NORTH);

    // TurnTowards resolved at projected position after `n` ticks:
    // Plane at (3,5) heading E; after 3 ticks it is at (6,5); turning towards Exit 2 (6,0) resolves to NORTH.
    let mut tt = GameState::new_empty(map.clone(), Rng::from_seed(4));
    tt.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(3, 5),
        Direction::EAST,
        9,
        Destination::Exit(2),
        false,
    ));
    tt.apply_command('a', CommandInput::parse_str("atte2@3").unwrap().1)
        .unwrap();
    assert_eq!(
        tt.find_plane('a').unwrap().delayed.unwrap().action,
        HeadingCommand::TurnTo(Direction::NORTH)
    );
    // TurnTowards where projected position equals target (beacon 0 at (6,5) after 3 ticks) errors cleanly.
    let err = tt
        .apply_command('a', CommandInput::parse_str("attb0@3").unwrap().1)
        .unwrap_err();
    assert_eq!(err.message, "Plane is already at the target location");

    // 4. Coexistence of delayed heading + delayed altitude, info_command_string, and independent clearing.
    let mut coex = GameState::new_empty(map.clone(), Rng::from_seed(5));
    coex.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(4, 5),
        Direction::EAST,
        3,
        Destination::Airport(0),
        false,
    ));
    // Delay descent to 0 by 3 ticks: (4,5)->(5,5)->(6,5)->(7,5) at alt 3, then descends 2@(8,5), 1@(9,5), 0@(10,5) Airport 0!
    coex.apply_command('a', CommandInput::parse_str("aa0@3").unwrap().1)
        .unwrap();
    coex.apply_command('a', CommandInput::parse_str("atd@b0").unwrap().1)
        .unwrap();
    assert_eq!(
        coex.find_plane('a').unwrap().info_command_string(),
        "90 @ b0, a0 @ 3t"
    );
    // Immediate heading clears delayed heading ONLY (keeps delayed altitude).
    coex.apply_command('a', CommandInput::parse_str("atd").unwrap().1)
        .unwrap();
    assert!(coex.find_plane('a').unwrap().delayed.is_none());
    assert!(coex.find_plane('a').unwrap().delayed_altitude.is_some());
    assert_eq!(
        coex.find_plane('a').unwrap().info_command_string(),
        "90, a0 @ 3t"
    );
    // Step 6 ticks -> safe landing at Airport 0 (10, 5)!
    for _ in 0..6 {
        coex.step();
    }
    assert_eq!(coex.safe_planes, 1);
    assert!(!coex.is_over());

    // Immediate altitude clears delayed altitude ONLY (keeps delayed heading).
    let mut coex2 = GameState::new_empty(map.clone(), Rng::from_seed(5));
    coex2.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(3, 5),
        Direction::EAST,
        5,
        Destination::Exit(2),
        false,
    ));
    coex2
        .apply_command('a', CommandInput::parse_str("atw@3").unwrap().1)
        .unwrap();
    coex2
        .apply_command('a', CommandInput::parse_str("aac2@2").unwrap().1)
        .unwrap();
    assert_eq!(
        coex2.find_plane('a').unwrap().info_command_string(),
        "0 @ 3t, a+2 @ 2t"
    );
    coex2
        .apply_command('a', PlaneCommand::SetAltitude(9))
        .unwrap();
    assert!(coex2.find_plane('a').unwrap().delayed_altitude.is_none());
    assert!(coex2.find_plane('a').unwrap().delayed.is_some());
    assert_eq!(
        coex2.find_plane('a').unwrap().info_command_string(),
        "0 @ 3t"
    );

    // Relative delayed Climb / Descend bounds validation against projected altitude.
    let mut bounds = GameState::new_empty(map.clone(), Rng::from_seed(6));
    bounds.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(3, 5),
        Direction::EAST,
        7,
        Destination::Exit(1),
        false,
    ));
    assert!(bounds
        .apply_command('a', CommandInput::parse_str("aac3@2").unwrap().1)
        .is_err());
    assert!(bounds
        .apply_command('a', CommandInput::parse_str("aad8@2").unwrap().1)
        .is_err());
    // If currently climbing to 9 (reaches 9 in 2 ticks), climbing +1 at 2 ticks is rejected, descending -2 is allowed!
    bounds
        .apply_command('a', PlaneCommand::SetAltitude(9))
        .unwrap();
    assert!(bounds
        .apply_command('a', CommandInput::parse_str("aac1@2").unwrap().1)
        .is_err());
    bounds
        .apply_command('a', CommandInput::parse_str("aad2@2").unwrap().1)
        .unwrap();
    bounds.step(); // alt 8
    bounds.step(); // alt 9; delayed Descend(2) fires -> target_altitude = 7
    assert_eq!(bounds.find_plane('a').unwrap().altitude, 9);
    assert_eq!(bounds.find_plane('a').unwrap().target_altitude, 7);
    bounds.step(); // alt 8
    assert_eq!(bounds.find_plane('a').unwrap().altitude, 8);

    // 5. Ground plane delayed takeoff (Jet & Prop), cancellation, and rejections.
    let mut ground = GameState::new_empty(map.clone(), Rng::from_seed(7));
    let mut g_jet = make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(10, 5),
        Direction::EAST,
        0,
        Destination::Exit(1),
        true,
    );
    g_jet.origin = Destination::Airport(0);
    ground.ground.push(g_jet);

    // Reject ground beacon-delayed altitude, descend, turn, and 0-tick delay.
    assert_eq!(
        ground
            .apply_command('a', CommandInput::parse_str("aa7@b0").unwrap().1)
            .unwrap_err()
            .message,
        "Delayed beacon/airport commands are not supported on the ground"
    );
    assert!(ground
        .apply_command('a', CommandInput::parse_str("aad1@2").unwrap().1)
        .is_err());
    assert!(ground
        .apply_command('a', CommandInput::parse_str("atd@2").unwrap().1)
        .is_err());
    assert!(ground
        .apply_command(
            'a',
            PlaneCommand::DelayedAltitude {
                action: AltitudeAction::Set(7),
                trigger: DelayTrigger::AfterTicks(0),
            },
        )
        .is_err());

    // Queue delayed takeoff `aa7@2`: stays on ground ticks 1 and 2, activates target_altitude=7 at end of tick 2, launches tick 3!
    ground
        .apply_command('a', CommandInput::parse_str("aa7@2").unwrap().1)
        .unwrap();
    assert_eq!(ground.ground[0].target_altitude, 0);
    assert!(ground.ground[0].delayed_altitude.is_some());
    ground.step(); // clock 1: still on ground, 1t left
    assert_eq!(ground.ground.len(), 1);
    assert_eq!(ground.airborne.len(), 0);
    assert_eq!(
        ground.ground[0].delayed_altitude.unwrap().trigger,
        DelayTrigger::AfterTicks(1)
    );
    ground.step(); // clock 2: still on ground during step 1, then activates target_altitude=7 at end of tick 2!
    assert_eq!(ground.ground.len(), 1);
    assert_eq!(ground.ground[0].target_altitude, 7);
    assert!(ground.ground[0].delayed_altitude.is_none());
    ground.step(); // clock 3: launches and climbs to alt 1 at (11,5)!
    assert_eq!(ground.ground.len(), 0);
    assert_eq!(ground.airborne.len(), 1);
    assert_eq!(ground.airborne[0].altitude, 1);
    assert_eq!(ground.airborne[0].pos, Coord::new(11, 5));

    // Cancelling delayed takeoff with `a0`.
    let mut g_cancel = GameState::new_empty(map.clone(), Rng::from_seed(7));
    let mut g2 = make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(10, 5),
        Direction::EAST,
        0,
        Destination::Exit(1),
        true,
    );
    g2.origin = Destination::Airport(0);
    g_cancel.ground.push(g2);
    g_cancel
        .apply_command('a', CommandInput::parse_str("aac5@3").unwrap().1)
        .unwrap();
    g_cancel
        .apply_command('a', PlaneCommand::SetAltitude(0))
        .unwrap();
    assert!(g_cancel.ground[0].delayed_altitude.is_none());
    assert_eq!(g_cancel.ground[0].target_altitude, 0);

    // 6. Classic mode rejects all tick-delayed and delayed-altitude commands.
    let mut classic = GameState::new_empty(map.clone(), Rng::from_seed(8)).with_classic_mode(true);
    classic.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(3, 5),
        Direction::EAST,
        7,
        Destination::Exit(1),
        false,
    ));
    assert!(classic
        .apply_command(
            'a',
            PlaneCommand::TurnTo {
                dir: Direction::NORTH,
                at: Some(DelayTrigger::after_ticks(2)),
            },
        )
        .is_err());
    assert!(classic
        .apply_command(
            'a',
            PlaneCommand::DelayedAltitude {
                action: AltitudeAction::Set(9),
                trigger: DelayTrigger::after_ticks(2),
            },
        )
        .is_err());

    // 7. Auto-ignore (`-i`) and fast-forward (`>`) with tick-delayed heading & altitude commands.
    let mut auto = GameState::new_empty(map.clone(), Rng::from_seed(9)).with_auto_ignore(true);
    // Safe tick-delayed descent to Airport 0 -> auto-ignored!
    auto.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(4, 5),
        Direction::EAST,
        3,
        Destination::Airport(0),
        false,
    ));
    auto.apply_command('a', CommandInput::parse_str("aa0@3").unwrap().1)
        .unwrap();
    assert_eq!(auto.find_plane('a').unwrap().status, PlaneStatus::Ignored);

    // Off-course tick-delayed turn -> auto-unmarked, and `>` stops on tick 3 when it activates & re-marks!
    auto.airborne.clear();
    auto.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(3, 5),
        Direction::EAST,
        5, // Too low for Exit 2
        Destination::Exit(2),
        false,
    ));
    auto.apply_command('a', CommandInput::parse_str("atw@3").unwrap().1)
        .unwrap();
    assert_eq!(auto.find_plane('a').unwrap().status, PlaneStatus::Unmarked);
    let (ff_ticks, ff_stop) = auto.step_until_next_plane(FAST_FORWARD_MAX_TICKS);
    assert_eq!(ff_ticks, 3);
    assert_eq!(ff_stop, FastForwardStop::Marked('a'));
    assert_eq!(auto.find_plane('a').unwrap().status, PlaneStatus::Marked);
    assert_eq!(
        auto.find_plane('a').unwrap().heading_cmd,
        HeadingCommand::TurnTo(Direction::NORTH)
    );

    // Off-course tick-delayed altitude -> auto-unmarked, and `>` stops when it activates & re-marks!
    auto.airborne.clear();
    auto.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(3, 5),
        Direction::EAST,
        7,
        Destination::Exit(2),
        false,
    ));
    auto.apply_command('a', CommandInput::parse_str("aa5@2").unwrap().1)
        .unwrap();
    assert_eq!(auto.find_plane('a').unwrap().status, PlaneStatus::Unmarked);
    let (alt_ticks, alt_stop) = auto.step_until_next_plane(FAST_FORWARD_MAX_TICKS);
    assert_eq!(alt_ticks, 2);
    assert_eq!(alt_stop, FastForwardStop::Marked('a'));
    assert_eq!(auto.find_plane('a').unwrap().target_altitude, 5);
}

#[test]
fn location_delayed_altitude_commands_align_landings_chain_and_validate() {
    // Map:
    // - Exit 0 (0,5) E, Exit 1 (15,5) W, Exit 2 (6,0) S, Exit 3 (6,11) N
    // - Beacon 0 (7,5) — 3 cells west of Airport 0 (10,5) facing EAST
    // - Beacon 1 (6,5) — turn point for chaining
    // - Beacon 2 (6,8) — 3 cells south of Beacon 1, on southbound leg toward Airport 1? No, let's place Airport 1 at (6,10) facing SOUTH!
    // - Beacon 3 (1,5) — 1 cell east of Exit 0 (for out-of-arena `after` offset test)
    let map_src = "\
update = 5;
newplane = 10;
width = 16;
height = 12;
exit: (0 5 d) (15 5 a) (6 0 x) (6 11 w);
beacon: (7 5) (6 5) (6 8) (1 5);
airport: (10 5 d) (6 10 x);
";
    let map = parse_map("loc_alt_test", map_src).unwrap();

    // 1. `aa0@b0`: plane at (5,5) alt 3 heading EAST toward Beacon 0 (7,5) and Airport 0 (10,5).
    //    Triggers at (7,5) BEFORE altitude step -> alt 2@(8,5), alt 1@(9,5), alt 0@(10,5) -> SAFE LANDING!
    let mut state = GameState::new_empty(map.clone(), Rng::from_seed(1)).with_auto_ignore(true);
    state.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(5, 5),
        Direction::EAST,
        3,
        Destination::Airport(0),
        false,
    ));
    state
        .apply_command('a', CommandInput::parse_str("aa0@b0").unwrap().1)
        .unwrap();
    // Auto-ignore recognizes exact landing course!
    assert_eq!(state.find_plane('a').unwrap().status, PlaneStatus::Ignored);
    assert_eq!(
        state.find_plane('a').unwrap().info_command_string(),
        "a0 @ b0"
    );
    for _ in 0..5 {
        state.step();
    }
    assert_eq!(state.safe_planes, 1);
    assert!(!state.is_over());

    let parse_with_offset = |input: &str, offset: i32| -> (char, PlaneCommand) {
        let mut ci = CommandInput::new();
        for ch in input.chars() {
            assert!(ci.push_char(ch), "unexpected char '{}' in '{}'", ch, input);
        }
        if offset != 0 {
            assert!(ci.adjust_delay_offset(offset));
        }
        match ci.submit() {
            SubmitOutcome::Command { plane, command } => (plane, command),
            other => panic!("expected command for '{}', got {:?}", input, other),
        }
    };

    // 2. `aa0@b0` + Down (1 before b0 -> triggers at (6,5), 4 cells from Airport 0) aligns alt 4 landing!
    let mut before = GameState::new_empty(map.clone(), Rng::from_seed(2)).with_auto_ignore(true);
    before.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(4, 5),
        Direction::EAST,
        4,
        Destination::Airport(0),
        false,
    ));
    before
        .apply_command('a', parse_with_offset("aa0@b0", -1).1)
        .unwrap();
    assert_eq!(before.find_plane('a').unwrap().status, PlaneStatus::Ignored);
    assert_eq!(
        before.find_plane('a').unwrap().info_command_string(),
        "a0 @ b0-1"
    );
    for _ in 0..6 {
        before.step();
    }
    assert_eq!(before.safe_planes, 1);
    assert!(!before.is_over());

    // 2b. Multi-step before (`aa0@b0` + Down*2 -> triggers at (5,5), 5 cells from Airport 0) aligns alt 5 landing!
    let mut before2 = GameState::new_empty(map.clone(), Rng::from_seed(22)).with_auto_ignore(true);
    before2.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(3, 5),
        Direction::EAST,
        5,
        Destination::Airport(0),
        false,
    ));
    before2
        .apply_command('a', parse_with_offset("aa0@b0", -2).1)
        .unwrap();
    assert_eq!(
        before2.find_plane('a').unwrap().status,
        PlaneStatus::Ignored
    );
    assert_eq!(
        before2.find_plane('a').unwrap().info_command_string(),
        "a0 @ b0-2"
    );
    for _ in 0..7 {
        before2.step();
    }
    assert_eq!(before2.safe_planes, 1);
    assert!(!before2.is_over());

    // 3. `aa0@b0` + Up (1 after b0 -> triggers at (8,5), 2 cells from Airport 0) aligns alt 2 landing,
    //    and multi-step after (+2 -> triggers at (9,5), 1 cell from Airport 0) aligns alt 1 landing!
    let mut after = GameState::new_empty(map.clone(), Rng::from_seed(3));
    after.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(7, 5), // Already on b0 -> `after` is still allowed!
        Direction::EAST,
        2,
        Destination::Airport(0),
        false,
    ));
    after
        .apply_command('a', parse_with_offset("aa0@b0", 1).1)
        .unwrap();
    for _ in 0..3 {
        after.step();
    }
    assert_eq!(after.safe_planes, 1);
    assert!(!after.is_over());

    let mut after2 = GameState::new_empty(map.clone(), Rng::from_seed(33));
    after2.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(6, 5),
        Direction::EAST,
        1,
        Destination::Airport(0),
        false,
    ));
    after2
        .apply_command('a', parse_with_offset("aa0@b0", 2).1)
        .unwrap();
    assert_eq!(
        after2.find_plane('a').unwrap().info_command_string(),
        "a0 @ b0+2"
    );
    for _ in 0..4 {
        after2.step();
    }
    assert_eq!(after2.safe_planes, 1);
    assert!(!after2.is_over());

    // 4. Chaining after a queued delayed turn: `atx@b1` (turn South at (6,5)) + `aa0@b2` (descend to 0 at (6,8),
    //    2 cells north of Airport 1 at (6,10) facing South) -> safe landing!
    let mut chain = GameState::new_empty(map.clone(), Rng::from_seed(4)).with_auto_ignore(true);
    chain.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(3, 5),
        Direction::EAST,
        2,
        Destination::Airport(1),
        false,
    ));
    chain
        .apply_command('a', CommandInput::parse_str("atx@b1").unwrap().1)
        .unwrap();
    assert_eq!(chain.find_plane('a').unwrap().status, PlaneStatus::Unmarked);
    chain
        .apply_command('a', CommandInput::parse_str("aa0@b2").unwrap().1)
        .unwrap();
    assert_eq!(chain.find_plane('a').unwrap().status, PlaneStatus::Ignored);
    assert_eq!(
        chain.find_plane('a').unwrap().info_command_string(),
        "180 @ b1, a0 @ b2"
    );
    for _ in 0..8 {
        chain.step();
    }
    assert_eq!(chain.safe_planes, 1);
    assert!(!chain.is_over());

    // 5. Validation errors: off-path beacon, already on beacon (`At`), out-of-arena `After`,
    //    behind-plane multi-step `Before`, and classic mode.
    let mut val = GameState::new_empty(map.clone(), Rng::from_seed(5));
    val.airborne.push(make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(7, 5), // On Beacon 0, heading WEST toward Beacon 3 (1,5)
        Direction::WEST,
        5,
        Destination::Exit(0),
        false,
    ));
    // Already standing on Beacon 0 is rejected for `At`.
    assert_eq!(
        val.apply_command('a', CommandInput::parse_str("aa0@b0").unwrap().1)
            .unwrap_err()
            .message,
        "Beacon is not in flight path"
    );
    // Off-path Beacon 2 (6,8) is rejected.
    assert_eq!(
        val.apply_command('a', CommandInput::parse_str("aa0@b2").unwrap().1)
            .unwrap_err()
            .message,
        "Beacon is not in flight path"
    );
    // `After` Beacon 3 (1,5) heading WEST lands on/beyond border (0,5) -> outside arena!
    assert_eq!(
        val.apply_command('a', parse_with_offset("aa0@b3", 1).1)
            .unwrap_err()
            .message,
        "Trigger cell after beacon is outside the arena"
    );
    assert_eq!(
        val.apply_command('a', parse_with_offset("aa0@b3", 3).1)
            .unwrap_err()
            .message,
        "Trigger cell after beacon is outside the arena"
    );
    // Multi-step `Before` whose trigger cell lies behind the plane (plane at (5,5) heading East,
    // 3 before Beacon 0 (7,5) = (4,5)) -> behind plane!
    val.airborne[0].pos = Coord::new(5, 5);
    val.airborne[0].dir = Direction::EAST;
    assert_eq!(
        val.apply_command('a', parse_with_offset("aa0@b0", -3).1)
            .unwrap_err()
            .message,
        "Trigger cell before beacon is behind plane"
    );
    // Off-path `After` when flying away from Beacon 0 (plane at (8,5) heading East, Beacon 0 at (7,5) behind it).
    val.airborne[0].pos = Coord::new(8, 5);
    val.airborne[0].dir = Direction::EAST;
    assert_eq!(
        val.apply_command('a', parse_with_offset("aa0@b0", 1).1)
            .unwrap_err()
            .message,
        "Beacon is not in flight path"
    );

    // Classic mode rejects beacon-delayed altitude.
    val.classic_mode = true;
    val.airborne[0].pos = Coord::new(5, 5);
    assert!(val
        .apply_command('a', CommandInput::parse_str("aa0@b0").unwrap().1)
        .is_err());
}

#[test]
fn project_delayed_altitude_start_covers_ticks_props_locations_and_bounds() {
    use atc_rs::types::{AltitudeAction, DelayedAltitude, DelayedAltitudeStart};

    let map_src = "\
update = 5;
newplane = 10;
width = 16;
height = 12;
exit: (0 5 d) (15 5 a) (6 0 x) (6 11 w);
beacon: (6 5) (6 8);
airport: (10 5 d);
";
    let map = parse_map("alt_start_proj", map_src).unwrap();
    let mut state = GameState::new_empty(map, Rng::from_seed(1));

    // Jet at (3,5) heading East, alt 4.
    let jet = make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(3, 5),
        Direction::EAST,
        4,
        Destination::Airport(0),
        false,
    );
    assert_eq!(
        state.project_delayed_altitude_start(
            &jet,
            DelayedAltitude {
                trigger: DelayTrigger::after_ticks(3),
                action: AltitudeAction::Set(0),
            }
        ),
        Some(DelayedAltitudeStart {
            pos: Coord::new(6, 5),
            current_alt: 4,
            target_alt: 0,
        })
    );
    assert_eq!(
        state.project_delayed_altitude_start(
            &jet,
            DelayedAltitude {
                trigger: DelayTrigger::after_ticks(2),
                action: AltitudeAction::Climb(3),
            }
        ),
        Some(DelayedAltitudeStart {
            pos: Coord::new(5, 5),
            current_alt: 4,
            target_alt: 7,
        })
    );
    // Out-of-range climb/descend, 0 ticks, and out-of-bounds tick projections return None.
    assert_eq!(
        state.project_delayed_altitude_start(
            &jet,
            DelayedAltitude {
                trigger: DelayTrigger::after_ticks(2),
                action: AltitudeAction::Climb(6),
            }
        ),
        None
    );
    assert_eq!(
        state.project_delayed_altitude_start(
            &jet,
            DelayedAltitude {
                trigger: DelayTrigger::after_ticks(0),
                action: AltitudeAction::Set(0),
            }
        ),
        None
    );
    assert_eq!(
        state.project_delayed_altitude_start(
            &jet,
            DelayedAltitude {
                trigger: DelayTrigger::after_ticks(20),
                action: AltitudeAction::Set(0),
            }
        ),
        None
    );

    // Ground plane returns None.
    let ground = make_plane(
        1,
        PlaneKind::Jet,
        Coord::new(10, 5),
        Direction::EAST,
        0,
        Destination::Exit(1),
        true,
    );
    assert_eq!(
        state.project_delayed_altitude_start(
            &ground,
            DelayedAltitude {
                trigger: DelayTrigger::after_ticks(2),
                action: AltitudeAction::Set(7),
            }
        ),
        None
    );

    // Prop plane respects even/odd clock parity.
    let prop = make_plane(
        2,
        PlaneKind::Prop,
        Coord::new(3, 5),
        Direction::EAST,
        5,
        Destination::Exit(1),
        false,
    );
    state.clock = 0; // Tick 1 is odd -> prop does not move during 1 tick.
    assert_eq!(
        state.project_delayed_altitude_start(
            &prop,
            DelayedAltitude {
                trigger: DelayTrigger::after_ticks(1),
                action: AltitudeAction::Descend(2),
            }
        ),
        Some(DelayedAltitudeStart {
            pos: Coord::new(3, 5),
            current_alt: 5,
            target_alt: 3,
        })
    );
    state.clock = 1; // Tick 2 is even -> prop moves 1 cell East to (4,5).
    assert_eq!(
        state.project_delayed_altitude_start(
            &prop,
            DelayedAltitude {
                trigger: DelayTrigger::after_ticks(1),
                action: AltitudeAction::Descend(2),
            }
        ),
        Some(DelayedAltitudeStart {
            pos: Coord::new(4, 5),
            current_alt: 5,
            target_alt: 3,
        })
    );

    // Location-delayed altitude chained after a queued delayed turn (`atx@b0` -> South to Beacon 1 (6,8)).
    let mut chained = jet.clone();
    chained.delayed = Some(atc_rs::types::DelayedCommand {
        trigger: DelayTrigger::at(DelayLocation::Beacon(0)),
        action: HeadingCommand::TurnTo(Direction::SOUTH),
    });
    assert_eq!(
        state.project_delayed_altitude_start(
            &chained,
            DelayedAltitude {
                trigger: DelayTrigger::before(DelayLocation::Beacon(1)),
                action: AltitudeAction::Set(0),
            }
        ),
        Some(DelayedAltitudeStart {
            pos: Coord::new(6, 7),
            current_alt: 4,
            target_alt: 0,
        })
    );
}

#[test]
fn simulate_altitude_level_off_covers_immediate_delayed_props_circles_exits_and_landing_exclusion()
{
    use atc_rs::types::{AltitudeAction, AltitudeLevelOff, DelayedAltitude};

    let map_src = "\
update = 5;
newplane = 10;
width = 16;
height = 12;
exit: (0 5 d) (15 5 a) (6 0 x) (6 11 w);
beacon: (6 5);
airport: (10 5 d);
";
    let map = parse_map("level_off_test", map_src).unwrap();
    let mut state = GameState::new_empty(map, Rng::from_seed(1));

    // 1. Immediate climb & descent vs already level vs landing (0).
    let mut jet = make_plane(
        0,
        PlaneKind::Jet,
        Coord::new(3, 5),
        Direction::EAST,
        5,
        Destination::Exit(1),
        false,
    );
    assert_eq!(state.simulate_altitude_level_off(&jet), None); // Already level

    jet.target_altitude = 9; // Climbs 5->6->7->8->9 over 4 moves to (7,5).
    assert_eq!(
        state.simulate_altitude_level_off(&jet),
        Some(AltitudeLevelOff {
            pos: Coord::new(7, 5),
            altitude: 9,
        })
    );

    jet.target_altitude = 2; // Descends 5->4->3->2 over 3 moves to (6,5).
    assert_eq!(
        state.simulate_altitude_level_off(&jet),
        Some(AltitudeLevelOff {
            pos: Coord::new(6, 5),
            altitude: 2,
        })
    );

    jet.target_altitude = 0; // Landing -> excluded!
    assert_eq!(state.simulate_altitude_level_off(&jet), None);

    // 2. Tick-delayed climb (`@2` -> moves to (5,5), then climbs 5->9 over 4 moves to (9,5))
    //    and beacon-delayed descent (`@b0` at (6,5) -> triggers leaving (6,5), descends 5->3 to (8,5)).
    jet.target_altitude = 5;
    jet.delayed_altitude = Some(DelayedAltitude {
        trigger: DelayTrigger::after_ticks(2),
        action: AltitudeAction::Set(9),
    });
    assert_eq!(
        state.simulate_altitude_level_off(&jet),
        Some(AltitudeLevelOff {
            pos: Coord::new(9, 5),
            altitude: 9,
        })
    );

    jet.delayed_altitude = Some(DelayedAltitude {
        trigger: DelayTrigger::at(DelayLocation::Beacon(0)),
        action: AltitudeAction::Descend(2),
    });
    assert_eq!(
        state.simulate_altitude_level_off(&jet),
        Some(AltitudeLevelOff {
            pos: Coord::new(8, 5),
            altitude: 3,
        })
    );

    // Delayed landing to 0 is excluded!
    jet.delayed_altitude = Some(DelayedAltitude {
        trigger: DelayTrigger::after_ticks(2),
        action: AltitudeAction::Set(0),
    });
    assert_eq!(state.simulate_altitude_level_off(&jet), None);

    // 3. Completing right on Exit 1 (15,5) is included; leaving on non-exit border returns None.
    jet.delayed_altitude = None;
    jet.pos = Coord::new(12, 5);
    jet.altitude = 6;
    jet.target_altitude = 9; // Reaches 9 right at Exit 1 (15,5)
    assert_eq!(
        state.simulate_altitude_level_off(&jet),
        Some(AltitudeLevelOff {
            pos: Coord::new(15, 5),
            altitude: 9,
        })
    );
    jet.pos = Coord::new(13, 5); // Only reaches 8 at Exit 1 -> doesn't complete inside or at exit
    assert_eq!(state.simulate_altitude_level_off(&jet), None);

    // Non-exit border (15, 4): leaves arena before leveling off -> None.
    jet.pos = Coord::new(12, 4);
    assert_eq!(state.simulate_altitude_level_off(&jet), None);

    // 4. Prop plane parity with tick-delayed climb (`@1`).
    let mut prop = make_plane(
        1,
        PlaneKind::Prop,
        Coord::new(3, 5),
        Direction::EAST,
        5,
        Destination::Exit(1),
        false,
    );
    prop.delayed_altitude = Some(DelayedAltitude {
        trigger: DelayTrigger::after_ticks(1),
        action: AltitudeAction::Set(7),
    });
    state.clock = 0; // Tick 1 odd (idle, triggers); ticks 2 & 4 climb to (5,5)
    assert_eq!(
        state.simulate_altitude_level_off(&prop),
        Some(AltitudeLevelOff {
            pos: Coord::new(5, 5),
            altitude: 7,
        })
    );
    state.clock = 1; // Tick 2 even (moves to (4,5) level, triggers); ticks 4 & 6 climb to (6,5)
    assert_eq!(
        state.simulate_altitude_level_off(&prop),
        Some(AltitudeLevelOff {
            pos: Coord::new(6, 5),
            altitude: 7,
        })
    );

    // 5. Circling plane climbing 5->7 finishes on its 2nd orbit step.
    let mut circling = make_plane(
        2,
        PlaneKind::Jet,
        Coord::new(6, 5),
        Direction::EAST,
        5,
        Destination::Exit(1),
        false,
    );
    circling.heading_cmd = HeadingCommand::Circle(CircleDir::Right);
    circling.target_altitude = 7;
    // Move 1: turns S -> (6,6) alt 6; Move 2: turns W -> (5,6) alt 7!
    assert_eq!(
        state.simulate_altitude_level_off(&circling),
        Some(AltitudeLevelOff {
            pos: Coord::new(5, 6),
            altitude: 7,
        })
    );
}
