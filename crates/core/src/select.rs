//! Tag-based selection shared by the download and install manifests.
use std::collections::BTreeMap;

pub const OPTIONAL_KIND: u16 = 0x4000;

/// Per group of `.build.info` tags and tag kind: the requested tags; and the tags of optional content that was not asked for.
pub struct Wanted {
    pub groups: Vec<BTreeMap<u16, Vec<String>>>,
    pub unwanted: Vec<String>,
}

impl Wanted {
    /// `manifest_tags` are (name, kind) pairs of the manifest, `requested` are the groups of names from `.build.info`.
    pub fn new(manifest_tags: &[(String, u16)], requested: &[Vec<String>]) -> Self {
        let by_kind = |asked: &dyn Fn(&String) -> bool| {
            let mut kinds: BTreeMap<u16, Vec<String>> = BTreeMap::new();
            // Optional content is added when asked for, never required: StarCraft II always asks for `code`, which
            // only its executables carry.
            for (name, kind) in manifest_tags.iter().filter(|(n, k)| k & OPTIONAL_KIND == 0 && asked(n)) {
                kinds.entry(*kind).or_default().push(name.clone());
            }
            kinds
        };
        let anywhere = |n: &String| requested.iter().any(|g| g.contains(n));
        let all = by_kind(&anywhere);
        let mut groups: Vec<_> = requested
            .iter()
            .map(|g| {
                let mut kinds = by_kind(&|n| g.contains(n));
                // A kind only other groups name counts for this one too.
                for (kind, tags) in &all {
                    kinds.entry(*kind).or_insert_with(|| tags.clone());
                }
                kinds
            })
            .collect();
        groups.sort();
        groups.dedup();
        let unwanted = manifest_tags.iter().filter(|(n, k)| k & OPTIONAL_KIND != 0 && !anywhere(n)).map(|(n, _)| n.clone()).collect();
        Self { groups, unwanted }
    }

    /// An entry installs when it matches one tag of every kind of some group and no optional tag that was not asked for.
    pub fn accepts(&self, mut has: impl FnMut(&str) -> bool) -> bool {
        self.groups.iter().any(|g| g.values().all(|tags| tags.iter().any(|t| has(t)))) && !self.unwanted.iter().any(|t| has(t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags() -> Vec<(String, u16)> {
        [("Windows", 1), ("OSX", 1), ("enUS", 3), ("deDE", 3), ("speech", 5), ("text", 5), ("Alternate", 0x4000)]
            .iter()
            .map(|(n, k)| (n.to_string(), *k))
            .collect()
    }

    fn entry(set: &'static [&'static str]) -> impl FnMut(&str) -> bool {
        move |t| set.contains(&t)
    }

    #[test]
    fn one_per_kind_and_optional_excluded() {
        let t = tags();
        let w = Wanted::new(&t, &[vec!["Windows".into(), "enUS".into(), "speech".into(), "text".into(), "acct-DEU".into()]]);
        assert!(w.accepts(entry(&["Windows", "enUS", "deDE", "text"])));
        assert!(!w.accepts(entry(&["OSX", "enUS", "text"])));
        assert!(!w.accepts(entry(&["Windows", "deDE", "text"])));
        assert!(!w.accepts(entry(&["Windows", "enUS", "Alternate", "text"])));
        let w2 = Wanted::new(&t, &[vec!["Windows".into(), "enUS".into(), "text".into(), "Alternate".into()]]);
        assert!(w2.accepts(entry(&["Windows", "enUS", "Alternate", "text"])));
        assert!(w2.accepts(entry(&["Windows", "enUS", "text"])), "asked-for optional content is added, not required");
    }

    #[test]
    fn text_and_speech_in_different_languages_bring_only_that() {
        let group = |tags: &str| tags.split(' ').map(String::from).collect::<Vec<_>>();
        let w = Wanted::new(&tags(), &[group("Windows deDE text"), group("enUS speech")]);
        assert!(w.accepts(entry(&["Windows", "deDE", "text"])));
        assert!(w.accepts(entry(&["Windows", "enUS", "speech"])));
        assert!(!w.accepts(entry(&["Windows", "deDE", "speech"])));
        assert!(!w.accepts(entry(&["Windows", "enUS", "text"])));
        assert!(!w.accepts(entry(&["OSX", "enUS", "speech"])), "the platform of the other group counts too");
    }
}
