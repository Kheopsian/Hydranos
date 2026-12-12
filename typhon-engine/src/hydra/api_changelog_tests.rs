//! The changelog the binary serves: CHANGELOG.md, with the fragments of
//! `changelog.d/` above it as an `## Unreleased` section.

#[path = "../../changelog_build.rs"]
mod changelog_build;

use changelog_build::{fragment_type, unreleased_section, with_unreleased};

const FILE: &str = "# Changelog\n\nRules.\n\n## v1.0.0 -- one\n\n### Fixed\n\n- old\n";

fn frag(name: &str, text: &str) -> (String, String) {
    (name.to_string(), text.to_string())
}

#[test]
fn with_no_fragment_the_page_is_the_file() {
    assert_eq!(with_unreleased(FILE, &[]), FILE);
}

#[test]
fn fragments_become_an_unreleased_section_above_the_releases() {
    let page = with_unreleased(
        FILE,
        &[
            frag("peer-a.fixed.md", "- fix peer\n"),
            frag("tracker-b.fixed.md", "- fix tracker\n\n"),
            frag("ui-c.added.md", "- add ui\n"),
            frag("api-d.security.md", "- sec one\n\n- sec two\n"),
        ],
    );
    let at = page.find("## Unreleased").expect("an Unreleased section");
    assert!(at > page.find("Rules.").unwrap(), "after the rules header");
    assert!(at < page.find("## v1.0.0").unwrap(), "above the releases");
    let heads: Vec<&str> = page.lines().filter(|l| l.starts_with("##")).collect();
    assert_eq!(
        heads[1..],
        [
            "### Security",
            "### Added",
            "### Fixed",
            "## v1.0.0 -- one",
            "### Fixed"
        ]
    );
    // sorted by name inside a type, one blank line between bullets
    assert!(page.contains("### Fixed\n\n- fix peer\n\n- fix tracker\n\n## v1.0.0"));
    assert!(page.contains("- sec one\n\n- sec two\n\n### Added"));
    // the published part is untouched
    assert!(page.ends_with(&FILE[FILE.find("## v1.0.0").unwrap()..]));
}

#[test]
fn the_order_of_the_subsections_is_the_scripts() {
    let all = [
        "deprecated",
        "removed",
        "fixed",
        "changed",
        "added",
        "security",
    ]
    .map(|t| frag(&format!("zone-x.{t}.md"), "- b\n"));
    let s = unreleased_section(&all).unwrap();
    let heads: Vec<&str> = s.lines().filter(|l| l.starts_with("### ")).collect();
    assert_eq!(
        heads,
        [
            "### Security",
            "### Added",
            "### Changed",
            "### Fixed",
            "### Removed",
            "### Deprecated"
        ]
    );
}

#[test]
fn only_well_formed_names_are_fragments() {
    assert_eq!(fragment_type("peer-short-id.fixed.md"), Some("Fixed"));
    assert_eq!(fragment_type("README.md"), None);
    assert_eq!(fragment_type("nozone.fixed.md"), None);
    assert_eq!(fragment_type("peer-x.bogus.md"), None);
    assert_eq!(fragment_type("Peer-x.fixed.md"), None);
    assert_eq!(fragment_type("peer-x.fixed.txt"), None);
}

/// What the running binary serves is the file of this tree plus the fragments
/// of this tree, whichever they are today: with none left (a release just cut)
/// it is the file itself.
#[tokio::test]
async fn the_served_page_is_the_file_plus_the_fragments_present() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let file = std::fs::read_to_string(root.join("CHANGELOG.md")).unwrap();
    let (fragments, _) = changelog_build::read_fragments(&root.join("changelog.d"));
    let resp = super::get_changelog().await;
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let served = String::from_utf8(bytes.to_vec()).unwrap();
    assert_eq!(served, with_unreleased(&file, &fragments));
    // A heading, not the words: the file's own preamble names the section.
    assert_eq!(
        served.lines().any(|l| l.starts_with("## Unreleased")),
        !fragments.is_empty(),
        "an Unreleased section exactly when fragments are waiting"
    );
}
