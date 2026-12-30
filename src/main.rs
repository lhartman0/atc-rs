use std::env;
use std::io;
use std::process;

use atc_rs::engine::GameState;
use atc_rs::map::{builtin_game_names, resolve_map};
use atc_rs::rng::Rng;
use atc_rs::score::{
    current_username, data_dir, default_score_path, finish_game, format_score_table, load_scores,
};
use atc_rs::ui::{self, UiOptions};

fn print_usage(prog: &str) {
    eprintln!(
        "usage: {} [-u?lstpciH] [-gf game] [-r seed]\n\
         \n\
         Options:\n\
         \x20 -u, -?, --help     Print this usage message and exit\n\
         \x20 -l                 List available games (first is default) and exit\n\
         \x20 -s, -t             Print high-score table and exit\n\
         \x20 -p                 Print data directory path and exit\n\
         \x20 -c, --classic      Use original BSD rules (no live beacons, airport delays, auto-mark/ignore, or command highlighting)\n\
         \x20 -i, --auto-ignore  Auto-ignore safe exit/landing courses and auto-unmark off-course delayed commands (disabled by -c)\n\
         \x20 -H, --highlight    Highlight flight paths, circling orbits, and targets\n\
         \x20 -g, -f <game>      Play the named game (or path to a custom map file)\n\
         \x20 -r <seed>          Set deterministic random seed",
        prog
    );
}

#[derive(Default)]
struct CliOptions {
    show_usage: bool,
    list_games: bool,
    show_scores: bool,
    print_path: bool,
    classic_mode: bool,
    auto_ignore: bool,
    highlight_commands: bool,
    game: Option<String>,
    seed: Option<u64>,
}

fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<CliOptions, String> {
    let mut opts = CliOptions::default();
    let mut iter = args.into_iter();
    let _prog = iter.next();

    while let Some(arg) = iter.next() {
        if arg == "--help" {
            opts.show_usage = true;
            continue;
        }
        if arg == "--classic" {
            opts.classic_mode = true;
            continue;
        }
        if arg == "--auto-ignore" {
            opts.auto_ignore = true;
            continue;
        }
        if arg == "--highlight" {
            opts.highlight_commands = true;
            continue;
        }
        if arg == "--version" {
            println!("atc-rs {}", env!("CARGO_PKG_VERSION"));
            process::exit(0);
        }
        if !arg.starts_with('-') || arg == "-" {
            return Err(format!("Unexpected argument '{}'", arg));
        }

        let chars: Vec<char> = arg[1..].chars().collect();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                'u' | '?' => opts.show_usage = true,
                'l' => opts.list_games = true,
                's' | 't' => opts.show_scores = true,
                'p' => opts.print_path = true,
                'c' => opts.classic_mode = true,
                'i' => opts.auto_ignore = true,
                'H' => opts.highlight_commands = true,
                'g' | 'f' => {
                    let rest: String = chars[i + 1..].iter().collect();
                    let val = if !rest.is_empty() {
                        rest
                    } else {
                        iter.next()
                            .ok_or_else(|| format!("Option '-{}' requires a game name", chars[i]))?
                    };
                    opts.game = Some(val);
                    break;
                }
                'r' => {
                    let rest: String = chars[i + 1..].iter().collect();
                    let val = if !rest.is_empty() {
                        rest
                    } else {
                        iter.next()
                            .ok_or_else(|| "Option '-r' requires a numeric seed".to_string())?
                    };
                    let seed = val
                        .parse::<u64>()
                        .map_err(|_| format!("Invalid random seed '{}'", val))?;
                    opts.seed = Some(seed);
                    break;
                }
                other => {
                    return Err(format!("Unknown option '-{}'", other));
                }
            }
            i += 1;
        }
    }

    Ok(opts)
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let prog = args.first().map(|s| s.as_str()).unwrap_or("atc");

    let opts = match parse_args(args.clone()) {
        Ok(o) => o,
        Err(msg) => {
            eprintln!("error: {}", msg);
            print_usage(prog);
            process::exit(1);
        }
    };

    if opts.show_usage {
        print_usage(prog);
        return;
    }

    if opts.list_games {
        for name in builtin_game_names() {
            println!("{}", name);
        }
        return;
    }

    if opts.print_path {
        println!("{}", data_dir().display());
        return;
    }

    if opts.show_scores {
        let scores = load_scores(&default_score_path());
        print!("{}", format_score_table(&scores));
        return;
    }

    let (map, is_official) = match resolve_map(opts.game.as_deref()) {
        Ok(res) => res,
        Err(err) => {
            eprintln!("{}", err);
            process::exit(1);
        }
    };

    let rng = match opts.seed {
        Some(seed) => Rng::from_seed(seed),
        None => Rng::from_entropy(),
    };

    let game_name = map.name.clone();
    let state = GameState::new(map, rng)
        .with_classic_mode(opts.classic_mode)
        .with_auto_ignore(opts.auto_ignore);
    let ui_opts = UiOptions {
        highlight_commands: opts.highlight_commands,
    };

    match ui::run_interactive_with_options(state, ui_opts) {
        Ok(res) => {
            let score_path = default_score_path();
            let mut stdout = io::stdout();
            let mut stderr = io::stderr();
            if let Err(err) = finish_game(
                &game_name,
                is_official,
                res,
                &score_path,
                current_username(),
                &mut stdout,
                &mut stderr,
            ) {
                eprintln!("Output error: {}", err);
                process::exit(1);
            }
        }
        Err(err) => {
            eprintln!("Terminal error: {}", err);
            process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<CliOptions, String> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parse_args_handles_valid_flags_and_values() {
        let empty = parse(&["atc"]).unwrap();
        assert!(!empty.show_usage);
        assert!(!empty.list_games);
        assert!(!empty.show_scores);
        assert!(!empty.print_path);
        assert!(!empty.classic_mode);
        assert!(!empty.auto_ignore);
        assert!(!empty.highlight_commands);
        assert!(empty.game.is_none());
        assert!(empty.seed.is_none());

        let help = parse(&["atc", "--help"]).unwrap();
        assert!(help.show_usage);

        let classic_short = parse(&["atc", "-c"]).unwrap();
        assert!(classic_short.classic_mode);
        assert!(!classic_short.auto_ignore);
        assert!(!classic_short.highlight_commands);

        let classic_long = parse(&["atc", "--classic"]).unwrap();
        assert!(classic_long.classic_mode);

        let auto_ignore_short = parse(&["atc", "-i"]).unwrap();
        assert!(auto_ignore_short.auto_ignore);
        assert!(!auto_ignore_short.classic_mode);
        assert!(!auto_ignore_short.highlight_commands);

        let auto_ignore_long = parse(&["atc", "--auto-ignore"]).unwrap();
        assert!(auto_ignore_long.auto_ignore);

        let highlight_short = parse(&["atc", "-H"]).unwrap();
        assert!(highlight_short.highlight_commands);
        assert!(!highlight_short.classic_mode);
        assert!(!highlight_short.auto_ignore);

        let highlight_long = parse(&["atc", "--highlight"]).unwrap();
        assert!(highlight_long.highlight_commands);

        let combined = parse(&["atc", "-u?lstpciH"]).unwrap();
        assert!(combined.show_usage);
        assert!(combined.list_games);
        assert!(combined.show_scores);
        assert!(combined.print_path);
        assert!(combined.classic_mode);
        assert!(combined.auto_ignore);
        assert!(combined.highlight_commands);

        let sep = parse(&["atc", "-c", "-i", "-H", "-g", "easy", "-r", "42"]).unwrap();
        assert!(sep.classic_mode);
        assert!(sep.auto_ignore);
        assert!(sep.highlight_commands);
        assert_eq!(sep.game.as_deref(), Some("easy"));
        assert_eq!(sep.seed, Some(42));

        let inline = parse(&["atc", "-ciHfcustom.atc", "-r99"]).unwrap();
        assert!(inline.classic_mode);
        assert!(inline.auto_ignore);
        assert!(inline.highlight_commands);
        assert_eq!(inline.game.as_deref(), Some("custom.atc"));
        assert_eq!(inline.seed, Some(99));
    }

    #[test]
    fn parse_args_rejects_invalid_and_incomplete_arguments() {
        assert!(parse(&["atc", "positional"]).is_err());
        assert!(parse(&["atc", "-"]).is_err());
        assert!(parse(&["atc", "-z"]).is_err());
        assert!(parse(&["atc", "-g"]).is_err());
        assert!(parse(&["atc", "-f"]).is_err());
        assert!(parse(&["atc", "-r"]).is_err());
        assert!(parse(&["atc", "-r", "notanumber"]).is_err());
    }
}
