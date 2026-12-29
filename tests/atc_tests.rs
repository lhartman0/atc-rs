use std::time::{SystemTime, UNIX_EPOCH};

use atc_rs::command::{CommandInput, SubmitOutcome};
use atc_rs::engine::{
    GameOverReason, GameState, Plane, PlaneCommand, ENTRY_ALTITUDE, LOW_FUEL_THRESHOLD,
};
use atc_rs::map::{builtin_game_names, load_builtin_map, parse_map, BUILTIN_GAMES};
use atc_rs::rng::Rng;
use atc_rs::score::{format_score_table, load_scores, record_score, ScoreEntry};
use atc_rs::types::{
    CircleDir, Coord, Destination, Direction, HeadingCommand, NavTarget, PlaneKind, PlaneStatus,
};
use atc_rs::ui::render_radar_plain;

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
                at_beacon: Some(1),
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
                at_beacon: None,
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
                at_beacon: Some(2),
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
                at_beacon: None,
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
                at_beacon: Some(0),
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
                at_beacon: None,
            }
        ))
    );
    assert_eq!(
        CommandInput::parse_str("ett*1"),
        Ok((
            'e',
            PlaneCommand::TurnTowards {
                target: NavTarget::Beacon(1),
                at_beacon: None,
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
                at_beacon: None,
            }
        }
    );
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
        altitude,
        target_altitude: altitude,
        fuel: 40,
        origin: Destination::Exit(0),
        destination,
        on_ground,
        move_parity: 0,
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
                at_beacon: None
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

    // Prop plane takeoff: immediately leaves runway at alt 1, holds 1 tick, then climbs to alt 2.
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

    state.step(); // takeoff tick: moves immediately off runway to (20, 14) alt 1
    let p1 = state.find_plane('b').unwrap();
    assert!(!p1.on_ground);
    assert_eq!(p1.pos, Coord::new(20, 14));
    assert_eq!(p1.altitude, 1);

    state.step(); // prop off-tick: holds at (20, 14) alt 1
    let p2 = state.find_plane('b').unwrap();
    assert_eq!(p2.pos, Coord::new(20, 14));
    assert_eq!(p2.altitude, 1);

    state.step(); // next move tick: advances to (20, 13) alt 2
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
                at_beacon: Some(0),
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
                at_beacon: None,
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
