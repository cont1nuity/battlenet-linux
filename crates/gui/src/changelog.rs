//! The changelog shipped with the launcher (`CHANGELOG.md`), cut into versions and lines for the "What's new" window.
use crate::selfupdate::newer;

const TEXT: &str = include_str!("../../../CHANGELOG.md");

#[derive(Debug, PartialEq)]
pub(crate) enum Kind {
    Item,
    Text,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Line {
    pub(crate) kind: Kind,
    pub(crate) text: String,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Section {
    pub(crate) version: String,
    pub(crate) lines: Vec<Line>,
}

/// Markdown marks that a plain text view would show as they are.
fn plain(s: &str) -> String {
    s.replace(['`', '*'], "")
}

fn parse(text: &str) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_end();
        if let Some(v) = line.strip_prefix("## ") {
            out.push(Section { version: v.trim().to_string(), lines: Vec::new() });
        } else if let Some(section) = out.last_mut() {
            if let Some(item) = line.strip_prefix("- ") {
                section.lines.push(Line { kind: Kind::Item, text: plain(item) });
            } else if let (Some(text), Some(last)) = (line.strip_prefix("  ").filter(|t| !t.trim().is_empty()), section.lines.last_mut().filter(|l| l.kind == Kind::Item)) {
                // a wrapped bullet goes on the line before
                last.text.push(' ');
                last.text.push_str(&plain(text.trim()));
            } else if !line.is_empty() {
                section.lines.push(Line { kind: Kind::Text, text: plain(line) });
            }
        }
    }
    out
}

/// Every version, newest first as in the file.
pub(crate) fn all() -> Vec<Section> {
    parse(TEXT)
}

/// The versions after `previous` up to and including `current`; the current one alone when none is listed.
pub(crate) fn since(sections: Vec<Section>, previous: &str, current: &str) -> Vec<Section> {
    let (mut newer_ones, mut rest): (Vec<_>, Vec<_>) = sections.into_iter().partition(|s| newer(&s.version, previous) && !newer(&s.version, current));
    if newer_ones.is_empty() {
        newer_ones = rest.drain(..).filter(|s| s.version == current).collect();
    }
    newer_ones
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# Changelog\n\n## 0.2.0\n\nSmall things.\n\n- First `thing`.\n- Second\n  wrapped.\n\n## 0.1.0\n\n- Start.\n";

    #[test]
    fn the_release_workflow_commit_is_not_listed_as_a_change() {
        let noise: Vec<_> = all().into_iter().flat_map(|s| s.lines).filter(|l| l.text.starts_with("Changelog for")).collect();
        assert!(noise.is_empty(), "{noise:?}");
    }

    #[test]
    fn parses_versions_items_and_wrapped_lines() {
        let s = parse(SAMPLE);
        assert_eq!(s.iter().map(|s| s.version.as_str()).collect::<Vec<_>>(), ["0.2.0", "0.1.0"]);
        assert_eq!(s[0].lines[0], Line { kind: Kind::Text, text: "Small things.".into() });
        assert_eq!(s[0].lines[1].text, "First thing.");
        assert_eq!(s[0].lines[2].text, "Second wrapped.");
    }

    #[test]
    fn only_the_versions_since_the_last_run_are_shown() {
        let names = |v: Vec<Section>| v.into_iter().map(|s| s.version).collect::<Vec<_>>();
        assert_eq!(names(since(parse(SAMPLE), "0.1.0", "0.2.0")), ["0.2.0"]);
        assert_eq!(names(since(parse(SAMPLE), "0.0.1", "0.2.0")), ["0.2.0", "0.1.0"]);
        // a version without notes still shows the notes of the one it is
        assert_eq!(names(since(parse(SAMPLE), "0.1.0", "0.1.0")), ["0.1.0"]);
    }

    #[test]
    fn the_shipped_changelog_has_notes_for_this_version() {
        assert!(all().iter().any(|s| s.version == crate::selfupdate::VERSION && !s.lines.is_empty()));
    }
}
