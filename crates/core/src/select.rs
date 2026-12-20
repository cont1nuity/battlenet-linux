//! Tag-based selection shared by the download and install manifests.
use std::collections::BTreeMap;

pub const OPTIONAL_KIND: u16 = 0x4000;

/// Per tag kind: the requested tags; and the tags of optional content that was not asked for.
pub struct Wanted {
    pub by_kind: BTreeMap<u16, Vec<String>>,
    pub unwanted: Vec<String>,
}

impl Wanted {
    /// `manifest_tags` are (name, kind) pairs of the manifest, `requested` are names from `.build.info`.
    pub fn new(manifest_tags: &[(String, u16)], requested: &[String]) -> Self {
        let mut by_kind: BTreeMap<u16, Vec<String>> = BTreeMap::new();
        let mut unwanted = Vec::new();
        for (name, kind) in manifest_tags {
            let asked = requested.iter().any(|r| r == name);
            // Optional content is added when asked for, never required: StarCraft II always asks for `code`, which
            // only its executables carry.
            if kind & OPTIONAL_KIND != 0 {
                if !asked {
                    unwanted.push(name.clone());
                }
            } else if asked {
                by_kind.entry(*kind).or_default().push(name.clone());
            }
        }
        Self { by_kind, unwanted }
    }

    /// An entry installs when it matches one tag of every requested kind and no optional tag that was not asked for.
    pub fn accepts(&self, mut has: impl FnMut(&str) -> bool) -> bool {
        self.by_kind.values().all(|tags| tags.iter().any(|t| has(t))) && !self.unwanted.iter().any(|t| has(t))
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
        let w = Wanted::new(&t, &["Windows".into(), "enUS".into(), "speech".into(), "text".into(), "acct-DEU".into()]);
        assert!(w.accepts(entry(&["Windows", "enUS", "deDE", "text"])));
        assert!(!w.accepts(entry(&["OSX", "enUS", "text"])));
        assert!(!w.accepts(entry(&["Windows", "deDE", "text"])));
        assert!(!w.accepts(entry(&["Windows", "enUS", "Alternate", "text"])));
        let w2 = Wanted::new(&t, &["Windows".into(), "enUS".into(), "text".into(), "Alternate".into()]);
        assert!(w2.accepts(entry(&["Windows", "enUS", "Alternate", "text"])));
        assert!(w2.accepts(entry(&["Windows", "enUS", "text"])), "asked-for optional content is added, not required");
    }
}
