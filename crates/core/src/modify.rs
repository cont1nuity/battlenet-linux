//! Changing what is installed of a game: its languages and optional packages.
use crate::config::Game;
use crate::fresh::{self, FileSizes, Package, in_language, is_locale};
use crate::install::Install;
use crate::select::OPTIONAL_KIND;
use anyhow::{Result, bail};
use bnet_tact::config::BuildConfig;
use bnet_ngdp::buildinfo::tag_groups;
use std::path::Path;

/// The languages whose `kind` ("text" or "speech") `.build.info` tags name. Not every game tells the two apart.
pub fn locales_in(tags: &str, kind: &str) -> Vec<String> {
    let mut found = Vec::new();
    for g in tag_groups(tags) {
        if g.iter().any(|t| t == kind) || !g.iter().any(|t| t == "text" || t == "speech") {
            found.extend(g.into_iter().filter(|t| is_locale(t)));
        }
    }
    found.sort();
    found.dedup();
    found
}

/// What can be changed about an installed game, and how large each choice is.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Content {
    /// The languages it comes in; none if it cannot be chosen.
    pub locales: Vec<String>,
    pub packages: Vec<Package>,
    /// The installed `.build.info` tags.
    pub tags: String,
    /// The version all this is about.
    pub version: String,
    pub files: FileSizes,
}

impl Content {
    /// With `installed` about the build that is installed, whose list of files is on the disk, else about the newest one.
    pub async fn fetch(game: &Game, installed: bool) -> Result<Self> {
        let inst = Install::open(&game.root)?;
        let row = inst.row(&game.product)?;
        if row.build_key.is_empty() {
            bail!("the install has to finish first");
        }
        let mut remote = fresh::fetch_remote(&game.region, &game.product).await?;
        let info = fresh::product_info(&remote).await?;
        if installed && remote.version.build_config != row.build_key {
            remote.bc = installed_build(&game.root.join(&info.storage), &row.build_key)?;
            remote.version.versions_name.clone_from(&row.version);
        }
        let files = FileSizes::fetch(&remote, &info, Some(&game.root), Some(&row.tags)).await?;
        let mut locales = fresh::offered_locales(info.locales, &files.tags);
        let installed = [locales_in(&row.tags, "text"), locales_in(&row.tags, "speech")].concat();
        if installed.is_empty() {
            locales.clear();
        }
        for l in installed {
            if !locales.contains(&l) {
                locales.push(l);
            }
        }
        let mut packages = info.packages;
        packages.retain(|p| p.tags.iter().all(|t| files.tags.iter().any(|(n, _)| n == t)));
        Ok(Content { locales, packages, tags: row.tags.clone(), version: remote.version.versions_name.clone(), files })
    }

    pub fn save(&self, file: &Path) -> Result<()> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Ok(std::fs::write(file, serde_json::to_vec(self)?)?)
    }

    /// What was saved the last time, with the tags `game` has now. What of it is on the disk may have changed since.
    pub fn saved(file: &Path, game: &Game) -> Option<Self> {
        let mut c: Self = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
        let inst = Install::open(&game.root).ok()?;
        let row = inst.row(&game.product).ok().filter(|r| !r.build_key.is_empty())?;
        c.tags.clone_from(&row.tags);
        Some(c)
    }

    /// Whether this still holds for `game`; `newest` is the version the servers have, if known.
    pub fn is_current(&self, game: &Game, newest: Option<&str>) -> bool {
        newest.is_none_or(|v| v == self.version)
            && Install::open(&game.root).is_ok_and(|i| i.row(&game.product).is_ok_and(|r| r.tags == self.tags))
    }

    fn kind(&self, tag: &str) -> u16 {
        self.files.tags.iter().find(|(n, _)| n == tag).map_or(0, |(_, k)| *k)
    }

    /// Whether `tags` install the package. A kind of content they say nothing about is installed whole, unless it is optional.
    pub fn has(&self, tags: &str, package: &Package) -> bool {
        let groups = tag_groups(tags);
        let names = |f: &dyn Fn(&str) -> bool| groups.iter().flatten().any(|t| f(t));
        package.tags.iter().all(|t| {
            let kind = self.kind(t);
            names(&|n| n == t) || (kind & OPTIONAL_KIND == 0 && !names(&|n| self.kind(n) == kind))
        })
    }

    /// The `.build.info` tags for these languages, with `text` and `speech` the ones the game starts in, and these packages
    /// (by id). What is not asked to change stays as it is. None if a kind of content would lose its last part.
    pub fn tags_for(&self, languages: &[String], text: &str, speech: &str, packages: &[String]) -> Option<String> {
        let bare = |t: &str| t.trim_end_matches('?').to_string();
        let mut groups: Vec<Vec<String>> = self.tags.split(':').map(|g| g.split_whitespace().map(String::from).collect()).collect();
        if let Some(like) = groups.iter().find(|g| g.iter().any(|t| is_locale(&bare(t)))).map(|g| g.join(" ")) {
            groups.retain_mut(|g| {
                let any = |g: &[String]| g.iter().any(|t| is_locale(&bare(t)));
                let had = any(g);
                g.retain(|t| !is_locale(&bare(t)) || languages.contains(&bare(t)));
                !had || any(g)
            });
            let installed = [("text", text), ("speech", speech)].map(|(kind, first)| (kind, first, locales_in(&self.tags, kind)));
            for l in languages {
                let new = !installed.iter().any(|(_, _, i)| i.contains(l));
                for (kind, first, i) in &installed {
                    // One that is installed only as text or only spoken stays so until the other is asked for.
                    if !i.contains(l) && (new || l == first) {
                        groups.push(in_language(&like, l, kind).split(' ').map(String::from).collect());
                    }
                }
            }
        }
        for p in &self.packages {
            let want = packages.contains(&p.id);
            if want == self.has(&self.tags, p) {
                continue;
            }
            for t in &p.tags {
                let kind = self.kind(t);
                for g in &mut groups {
                    g.retain(|n| bare(n) != *t);
                    if want {
                        g.push(t.clone());
                    }
                }
                // Naming none of a kind means all of it, so what is left of it has to be named.
                if !want && kind & OPTIONAL_KIND == 0 && !groups.iter().flatten().any(|n| self.kind(&bare(n)) == kind) {
                    let left_out = |n: &String| self.packages.iter().any(|p| !packages.contains(&p.id) && p.tags.contains(n));
                    let rest: Vec<String> = self.files.tags.iter().filter(|(n, k)| *k == kind && !left_out(n)).map(|(n, _)| n.clone()).collect();
                    if rest.is_empty() {
                        return None;
                    }
                    groups.iter_mut().for_each(|g| g.extend(rest.iter().cloned()));
                }
            }
        }
        Some(groups.iter().map(|g| g.join(" ")).collect::<Vec<_>>().join(":"))
    }
}

/// The build configuration a game keeps next to its files.
fn installed_build(storage: &Path, key: &str) -> Result<BuildConfig> {
    let (Some(a), Some(b)) = (key.get(..2), key.get(2..4)) else { bail!("no build key: {key}") };
    Ok(BuildConfig::parse(&std::fs::read_to_string(storage.join("config").join(a).join(b).join(key))?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn content(tags: &str, manifest: &[(&str, u16)], packages: &[(&str, &str)], files: &[(&str, u64, u64)]) -> Content {
        let manifest_tags: Vec<_> = manifest.iter().map(|(n, k)| (n.to_string(), *k)).collect();
        let set = |has: &str| manifest_tags.iter().map(|(n, _)| strings(has).contains(n)).collect();
        Content {
            locales: vec![],
            packages: packages.iter().map(|(id, tags)| Package { id: id.to_string(), title: String::new(), tags: strings(tags), default_checked: false }).collect(),
            tags: tags.into(),
            version: String::new(),
            files: FileSizes { sizes: files.iter().map(|(has, all, missing)| (set(has), (*all, *missing))).collect(), tags: manifest_tags },
        }
    }

    #[test]
    fn what_is_known_holds_until_the_version_or_the_installed_tags_change() {
        let d = tempfile::tempdir().unwrap();
        let build_info = |tags: &str| {
            let header = "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0";
            std::fs::write(d.path().join(".build.info"), format!("{header}\neu|1|aa|bb||p|h|s|{tags}|1.0||fenris\n")).unwrap();
        };
        build_info("Windows enUS");
        let game: Game = toml::from_str(&format!("product = 'fenris'\nregion = 'eu'\nroot = '{}'", d.path().display())).unwrap();
        let c = Content { version: "1.0".into(), ..content("Windows enUS", &[], &[], &[]) };
        assert!(c.is_current(&game, Some("1.0")) && c.is_current(&game, None));
        assert!(!c.is_current(&game, Some("1.1")), "there is a newer version");
        build_info("Windows deDE");
        assert!(!c.is_current(&game, Some("1.0")), "something else is installed now");

        let file = d.path().join("cache/fenris.json");
        assert!(Content::saved(&file, &game).is_none());
        let c = content("Windows enUS", &[("enUS", 1), ("deDE", 1)], &[], &[("enUS", 5, 0), ("deDE", 7, 7)]);
        c.save(&file).unwrap();
        let saved = Content::saved(&file, &game).unwrap();
        assert_eq!((saved.tags.as_str(), saved.files.size("deDE")), ("Windows deDE", (7, 7)), "the sizes as saved, the tags as installed");
    }

    #[test]
    fn languages_are_added_and_dropped_and_the_rest_stays() {
        let c = content("Windows EU? enUS speech?:Windows EU? enUS text?", &[], &[], &[]);
        let tags = |l: &str, text: &str, speech: &str| c.tags_for(&strings(l), text, speech, &[]).unwrap();
        assert_eq!(tags("enUS", "enUS", "enUS"), c.tags);
        assert_eq!(tags("enUS deDE", "enUS", "enUS"), format!("{}:Windows EU? deDE text:Windows EU? deDE speech", c.tags));
        assert_eq!(tags("frFR", "frFR", "frFR"), "Windows EU? frFR text:Windows EU? frFR speech");

        // Installed as text only: that is no change, until it is to be spoken too.
        let c = content("Windows enUS speech text:Windows deDE text", &[], &[], &[]);
        assert_eq!(c.tags_for(&strings("enUS deDE"), "deDE", "enUS", &[]).unwrap(), c.tags);
        assert_eq!(c.tags_for(&strings("enUS deDE"), "deDE", "deDE", &[]).unwrap(), format!("{}:Windows deDE speech", c.tags));

        for whole in ["Windows enUS", "Windows"] {
            let c = content(whole, &[], &[], &[]);
            assert_eq!(c.tags_for(&strings("enUS"), "enUS", "enUS", &[]).unwrap(), whole, "text and speech are one, or there is no language");
        }
        assert_eq!(locales_in("Windows enUS", "speech"), ["enUS"]);
    }

    #[test]
    fn leaving_out_high_resolution_asks_for_the_low_one() {
        let manifest = [("Windows", 1), ("hires", 3), ("lowres", 3), ("enUS", 5)];
        let files = [("Windows enUS hires lowres", 90, 0), ("Windows enUS hires", 80, 0), ("Windows enUS lowres", 5, 5)];
        for (now, less) in [("Windows hires? enUS", "Windows enUS lowres"), ("Windows enUS", "Windows enUS lowres"), ("Windows hires lowres enUS", "Windows lowres enUS")] {
            let c = content(now, &manifest, &[("hd", "hires")], &files);
            assert!(c.has(now, &c.packages[0]) && !c.has(less, &c.packages[0]), "{now}");
            assert_eq!(c.tags_for(&strings("enUS"), "enUS", "enUS", &strings("hd")).unwrap(), now);
            assert_eq!(c.tags_for(&strings("enUS"), "enUS", "enUS", &[]).unwrap(), less);
            assert_eq!(c.files.size(less), (95, 5));
        }
        let c = content("Windows enUS lowres", &manifest, &[("hd", "hires")], &files);
        let more = c.tags_for(&strings("enUS"), "enUS", "enUS", &strings("hd")).unwrap();
        assert_eq!((more.as_str(), c.files.size(&more)), ("Windows enUS lowres hires", (175, 5)));
    }

    #[test]
    fn optional_textures_are_added_and_parts_cannot_all_go() {
        let c = content("Windows enUS", &[("Windows", 1), ("enUS", 3), ("HighRes", 0x4000)], &[("hd", "HighRes")], &[("Windows enUS", 20, 0), ("Windows enUS HighRes", 60, 60)]);
        assert!(!c.has(&c.tags, &c.packages[0]));
        let more = c.tags_for(&strings("enUS"), "enUS", "enUS", &strings("hd")).unwrap();
        assert_eq!((more.as_str(), c.files.size(&c.tags), c.files.size(&more)), ("Windows enUS HighRes", (20, 0), (80, 60)));

        let c = content("Windows", &[("Windows", 1), ("sp", 4), ("mp", 4)], &[("campaign", "sp"), ("multiplayer", "mp")], &[]);
        assert_eq!(c.tags_for(&[], "", "", &strings("multiplayer")).unwrap(), "Windows mp");
        assert_eq!(c.tags_for(&[], "", "", &[]), None);
    }
}
