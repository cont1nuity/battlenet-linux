//! The download queue's rules, kept free of threads and the UI so they can be tested.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bnet_core::config::{DownloadKind, Game, Partial};

/// The folder as a comparable key, so two games in one folder are noticed.
pub(crate) fn folder_key(root: &Path) -> PathBuf {
    std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

/// Nothing is at `root`, or an empty folder.
pub(crate) fn is_empty(root: &Path) -> bool {
    match std::fs::read_dir(root) {
        Ok(mut d) => d.next().is_none(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// `root` holds the unfinished install of `product` and no other version, nor what an uninstalled one left (settings, addons).
pub(crate) fn only_unfinished(root: &Path, product: &str) -> bool {
    bnet_core::install::Install::open(root).is_ok_and(|i| matches!(&i.info.rows[..], [r] if r.product == product && r.build_key.is_empty()) && i.flavors().iter().all(|(_, p)| p == product))
}

/// Whether one of `folders` is `dir` or lies in it.
pub(crate) fn any_in<'a>(dir: &Path, mut folders: impl Iterator<Item = &'a PathBuf>) -> bool {
    let dir = folder_key(dir);
    folders.any(|f| folder_key(f).starts_with(&dir))
}

/// Deletes `root` with everything in it, but not what links in it lead to.
pub(crate) fn clear(root: &Path) -> std::io::Result<()> {
    for e in std::fs::read_dir(root)? {
        let e = e?;
        if e.file_type()?.is_dir() { std::fs::remove_dir_all(e.path())? } else { std::fs::remove_file(e.path())? }
    }
    // A folder that cannot go (a drive's own folder, a link) may stay behind empty.
    let _ = std::fs::remove_dir(root);
    Ok(())
}

/// What the scheduler looks at.
pub(crate) struct World<'a> {
    pub queue: &'a [String],
    /// Downloads with a live thread, oldest start first (stopping ones included).
    pub running: &'a [String],
    pub stopping: &'a [String],
    /// `None` for a game no longer in the config.
    pub folder: &'a dyn Fn(&str) -> Option<PathBuf>,
    /// Folders of running games.
    pub playing: &'a [PathBuf],
    /// "Pause while playing" is on and some game runs.
    pub hold_all: bool,
    /// Started with start now, so exempt from `hold_all`.
    pub forced: &'a [String],
    pub cap: usize,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    pub start: Vec<String>,
    pub stop: Vec<String>,
}

fn has(list: &[String], name: &str) -> bool {
    list.iter().any(|n| n == name)
}

pub(crate) fn schedule(w: &World) -> Plan {
    let cap = w.cap.max(1);
    let mut plan = Plan::default();
    if w.hold_all {
        plan.stop = w.running.iter().filter(|n| !has(w.stopping, n) && !has(w.forced, n)).cloned().collect();
    }
    let mut used: Vec<PathBuf> = w.running.iter().filter_map(|n| (w.folder)(n)).collect();
    for name in w.queue {
        if w.running.len() + plan.start.len() >= cap {
            break;
        }
        if has(w.running, name) || (w.hold_all && !has(w.forced, name)) {
            continue;
        }
        let Some(folder) = (w.folder)(name) else { continue };
        if w.playing.contains(&folder) || used.contains(&folder) {
            continue;
        }
        used.push(folder);
        plan.start.push(name.clone());
    }
    plan
}

/// The start-nows other than `name` that wait for their turn. One that is stopping waits too: it was started again
/// before its thread ended.
fn waiting_start_nows<'a>(name: &str, w: &World<'a>) -> impl Iterator<Item = &'a String> {
    let World { queue, running, stopping, forced, .. } = *w;
    queue.iter().filter(move |n| *n != name && has(forced, n) && (!has(running, n) || has(stopping, n)))
}

/// The running downloads that must stop for `name` to start now: the one in its folder, and the newest others until
/// there is room for `name` and for the start-nows still waiting. One already stopping makes its room anyway.
pub(crate) fn displaced_by(name: &str, w: &World) -> Vec<String> {
    let Some(folder) = (w.folder)(name).filter(|f| !w.playing.contains(f)) else { return Vec::new() };
    let live = w.running.iter().filter(|n| *n != name && !has(w.stopping, n));
    let (mut out, mut others): (Vec<String>, Vec<String>) = live.cloned().partition(|n| (w.folder)(n).as_ref() == Some(&folder));
    // By folder, as versions sharing one take turns.
    let waiting: BTreeSet<PathBuf> = waiting_start_nows(name, w).filter_map(|n| (w.folder)(n)).filter(|f| *f != folder && !w.playing.contains(f)).collect();
    while 1 + others.len() + waiting.len() > w.cap.max(1)
        && let Some(newest) = others.pop()
    {
        out.push(newest);
    }
    out
}

/// The queue once `displaced` step back for `name`, which is in it already: behind it and the start-nows still
/// waiting, so those get the freed places first.
pub(crate) fn step_back(name: &str, displaced: &[String], w: &World) -> Vec<String> {
    let (back, mut q): (Vec<String>, Vec<String>) = w.queue.iter().cloned().partition(|n| has(displaced, n));
    let waiting: Vec<&String> = waiting_start_nows(name, w).collect();
    let at = q.iter().rposition(|n| n == name || waiting.contains(&n)).map_or(0, |i| i + 1);
    q.splice(at..at, back);
    q
}

/// Queue `name` (once) at the front or back, and make its record live again.
pub(crate) fn enqueue(q: &mut Vec<String>, d: &mut BTreeMap<String, Partial>, name: &str, kind: DownloadKind, front: bool) {
    let p = d.entry(name.to_string()).or_insert_with(|| Partial { kind, held: false, error: None, build: String::new(), full: 0, done: 0, started: 0 });
    p.kind = kind;
    p.held = false;
    p.error = None;
    q.retain(|n| n != name);
    if front {
        q.insert(0, name.to_string());
    } else {
        q.push(name.to_string());
    }
}

/// Take `name` out of the queue and keep its partial, so it stays put until resumed.
pub(crate) fn hold(q: &mut Vec<String>, d: &mut BTreeMap<String, Partial>, name: &str, error: Option<String>) {
    q.retain(|n| n != name);
    if let Some(p) = d.get_mut(name) {
        p.held = true;
        p.error = error;
    }
}

/// Queue the downloads again that stopped with an error; those the user paused stay paused.
pub(crate) fn retry_failed(q: &mut Vec<String>, d: &mut BTreeMap<String, Partial>) {
    let failed: Vec<(String, DownloadKind)> = d.iter().filter(|(_, p)| p.held && p.error.is_some()).map(|(n, p)| (n.clone(), p.kind)).collect();
    for (name, kind) in failed {
        enqueue(q, d, &name, kind, false);
    }
}

pub(crate) fn finished(q: &mut Vec<String>, d: &mut BTreeMap<String, Partial>, name: &str) {
    q.retain(|n| n != name);
    d.remove(name);
}

/// Move `name` to index `to` among the waiting entries; running ones keep their places.
pub(crate) fn move_waiting(q: &mut [String], running: &[String], name: &str, to: usize) {
    let mut waiting: Vec<String> = q.iter().filter(|n| !has(running, n)).cloned().collect();
    let Some(from) = waiting.iter().position(|n| n == name) else { return };
    let item = waiting.remove(from);
    waiting.insert(to.min(waiting.len()), item);
    let mut waiting = waiting.into_iter();
    for slot in q.iter_mut().filter(|n| !has(running, n)) {
        *slot = waiting.next().expect("same count of waiting entries");
    }
}

/// Whether an install chosen in the launcher is not done yet, which only looks like an old version.
pub(crate) fn begun(g: &Game, p: Option<&Partial>) -> bool {
    g.install.is_some() && p.is_some_and(|p| p.kind == DownloadKind::Install)
}

/// Brings what is saved about a game in line with a check that found it not installed; true when that changed something.
pub(crate) fn not_installed(g: &mut Game, p: Option<&mut Partial>, unlisted: bool) -> bool {
    if p.as_ref().is_some_and(|p| p.kind == DownloadKind::Install) {
        return false;
    }
    if !unlisted {
        // No install is under way: the folder and the prefix are no longer only what one put there.
        let Some(c) = g.install.as_mut().filter(|c| c.own_folder || c.own_prefix) else { return false };
        (c.own_folder, c.own_prefix) = (false, false);
        return true;
    }
    // Without its entry in `.build.info` only an install can bring it up to date, with the languages it has now.
    let mut changed = g.install.take().is_some();
    if let Some(p) = p {
        (p.kind, p.full, p.done) = (DownloadKind::Install, 0, 0);
        // It may have failed for the missing entry only; one the user paused stays paused.
        p.held &= p.error.take().is_none();
        changed = true;
    }
    changed
}

/// Text and speech of a download when `tags` are installed beside it. A WoW folder may no longer say which languages it has.
pub(crate) fn locales(game: &Game, tags: &str) -> (String, String) {
    if !tags.is_empty() || !game.product.starts_with("wow") {
        return bnet_core::login::locales_with(game, tags);
    }
    let all = ["enUS", "koKR", "frFR", "deDE", "zhCN", "esES", "zhTW", "esMX", "ruRU", "ptBR", "itIT"].map(String::from);
    let of = |picked: &Option<String>| picked.clone().unwrap_or_else(|| bnet_core::fresh::default_locale(&all));
    (of(&game.locale), of(&game.speech))
}

/// Note the build being downloaded; a different one makes the partial worthless.
pub(crate) fn new_build(d: &mut BTreeMap<String, Partial>, name: &str, build: &str) -> bool {
    let Some(p) = d.get_mut(name) else { return false };
    let reset = !p.build.is_empty() && p.build != build;
    if reset {
        p.full = 0;
        p.done = 0;
        p.held = false;
        p.error = None;
    }
    p.build = build.to_string();
    reset
}

/// New `(full, done)` from the bytes still to fetch and those done in this run.
pub(crate) fn overall(full: u64, remaining: u64, done_now: u64) -> (u64, u64) {
    let full = full.max(remaining);
    (full, (full - remaining + done_now).min(full))
}

/// The place in the Available list, before the title: paused ones on top, the last started first, then the updates.
pub(crate) fn rank(paused: bool, p: Option<&Partial>) -> (bool, Reverse<u64>) {
    (!paused, Reverse(p.filter(|_| paused).map_or(0, |p| p.started)))
}

pub(crate) fn prune(q: &mut Vec<String>, d: &mut BTreeMap<String, Partial>, exists: impl Fn(&str) -> bool) {
    q.retain(|n| exists(n));
    d.retain(|n, _| exists(n));
}

#[cfg(test)]
mod tests {
    use super::*;
    use bnet_core::config::InstallChoice;

    #[test]
    fn a_version_the_official_launcher_dropped_is_installed_anew() {
        let part = |kind, full| Partial { kind, held: false, error: None, build: String::new(), full, done: full / 2, started: 0 };
        let choice = InstallChoice { locale: "frFR".into(), speech: None, skip: Some(vec!["HighRes".into()]), own_folder: true, own_prefix: true };
        let mut g = Game { install: Some(choice.clone()), ..crate::controller::account_game("eu".into()) };

        // A real install keeps everything.
        let mut p = part(DownloadKind::Install, 10);
        assert!(!not_installed(&mut g, Some(&mut p), true) && g.install.is_some() && p.full == 10);

        // Older launchers kept the choice after the install was done.
        assert!(begun(&g, Some(&part(DownloadKind::Install, 0))) && !begun(&g, None) && !begun(&g, Some(&part(DownloadKind::Update, 10))));
        assert!(!begun(&crate::controller::account_game("eu".into()), Some(&part(DownloadKind::Install, 10))), "an old version that is brought up to date");

        // An update cannot work without the entry, and the old choice says nothing about the files there now.
        let mut p = Partial { held: true, error: Some("no entry".into()), ..part(DownloadKind::Update, 10) };
        assert!(not_installed(&mut g, Some(&mut p), true));
        assert_eq!((p.kind, p.full, p.done, p.held, p.error, g.install.is_none()), (DownloadKind::Install, 0, 0, false, None, true));
        assert!(!not_installed(&mut g, None, true), "nothing left to change");

        // Nothing there at all: the choice stays, the folder and prefix are not only the launcher's any more.
        g.install = Some(choice);
        assert!(not_installed(&mut g, None, false) && !not_installed(&mut g, None, false));
        assert!(g.install.as_ref().is_some_and(|c| c.locale == "frFR" && !c.own_folder && !c.own_prefix));
    }

    #[test]
    fn a_wow_folder_without_languages_gets_the_chosen_ones() {
        let mut game = Game { product: "wow_beta".into(), locale: Some("deDE".into()), speech: Some("frFR".into()), ..crate::controller::account_game("eu".into()) };
        assert_eq!(locales(&game, ""), ("deDE".into(), "frFR".into()));
        let tags = "Windows enUS speech?:Windows enUS text?";
        assert_eq!(locales(&game, tags), ("enUS".into(), "enUS".into()), "only what is there");
        game.product = "fenris".into();
        assert_eq!(locales(&game, ""), bnet_core::login::locales_with(&game, ""), "other games have other languages");
        assert_ne!(locales(&game, "").0, "deDE");
    }

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    /// `"wow"` and `"wow classic"` share a folder.
    fn folder_of(n: &str) -> Option<PathBuf> {
        Some(PathBuf::from(format!("/g/{}", n.split(' ').next().unwrap())))
    }

    #[allow(clippy::too_many_arguments)]
    fn plan(queue: &[&str], running: &[&str], stopping: &[&str], playing: &[&str], hold_all: bool, forced: &[&str], cap: usize) -> (Plan, Vec<String>) {
        let (queue, running, stopping, forced) = (v(queue), v(running), v(stopping), v(forced));
        let playing: Vec<PathBuf> = playing.iter().map(PathBuf::from).collect();
        let w = World { queue: &queue, running: &running, stopping: &stopping, folder: &folder_of, playing: &playing, hold_all, forced: &forced, cap };
        (schedule(&w), displaced_by("wow", &w))
    }

    #[test]
    fn only_a_folder_with_nothing_but_the_unfinished_install_is_deleted() {
        let d = std::env::temp_dir().join(format!("bnet-empty-{}", std::process::id()));
        let (root, outside) = (d.join("game"), d.join("outside"));
        assert!(is_empty(&root), "a folder that is not there yet");
        std::fs::create_dir_all(root.join("Data/data")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("mine"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        assert!(!is_empty(&root));
        let head = "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|IM Size!DEC:4|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Armadillo!STRING:0|Last Activated!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0";
        let info = |rows: &[(&str, &str)]| {
            let rows: String = rows.iter().map(|(key, product)| format!("eu|1|{key}|bb||0|tpr/x|h|s|tags||t|1.0||{product}\n")).collect();
            std::fs::write(root.join(".build.info"), format!("{head}\n{rows}")).unwrap();
        };

        assert!(!only_unfinished(&root, "s2"), "no install at all");
        info(&[("", "s2")]);
        assert!(only_unfinished(&root, "s2"));
        info(&[("", "s2"), ("ab", "s1")]);
        assert!(!only_unfinished(&root, "s2"), "another version");
        info(&[("ab", "s2")]);
        assert!(!only_unfinished(&root, "s2"), "finished");
        info(&[("", "s2")]);
        std::fs::create_dir_all(root.join("_x_")).unwrap();
        std::fs::write(root.join("_x_/.flavor.info"), "Product Flavor!STRING:0\ns1\n").unwrap();
        assert!(!only_unfinished(&root, "s2"), "another version, which the list leaves out");

        assert!(!any_in(&root, [d.join("game two"), d.clone()].iter()), "neighbours and the folder around it do not count");
        assert!(any_in(&root, [root.join("prefix")].iter()));
        assert!(any_in(&root, [d.join("outside/../game")].iter()), "the same folder, written another way");

        clear(&root).unwrap();
        assert!(!root.exists() && d.is_dir());
        assert!(outside.join("mine").exists(), "what a link leads to stays");
        let link = d.join("linked");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        clear(&link).unwrap();
        assert!(outside.is_dir() && is_empty(&link), "a linked folder is only emptied");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn paused_downloads_are_listed_first_and_the_last_started_on_top() {
        let at = |started| Partial { kind: DownloadKind::Install, held: true, error: None, build: String::new(), full: 0, done: 0, started };
        let (old, new) = (at(1), at(2));
        let mut list = [("a", false, None), ("b", false, Some(&new)), ("c", true, None), ("d", true, Some(&old)), ("e", true, Some(&new))];
        list.sort_by_key(|(title, paused, p)| (rank(*paused, *p), *title));
        assert_eq!(list.map(|l| l.0), ["e", "d", "c", "a", "b"]);
    }

    #[test]
    fn one_folder_runs_one_download() {
        let (p, _) = plan(&["wow", "wow classic", "d4"], &[], &[], &[], false, &[], 2);
        assert_eq!(p.start, v(&["wow", "d4"]));
    }

    #[test]
    fn the_cap_counts_stopping_downloads() {
        let (p, _) = plan(&["d4", "ow", "sc"], &["d4"], &["d4"], &[], false, &[], 2);
        assert_eq!(p.start, v(&["ow"]));
    }

    #[test]
    fn start_now_waits_for_the_displaced_download() {
        let (p, _) = plan(&["wow classic", "wow"], &["wow"], &["wow"], &[], false, &[], 3);
        assert!(p.start.is_empty());
    }

    #[test]
    fn a_playing_folder_is_never_started() {
        let (p, _) = plan(&["wow classic", "d4"], &[], &[], &["/g/wow"], false, &[], 3);
        assert_eq!(p.start, v(&["d4"]));
    }

    #[test]
    fn hold_all_stops_all_but_forced() {
        let (p, _) = plan(&["sc"], &["d4", "ow"], &[], &[], true, &["ow"], 5);
        assert_eq!(p.stop, v(&["d4"]));
        assert!(p.start.is_empty());
    }

    #[test]
    fn displaced_by_frees_the_folder_and_the_cap() {
        let queue = v(&[]);
        let running = v(&["d4", "ow"]);
        let w = World { queue: &queue, running: &running, stopping: &[], folder: &folder_of, playing: &[], hold_all: false, forced: &[], cap: 2 };
        assert_eq!(displaced_by("wow", &w), v(&["ow"]));
        let running = v(&["wow"]);
        let w = World { running: &running, ..w };
        assert_eq!(displaced_by("wow classic", &w), v(&["wow"]));
    }

    /// The queue over several clicks, with the controller's steps around the rules.
    #[derive(Default)]
    struct Sim {
        queue: Vec<String>,
        running: Vec<String>,
        stopping: Vec<String>,
        forced: Vec<String>,
        playing: Vec<PathBuf>,
        hold_all: bool,
        cap: usize,
    }

    impl Sim {
        /// `running` are downloading, oldest first, and `waiting` are queued behind them.
        fn new(cap: usize, running: &[&str], waiting: &[&str]) -> Self {
            Sim { queue: v(&[running, waiting].concat()), running: v(running), cap, ..Default::default() }
        }

        fn world(&self) -> World<'_> {
            let Sim { queue, running, stopping, forced, playing, hold_all, cap } = self;
            World { queue, running, stopping, folder: &folder_of, playing, hold_all: *hold_all, forced, cap: *cap }
        }

        fn pump(&mut self) {
            let plan = schedule(&self.world());
            self.stopping.extend(plan.stop);
            self.running.extend(plan.start);
        }

        fn start_now(&mut self, name: &str) -> Vec<String> {
            self.queue.retain(|n| n != name);
            self.queue.insert(0, name.to_string());
            if !has(&self.forced, name) {
                self.forced.push(name.to_string());
            }
            let displaced = displaced_by(name, &self.world());
            self.queue = step_back(name, &displaced, &self.world());
            self.forced.retain(|n| !has(&displaced, n));
            self.stopping.extend(displaced.clone());
            self.pump();
            displaced
        }

        fn pause(&mut self, name: &str) {
            self.queue.retain(|n| n != name);
            self.forced.retain(|n| n != name);
            self.stopping.push(name.to_string());
            self.pump();
        }

        /// A stopped download's thread is gone.
        fn ended(&mut self, name: &str) {
            assert!(has(&self.stopping, name), "{name} was not stopping");
            self.running.retain(|n| n != name);
            self.stopping.retain(|n| n != name);
            self.pump();
        }
    }

    #[test]
    fn two_quick_start_nows_both_run() {
        let mut s = Sim::new(2, &["a", "b"], &["x"]);
        assert_eq!(s.start_now("c"), v(&["b"]));
        assert_eq!(s.start_now("d"), v(&["a"]));
        assert_eq!(s.queue, v(&["d", "c", "a", "b", "x"]));
        s.ended("a");
        assert_eq!(s.running, v(&["b", "d"]));
        s.ended("b");
        assert_eq!(s.running, v(&["d", "c"]));
    }

    #[test]
    fn of_one_folder_the_last_start_now_runs_and_the_one_before_is_next() {
        let mut s = Sim::new(2, &["ow", "wow"], &[]);
        assert_eq!(s.start_now("wow classic"), v(&["wow"]));
        assert!(s.start_now("wow ptr").is_empty());
        assert_eq!(s.queue, v(&["wow ptr", "wow classic", "wow", "ow"]));
        s.ended("wow");
        assert_eq!(s.running, v(&["ow", "wow ptr"]));
    }

    #[test]
    fn a_download_being_paused_makes_the_room() {
        let mut s = Sim::new(2, &["a", "b"], &[]);
        s.pause("b");
        assert!(s.start_now("c").is_empty());
        s.ended("b");
        assert_eq!(s.running, v(&["a", "c"]));
    }

    #[test]
    fn a_lowered_cap_displaces_all_it_takes() {
        let mut s = Sim::new(3, &["a", "b", "c"], &["x"]);
        s.cap = 1;
        assert_eq!(s.start_now("d"), v(&["c", "b", "a"]));
        assert_eq!(s.queue, v(&["d", "a", "b", "c", "x"]));
        for n in ["a", "b", "c"] {
            assert!(!has(&s.running, "d"));
            s.ended(n);
        }
        assert_eq!(s.running, v(&["d"]));
    }

    #[test]
    fn start_now_runs_while_a_game_holds_the_rest() {
        let mut s = Sim::new(2, &[], &["a", "b"]);
        s.hold_all = true;
        s.pump();
        assert!(s.running.is_empty());
        s.start_now("b");
        assert_eq!(s.running, v(&["b"]));
        // Displaced, it is held like the rest.
        s.cap = 1;
        assert_eq!(s.start_now("a"), v(&["b"]));
        assert_eq!(s.forced, v(&["a"]));
    }

    #[test]
    fn the_folder_and_the_cap_are_both_freed() {
        let mut s = Sim::new(2, &["wow", "a", "b"], &[]);
        assert_eq!(s.start_now("wow classic"), v(&["wow", "b"]));
        assert_eq!(s.queue, v(&["wow classic", "wow", "b", "a"]));
    }

    #[test]
    fn start_now_into_a_played_folder_displaces_nothing() {
        let mut s = Sim::new(1, &["a"], &[]);
        s.playing = vec!["/g/wow".into()];
        assert!(s.start_now("wow").is_empty());
        // Nor does it take up room for the next one.
        s.cap = 2;
        assert!(s.start_now("b").is_empty());
        assert_eq!(s.running, v(&["a", "b"]));
    }

    #[test]
    fn a_stopping_download_started_again_counts_as_waiting() {
        let mut s = Sim::new(3, &["a", "b", "c"], &[]);
        assert_eq!(s.start_now("d"), v(&["c"]));
        assert_eq!(s.start_now("c"), v(&["b"]));
        assert_eq!(s.start_now("e"), v(&["a"]));
        for n in ["a", "b", "c"] {
            s.ended(n);
        }
        assert_eq!(s.running, v(&["e", "d", "c"]));
    }

    #[test]
    fn a_paused_keep_game_is_not_requeued_by_a_check() {
        let (mut q, mut d) = (v(&[]), BTreeMap::new());
        enqueue(&mut q, &mut d, "wow", DownloadKind::Update, false);
        hold(&mut q, &mut d, "wow", Some("paused".into()));
        assert!(q.is_empty());
        assert!(d["wow"].held);
        enqueue(&mut q, &mut d, "wow", DownloadKind::Update, false);
        assert!(!d["wow"].held);
        assert_eq!(d["wow"].error, None);
        assert_eq!(q, v(&["wow"]));
        hold(&mut q, &mut d, "none", None);
        assert!(!d.contains_key("none"));
    }

    #[test]
    fn a_failed_download_is_tried_again_and_a_paused_one_is_not() {
        let (mut q, mut d) = (v(&[]), BTreeMap::new());
        for (name, kind, error) in [("wow", DownloadKind::Update, None), ("s2", DownloadKind::Repair, Some("no network".into()))] {
            enqueue(&mut q, &mut d, name, kind, false);
            hold(&mut q, &mut d, name, error);
        }
        retry_failed(&mut q, &mut d);
        assert_eq!(q, v(&["s2"]));
        assert_eq!((d["s2"].kind, d["s2"].held, &d["s2"].error), (DownloadKind::Repair, false, &None));
        assert!(d["wow"].held);
    }

    #[test]
    fn move_waiting_keeps_running_in_place() {
        let mut q = v(&["a", "b", "c", "d"]);
        move_waiting(&mut q, &v(&["b"]), "d", 0);
        assert_eq!(q, v(&["d", "b", "a", "c"]));
    }

    #[test]
    fn a_new_build_releases_a_held_download() {
        let mut d = BTreeMap::new();
        d.insert("wow".to_string(), Partial { kind: DownloadKind::Update, held: true, error: None, build: "1".into(), full: 10, done: 5, started: 0 });
        assert!(new_build(&mut d, "wow", "2"));
        assert!(!d["wow"].held);
        assert_eq!(d["wow"].full, 0);
        assert!(!new_build(&mut d, "wow", "2"));
    }

    #[test]
    fn overall_progress_never_passes_full() {
        assert_eq!(overall(0, 100, 0), (100, 0));
        assert_eq!(overall(100, 40, 10), (100, 70));
        assert_eq!(overall(100, 150, 200), (150, 150));
    }

    #[test]
    fn games_that_no_longer_exist_leave_the_queue() {
        let mut q = v(&["wow", "gone"]);
        let mut d = BTreeMap::new();
        enqueue(&mut q, &mut d, "gone", DownloadKind::Install, false);
        prune(&mut q, &mut d, |n| n != "gone");
        assert_eq!(q, v(&["wow"]));
        assert!(d.is_empty());
    }
}
