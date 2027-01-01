//! Which files of a new torrent are not downloaded: those left out by whoever
//! adds it, or by the rules of its category and of its RSS rule.
//!
//! Only when it is added. A rule changed later touches no torrent, and a
//! choice made by hand is never undone by a rule.

use typhon_engine::torrent::meta::TorrentMeta;
use typhon_engine::torrent::piece_picker::{is_valid_file_priority, PRIO_NORMAL, PRIO_SKIP};

/// Most rules of a category or an RSS rule, and the longest one.
const MOST_RULES: usize = 50;
const LONGEST_RULE: usize = 200;

/// What an add says of the files.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Choice {
    /// One per file, 0 for one to skip. Not empty: the rules have no say.
    pub priorities: Vec<u8>,
    /// Rules besides those of the category.
    pub rules: Vec<String>,
}

impl Choice {
    /// Every file of `n`, whatever the rules say: a torrent that comes from
    /// another node brings its own selection.
    pub fn all(n: usize) -> Choice {
        Choice {
            priorities: vec![PRIO_NORMAL; n],
            rules: Vec::new(),
        }
    }
}

/// `1,0,7`: the priorities as a form sends them.
pub(crate) fn parse_priorities(text: &str) -> Result<Vec<u8>, String> {
    text.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| p.parse().map_err(|_| bad_priority(p)))
        .collect::<Result<Vec<u8>, _>>()
        .and_then(checked)
}

/// `[1,0,7]` or `"1,0,7"`, and nothing at all when it is absent.
pub(crate) fn read_priorities(v: Option<&serde_json::Value>) -> Result<Vec<u8>, String> {
    match v {
        None | Some(serde_json::Value::Null) => Ok(Vec::new()),
        Some(serde_json::Value::String(s)) => parse_priorities(s),
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .map(|p| {
                p.as_u64()
                    .and_then(|p| u8::try_from(p).ok())
                    .ok_or_else(|| bad_priority(&p.to_string()))
            })
            .collect::<Result<Vec<u8>, _>>()
            .and_then(checked),
        Some(_) => Err("file_priorities must be a list, one priority per file".into()),
    }
}

fn bad_priority(p: &str) -> String {
    format!("file priority must be 0, 1, 6 or 7, not {p}")
}

fn checked(list: Vec<u8>) -> Result<Vec<u8>, String> {
    match list.iter().find(|&&p| !is_valid_file_priority(p)) {
        Some(p) => Err(bad_priority(&p.to_string())),
        None if !list.is_empty() && list.iter().all(|&p| p == PRIO_SKIP) => {
            Err("at least one file must be downloaded".into())
        }
        None => Ok(list),
    }
}

/// Rules as they are stored: trimmed, without the empty and the repeated ones.
pub(crate) fn clean_rules(rules: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for rule in rules.iter().map(|r| r.trim()).filter(|r| !r.is_empty()) {
        if rule.chars().count() > LONGEST_RULE {
            return Err(format!(
                "a rule to skip files is {LONGEST_RULE} characters at most"
            ));
        }
        if !out.iter().any(|r| r == rule) {
            out.push(rule.to_string());
        }
    }
    if out.len() > MOST_RULES {
        return Err(format!("{MOST_RULES} rules to skip files at most"));
    }
    Ok(out)
}

/// `*` is any text, `?` any one character; both lower case already.
fn fits(rule: &[char], text: &[char]) -> bool {
    let (mut r, mut t) = (0, 0);
    // The last `*` seen, and where it began to stand for something.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if rule.get(r) == Some(&'*') {
            star = Some((r, t));
            r += 1;
        } else if rule.get(r).is_some_and(|&c| c == '?' || c == text[t]) {
            r += 1;
            t += 1;
        } else if let Some((at, from)) = star {
            star = Some((at, from + 1));
            r = at + 1;
            t = from + 1;
        } else {
            return false;
        }
    }
    rule[r..].iter().all(|&c| c == '*')
}

fn lowered(text: &str) -> Vec<char> {
    text.to_lowercase().chars().collect()
}

/// Whether `rule` names the file at `path`, below the torrent's own folder: by
/// its whole path when the rule has a `/`, else by its name or the name of a
/// folder it is in.
fn names(rule: &str, path: &str) -> bool {
    let rule = lowered(rule);
    if rule.contains(&'/') {
        return fits(&rule, &lowered(path));
    }
    path.split('/').any(|part| fits(&rule, &lowered(part)))
}

/// What the rules make of the files of a torrent; empty = all are downloaded.
/// Rules that would leave nothing to download are not followed.
fn by_rules(rules: &[String], paths: &[String]) -> Vec<u8> {
    let list: Vec<u8> = paths
        .iter()
        .map(|p| {
            if rules.iter().any(|r| names(r, p)) {
                PRIO_SKIP
            } else {
                PRIO_NORMAL
            }
        })
        .collect();
    if list.contains(&PRIO_SKIP) && list.contains(&PRIO_NORMAL) {
        list
    } else {
        Vec::new()
    }
}

/// The priorities a new torrent starts with. `follow_rules`: false where they
/// have no meaning, a race or a torrent said to be whole.
pub(crate) fn priorities(
    choice: &Choice,
    category_rules: &[String],
    follow_rules: bool,
    meta: &TorrentMeta,
) -> Result<Vec<u8>, String> {
    let n = meta.files.len();
    if !choice.priorities.is_empty() {
        if choice.priorities.len() != n {
            return Err(format!(
                "file_priorities has {} entries, the torrent has {n} files",
                choice.priorities.len()
            ));
        }
        // All normal is what a torrent has with nothing set.
        return Ok(if choice.priorities.iter().all(|&p| p == PRIO_NORMAL) {
            Vec::new()
        } else {
            choice.priorities.clone()
        });
    }
    let rules = [category_rules, &choice.rules].concat();
    if !follow_rules || rules.is_empty() {
        return Ok(Vec::new());
    }
    let paths: Vec<String> = (0..n)
        .map(|i| meta.folder_split(i).1.to_string_lossy().replace('\\', "/"))
        .collect();
    Ok(by_rules(&rules, &paths))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_rule_names_a_file_or_a_folder_it_is_in() {
        for (rule, path, yes) in [
            ("*sample*", "Film.Sample.mkv", true),
            ("*sample*", "SAMPLE/film.mkv", true),
            ("*.nfo", "film.NFO", true),
            ("*.nfo", "film.nfo.txt", false),
            ("extras/*", "Extras/a/b.mkv", true),
            ("extras/*", "disc/extras/b.mkv", false),
            ("s?.mkv", "s1.mkv", true),
            ("s?.mkv", "s10.mkv", false),
            ("film", "film.mkv", false),
            ("*a*b*", "xaxxbx", true),
            ("*a*b", "xaxxbx", false),
        ] {
            assert_eq!(names(rule, path), yes, "{rule} on {path}");
        }
    }

    /// ⭐ Rules never leave a torrent with nothing to download.
    #[test]
    fn rules_that_skip_everything_are_not_followed() {
        let files = list(&["a.nfo", "b.nfo"]);
        assert!(by_rules(&list(&["*.nfo"]), &files).is_empty());
        assert_eq!(by_rules(&list(&["a*"]), &files), [0, 1]);
        assert!(by_rules(&list(&["*.txt"]), &files).is_empty());
    }

    #[test]
    fn rules_and_priorities_are_read_or_refused() {
        assert_eq!(
            clean_rules(&list(&[" *.nfo ", "", "*.nfo", "x"])).unwrap(),
            ["*.nfo", "x"]
        );
        assert!(clean_rules(&["x".repeat(201)]).is_err());
        assert!(clean_rules(&(0..51).map(|i| i.to_string()).collect::<Vec<_>>()).is_err());
        assert_eq!(parse_priorities("1, 0,7").unwrap(), [1, 0, 7]);
        assert!(parse_priorities("").unwrap().is_empty());
        for bad in ["2", "1,x", "0,0", "300"] {
            assert!(parse_priorities(bad).is_err(), "{bad}");
        }
        assert_eq!(
            read_priorities(Some(&serde_json::json!([0, 1]))),
            Ok(vec![0, 1])
        );
        assert!(read_priorities(Some(&serde_json::json!(3))).is_err());
    }
}
