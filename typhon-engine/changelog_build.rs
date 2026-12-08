//! The changelog the binary serves: CHANGELOG.md, with the fragments of
//! `changelog.d/` that are not released yet put above it as a `## Unreleased`
//! section.
//!
//! Shared by `build.rs`, which bakes the result into the binary, and by the
//! tests, which check it. Same order and same sort as
//! `packaging/changelog-assemble.sh`, which writes the real section at release
//! time: change one, change the other.
#![allow(dead_code)]

use std::path::Path;

/// File-name type, then the subsection it makes, in the order they come out.
pub const TYPES: [(&str, &str); 6] = [
    ("security", "Security"),
    ("added", "Added"),
    ("changed", "Changed"),
    ("fixed", "Fixed"),
    ("removed", "Removed"),
    ("deprecated", "Deprecated"),
];

pub const UNRELEASED_HEADING: &str = "## Unreleased -- merged since the last release";

/// `<zone>-<slug>.<type>.md`, lowercase, at least a zone and a slug: the type
/// it carries, or None for any other name (the README, a typo).
pub fn fragment_type(name: &str) -> Option<&'static str> {
    let stem = name.strip_suffix(".md")?;
    let (base, kind) = stem.rsplit_once('.')?;
    let (_, heading) = TYPES.iter().find(|(t, _)| *t == kind)?;
    let mut words = 0;
    for w in base.split('-') {
        if w.is_empty()
            || !w
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        {
            return None;
        }
        words += 1;
    }
    (words >= 2).then_some(*heading)
}

/// The fragments of a folder as (file name, content), sorted by name (bytes),
/// and the names that were skipped for not being fragments (README.md aside).
pub fn read_fragments(dir: &Path) -> (Vec<(String, String)>, Vec<String>) {
    let mut found = Vec::new();
    let mut skipped = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (found, skipped);
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == "README.md" {
            continue;
        }
        match (fragment_type(&name), std::fs::read_to_string(e.path())) {
            (Some(_), Ok(text)) if !text.trim().is_empty() => found.push((name, text)),
            _ => skipped.push(name),
        }
    }
    found.sort();
    skipped.sort();
    (found, skipped)
}

/// The `## Unreleased` section for these fragments (as read by
/// `read_fragments`), or None when there are none.
pub fn unreleased_section(fragments: &[(String, String)]) -> Option<String> {
    let mut out = String::new();
    for (kind, heading) in TYPES {
        let suffix = format!(".{kind}.md");
        let mine: Vec<&(String, String)> = fragments
            .iter()
            .filter(|(name, _)| name.ends_with(&suffix))
            .collect();
        if mine.is_empty() {
            continue;
        }
        if out.is_empty() {
            out.push_str(UNRELEASED_HEADING);
            out.push_str("\n\n");
        }
        out.push_str(&format!("### {heading}\n\n"));
        for (_, text) in mine {
            out.push_str(text.trim_matches(|c| c == '\n' || c == '\r' || c == ' ' || c == '\t'));
            out.push_str("\n\n");
        }
    }
    (!out.is_empty()).then_some(out)
}

/// CHANGELOG.md with the unreleased section above its first `## ` section.
/// With no fragment it is the file itself, byte for byte.
pub fn with_unreleased(changelog: &str, fragments: &[(String, String)]) -> String {
    let Some(section) = unreleased_section(fragments) else {
        return changelog.to_string();
    };
    let at = if changelog.starts_with("## ") {
        Some(0)
    } else {
        changelog.find("\n## ").map(|i| i + 1)
    };
    match at {
        Some(i) => format!("{}{}{}", &changelog[..i], section, &changelog[i..]),
        None => format!("{}\n\n{}", changelog.trim_end(), section),
    }
}
