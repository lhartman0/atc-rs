use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoreEntry {
    pub user: String,
    pub game: String,
    pub safe_planes: u32,
    pub time_ticks: u32,
    pub real_secs: u64,
}

impl ScoreEntry {
    fn to_tsv_line(&self) -> String {
        let clean_user = self.user.replace('\t', " ").replace('\n', "");
        let clean_game = self.game.replace('\t', " ").replace('\n', "");
        format!(
            "{}\t{}\t{}\t{}\t{}",
            clean_user, clean_game, self.safe_planes, self.time_ticks, self.real_secs
        )
    }

    fn from_tsv_line(line: &str) -> Option<Self> {
        let mut parts = line.split('\t');
        let user = parts.next()?.to_string();
        let game = parts.next()?.to_string();
        let safe_planes = parts.next()?.parse().ok()?;
        let time_ticks = parts.next()?.parse().ok()?;
        let real_secs = parts.next()?.parse().ok()?;
        Some(Self {
            user,
            game,
            safe_planes,
            time_ticks,
            real_secs,
        })
    }
}

/// Directory where `atc-rs` keeps persistent score files (printed by `-p`).
pub fn data_dir() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("atc-rs");
        }
    }
    if let Ok(home) = env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("atc-rs");
        }
    }
    PathBuf::from(".atc-rs")
}

pub fn default_score_path() -> PathBuf {
    data_dir().join("scores.tsv")
}

pub fn current_username() -> String {
    env::var("USER")
        .or_else(|_| env::var("USERNAME"))
        .unwrap_or_else(|_| "controller".to_string())
}

pub fn load_scores(path: &Path) -> Vec<ScoreEntry> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut entries: Vec<ScoreEntry> = content
        .lines()
        .filter_map(ScoreEntry::from_tsv_line)
        .collect();
    sort_scores(&mut entries);
    entries
}

pub fn sort_scores(entries: &mut [ScoreEntry]) {
    // Classic BSD `atc` rule: highest safe planes first; faster game time breaks ties.
    entries.sort_by(|a, b| {
        b.safe_planes
            .cmp(&a.safe_planes)
            .then_with(|| a.time_ticks.cmp(&b.time_ticks))
            .then_with(|| a.real_secs.cmp(&b.real_secs))
    });
}

pub fn record_score(path: &Path, entry: ScoreEntry) -> io::Result<Vec<ScoreEntry>> {
    let mut entries = load_scores(path);
    entries.push(entry);
    sort_scores(&mut entries);
    entries.truncate(50);

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut out = String::new();
    for e in &entries {
        out.push_str(&e.to_tsv_line());
        out.push('\n');
    }
    fs::write(path, out)?;
    Ok(entries)
}

pub fn format_real_time(secs: u64) -> String {
    let mins = secs / 60;
    let rem = secs % 60;
    format!("{}:{:02}", mins, rem)
}

pub fn format_score_table(entries: &[ScoreEntry]) -> String {
    if entries.is_empty() {
        return "No scores recorded yet.\n".to_string();
    }

    let mut out = String::new();
    out.push_str(&format!(
        "{:<14} {:>6} {:>6} {:>10}   {}\n",
        "Name", "Time", "Safe", "Real Time", "Game"
    ));
    out.push_str(&"-".repeat(52));
    out.push('\n');

    for e in entries.iter().take(20) {
        let name: String = e.user.chars().take(14).collect();
        out.push_str(&format!(
            "{:<14} {:>6} {:>6} {:>10}   {}\n",
            name,
            e.time_ticks,
            e.safe_planes,
            format_real_time(e.real_secs),
            e.game
        ));
    }
    out
}
