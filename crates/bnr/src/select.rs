//! Tag-based selection shared by the download and install manifests.
use std::collections::BTreeMap;

pub const OPTIONAL_KIND: u16 = 0x4000;

/// Per tag kind: the requested tags, and whether the kind is optional content.
pub struct Wanted {
    pub by_kind: BTreeMap<u16, Vec<String>>,
    pub optional_kinds: Vec<u16>,
}

impl Wanted {
    /// `manifest_tags` are (name, kind) pairs of the manifest, `requested` are names from `.build.info`.
    pub fn new(manifest_tags: &[(String, u16)], requested: &[String]) -> Self {
        let mut by_kind: BTreeMap<u16, Vec<String>> = BTreeMap::new();
        let mut optional_kinds = Vec::new();
        for (name, kind) in manifest_tags {
            if kind & OPTIONAL_KIND != 0 && !optional_kinds.contains(kind) {
                optional_kinds.push(*kind);
            }
            if requested.iter().any(|r| r == name) {
                by_kind.entry(*kind).or_default().push(name.clone());
            }
        }
        Self { by_kind, optional_kinds }
    }

    /// An entry installs when it matches one tag of every requested kind and none of an unrequested optional kind.
    pub fn accepts(&self, mut has: impl FnMut(&str) -> bool, manifest_tags: &[(String, u16)]) -> bool {
        for tags in self.by_kind.values() {
            if !tags.iter().any(|t| has(t)) {
                return false;
            }
        }
        for kind in &self.optional_kinds {
            if self.by_kind.contains_key(kind) {
                continue;
            }
            if manifest_tags.iter().any(|(n, k)| k == kind && has(n)) {
                return false;
            }
        }
        true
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
        assert!(w.accepts(entry(&["Windows", "enUS", "deDE", "text"]), &t));
        assert!(!w.accepts(entry(&["OSX", "enUS", "text"]), &t));
        assert!(!w.accepts(entry(&["Windows", "deDE", "text"]), &t));
        assert!(!w.accepts(entry(&["Windows", "enUS", "Alternate", "text"]), &t));
        let w2 = Wanted::new(&t, &["Windows".into(), "enUS".into(), "text".into(), "Alternate".into()]);
        assert!(w2.accepts(entry(&["Windows", "enUS", "Alternate", "text"]), &t));
    }
}
