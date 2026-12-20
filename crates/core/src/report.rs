//! The text of a bug report: facts about the system and the newest log lines, with everything personal swapped for a
//! plain word (account names, folders, the user and machine name, tokens).

use crate::config::Config;
use regex::{Captures, Regex};
use std::path::Path;

/// What has to disappear from a text, found once per report.
#[derive(Debug, Default, Clone)]
pub struct Facts {
    pub home: Option<String>,
    pub user: Option<String>,
    pub host: Option<String>,
    /// Exact texts and what stands for each (game folders, Wine prefixes, the Proton build).
    pub places: Vec<(String, &'static str)>,
    /// Account names: the player's own and the friends'.
    pub names: Vec<String>,
    /// Account numbers.
    pub numbers: Vec<String>,
}

impl Facts {
    pub fn current(cfg: &Config, names: Vec<String>, own_id: Option<u64>) -> Facts {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let mut places = Vec::new();
        for g in cfg.games.values() {
            places.push((g.root.to_string_lossy().into_owned(), "<game folder>"));
            if let Some(p) = &g.prefix {
                places.push((p.to_string_lossy().into_owned(), "<wine prefix>"));
            }
            if let Some(r) = g.runtime.as_ref().filter(|r| r.contains('/')) {
                places.push((r.clone(), "<proton>"));
            }
        }
        Facts {
            home: var("HOME"),
            user: var("USER").or_else(|| var("LOGNAME")),
            host: std::fs::read_to_string("/proc/sys/kernel/hostname").ok().map(|h| h.trim().to_string()).filter(|h| !h.is_empty()),
            places,
            names,
            numbers: own_id.map(|i| i.to_string()).into_iter().collect(),
        }
    }
}

/// Folders that hold nothing personal: paths below them are left as they are.
const SYSTEM_ROOTS: &[&str] = &["/usr", "/lib", "/lib64", "/bin", "/sbin", "/etc", "/proc", "/sys", "/dev", "/opt", "/tmp", "/var", "/run/user", "/snap", "/nix"];

pub struct Scrubber {
    exact: Vec<(String, &'static str)>,
    patterns: Vec<(Regex, &'static str)>,
    names: Option<Regex>,
    words: Vec<(Regex, &'static str)>,
    unix_paths: Regex,
    wine_paths: Regex,
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("a fixed pattern")
}

/// A name matched as a whole word, in any letter case.
fn word(name: &str) -> String {
    format!(r"\b{}\b", regex::escape(name))
}

impl Scrubber {
    pub fn new(f: &Facts) -> Scrubber {
        let mut exact = f.places.clone();
        if let Some(h) = f.home.as_ref().filter(|h| h.len() > 1) {
            exact.push((h.trim_end_matches('/').to_string(), "~"));
        }
        // The longest first, so a folder inside another is not cut by the outer one.
        exact.retain(|(from, _)| from.len() > 1);
        exact.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
        exact.dedup_by(|a, b| a.0 == b.0);
        let mut names: Vec<&str> = f.names.iter().map(String::as_str).filter(|n| n.chars().count() >= 3).collect();
        names.sort_unstable();
        names.dedup();
        let names = (!names.is_empty())
            .then(|| regex::RegexBuilder::new(&format!("(?i)\\b(?:{})\\b", names.iter().map(|n| regex::escape(n)).collect::<Vec<_>>().join("|"))).size_limit(40 << 20).build().ok())
            .flatten();
        let mut words = Vec::new();
        for (value, to) in [(&f.user, "<user>"), (&f.host, "<host>")] {
            if let Some(v) = value.as_ref().filter(|v| v.chars().count() >= 3) {
                words.push((re(&format!("(?i){}", word(v))), to));
            }
        }
        for n in f.numbers.iter().filter(|n| n.len() >= 5) {
            words.push((re(&word(n)), "<account id>"));
        }
        Scrubber {
            exact,
            patterns: vec![
                (re(r"ST=[^&\s'#]+"), "ST=<token>"),
                (re(r"\b[A-Za-z]{2}-[0-9a-fA-F]{32}-\d+\b"), "<token>"),
                (re(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}"), "<email>"),
                (re(r"\b[\p{L}\p{N}_]{2,}#\d{3,5}\b"), "<battletag>"),
                (re(r"\b[0-9a-fA-F]{8}-(?:[0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12}\b"), "<id>"),
                (re(r"\b[0-9a-fA-F]{32,}\b"), "<hex>"),
                (re(r"(?:^|[^.\d])((?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)(?:\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)){3})(?:$|[^.\d])"), "<ip>"),
                (re(r"(?i)\b([a-z]:\\users\\)[^\\\s'\x22]+"), "${1}<user>"),
            ],
            names,
            words,
            // A folder name may hold spaces: up to three words are taken in when a slash follows them.
            unix_paths: re(r#"(^|[\s"'=(\[,])(~?/[^\s"'()<>,;]*(?:(?: [^\s/~"'()<>,;]+){1,3}/[^\s"'()<>,;]*)*)"#),
            wine_paths: re(r#"(?i)\bz:(?:\\[^\\\s'"]+)+"#),
        }
    }

    pub fn scrub(&self, text: &str) -> String {
        let mut s = text.to_string();
        for (from, to) in &self.exact {
            s = s.replace(from.as_str(), to);
        }
        for (r, to) in &self.patterns {
            // An address is cut out of its neighbours, which must stay.
            s = if *to == "<ip>" { r.replace_all(&s, |c: &Captures| c[0].replacen(&c[1], "<ip>", 1)).into_owned() } else { r.replace_all(&s, *to).into_owned() };
        }
        if let Some(r) = &self.names {
            s = r.replace_all(&s, "<name>").into_owned();
        }
        for (r, to) in &self.words {
            s = r.replace_all(&s, *to).into_owned();
        }
        s = self.wine_paths.replace_all(&s, |c: &Captures| fold_wine(&c[0])).into_owned();
        self.unix_paths.replace_all(&s, |c: &Captures| format!("{}{}", &c[1], fold_unix(&c[2]))).into_owned()
    }
}

/// A path without its folders ("<folder>/Wow.exe"), unless it holds nothing personal.
fn fold_unix(path: &str) -> String {
    if path.contains("/bnet-client") || SYSTEM_ROOTS.iter().any(|r| path == *r || path.starts_with(&format!("{r}/"))) {
        return path.to_string();
    }
    let trimmed = path.trim_end_matches('/');
    let (dirs, last) = trimmed.rsplit_once('/').unwrap_or(("", trimmed));
    // One segment ("/login") or one below the home folder ("~/x") says nothing about the person.
    if last.is_empty() || dirs.is_empty() || dirs == "~" {
        return path.to_string();
    }
    format!("<folder>/{last}")
}

fn fold_wine(path: &str) -> String {
    let last = path.rsplit('\\').next().unwrap_or("");
    if path.matches('\\').count() <= 1 { path.to_string() } else { format!("Z:\\<folder>\\{last}") }
}

/// Percent-encoding for a link's query.
pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The last lines of a text that fit in `budget` bytes once encoded for a link.
fn tail_within(text: &str, budget: usize) -> String {
    let mut used = 0;
    let mut keep: Vec<&str> = Vec::new();
    for line in text.lines().rev() {
        let cost = url_encode(line).len() + 3;
        if used + cost > budget {
            break;
        }
        used += cost;
        keep.push(line);
    }
    keep.reverse();
    keep.join("\n")
}

/// Facts about the system that help with a report; nothing in it names the person.
pub fn system_summary(version: &str, appimage: bool, cfg: &Config) -> String {
    let os_release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let os = os_release.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).map(|v| v.trim_matches('"').to_string()).unwrap_or_else(|| "unknown".into());
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|k| k.trim().to_string()).unwrap_or_default();
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "-".into());
    let games: Vec<String> = cfg.games.values().map(|g| format!("{} ({:?}{})", g.product, g.launcher, g.runtime.as_ref().map_or(String::new(), |r| format!(", {}", r.rsplit('/').next().unwrap_or(r))))).collect();
    format!(
        "bnet-client {version}{}\nOS: {os}\nKernel: {kernel}\nDesktop: {} ({}), display {}, wayland {}\nGames: {}",
        if appimage { " (AppImage)" } else { "" },
        env("XDG_CURRENT_DESKTOP"),
        env("XDG_SESSION_TYPE"),
        env("DISPLAY"),
        env("WAYLAND_DISPLAY"),
        if games.is_empty() { "none".to_string() } else { games.join(", ") },
    )
}

/// The log files of a folder, the newest lines of each, in the order they help most.
fn read_logs(dir: &Path, lines: usize) -> Vec<(String, String)> {
    let mut files: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| n.ends_with(".log")).collect();
    let rank = |n: &String| ["launcher.log", "crash.log", "login-webview.log", "helper.log", "chat.log"].iter().position(|f| f == n).unwrap_or(10);
    files.sort_by_key(|n| (rank(n), n.clone()));
    files
        .into_iter()
        .filter_map(|n| {
            let text = std::fs::read_to_string(dir.join(&n)).ok()?;
            let all: Vec<&str> = text.lines().collect();
            let tail = all[all.len().saturating_sub(lines)..].join("\n");
            (!tail.trim().is_empty()).then_some((n, tail))
        })
        .collect()
}

pub struct Report {
    /// Everything, for the clipboard and the saved file.
    pub full: String,
    /// What fits in the link of the new issue.
    pub body: String,
}

/// Builds the report from the logs in `dir`; `scrub` is applied to every piece before it is kept.
pub fn build(dir: &Path, system: &str, scrub: &Scrubber, link_budget: usize) -> Report {
    let system = scrub.scrub(system);
    let logs: Vec<(String, String)> = read_logs(dir, 150).into_iter().map(|(n, t)| (n, scrub.scrub(&t))).collect();
    let mut full = format!("{system}\n");
    for (name, text) in &logs {
        full.push_str(&format!("\n===== {name} =====\n{text}\n"));
    }
    let intro = "**What happened?**\n\n\n\n**System**\n```\n";
    let mut body = format!("{intro}{system}\n```\n");
    let fixed = url_encode(&body).len() + 200;
    let mut left = link_budget.saturating_sub(fixed);
    if !logs.is_empty() {
        body.push_str("\n**Log** (names and folders replaced; the whole log is in the clipboard, paste it below if it is asked for)\n```\n");
        let mut remaining = logs.len();
        for (name, text) in &logs {
            let share = left / remaining;
            remaining -= 1;
            let part = tail_within(text, share.saturating_sub(url_encode(name).len() + 20));
            if part.is_empty() {
                continue;
            }
            let piece = format!("# {name}\n{part}\n");
            left = left.saturating_sub(url_encode(&piece).len());
            body.push_str(&piece);
        }
        body.push_str("```\n");
    }
    Report { full, body }
}

/// The address that opens a new issue with the text filled in.
pub fn issue_url(repo: &str, body: &str) -> String {
    format!("{repo}/issues/new?body={}", url_encode(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            home: Some("/home/alice".into()),
            user: Some("alice".into()),
            host: Some("ragnarok".into()),
            places: vec![("/mnt/ssd/Games/World of Warcraft".into(), "<game folder>"), ("/mnt/ssd/prefixes/bnet".into(), "<wine prefix>")],
            names: vec!["Alice".into(), "Brom".into(), "Xo".into()],
            numbers: vec!["424242".into()],
        }
    }

    #[test]
    fn nothing_personal_is_left_and_the_rest_is_kept() {
        let s = Scrubber::new(&facts());
        let text = "start 0.1.8, session wayland, display :0\n\
            opened /mnt/ssd/Games/World of Warcraft/_retail_/Wow.exe in /mnt/ssd/prefixes/bnet/drive_c\n\
            config /home/alice/.config/bnet-client/config.toml and /home/alice/Documents/notes.txt\n\
            Alice#1234 whispered Brom; mail alice@example.com on ragnarok as alice (account 424242)\n\
            token EU-0123456789abcdef0123456789abcdef-424242 and ST=EU-deadbeef&x=1\n\
            device 0f8fad5b-d9cb-469f-a165-70867728950e from 192.168.1.20, build 12.1.7.71586, webkit 2.50.4\n\
            C:\\users\\steamuser\\AppData and Z:\\mnt\\ssd\\Games\\x\\Wow.exe\n\
            https://eu.battle.net/login/en/?externalChallenge=login&app=app libwebkit in /usr/lib/x86_64/libx.so";
        let out = s.scrub(text);
        for secret in ["alice", "Alice", "Brom", "ragnarok", "424242", "example.com", "0123456789abcdef", "deadbeef", "0f8fad5b", "192.168", "steamuser", "Documents", "ssd", "prefixes", "World of Warcraft"] {
            assert!(!out.contains(secret), "{secret} is still there:\n{out}");
        }
        for kept in [
            "start 0.1.8, session wayland, display :0",
            "<game folder>/_retail_/Wow.exe",
            "<wine prefix>/drive_c",
            "~/.config/bnet-client/config.toml",
            "<folder>/notes.txt",
            "<battletag> whispered <name>",
            "<email>",
            "<host>",
            "<user>",
            "<account id>",
            "build 12.1.7.71586, webkit 2.50.4",
            "https://eu.battle.net/login/en/?externalChallenge=login&app=app",
            "/usr/lib/x86_64/libx.so",
            "Z:\\<folder>\\Wow.exe",
        ] {
            assert!(out.contains(kept), "{kept} is gone:\n{out}");
        }
    }

    #[test]
    fn folders_with_spaces_go_whole_and_the_text_around_stays() {
        let s = Scrubber::new(&facts());
        let out = s.scrub("could not read /home/alice/Games/Battle Net Games/prefix/drive_c/users/steamuser/token for x\nopened /mnt/a/b/c.exe in /mnt/a/b and done");
        assert_eq!(out, "could not read <folder>/token for x\nopened <folder>/c.exe in <folder>/b and done");
    }

    #[test]
    fn short_names_are_left_alone_and_words_are_not_cut_in_half() {
        let s = Scrubber::new(&facts());
        // "Xo" is too short to hide safely; "Bromine" is not "Brom".
        assert_eq!(s.scrub("Xo met Bromine"), "Xo met Bromine");
    }

    #[test]
    fn the_link_holds_the_newest_lines_within_its_budget() {
        let dir = tempfile::tempdir().unwrap();
        let many: String = (0..400).map(|i| format!("2026-12-19 12:00:00 line number {i} of alice's log\n")).collect();
        std::fs::write(dir.path().join("launcher.log"), &many).unwrap();
        std::fs::write(dir.path().join("chat.log"), "online\n").unwrap();
        std::fs::write(dir.path().join("empty.log"), "").unwrap();
        std::fs::write(dir.path().join("login-wow.json"), "{\"key\":\"secret\"}").unwrap();
        let s = Scrubber::new(&facts());
        let r = build(dir.path(), "bnet-client 0.1.8\nOS: Test", &s, 4000);
        assert!(r.full.contains("line number 399") && r.full.contains("line number 250") && !r.full.contains("line number 249"), "150 lines of each file");
        assert!(!r.full.contains("alice") && !r.full.contains("secret") && !r.full.contains("empty.log"));
        let url = issue_url("https://github.com/x/y", &r.body);
        assert!(url.len() <= 4300, "{}", url.len());
        assert!(r.body.contains("line number 399") && !r.body.contains("line number 100"), "the newest lines go in the link");
        assert!(r.body.contains("online") && r.body.contains("OS: Test"));
    }

    #[test]
    fn encoding_keeps_unreserved_bytes_only() {
        assert_eq!(url_encode("a b/ü~"), "a%20b%2F%C3%BC~");
    }
}
