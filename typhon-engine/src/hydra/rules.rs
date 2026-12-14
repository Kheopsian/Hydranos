//! Workflows: conditions in, actions out.
//!
//! An automation people otherwise write as a cron script -- "file it under
//! `done` when it finishes", "seed for two days then stop". The shape is the
//! one qui settled on and it is the right one: a tree of AND/OR groups rather
//! than a flat list, because the flat list forces you to write the same rule
//! three times the first moment you want "tracker A or tracker B".
//!
//! This module imports NOTHING from the rest of Hydra. That is structural, not
//! stylistic: a condition that needed a live engine to evaluate could not be
//! unit tested, so the type system is what stops one being added. Everything
//! arrives as `Facts`, a flat struct someone else fills in.
//!
//! Conditions compile ONCE into closures. A pass looks at three hundred
//! thousand torrents; parsing "500GiB" or building a regex per torrent per rule
//! is the difference between a background task and a stall.

use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Everything a condition may look at, flattened.
///
/// Sourced from the row builder and the store, so a field here exists because
/// Hydra already knows it -- not because a comparable product has it.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub info_hash: String,
    pub name: String,
    pub category: String,
    pub tags: Vec<String>,
    pub state: String,
    pub engine: String,
    pub save_path: String,
    pub tracker_host: String,
    pub tracker_error: bool,
    pub tracker_error_msg: String,
    /// `torrent::meta::tracker_error_class`: `dead` only when EVERY tracker
    /// listed answered dead. `""` when not known to be in error.
    pub tracker_error_class: String,
    pub torrent_error: bool,
    pub user_paused: bool,
    pub multi_file: bool,
    /// The .torrent's `private` flag: the tracker forbids DHT, PEX, and any
    /// tracker it did not hand out.
    pub private: bool,
    /// Every announce URL the torrent carries, all tiers. Gathered only when a
    /// workflow's action needs it (see `Action::needs_trackers`); empty
    /// otherwise.
    pub trackers: Vec<String>,

    pub progress: f64,
    pub ratio: f64,
    pub total_size: f64,
    pub total_uploaded: f64,
    pub total_downloaded: f64,
    pub upload_rate: f64,
    pub download_rate: f64,
    pub num_peers: f64,
    pub num_seeds: f64,
    pub swarm_seeds: f64,
    pub swarm_leechers: f64,

    /// Seconds. See `NEVER` for the ones that may not have happened.
    pub seeding_time: f64,
    pub added_age: f64,
    pub completed_age: f64,

    /// Bytes free on the filesystem holding this torrent's data.
    pub free_space: f64,
    /// Highest link count across the torrent's files: >1 means hardlinked.
    ///
    /// ⚠️ On its own this number decides nothing. It counts an inode's names
    /// without saying whose they are, so two cross-seeds of each other report
    /// the same `2` as a file the media library is using. `external_links` is
    /// the one that separates them.
    pub link_count: f64,
    /// Names held by someone OUTSIDE this catalogue. Zero means every name is
    /// ours, so removing our torrents orphans the bytes and nothing else
    /// notices. `NEVER` until a scan has actually measured it.
    pub external_links: f64,
    /// Bytes that removing this torrent would really give back: only the files
    /// no other name shares. `NEVER` until measured.
    pub freeable_bytes: f64,
    /// Not one of the torrent's files could be read. A seeding torrent in this
    /// state announces data it cannot serve.
    pub data_missing: bool,
    /// Does one of the torrent's files share blocks with another file (a
    /// reflink clone)? `None` is "cannot tell": a filesystem that does not
    /// report it (ZFS, ...), a failed `statfs`, not measured yet, a measurement
    /// from before this existed. NEVER a default `false`: a condition on it
    /// must not match what nobody measured.
    pub shared_blocks: Option<bool>,
    /// Seconds since each tag the torrent wears was set, `(tag, age)`. Filled
    /// only for the tags a condition on `tag_age` names, and only when one
    /// exists (see `tag_ages_used`): reading the dates is a store query a pass
    /// does not pay for otherwise. A tag not listed is a tag not worn.
    pub tag_ages: Vec<(String, f64)>,
}

/// The value of a duration that has not happened yet.
///
/// ⚠️ This is NaN on purpose and the choice is not cosmetic. A torrent that
/// never completed has no completion age, and EVERY finite sentinel is wrong:
/// -1, 0 and the epoch all satisfy `completed_age < 1d`, so a rule meaning
/// "finished in the last day" would match the entire never-finished catalogue.
/// NaN compares false to every ordering operator, which is exactly the wanted
/// answer. `!=` is handled explicitly below, because NaN != x is true and that
/// would leak the same bug back through the other door. `not` is the third
/// door, closed by `Judge`: a comparison with `NEVER` is neither true nor
/// false.
pub const NEVER: f64 = f64::NAN;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    Contains,
    NotContains,
    StartsWith,
    EndsWith,
    Matches,
    HasTag,
    NotHasTag,
}

/// One comparison. `field` is checked against the known set when compiled.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cond {
    pub field: String,
    pub op: Op,
    #[serde(default)]
    pub value: String,
    /// "For at least": the condition counts only once it has held this long,
    /// without a break (`7d`, `36h`, `90m`, or a bare count of seconds), like
    /// the `for:` of a Prometheus alert. JSON key `for`. Absent -- every
    /// workflow saved before it existed -- the condition is judged on the
    /// torrent as it is now, exactly as it always was. See `Timing`.
    #[serde(rename = "for", default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
    /// The argument of a field that is about one tag (`tag_age`): which tag.
    /// `value` stays what the field compares to (a duration), so the editor's
    /// duration box and its units work unchanged. Ignored by every other field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

/// A condition tree.
///
/// `All` and `Any` nest, so "(tracker is A or tracker is B) and ratio >= 2"
/// is expressible without repeating the ratio.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Node {
    All { of: Vec<Node> },
    Any { of: Vec<Node> },
    Not { of: Box<Node> },
    Cond(Cond),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Pause,
    Resume,
    /// The LABEL only: nothing moves the data, and nothing queues a job for
    /// it. A category of the other mode than the engine holding the torrent
    /// is refused (see `Graduate`, which moves the data to the other engine,
    /// and `SetLocation`, which moves it inside one).
    SetCategory {
        to: String,
    },
    AddTags {
        tags: Vec<String>,
    },
    RemoveTags {
        tags: Vec<String>,
    },
    /// The one that cannot be undone. Kept apart everywhere: it may not share a
    /// workflow with another action, and it ends processing for that torrent.
    Delete {
        #[serde(default)]
        with_files: bool,
    },
    /// POST what happened to a URL: a Discord or Slack webhook, ntfy, n8n, a
    /// script behind a small HTTP server. Never a command run here -- an API
    /// key that leaks must not become a shell on this machine.
    Webhook {
        url: String,
    },
    /// Move the torrent's data to a folder, category unchanged: the job
    /// "Set location..." submits. Queued, never inline. A file hardlinked
    /// elsewhere is not copied across filesystems (that would double the
    /// space it takes) unless `allow_breaking_hardlinks`.
    SetLocation {
        to: String,
        #[serde(default)]
        allow_breaking_hardlinks: bool,
    },
    /// Move the torrent's data to the other engine, into the category `to`
    /// (which is of the other mode: race to hoard, or back), and file it
    /// there: the job the "graduate" route queues, with the same checks.
    /// Queued, never inline. Not a `SetCategory`, which only relabels.
    Graduate {
        to: String,
        #[serde(default)]
        allow_breaking_hardlinks: bool,
    },
    /// Add trackers: announce URLs given here, and/or the URL of a list to
    /// fetch (ngosang's trackerslist, say). ⚠️ NEVER on a private torrent,
    /// whatever the conditions: giving a private torrent's hash to public
    /// trackers is what gets an account banned.
    AddTrackers {
        #[serde(default)]
        urls: Vec<String>,
        #[serde(default)]
        list_url: String,
    },
}

impl Action {
    pub fn is_delete(&self) -> bool {
        matches!(self, Action::Delete { .. })
    }
    pub fn is_webhook(&self) -> bool {
        matches!(self, Action::Webhook { .. })
    }
    pub fn is_graduate(&self) -> bool {
        matches!(self, Action::Graduate { .. })
    }
    /// Its convergence check reads `Facts::trackers`, which a pass gathers only
    /// when asked: copying every torrent's tracker list costs memory on a
    /// million-torrent catalogue.
    pub fn needs_trackers(&self) -> bool {
        matches!(self, Action::AddTrackers { .. })
    }
}

/// The one engine a workflow is limited to, when its condition says so:
/// `engine is X` on its own or as one of the conditions that must all hold.
/// `None` when the workflow may reach torrents of more than one engine (an
/// `any`, a `not`, or no condition on the engine at all) -- which of them a
/// torrent is in is then only known as the pass reaches it.
pub fn engine_scope(node: &Node) -> Option<&str> {
    match node {
        Node::Cond(c) if c.field == "engine" && c.op == Op::Eq && c.hold.is_none() => {
            Some(c.value.trim())
        }
        Node::All { of } => of.iter().find_map(engine_scope),
        _ => None,
    }
}

/// A folder, compared the way a person reads it: `/data/films/` is `/data/films`.
pub fn same_folder(a: &str, b: &str) -> bool {
    let t = |s: &str| s.trim().trim_end_matches('/').to_string();
    !b.trim().is_empty() && t(a) == t(b)
}

/// The most a `matches` pattern may compile to, as the RSS matcher caps its
/// own. The regex crate's default is ten times that, per condition.
pub const REGEX_SIZE_LIMIT: usize = 1 << 20;
/// The most conditions (and groups) one workflow may hold. Far past anything a
/// person writes; it bounds the work of compiling a tree and of running it.
pub const MAX_CONDITIONS: usize = 200;

/// How many graduations one pass of a workflow may put in the queue.
///
/// ⭐ Below `DEFAULT_CAP` on purpose. A graduation is a job that copies the
/// torrent's data, jobs run one at a time, and a rule matching a thousand
/// torrents of a race disk would put a thousand of them in the queue in one
/// pass, each a promise of space. The ones left over are not lost: they still
/// match, and the next pass takes the next ones as these finish. It is a
/// limit on the pass, not the delete breaker: a graduation can be undone by
/// graduating back, and stopping a rule whole because it matches a lot is
/// what a drain rule is for.
///
/// ⚠️ It counts the graduations that WERE queued (or already were, for that
/// torrent), not the torrents that matched. A torrent whose graduation is
/// refused (hardlinks, space, a folder outside the roots...) keeps its
/// category, matches again next pass, and would otherwise take one of the
/// places each time: twenty of them at the head of the order would block the
/// rule for good. A refusal takes no place; the pass goes on to the next match.
pub const MAX_GRADUATIONS_PER_PASS: usize = 20;

/// How many graduations one pass of a workflow may TRY, refused ones included.
///
/// Each attempt plans the move (a walk of the torrent's files) and may stat
/// the target volume, which is disk wait. A rule whose first thousand matches
/// are all refused would pay that thousand times, every pass; this bounds the
/// cost. When it is reached the pass stops and says it was capped, and the
/// next pass starts again from the head of the order.
pub const MAX_GRADUATION_ATTEMPTS_PER_PASS: usize = 200;

/// How many torrents one pass of one workflow may touch.
pub const DEFAULT_CAP: usize = 500;
/// The most a `cap` can be set to. A larger value is lowered to this one, when
/// the workflow is saved and again when a stored one is read.
pub const MAX_CAP: usize = 5000;
/// Catalogues smaller than this are not covered by the breaker: deleting most
/// of twelve torrents is a plausible clean-up.
pub const BREAKER_MIN_CATALOGUE: usize = 20;
/// The floor qui uses too. A rule that runs every second is a rule that has
/// stopped being an automation and started being a load generator.
pub const MIN_INTERVAL_SECS: i64 = 60;
pub const DEFAULT_INTERVAL_SECS: i64 = 900;

/// What sets a workflow off.
///
/// ⭐ Two different things, not two speeds of one. A scheduled workflow asks
/// "which torrents are like this NOW?" and converges on the answer. An event
/// workflow asks "what just HAPPENED to this torrent?", and the answer exists
/// once. "When a download finishes" cannot be written as a condition: the
/// nearest one, `completed_age < 15m`, also matches after a restart, after a
/// recheck, or on a torrent that was never downloaded at all -- and matches
/// again on the next pass unless something remembers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    /// On a timer, against the whole catalogue.
    #[default]
    Schedule,
    /// Once, when a torrent finishes downloading: the moment its trackers are
    /// told `completed`. A torrent added with its data already there, or
    /// rechecked whole, never finished downloading and never fires this.
    Completed,
    /// Once, when a torrent is added to Hydranos: by the API, the qBittorrent
    /// shim (autobrr, the *arrs), a resolved magnet or a watched folder.
    /// Moving a torrent between engines or folders is not an add, and neither
    /// is taking a library over with the import wizard: those torrents were
    /// not new, they changed client.
    Added,
}

impl Trigger {
    /// Fires on something that happens to one torrent, not on the clock.
    pub fn is_event(self) -> bool {
        self != Trigger::Schedule
    }

    /// The name the event is queued under, and the one a webhook reports.
    pub fn event_name(self) -> &'static str {
        match self {
            Trigger::Schedule => "matched",
            Trigger::Completed => "completed",
            Trigger::Added => "added",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workflow {
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// A new workflow is off. It is the only default that cannot cause damage
    /// while its author is still typing.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub position: i64,
    /// Absent in every workflow saved before events existed, which were all
    /// scheduled: the default keeps them exactly what they were.
    #[serde(default)]
    pub trigger: Trigger,
    /// Scheduled workflows only. An event workflow keeps it but never reads it.
    #[serde(default = "default_interval")]
    pub interval_secs: i64,
    pub when: Node,
    pub then: Vec<Action>,
    #[serde(default = "default_cap")]
    pub cap: usize,
}

fn default_interval() -> i64 {
    DEFAULT_INTERVAL_SECS
}
fn default_cap() -> usize {
    DEFAULT_CAP
}

/// A compiled condition: no parsing, no allocation, one call per torrent.
pub type Matcher = Box<dyn Fn(&Facts) -> bool + Send + Sync>;

/// A condition tree while it is being judged: `None` is "cannot tell", for a
/// value the torrent does not have (`NEVER`, a tag not worn).
///
/// ⚠️ A plain `false` is not enough there: `not` would turn it into a match,
/// and `not(external_links > 0)` would delete torrents nobody has measured.
type Judge = Box<dyn Fn(&Facts) -> Option<bool> + Send + Sync>;

/// A rule acts on what it knows to hold: "cannot tell" does not match.
fn matcher(judge: Judge) -> Matcher {
    Box::new(move |f: &Facts| judge(f) == Some(true))
}

#[derive(Debug, PartialEq)]
pub enum CompileError {
    UnknownField(String),
    BadValue {
        field: String,
        value: String,
    },
    BadRegex(String),
    /// More than `MAX_CONDITIONS` nodes in the condition tree.
    TooManyConditions(usize),
    Empty,
    /// Delete refuses company. Combining it with a tag action would raise the
    /// question of whether the tag was written before the files went away.
    DeleteNotAlone,
    NoActions,
    /// Not an http(s) URL.
    BadWebhookUrl(String),
    /// A webhook on a timer with nothing else to do: nothing would mark the
    /// torrent as told, and it would be told again every pass.
    WebhookAlone,
    /// A hardlink condition on an event workflow. Those facts come from the
    /// background index, which has not seen a torrent that finished a second
    /// ago: the condition would read NEVER and quietly never match.
    LinkFieldOnEvent(String),
    /// Not an absolute folder made of plain names.
    BadLocation(String),
    /// Not an http(s):// or udp:// announce URL.
    BadTracker(String),
    /// Add trackers with neither a tracker nor a list.
    NoTrackers,
    /// Graduate without saying into which category.
    NoGraduateTarget,
    /// A `for` on an event workflow. An event fires once, at the moment it
    /// happens: there is no stretch of time for a condition to have held.
    ForOnEvent,
    /// A `tag_age` condition on an event workflow: the age of a tag is read by
    /// the timer's pass, not at the moment of an event.
    TagAgeOnEvent,
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CompileError::UnknownField(x) => write!(f, "unknown field {x:?}"),
            CompileError::BadValue { field, value } => {
                write!(f, "{value:?} is not a valid value for {field:?}")?;
                if field == "for" || field == "tag_age" || kind_of(field) == Some(Kind::Duration) {
                    write!(
                        f,
                        ": a duration is a number of seconds, or a number followed by s, m, h or d, and is never negative"
                    )?;
                }
                Ok(())
            }
            CompileError::BadRegex(e) => write!(f, "invalid regex: {e}"),
            CompileError::TooManyConditions(n) => write!(
                f,
                "{n} conditions is too many: a workflow may hold at most {MAX_CONDITIONS}"
            ),
            CompileError::Empty => write!(f, "a workflow with no condition would match everything"),
            CompileError::DeleteNotAlone => {
                write!(f, "delete cannot be combined with another action")
            }
            CompileError::NoActions => write!(f, "a workflow with no action would do nothing"),
            CompileError::BadWebhookUrl(u) => write!(f, "{u:?} is not an http:// or https:// URL"),
            CompileError::WebhookAlone => write!(
                f,
                "on a timer, a webhook needs another action that changes the torrent (a tag, say), or it would be called again every pass"
            ),
            CompileError::BadLocation(x) => write!(f, "{x:?} is not an absolute folder (no `..`)"),
            CompileError::BadTracker(x) => write!(f, "{x:?} is not an http://, https:// or udp:// announce URL"),
            CompileError::NoTrackers => write!(f, "add trackers needs at least one tracker or the URL of a list"),
            CompileError::NoGraduateTarget => {
                write!(f, "graduate needs the category to move the torrent into")
            }
            CompileError::TagAgeOnEvent => write!(
                f,
                "\"tag age\" needs a schedule: an event fires at the moment it happens, not on the dates of the tags"
            ),
            CompileError::ForOnEvent => write!(
                f,
                "\"for\" needs a schedule: an event fires once, there is no time for a condition to have held"
            ),
            CompileError::LinkFieldOnEvent(x) => write!(
                f,
                "{x:?} cannot be used when a download completes: the hardlink index has not measured the torrent yet"
            ),
        }
    }
}

/// What kind of value a field holds, which decides the operators it accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Number,
    /// Seconds, entered as `2d`, `36h`, `90m` or a bare count.
    Duration,
    /// Bytes, entered as `500GB` or `500GiB` -- which differ, and the
    /// difference is 7% at that size, so both spellings are honoured exactly.
    Size,
    Bool,
    /// A set, compared with has_tag rather than equals.
    Tags,
    /// 0-100, entered as a percentage.
    Percent,
}

/// The states a torrent row can report, for the editor's dropdown.
///
/// Listed rather than derived: they come out of `derive_state_static`, which
/// is a match on strings the engine writes, so there is nothing to enumerate
/// at runtime. Kept beside FIELDS so the two are read together.
pub const STATES: &[&str] = &[
    "seeding",
    "downloading",
    "seed_only",
    "stopped",
    "queued",
    "checking_files",
    "error",
];

/// The classes `tracker_error_class` can read, for the editor's dropdown.
/// `""` (no error, or not known to be) is not one: it is the absence of a class.
pub const TRACKER_ERROR_CLASSES: &[&str] = &["auth", "dead", "throttled", "unreachable", "other"];

/// Every field a condition may name, with the kind that decides its operators.
///
/// The single source of truth: `/api/workflows/fields` serves this, the
/// compiler validates against it, and the UI builds its dropdowns from it. A
/// field added here appears in all three at once, which is the only way they
/// stay in agreement.
pub const FIELDS: &[(&str, Kind)] = &[
    ("name", Kind::Text),
    ("info_hash", Kind::Text),
    ("category", Kind::Text),
    ("tags", Kind::Tags),
    ("state", Kind::Text),
    ("engine", Kind::Text),
    ("save_path", Kind::Text),
    ("tracker_host", Kind::Text),
    ("tracker_error", Kind::Bool),
    ("tracker_error_msg", Kind::Text),
    ("tracker_error_class", Kind::Text),
    ("torrent_error", Kind::Bool),
    ("user_paused", Kind::Bool),
    ("multi_file", Kind::Bool),
    ("private", Kind::Bool),
    ("progress", Kind::Percent),
    ("ratio", Kind::Number),
    ("total_size", Kind::Size),
    ("total_uploaded", Kind::Size),
    ("total_downloaded", Kind::Size),
    ("upload_rate", Kind::Size),
    ("download_rate", Kind::Size),
    ("num_peers", Kind::Number),
    ("num_seeds", Kind::Number),
    ("swarm_seeds", Kind::Number),
    ("swarm_leechers", Kind::Number),
    // Back, and real: it comes from the engine's accumulated counter now, not
    // from the store column that 4.x never writes. Withholding it was right
    // while it read zero for every torrent.
    ("seeding_time", Kind::Duration),
    ("added_age", Kind::Duration),
    ("completed_age", Kind::Duration),
    ("free_space", Kind::Size),
    ("link_count", Kind::Number),
    ("external_links", Kind::Number),
    ("freeable_bytes", Kind::Size),
    ("data_missing", Kind::Bool),
    ("shared_blocks", Kind::Bool),
    // How long ago a tag was set on the torrent. The one field that takes an
    // argument: the tag, in `Cond::tag`. Its date comes from `tag_since`.
    ("tag_age", Kind::Duration),
];

/// The tags the `tag_age` conditions of a tree name, distinct. Empty when the
/// tree has none -- which is the whole catalogue of workflows that exist, and
/// is what keeps a pass from reading `tag_since` for nothing.
pub fn tag_ages_used(n: &Node) -> Vec<String> {
    fn walk(n: &Node, out: &mut Vec<String>) {
        match n {
            Node::All { of } | Node::Any { of } => of.iter().for_each(|c| walk(c, out)),
            Node::Not { of } => walk(of, out),
            Node::Cond(c) => {
                if let (true, Some(t)) = (c.field == "tag_age", c.tag.as_deref()) {
                    let t = t.trim().to_string();
                    if !t.is_empty() && !out.contains(&t) {
                        out.push(t);
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(n, &mut out);
    out
}

/// Does any condition of this tree read `field`?
pub fn uses_field(n: &Node, field: &str) -> bool {
    match n {
        Node::All { of } | Node::Any { of } => of.iter().any(|c| uses_field(c, field)),
        Node::Not { of } => uses_field(of, field),
        Node::Cond(c) => c.field == field,
    }
}

/// The fields read from the hardlink index rather than from the torrent.
pub const LINK_FIELDS: &[&str] = &[
    "link_count",
    "external_links",
    "freeable_bytes",
    "data_missing",
    "shared_blocks",
];

/// Does this condition tree ask anything that needs the link scan?
///
/// The scan is one `stat` per file in the catalogue. Worth it when a rule uses
/// it, pure waste every fifteen minutes when none does -- and no workflow uses
/// it by default, so the common case must stay free.
pub fn needs_link_scan(n: &Node) -> bool {
    LINK_FIELDS.iter().any(|f| uses_field(n, f))
}

pub fn kind_of(field: &str) -> Option<Kind> {
    FIELDS.iter().find(|(n, _)| *n == field).map(|(_, k)| *k)
}

/// The name of a field's kind as the API spells it (`/api/workflows/fields`).
pub fn kind_name(field: &str) -> &'static str {
    match kind_of(field) {
        Some(Kind::Text) => "text",
        Some(Kind::Number) => "number",
        Some(Kind::Duration) => "duration",
        Some(Kind::Size) => "size",
        Some(Kind::Percent) => "percent",
        Some(Kind::Bool) => "bool",
        Some(Kind::Tags) => "tags",
        None => "unknown",
    }
}

/// What `field` reads on this torrent right now, for showing next to a
/// condition: a string, a number (seconds, bytes, a percentage or a plain
/// count according to the kind), a boolean, the list of tags, or null when the
/// torrent has no such value (`NEVER`, a tag not worn, a link fact not
/// measured). `tag` is the argument of `tag_age`.
pub fn current_value(f: &Facts, field: &str, tag: Option<&str>) -> serde_json::Value {
    use serde_json::Value;
    if field == "tag_age" {
        let tag = tag.map(str::trim).unwrap_or_default();
        return f
            .tag_ages
            .iter()
            .find(|(t, _)| t == tag)
            .map(|(_, age)| Value::from(*age))
            .unwrap_or(Value::Null);
    }
    match kind_of(field) {
        Some(Kind::Bool) => bool_of(f, field).map(Value::from).unwrap_or(Value::Null),
        Some(Kind::Tags) => Value::from(f.tags.clone()),
        Some(Kind::Text) => text_of(f, field).map(Value::from).unwrap_or(Value::Null),
        Some(_) => number_of(f, field)
            .filter(|n| n.is_finite())
            .map(Value::from)
            .unwrap_or(Value::Null),
        None => Value::Null,
    }
}

/// `2d`, `36h`, `90m`, `45s`, or a bare number of seconds.
///
/// A length of time is never negative and never `nan` or infinite, though
/// `f64::parse` accepts all three: `for: -5` or `for: nan` would otherwise read
/// as a delay that is already over, and `completed_age != nan` as true of every
/// torrent. They are not durations, so the rule that carries one does not
/// compile.
pub fn parse_duration(text: &str) -> Option<f64> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let (digits, mult) = match t.chars().last()? {
        'd' | 'D' => (&t[..t.len() - 1], 86400.0),
        'h' | 'H' => (&t[..t.len() - 1], 3600.0),
        'm' | 'M' => (&t[..t.len() - 1], 60.0),
        's' | 'S' => (&t[..t.len() - 1], 1.0),
        _ => (t, 1.0),
    };
    digits
        .trim()
        .parse::<f64>()
        .ok()
        .map(|n| n * mult)
        .filter(|s| s.is_finite() && *s >= 0.0)
}

/// `500GB` (decimal) and `500GiB` (binary) are different numbers.
///
/// Guessing which one somebody meant is how a "free space below 100GB" rule
/// fires 7% early or late forever without anybody noticing. Both are accepted
/// and neither is reinterpreted.
pub fn parse_size(text: &str) -> Option<f64> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    const UNITS: &[(&str, f64)] = &[
        ("kib", 1024.0),
        ("mib", 1024.0 * 1024.0),
        ("gib", 1024.0 * 1024.0 * 1024.0),
        ("tib", 1024.0 * 1024.0 * 1024.0 * 1024.0),
        ("kb", 1000.0),
        ("mb", 1e6),
        ("gb", 1e9),
        ("tb", 1e12),
        ("b", 1.0),
    ];
    for (suffix, mult) in UNITS {
        if let Some(head) = lower.strip_suffix(suffix) {
            return head.trim().parse::<f64>().ok().map(|n| n * mult);
        }
    }
    lower.parse::<f64>().ok()
}

fn number_for(field: &str, kind: Kind, value: &str) -> Option<f64> {
    // A target that is not a finite, non-negative number is no target: `nan`,
    // `inf` and `-1` all parse, and `ne nan` or `>= -1` would match every
    // torrent. No field here measures a negative quantity.
    number_for_raw(field, kind, value).filter(|n| n.is_finite() && *n >= 0.0)
}

fn number_for_raw(field: &str, kind: Kind, value: &str) -> Option<f64> {
    match kind {
        Kind::Duration => parse_duration(value),
        Kind::Size => parse_size(value),
        Kind::Percent | Kind::Number => value.trim().parse::<f64>().ok(),
        _ => {
            let _ = field;
            None
        }
    }
}

fn text_of<'a>(f: &'a Facts, field: &str) -> Option<&'a str> {
    Some(match field {
        "name" => &f.name,
        "info_hash" => &f.info_hash,
        "category" => &f.category,
        "state" => &f.state,
        "engine" => &f.engine,
        "save_path" => &f.save_path,
        "tracker_host" => &f.tracker_host,
        "tracker_error_msg" => &f.tracker_error_msg,
        "tracker_error_class" => &f.tracker_error_class,
        _ => return None,
    })
}

fn number_of(f: &Facts, field: &str) -> Option<f64> {
    Some(match field {
        "progress" => f.progress,
        "ratio" => f.ratio,
        "total_size" => f.total_size,
        "total_uploaded" => f.total_uploaded,
        "total_downloaded" => f.total_downloaded,
        "upload_rate" => f.upload_rate,
        "download_rate" => f.download_rate,
        "num_peers" => f.num_peers,
        "num_seeds" => f.num_seeds,
        "swarm_seeds" => f.swarm_seeds,
        "swarm_leechers" => f.swarm_leechers,
        "seeding_time" => f.seeding_time,
        "added_age" => f.added_age,
        "completed_age" => f.completed_age,
        "free_space" => f.free_space,
        "link_count" => f.link_count,
        "external_links" => f.external_links,
        "freeable_bytes" => f.freeable_bytes,
        _ => return None,
    })
}

fn bool_of(f: &Facts, field: &str) -> Option<bool> {
    Some(match field {
        "tracker_error" => f.tracker_error,
        "torrent_error" => f.torrent_error,
        "user_paused" => f.user_paused,
        "multi_file" => f.multi_file,
        "private" => f.private,
        // Offered in the picker and filled by the link index, but missing
        // here: in 4.3 the condition never matched, and NOT of it matched
        // every torrent.
        "data_missing" => f.data_missing,
        // The one flag that can be unknown: `None` flows out as "cannot
        // tell", which no `=`, `!=` nor `not` turns into a match.
        "shared_blocks" => return f.shared_blocks,
        _ => return None,
    })
}

/// Compare two numbers, with NaN meaning "this never happened".
///
/// Every ordering answers false against NaN, which is what makes a
/// never-completed torrent fail `completed_age < 1d` instead of matching it.
/// `Ne` is spelled out: leaving it to `!=` would answer true and hand the bug
/// straight back.
fn cmp_num(op: Op, left: f64, right: f64) -> bool {
    if left.is_nan() || right.is_nan() {
        return false;
    }
    match op {
        Op::Eq => left == right,
        Op::Ne => left != right,
        Op::Gt => left > right,
        Op::Ge => left >= right,
        Op::Lt => left < right,
        Op::Le => left <= right,
        _ => false,
    }
}

fn bad_value(field: &str, value: &str) -> CompileError {
    CompileError::BadValue {
        field: field.to_string(),
        value: value.to_string(),
    }
}

fn compile_cond(c: &Cond) -> Result<Judge, CompileError> {
    let kind = kind_of(&c.field).ok_or_else(|| CompileError::UnknownField(c.field.clone()))?;
    let field = c.field.clone();
    let op = c.op;

    // The age of ONE tag. A torrent that does not wear it has no age at all:
    // no match for any operator (NaN's rule, `ne` and `not` included), never
    // an infinite one that "older than" would match.
    if field == "tag_age" {
        let tag = c.tag.as_deref().map(str::trim).unwrap_or_default();
        if tag.is_empty() {
            return Err(CompileError::BadValue {
                field: "tag".into(),
                value: String::new(),
            });
        }
        let want = parse_duration(&c.value).ok_or_else(|| CompileError::BadValue {
            field: field.clone(),
            value: c.value.clone(),
        })?;
        let tag = tag.to_string();
        return Ok(Box::new(move |f: &Facts| {
            f.tag_ages
                .iter()
                .find(|(t, _)| *t == tag)
                .map(|(_, age)| cmp_num(op, *age, want))
        }));
    }

    match kind {
        Kind::Number | Kind::Duration | Kind::Size | Kind::Percent => {
            let want =
                number_for(&field, kind, &c.value).ok_or_else(|| CompileError::BadValue {
                    field: field.clone(),
                    value: c.value.clone(),
                })?;
            Ok(Box::new(move |f: &Facts| {
                number_of(f, &field)
                    .filter(|got| !got.is_nan())
                    .map(|got| cmp_num(op, got, want))
            }))
        }
        Kind::Bool => {
            // A flag is true or false, and is compared for equality only. A
            // blank or misspelt value used to read as "false" and match every
            // torrent whose flag is off.
            let want = match c.value.trim().to_ascii_lowercase().as_str() {
                "true" | "yes" | "1" => true,
                "false" | "no" | "0" => false,
                _ => return Err(bad_value(&c.field, &c.value)),
            };
            if !matches!(op, Op::Eq | Op::Ne) {
                return Err(bad_value(&c.field, &c.value));
            }
            Ok(Box::new(move |f: &Facts| {
                bool_of(f, &field).map(|got| match op {
                    Op::Ne => got != want,
                    _ => got == want,
                })
            }))
        }
        Kind::Tags => {
            // An empty tag is worn by no torrent: "does not have it" would be
            // true of every one.
            let want = c.value.trim().to_string();
            if want.is_empty() {
                return Err(bad_value(&c.field, &c.value));
            }
            Ok(Box::new(move |f: &Facts| {
                let present = f.tags.iter().any(|t| t == &want);
                Some(match op {
                    Op::NotHasTag | Op::Ne | Op::NotContains => !present,
                    _ => present,
                })
            }))
        }
        Kind::Text => {
            // A blank value is a real value only where blank is a real state:
            // an uncategorised torrent, a tracker with no error. Anywhere else
            // `contains ""` and `ne ""` are true of every torrent, and a blank
            // regex matches everything.
            let blank_is_a_value = matches!(op, Op::Eq | Op::Ne)
                && matches!(
                    field.as_str(),
                    "category" | "tracker_host" | "tracker_error_msg" | "tracker_error_class"
                );
            if c.value.is_empty() && !blank_is_a_value {
                return Err(bad_value(&c.field, &c.value));
            }
            if op == Op::Matches {
                let re = regex::RegexBuilder::new(&c.value)
                    .size_limit(REGEX_SIZE_LIMIT)
                    .build()
                    .map_err(|e| CompileError::BadRegex(e.to_string()))?;
                return Ok(Box::new(move |f: &Facts| {
                    text_of(f, &field).map(|got| re.is_match(got))
                }));
            }
            // Case-insensitive, like qui: a category typed `Done` and stored
            // `done` is the same category to everyone except a comparison.
            let want = c.value.to_lowercase();
            Ok(Box::new(move |f: &Facts| {
                let got = text_of(f, &field)?.to_lowercase();
                Some(match op {
                    Op::Eq => got == want,
                    Op::Ne => got != want,
                    Op::Contains => got.contains(&want),
                    Op::NotContains => !got.contains(&want),
                    Op::StartsWith => got.starts_with(&want),
                    Op::EndsWith => got.ends_with(&want),
                    _ => false,
                })
            }))
        }
    }
}

/// `tag_age` judged on the clock of `timing`, not on the instant the ages were
/// read: a preview moves that clock forward to ask when the rule will hold,
/// and a tag grows older with it. A real pass never moves it. On the
/// "held long enough" clock of a preview, "older than" holds for any torrent
/// that wears the tag: the age is the time that is waited for.
fn compile_tag_age_in(c: &Cond, timing: &Arc<Timing>) -> Result<Judge, CompileError> {
    let fixed = compile_cond(c)?;
    let (Some(tag), Some(want)) = (c.tag.as_deref().map(str::trim), parse_duration(&c.value))
    else {
        return Ok(fixed);
    };
    let (tag, op, timing) = (tag.to_string(), c.op, timing.clone());
    Ok(Box::new(move |f: &Facts| {
        f.tag_ages.iter().find(|(t, _)| *t == tag).map(|(_, age)| {
            (timing.is_ungated() && matches!(op, Op::Gt | Op::Ge))
                || cmp_num(op, *age + timing.elapsed() as f64, want)
        })
    }))
}

/// When a `tag_age` condition that carries a `for` will have held long enough
/// on this torrent: the row of the record plus the `for` if the pass has seen
/// the condition true, else the moment the tag reaches the age plus the `for`
/// (the `for` runs from the moment the comparison becomes true, not before).
pub fn tag_age_hold_due(c: &Cond, f: &Facts, timing: &Timing, secs: i64) -> i64 {
    if let Some(row) = timing.recorded(&condition_key(c), &f.info_hash) {
        return row.saturating_add(secs);
    }
    let origin = timing.origin();
    let tag = c.tag.as_deref().map(str::trim).unwrap_or_default();
    let age = f.tag_ages.iter().find(|(t, _)| t == tag).map(|(_, a)| *a);
    let want = parse_duration(&c.value);
    let start = match (age, want) {
        (Some(age), Some(want)) if matches!(c.op, Op::Gt | Op::Ge) => {
            origin.max((origin - age.round() as i64).saturating_add(want.round() as i64))
        }
        _ => origin,
    };
    start.saturating_add(secs)
}

/// The distinct `tag_age` conditions of a tree.
pub fn tag_age_conditions(n: &Node) -> Vec<&Cond> {
    fn walk<'a>(n: &'a Node, out: &mut Vec<&'a Cond>) {
        match n {
            Node::All { of } | Node::Any { of } => of.iter().for_each(|c| walk(c, out)),
            Node::Not { of } => walk(of, out),
            Node::Cond(c) => {
                if c.field == "tag_age" && !out.iter().any(|o| condition_key(o) == condition_key(c))
                {
                    out.push(c);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(n, &mut out);
    out
}

/// One condition judged on the torrent as it is now, its `for` ignored.
pub fn compile_raw(c: &Cond) -> Result<Matcher, CompileError> {
    compile_cond(c).map(matcher)
}

/// Compile a condition tree into one closure.
///
/// A condition carrying `for` can only be judged against a `Timing`; compiled
/// without one it never holds, which is the safe answer (nothing acts on a
/// duration nobody measured).
#[cfg(test)]
pub fn compile(node: &Node) -> Result<Matcher, CompileError> {
    compile_in(node, None)
}

/// `compile`, with the record of how long each condition has held.
pub fn compile_in(node: &Node, timing: Option<&Arc<Timing>>) -> Result<Matcher, CompileError> {
    judge_in(node, timing).map(matcher)
}

fn judge_in(node: &Node, timing: Option<&Arc<Timing>>) -> Result<Judge, CompileError> {
    match node {
        Node::Cond(c) => {
            let raw = match timing {
                Some(t) if c.field == "tag_age" => compile_tag_age_in(c, t)?,
                _ => compile_cond(c)?,
            };
            let Some(secs) = hold_secs(c)? else {
                return Ok(raw);
            };
            // ⭐ A `tag_age` with a `for`: the `for` starts to run once the tag
            // is old enough, not when the pass first looks.
            if c.field == "tag_age" {
                let c = c.clone();
                let timing = timing.cloned();
                return Ok(Box::new(move |f: &Facts| {
                    raw(f).map(|now| {
                        now && timing.as_ref().is_some_and(|t| {
                            t.is_ungated()
                                || t.origin() + t.elapsed() >= tag_age_hold_due(&c, f, t, secs)
                        })
                    })
                }));
            }
            let (key, timing) = (condition_key(c), timing.cloned());
            Ok(Box::new(move |f: &Facts| {
                raw(f).map(|now| {
                    now && timing
                        .as_ref()
                        .is_some_and(|t| t.held(&key, &f.info_hash, secs))
                })
            }))
        }
        Node::Not { of } => {
            let inner = judge_in(of, timing)?;
            Ok(Box::new(move |f: &Facts| inner(f).map(|v| !v)))
        }
        Node::All { of } => {
            if of.is_empty() {
                return Err(CompileError::Empty);
            }
            let parts: Vec<Judge> = of
                .iter()
                .map(|n| judge_in(n, timing))
                .collect::<Result<_, _>>()?;
            Ok(Box::new(move |f: &Facts| settle(&parts, f, false)))
        }
        Node::Any { of } => {
            if of.is_empty() {
                return Err(CompileError::Empty);
            }
            let parts: Vec<Judge> = of
                .iter()
                .map(|n| judge_in(n, timing))
                .collect::<Result<_, _>>()?;
            Ok(Box::new(move |f: &Facts| settle(&parts, f, true)))
        }
    }
}

/// `all` and `any` over parts that may not know: one part equal to `decides`
/// (a false one for `all`, a true one for `any`) settles it whatever the
/// others say; otherwise one unknown part leaves the whole unknown.
fn settle(parts: &[Judge], f: &Facts, decides: bool) -> Option<bool> {
    let mut unknown = false;
    for part in parts {
        match part(f) {
            Some(v) if v == decides => return Some(decides),
            Some(_) => {}
            None => unknown = true,
        }
    }
    (!unknown).then_some(!decides)
}

// ---------------------------------------------------------------------------
// Durations of state: "for at least"
// ---------------------------------------------------------------------------
//
// "Paused for more than 7 days", "no hardlink for 3 days", "in error for 5
// days" are not events: nothing happens when a hardlink is absent, and nothing
// logs it. The only way to know is to remember WHEN a condition became true.
//
// One row, `rule_since(workflow, condition key, info hash, since)`, exists
// for every torrent on which a `for` condition is true right now. A pass
// writes only the TRANSITIONS: a torrent that just became true gets a row, a
// torrent that just became false loses it, an unchanged one is not touched --
// at a million torrents the table can hold a million rows, so a pass that
// rewrote them would be the load. The action waits until `now - since >=
// for`. The resolution is the pass cadence: a condition seen true at 10:00
// and `for: 1h` fires on the first pass at or after 11:00.
//
// ⭐ The condition KEY derives from the condition's content (field, operator,
// value), never from its position, so reordering the conditions of a workflow
// keeps every date. Editing the field, operator or value is a different
// condition and starts from zero, on purpose. The duration itself is NOT in
// the key: lengthening or shortening `for` keeps the date the condition has
// been true since, which is what the person means.
//
// Safe default: a database that has no rows has nothing to go on, so a new
// `for` condition counts from the first pass that sees it. Nothing is ever
// assumed to have held "since before".
//
// ⚠️ Where a field that is a time per TAG ("tag older than...") will go: it
// needs no row here. Its date is the tag's own (the `tag_since` table), so it
// becomes a `Facts` number filled by the row builder and an entry in FIELDS,
// compared like `added_age`. It would also take a `for`, which then counts
// the time the comparison has held, a different thing from the tag's age.

/// `for` of a condition in seconds. None: absent, blank or zero, which all
/// mean "judge it now".
pub fn hold_secs(c: &Cond) -> Result<Option<i64>, CompileError> {
    let Some(text) = c.hold.as_deref().filter(|t| !t.trim().is_empty()) else {
        return Ok(None);
    };
    // `parse_duration` has already refused a negative or non-finite value.
    match parse_duration(text) {
        Some(s) => Ok((s >= 1.0).then_some(s.round() as i64)),
        None => Err(CompileError::BadValue {
            field: "for".into(),
            value: text.to_string(),
        }),
    }
}

/// The identity of a condition across saves: sixteen hex digits derived from
/// field, operator and value. See the section comment for why not its index.
pub fn condition_key(c: &Cond) -> String {
    use sha1::{Digest, Sha1};
    let op = serde_json::to_string(&c.op).unwrap_or_default();
    let mut h = Sha1::new();
    h.update(c.field.as_bytes());
    h.update([0]);
    h.update(op.as_bytes());
    h.update([0]);
    h.update(c.value.trim().as_bytes());
    // The tag is part of what the condition says: two tags are two conditions.
    // Only when there is one, so the key of every other condition is unchanged.
    if let Some(tag) = c.tag.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        h.update([0]);
        h.update(tag.as_bytes());
    }
    typhon_engine::torrent::hex_encode_bytes(&h.finalize()[..8])
}

/// A condition of a workflow that carries a `for`.
#[derive(Debug, Clone)]
pub struct TimedCond {
    pub key: String,
    pub secs: i64,
    pub cond: Cond,
}

/// Every `for` condition of a tree, one per distinct key.
pub fn timed_conditions(n: &Node) -> Result<Vec<TimedCond>, CompileError> {
    fn walk(n: &Node, out: &mut Vec<TimedCond>) -> Result<(), CompileError> {
        match n {
            Node::All { of } | Node::Any { of } => of.iter().try_for_each(|c| walk(c, out)),
            Node::Not { of } => walk(of, out),
            Node::Cond(c) => {
                if let Some(secs) = hold_secs(c)? {
                    let key = condition_key(c);
                    if !out.iter().any(|t| t.key == key) {
                        out.push(TimedCond {
                            key,
                            secs,
                            cond: c.clone(),
                        });
                    }
                }
                Ok(())
            }
        }
    }
    let mut out = Vec::new();
    walk(n, &mut out)?;
    Ok(out)
}

/// condition key -> info hash -> unix seconds it has been true since.
pub type SinceRows = std::collections::HashMap<String, std::collections::HashMap<String, i64>>;

/// How long each `for` condition has held, as of one pass.
///
/// A torrent with no row on a condition that is true has just become true:
/// its date is the pass itself (`origin`), whether or not the row has been
/// written yet. That makes a first pass, a preview and a pass whose write
/// failed all answer the same: not yet.
pub struct Timing {
    now: std::sync::atomic::AtomicI64,
    origin: i64,
    ungated: bool,
    rows: Arc<SinceRows>,
}

impl Timing {
    pub fn new(now: i64, rows: SinceRows) -> Self {
        Timing {
            now: now.into(),
            origin: now,
            ungated: false,
            rows: Arc::new(rows),
        }
    }
    /// The same record, answering "held long enough" to everything: what a
    /// preview needs to find the torrents that are only waiting on time.
    pub fn ungated(&self) -> Self {
        Timing {
            now: self.now.load(std::sync::atomic::Ordering::Relaxed).into(),
            origin: self.origin,
            ungated: true,
            rows: self.rows.clone(),
        }
    }
    /// Move the clock, to ask when a torrent will be due. Only a preview does.
    pub fn set_now(&self, t: i64) {
        self.now.store(t, std::sync::atomic::Ordering::Relaxed);
    }
    /// Seconds the clock has been moved from the pass's own time. Zero except
    /// in a preview asking when a rule will hold.
    pub fn elapsed(&self) -> i64 {
        self.now.load(std::sync::atomic::Ordering::Relaxed) - self.origin
    }
    /// Is this the clock that answers "held long enough" to everything?
    pub fn is_ungated(&self) -> bool {
        self.ungated
    }
    /// The pass's own time: what a torrent with no row counts from.
    pub fn origin(&self) -> i64 {
        self.origin
    }
    /// The date of the row, if the torrent has one.
    pub fn recorded(&self, key: &str, hash: &str) -> Option<i64> {
        self.rows.get(key).and_then(|m| m.get(hash)).copied()
    }
    fn since(&self, key: &str, hash: &str) -> i64 {
        self.recorded(key, hash).unwrap_or(self.origin)
    }
    pub fn held(&self, key: &str, hash: &str, secs: i64) -> bool {
        self.ungated
            || self.now.load(std::sync::atomic::Ordering::Relaxed) - self.since(key, hash) >= secs
    }
    /// When a condition true since its row (or this pass) has held `secs`.
    pub fn due(&self, key: &str, hash: &str, secs: i64) -> i64 {
        self.since(key, hash).saturating_add(secs)
    }
}

/// What a pass changes in the record: the transitions and nothing else.
#[derive(Debug, Default)]
pub struct SinceDelta<'a> {
    /// (index into the timed conditions, info hash): became true.
    pub put: Vec<(usize, &'a str)>,
    /// (condition key, info hash): became false, or its condition is gone.
    pub del: Vec<(String, String)>,
}

/// Compare what is true now with what the record says, and return the
/// difference. Reads `rows` once, writes nothing.
///
/// Every `for` condition is judged on its own, whatever the rest of the tree
/// says: a condition skipped because a sibling was false must still keep or
/// lose its row.
pub fn since_delta<'a>(
    timed: &[TimedCond],
    facts: &'a [Facts],
    rows: &SinceRows,
) -> Result<SinceDelta<'a>, CompileError> {
    let mut out = SinceDelta::default();
    for (i, t) in timed.iter().enumerate() {
        let raw = compile_raw(&t.cond)?;
        let have = rows.get(&t.key);
        let mut kept: std::collections::HashSet<&str> = Default::default();
        let mut lost: Vec<&str> = Vec::new();
        for f in facts {
            let on = raw(f);
            let has = have.is_some_and(|m| m.contains_key(f.info_hash.as_str()));
            match (on, has) {
                (true, false) => out.put.push((i, f.info_hash.as_str())),
                (true, true) => {
                    kept.insert(f.info_hash.as_str());
                }
                (false, true) => lost.push(f.info_hash.as_str()),
                (false, false) => {}
            }
        }
        // A hash held by two engines is one row: it stays while any copy holds.
        for h in lost {
            if !kept.contains(h) {
                out.del.push((t.key.clone(), h.to_string()));
            }
        }
    }
    // A condition edited or removed leaves rows nobody reads.
    for (key, m) in rows {
        if !timed.iter().any(|t| &t.key == key) {
            out.del.extend(m.keys().map(|h| (key.clone(), h.clone())));
        }
    }
    Ok(out)
}

fn count_nodes(n: &Node) -> usize {
    match n {
        Node::Cond(_) => 1,
        Node::Not { of } => 1 + count_nodes(of),
        Node::All { of } | Node::Any { of } => 1 + of.iter().map(count_nodes).sum::<usize>(),
    }
}

/// Compile a whole workflow, refusing the shapes that are always mistakes.
pub fn compile_workflow(w: &Workflow) -> Result<Matcher, CompileError> {
    compile_workflow_in(w, None)
}

/// `compile_workflow`, judging `for` conditions against `timing`.
pub fn compile_workflow_in(
    w: &Workflow,
    timing: Option<&Arc<Timing>>,
) -> Result<Matcher, CompileError> {
    if w.then.is_empty() {
        return Err(CompileError::NoActions);
    }
    let nodes = count_nodes(&w.when);
    if nodes > MAX_CONDITIONS {
        return Err(CompileError::TooManyConditions(nodes));
    }
    if w.then.iter().any(Action::is_delete) && w.then.len() > 1 {
        return Err(CompileError::DeleteNotAlone);
    }
    let http_url = |url: &str| {
        let u = url.trim().to_ascii_lowercase();
        let host = u
            .strip_prefix("https://")
            .or_else(|| u.strip_prefix("http://"))
            .unwrap_or("");
        !host.is_empty() && !host.starts_with('/')
    };
    for a in &w.then {
        match a {
            Action::Webhook { url } if !http_url(url) => {
                return Err(CompileError::BadWebhookUrl(url.clone()));
            }
            Action::SetLocation { to, .. } => {
                let p = std::path::Path::new(to.trim());
                // A drive or UNC prefix is part of a plain absolute path on
                // Windows: 4.3 refused `D:\data` and every other path there.
                let plain = p.components().all(|c| {
                    matches!(
                        c,
                        std::path::Component::Prefix(_)
                            | std::path::Component::RootDir
                            | std::path::Component::Normal(_)
                    )
                });
                if !p.is_absolute() || !plain {
                    return Err(CompileError::BadLocation(to.clone()));
                }
            }
            Action::Graduate { to, .. } if to.trim().is_empty() => {
                return Err(CompileError::NoGraduateTarget);
            }
            Action::AddTrackers { urls, list_url } => {
                if let Some(bad) = urls
                    .iter()
                    .find(|u| !crate::trackerlists::is_announce_url(u))
                {
                    return Err(CompileError::BadTracker(bad.clone()));
                }
                if !list_url.trim().is_empty() && !http_url(list_url) {
                    return Err(CompileError::BadTracker(list_url.clone()));
                }
                if urls.is_empty() && list_url.trim().is_empty() {
                    return Err(CompileError::NoTrackers);
                }
            }
            _ => {}
        }
    }
    // ⭐ A webhook is never "already done", so on a timer it fires for every
    // match on every pass. It is sent in the pass where another action
    // actually changes the torrent -- which then converges -- and that other
    // action has to exist.
    if w.trigger == Trigger::Schedule
        && w.then.iter().any(Action::is_webhook)
        && w.then.iter().all(Action::is_webhook)
    {
        return Err(CompileError::WebhookAlone);
    }
    if w.trigger.is_event() {
        if !timed_conditions(&w.when)?.is_empty() {
            return Err(CompileError::ForOnEvent);
        }
        if uses_field(&w.when, "tag_age") {
            return Err(CompileError::TagAgeOnEvent);
        }
        if let Some(f) = LINK_FIELDS.iter().find(|f| uses_field(&w.when, f)) {
            return Err(CompileError::LinkFieldOnEvent(f.to_string()));
        }
        // No condition is a real rule here: "every download that finishes",
        // "every torrent that arrives". On a schedule the same empty tree is
        // the whole catalogue, which is why it stays refused there.
        if matches!(&w.when, Node::All { of } | Node::Any { of } if of.is_empty()) {
            return Ok(Box::new(|_: &Facts| true));
        }
    }
    compile_in(&w.when, timing)
}

/// Is this torrent already how the action would leave it?
///
/// The convergence check, and the reason a workflow settles instead of
/// rewriting the same tag every fifteen minutes. Without it `applied` counts
/// passes rather than changes, and the activity log becomes unreadable within
/// a day.
pub fn already_satisfied(action: &Action, f: &Facts) -> bool {
    match action {
        Action::Pause => f.user_paused,
        Action::Resume => !f.user_paused,
        Action::SetCategory { to } => f.category.eq_ignore_ascii_case(to),
        Action::AddTags { tags } => tags.iter().all(|t| f.tags.contains(t)),
        Action::RemoveTags { tags } => tags.iter().all(|t| !f.tags.contains(t)),
        // Deleting is never already done: the torrent is still here.
        Action::Delete { .. } => false,
        // Nor is telling someone. When it is sent is decided by `evaluate`.
        Action::Webhook { .. } => false,
        Action::SetLocation { to, .. } => same_folder(&f.save_path, to),
        // Done once the torrent wears the target category: the job files it
        // there when its data has arrived. While the job runs the label is
        // still the old one, and the hook treats a job already queued as done.
        Action::Graduate { to, .. } => f.category.eq_ignore_ascii_case(to.trim()),
        // A private torrent counts as done: it is never touched, and skipping
        // it here keeps it out of the pass instead of failing every time.
        // A list not fetched yet is not done; the action fetches it.
        Action::AddTrackers { urls, list_url } => {
            if f.private {
                return true;
            }
            let listed = if list_url.trim().is_empty() {
                Some(Vec::new())
            } else {
                crate::trackerlists::cached(list_url.trim())
            };
            match listed {
                None => false,
                Some(l) => urls
                    .iter()
                    .chain(l.iter())
                    .all(|u| f.trackers.iter().any(|t| t == u)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `not` of a value the torrent does not have is no match either: a
    /// delete guard written as `not(external_links > 0)` must not fire on a
    /// torrent nobody has measured.
    #[test]
    fn not_of_an_unknown_value_does_not_match() {
        let cond = |field: &str, op: Op, value: &str| {
            Node::Cond(Cond {
                field: field.into(),
                op,
                value: value.into(),
                hold: None,
                tag: None,
            })
        };
        let not = |n: Node| Node::Not { of: Box::new(n) };
        let holds = |n: &Node, f: &Facts| compile(n).unwrap()(f);

        let unmeasured = Facts {
            external_links: NEVER,
            ratio: 2.0,
            ..Facts::default()
        };
        let free = Facts {
            external_links: 0.0,
            ..unmeasured.clone()
        };
        let linked = || cond("external_links", Op::Gt, "0");
        let seeded = || cond("ratio", Op::Gt, "1");
        let unseeded = || cond("ratio", Op::Lt, "1");

        assert!(!holds(&not(linked()), &unmeasured));
        assert!(holds(&not(linked()), &free));
        // Twice negated is still unknown, and so is a group that depends on it.
        assert!(!holds(&not(not(linked())), &unmeasured));
        for group in [
            Node::All {
                of: vec![seeded(), linked()],
            },
            Node::Any {
                of: vec![unseeded(), linked()],
            },
        ] {
            assert!(!holds(&group, &unmeasured));
            assert!(!holds(&not(group), &unmeasured));
        }
        // A part that settles the group on its own still does.
        let none = Node::All {
            of: vec![unseeded(), linked()],
        };
        assert!(holds(&not(none), &unmeasured));
        let either = Node::Any {
            of: vec![seeded(), linked()],
        };
        assert!(holds(&either, &unmeasured));
    }

    /// `shared_blocks` is a flag that can be UNKNOWN (ZFS, not measured, an
    /// old measurement). Whatever is asked of it, unknown is "cannot tell":
    /// `= false`, `!= true` and `not(= true)` do not match, and a deletion
    /// rule that requires "no shared blocks" selects nothing.
    #[test]
    fn reflink_shared_blocks_unknown_never_matches_in_any_spelling() {
        let cond = |field: &str, op: Op, value: &str| {
            Node::Cond(Cond {
                field: field.into(),
                op,
                value: value.into(),
                hold: None,
                tag: None,
            })
        };
        let judge = |n: &Node, f: &Facts| judge_in(n, None).unwrap()(f);
        let unknown = Facts {
            external_links: 0.0,
            shared_blocks: None,
            ..Facts::default()
        };
        let yes = Facts {
            shared_blocks: Some(true),
            ..unknown.clone()
        };
        let no = Facts {
            shared_blocks: Some(false),
            ..unknown.clone()
        };
        let is = |v: &str| cond("shared_blocks", Op::Eq, v);
        let not_true = cond("shared_blocks", Op::Ne, "true");
        let not_of_true = Node::Not {
            of: Box::new(is("true")),
        };
        for n in [&is("false"), &is("true"), &not_true, &not_of_true] {
            assert_eq!(judge(n, &unknown), None, "{n:?} on an unknown value");
        }
        assert_eq!(judge(&is("true"), &yes), Some(true));
        assert_eq!(judge(&is("false"), &yes), Some(false));
        assert_eq!(judge(&is("false"), &no), Some(true));
        assert_eq!(judge(&not_true, &no), Some(true));
        assert_eq!(judge(&not_of_true, &no), Some(true));
        assert_eq!(judge(&not_of_true, &yes), Some(false));

        // The deletion rule: nobody else holds a name AND no shared blocks.
        let delete_rule = Node::All {
            of: vec![cond("external_links", Op::Eq, "0"), is("false")],
        };
        let m = compile(&delete_rule).unwrap();
        assert!(!m(&unknown), "unknown selects nothing");
        assert!(!m(&yes), "shared blocks are kept");
        assert!(m(&no), "measured unshared is selected");
        assert!(uses_field(&delete_rule, "shared_blocks"));
        assert!(needs_link_scan(&delete_rule));
        assert_eq!(
            current_value(&unknown, "shared_blocks", None),
            serde_json::Value::Null
        );
        assert_eq!(
            current_value(&yes, "shared_blocks", None),
            serde_json::Value::Bool(true)
        );
    }

    /// `data_missing` is read like every other flag: 4.3 offered it and
    /// answered None for it, so it never matched and its NOT matched all.
    #[test]
    fn data_missing_matches_a_torrent_whose_files_are_gone() {
        let cond = |v: &str| {
            Node::Cond(Cond {
                field: "data_missing".into(),
                op: Op::Eq,
                value: v.into(),
                hold: None,
                tag: None,
            })
        };
        let m = compile(&cond("true")).unwrap();
        let gone = Facts {
            data_missing: true,
            ..Default::default()
        };
        assert!(m(&gone));
        assert!(!m(&Facts::default()));
        let not = compile(&Node::Not {
            of: Box::new(cond("true")),
        })
        .unwrap();
        assert!(not(&Facts::default()) && !not(&gone));
    }

    #[test]
    fn a_move_is_done_once_the_torrent_is_in_the_folder() {
        let f = Facts {
            save_path: "/data/final".into(),
            ..Default::default()
        };
        let mv = |to: &str| Action::SetLocation {
            to: to.into(),
            allow_breaking_hardlinks: false,
        };
        assert!(
            already_satisfied(&mv("/data/final/"), &f),
            "a trailing slash is the same folder"
        );
        assert!(!already_satisfied(&mv("/data/temp"), &f));
    }

    #[test]
    fn trackers_are_done_when_present_and_always_on_a_private_torrent() {
        let add = Action::AddTrackers {
            urls: vec!["udp://a.example:1/announce".into()],
            list_url: String::new(),
        };
        let mut f = Facts {
            trackers: vec!["udp://a.example:1/announce".into()],
            ..Default::default()
        };
        assert!(already_satisfied(&add, &f));
        f.trackers.clear();
        assert!(!already_satisfied(&add, &f));
        f.private = true;
        assert!(already_satisfied(&add, &f), "never touched, so never due");
        let listed = Action::AddTrackers {
            urls: vec![],
            list_url: "https://lists.example/never-fetched.txt".into(),
        };
        assert!(
            !already_satisfied(&listed, &Facts::default()),
            "a list not fetched yet is not done"
        );
    }

    /// A pass pays for `free_space` -- a `statvfs` per save path -- only when
    /// a condition reads it, however deep in the tree.
    #[test]
    fn a_field_is_found_wherever_the_tree_puts_it() {
        let c = |f: &str| {
            Node::Cond(Cond {
                field: f.into(),
                op: Op::Eq,
                value: "0".into(),
                hold: None,
                tag: None,
            })
        };
        let tree = Node::All {
            of: vec![
                c("external_links"),
                Node::Any {
                    of: vec![
                        c("category"),
                        Node::Not {
                            of: Box::new(c("free_space")),
                        },
                    ],
                },
            ],
        };
        assert!(uses_field(&tree, "free_space"));
        assert!(uses_field(&tree, "external_links"));
        assert!(!uses_field(
            &Node::All {
                of: vec![c("external_links"), c("category")]
            },
            "free_space"
        ));
    }

    fn facts() -> Facts {
        Facts {
            name: "Shirley.2024.MULTi.1080p".into(),
            category: "animes".into(),
            tags: vec!["keep".into()],
            tracker_host: "tracker.example.net".into(),
            progress: 100.0,
            ratio: 2.5,
            seeding_time: 3.0 * 86400.0,
            completed_age: 3.0 * 86400.0,
            total_size: 2.0 * 1024.0 * 1024.0 * 1024.0,
            ..Default::default()
        }
    }

    fn m(node: Node, f: &Facts) -> bool {
        compile(&node).expect("compiles")(f)
    }

    fn cond(field: &str, op: Op, value: &str) -> Node {
        Node::Cond(Cond {
            field: field.into(),
            op,
            value: value.into(),
            hold: None,
            tag: None,
        })
    }

    /// The two examples that motivated the feature, and its whole point.
    #[test]
    fn the_two_canonical_workflows_match() {
        let f = facts();
        // "file it under done once it is finished"
        let finished = Node::All {
            of: vec![
                cond("progress", Op::Ge, "100"),
                cond("category", Op::Eq, "animes"),
            ],
        };
        assert!(m(finished, &f));

        // "seed for two days, then stop" -- expressed on completed_age,
        // because nothing writes seeding_time in 4.x. See FIELDS.
        assert!(m(cond("completed_age", Op::Ge, "2d"), &f));
        assert!(!m(cond("completed_age", Op::Ge, "7d"), &f));
    }

    /// The reason a flat AND list was not enough.
    #[test]
    fn or_groups_nest_inside_and_groups() {
        let f = facts();
        let node = Node::All {
            of: vec![
                Node::Any {
                    of: vec![
                        cond("tracker_host", Op::Eq, "nope.example"),
                        cond("tracker_host", Op::EndsWith, "example.net"),
                    ],
                },
                cond("ratio", Op::Ge, "2"),
            ],
        };
        assert!(m(node, &f));

        // The OR still has to be satisfied by something.
        let node = Node::All {
            of: vec![
                Node::Any {
                    of: vec![
                        cond("tracker_host", Op::Eq, "nope.example"),
                        cond("tracker_host", Op::Eq, "also-nope.example"),
                    ],
                },
                cond("ratio", Op::Ge, "2"),
            ],
        };
        assert!(!m(node, &f));
    }

    /// ⭐ The bug the Go v1 found by breaking a test, kept dead here.
    ///
    /// A torrent that never completed must not satisfy "completed less than a
    /// day ago". Every finite sentinel does; NaN is the only value that does
    /// not, and `!=` has to be spelled out or it comes back.
    #[test]
    fn a_never_completed_torrent_matches_no_completion_rule() {
        let f = Facts {
            completed_age: NEVER,
            ..Default::default()
        };
        for op in [Op::Lt, Op::Le, Op::Gt, Op::Ge, Op::Eq, Op::Ne] {
            assert!(
                !m(cond("completed_age", op, "1d"), &f),
                "{op:?} must be false against a completion that never happened"
            );
        }
        // A torrent that DID complete still compares normally.
        let done = Facts {
            completed_age: 3600.0,
            ..Default::default()
        };
        assert!(m(cond("completed_age", Op::Lt, "1d"), &done));
    }

    #[test]
    fn durations_and_sizes_are_read_the_way_they_are_written() {
        assert_eq!(parse_duration("2d"), Some(172800.0));
        assert_eq!(parse_duration("36h"), Some(129600.0));
        assert_eq!(parse_duration("90"), Some(90.0));
        // GB and GiB differ by 7% at this size. Neither is reinterpreted.
        assert_eq!(parse_size("500GB"), Some(5e11));
        assert_eq!(parse_size("500GiB"), Some(536870912000.0));
        assert_ne!(parse_size("500GB"), parse_size("500GiB"));
    }

    /// A duration is a length of time: never negative, never `nan` or
    /// infinite. `parse_duration` used to hand back whatever `f64::parse`
    /// accepted, so `-5` and `nan` were durations.
    #[test]
    fn a_negative_or_non_finite_duration_is_not_a_duration() {
        for bad in [
            "-5", "-5s", "-1d", "-0.5h", "nan", "NaN", "nand", "inf", "-inf", "infinity", "infh",
            "1e999", "1e999d",
        ] {
            assert_eq!(parse_duration(bad), None, "{bad:?} is not a duration");
        }
        assert_eq!(parse_duration("0"), Some(0.0));
        assert_eq!(parse_duration("1.5h"), Some(5400.0));
        assert_eq!(parse_duration(" 45s "), Some(45.0));
        assert_eq!(parse_duration("90m"), Some(5400.0));
    }

    /// The same value in a condition, in a `tag_age` condition and as the
    /// `for` of a condition: refused when the rule is compiled, with a message
    /// that says what a duration is. `completed_age != nan` used to compile and
    /// to hold for every torrent (`!=` against NaN is true).
    #[test]
    fn a_rule_with_a_negative_or_non_finite_duration_does_not_compile() {
        for bad in ["-5", "-2d", "nan", "inf", "1e999"] {
            let field = |name: &str| CompileError::BadValue {
                field: name.into(),
                value: bad.into(),
            };
            assert_eq!(
                compile(&cond("completed_age", Op::Ne, bad)).err(),
                Some(field("completed_age")),
                "a condition on {bad:?}"
            );
            let mut tag_age = Cond {
                field: "tag_age".into(),
                op: Op::Gt,
                value: bad.into(),
                hold: None,
                tag: Some("old".into()),
            };
            assert_eq!(
                compile(&Node::Cond(tag_age.clone())).err(),
                Some(field("tag_age")),
                "a tag age of {bad:?}"
            );
            tag_age.value = "1d".into();
            tag_age.hold = Some(bad.into());
            assert_eq!(
                compile(&Node::Cond(tag_age)).err(),
                Some(field("for")),
                "a tag age held for {bad:?}"
            );
            let mut held = Cond {
                field: "seeding_time".into(),
                op: Op::Gt,
                value: "1d".into(),
                hold: Some(bad.into()),
                tag: None,
            };
            assert_eq!(
                hold_secs(&held).err(),
                Some(field("for")),
                "a for of {bad:?}"
            );
            assert_eq!(
                compile(&Node::Cond(held.clone())).err(),
                Some(field("for")),
                "a compiled for of {bad:?}"
            );
            // A delay is the one thing a rule may omit: blank or zero judge now.
            held.hold = Some("0".into());
            assert_eq!(hold_secs(&held), Ok(None));
        }
        let msg = CompileError::BadValue {
            field: "for".into(),
            value: "-5".into(),
        }
        .to_string();
        assert!(
            msg.contains("\"-5\"") && msg.contains("never negative"),
            "the message names the value and what a duration is: {msg}"
        );
    }

    // ----- comparisons -----------------------------------------------------

    /// Each operator judged below, at, and above the value: `>` and `>=` (and
    /// `<`, `<=`) differ only at the value itself.
    #[test]
    fn every_number_operator_is_judged_below_at_and_above_the_value() {
        let at = |peers: f64| Facts {
            num_peers: peers,
            ..Default::default()
        };
        // (operator, holds at 4, at 5, at 6) against "5".
        for (op, expected) in [
            (Op::Eq, [false, true, false]),
            (Op::Ne, [true, false, true]),
            (Op::Gt, [false, false, true]),
            (Op::Ge, [false, true, true]),
            (Op::Lt, [true, false, false]),
            (Op::Le, [true, true, false]),
            // Not a number's operators.
            (Op::Contains, [false, false, false]),
            (Op::HasTag, [false, false, false]),
            (Op::Matches, [false, false, false]),
        ] {
            let got = [4.0, 5.0, 6.0].map(|p| m(cond("num_peers", op, "5"), &at(p)));
            assert_eq!(got, expected, "{op:?}");
        }
        assert!(m(
            cond("ratio", Op::Ge, "1.5"),
            &Facts {
                ratio: 1.5,
                ..Default::default()
            }
        ));
        assert!(!m(
            cond("ratio", Op::Gt, "1.5"),
            &Facts {
                ratio: 1.5,
                ..Default::default()
            }
        ));
        assert!(m(
            cond("ratio", Op::Lt, "1.5"),
            &Facts {
                ratio: 1.4999,
                ..Default::default()
            }
        ));
    }

    /// NaN is "it never happened": no operator holds for it, `!=` included.
    #[test]
    fn a_fact_that_never_happened_satisfies_no_operator() {
        let never = Facts {
            completed_age: NEVER,
            ..Default::default()
        };
        for op in [Op::Eq, Op::Ne, Op::Gt, Op::Ge, Op::Lt, Op::Le] {
            assert!(!m(cond("completed_age", op, "1d"), &never), "{op:?}");
            assert!(!m(cond("completed_age", op, "0"), &never), "{op:?} 0");
        }
        let thing = |n: f64| cmp_num(Op::Ne, n, 1.0);
        assert!(thing(2.0) && !thing(f64::NAN) && !thing(1.0));
    }

    /// Every field a rule can name is read from its own fact: swapping two of
    /// them, or dropping one, changes which torrents a rule matches.
    #[test]
    fn each_field_reads_its_own_fact() {
        let table = [
            ("progress", 1.0),
            ("ratio", 2.0),
            ("total_size", 3.0),
            ("total_uploaded", 4.0),
            ("total_downloaded", 5.0),
            ("upload_rate", 6.0),
            ("download_rate", 7.0),
            ("num_peers", 8.0),
            ("num_seeds", 9.0),
            ("swarm_seeds", 10.0),
            ("swarm_leechers", 11.0),
            ("seeding_time", 12.0),
            ("added_age", 13.0),
            ("completed_age", 14.0),
            ("free_space", 15.0),
            ("link_count", 16.0),
            ("external_links", 17.0),
            ("freeable_bytes", 18.0),
        ];
        let f = Facts {
            progress: 1.0,
            ratio: 2.0,
            total_size: 3.0,
            total_uploaded: 4.0,
            total_downloaded: 5.0,
            upload_rate: 6.0,
            download_rate: 7.0,
            num_peers: 8.0,
            num_seeds: 9.0,
            swarm_seeds: 10.0,
            swarm_leechers: 11.0,
            seeding_time: 12.0,
            added_age: 13.0,
            completed_age: 14.0,
            free_space: 15.0,
            link_count: 16.0,
            external_links: 17.0,
            freeable_bytes: 18.0,
            ..Default::default()
        };
        for (field, v) in table {
            for (other, w) in table {
                assert_eq!(
                    m(cond(field, Op::Eq, &w.to_string()), &f),
                    v == w,
                    "{field} == {w} ({other})"
                );
            }
            assert_eq!(
                current_value(&f, field, None),
                serde_json::json!(v),
                "{field}"
            );
        }

        let texts = [
            ("name", "n"),
            ("info_hash", "h"),
            ("category", "c"),
            ("state", "s"),
            ("engine", "e"),
            ("save_path", "p"),
            ("tracker_host", "th"),
            ("tracker_error_msg", "tm"),
            ("tracker_error_class", "tc"),
        ];
        let f = Facts {
            name: "n".into(),
            info_hash: "h".into(),
            category: "c".into(),
            state: "s".into(),
            engine: "e".into(),
            save_path: "p".into(),
            tracker_host: "th".into(),
            tracker_error_msg: "tm".into(),
            tracker_error_class: "tc".into(),
            ..Default::default()
        };
        for (field, v) in texts {
            for (other, w) in texts {
                assert_eq!(
                    m(cond(field, Op::Eq, w), &f),
                    v == w,
                    "{field} == {w} ({other})"
                );
            }
            assert_eq!(
                current_value(&f, field, None),
                serde_json::json!(v),
                "{field}"
            );
        }

        let flags = [
            "tracker_error",
            "torrent_error",
            "user_paused",
            "multi_file",
            "private",
            "data_missing",
        ];
        for field in flags {
            let f = Facts {
                tracker_error: field == "tracker_error",
                torrent_error: field == "torrent_error",
                user_paused: field == "user_paused",
                multi_file: field == "multi_file",
                private: field == "private",
                data_missing: field == "data_missing",
                ..Default::default()
            };
            for other in flags {
                assert_eq!(
                    m(cond(other, Op::Eq, "true"), &f),
                    field == other,
                    "{other} is true ({field} is the one set)"
                );
                assert_eq!(
                    current_value(&f, other, None),
                    serde_json::json!(field == other)
                );
            }
        }
        // A field nobody offers is not read.
        assert_eq!(current_value(&f, "nonesuch", None), serde_json::Value::Null);
        assert_eq!(number_of(&f, "name"), None);
        assert_eq!(text_of(&f, "progress"), None);
        assert_eq!(bool_of(&f, "progress"), None);
    }

    #[test]
    fn a_flag_is_compared_with_the_spellings_of_true() {
        let on = Facts {
            private: true,
            ..Default::default()
        };
        let off = Facts::default();
        for yes in ["true", "TRUE", "yes", "1", " true "] {
            assert!(m(cond("private", Op::Eq, yes), &on), "eq {yes:?}");
            assert!(!m(cond("private", Op::Eq, yes), &off), "eq {yes:?} off");
            assert!(!m(cond("private", Op::Ne, yes), &on), "ne {yes:?}");
            assert!(m(cond("private", Op::Ne, yes), &off), "ne {yes:?} off");
        }
        for no in ["false", "no", "0", " False "] {
            assert!(!m(cond("private", Op::Eq, no), &on), "eq {no:?}");
            assert!(m(cond("private", Op::Eq, no), &off), "eq {no:?} off");
            assert!(m(cond("private", Op::Ne, no), &on), "ne {no:?}");
            assert!(!m(cond("private", Op::Ne, no), &off), "ne {no:?} off");
        }
        // Anything else is not a spelling of either: refused, where it used to
        // read as "false" and so match every torrent whose flag is off.
        for junk in ["", "maybe"] {
            assert!(compile(&cond("private", Op::Eq, junk)).is_err(), "{junk:?}");
            assert!(compile(&cond("private", Op::Ne, junk)).is_err(), "{junk:?}");
        }
    }

    #[test]
    fn text_operators_ignore_case_and_say_what_they_mean() {
        let f = Facts {
            name: "Foo Bar Baz".into(),
            ..Default::default()
        };
        let t = |op, v: &str| m(cond("name", op, v), &f);
        assert!(t(Op::Eq, "foo bar BAZ") && !t(Op::Eq, "foo"));
        assert!(t(Op::Ne, "foo") && !t(Op::Ne, "FOO BAR BAZ"));
        assert!(t(Op::Contains, "BAR") && !t(Op::Contains, "qux"));
        assert!(t(Op::NotContains, "qux") && !t(Op::NotContains, "bar"));
        assert!(t(Op::StartsWith, "FOO") && !t(Op::StartsWith, "bar"));
        assert!(t(Op::EndsWith, "BAZ") && !t(Op::EndsWith, "foo"));
        // A regex is case-sensitive: it is what was typed.
        assert!(t(Op::Matches, "^Foo") && !t(Op::Matches, "^foo"));
        // Not a text operator.
        assert!(!t(Op::Gt, "a") && !t(Op::HasTag, "foo"));
    }

    #[test]
    fn tag_operators_say_whether_the_tag_is_worn() {
        let f = Facts {
            tags: vec!["keep".into(), "x".into()],
            ..Default::default()
        };
        for (op, worn, absent) in [
            (Op::HasTag, true, false),
            (Op::Eq, true, false),
            (Op::Contains, true, false),
            (Op::NotHasTag, false, true),
            (Op::Ne, false, true),
            (Op::NotContains, false, true),
        ] {
            assert_eq!(m(cond("tags", op, " keep "), &f), worn, "{op:?} worn");
            assert_eq!(m(cond("tags", op, "other"), &f), absent, "{op:?} absent");
        }
    }

    /// Sizes, durations and percentages are numbers once compiled, in the
    /// unit the fact is kept in.
    #[test]
    fn a_size_a_duration_and_a_percentage_compile_to_their_own_units() {
        let f = Facts {
            total_size: 5e11,
            seeding_time: 172800.0,
            progress: 99.5,
            ..Default::default()
        };
        assert!(m(cond("total_size", Op::Eq, "500GB"), &f));
        assert!(!m(cond("total_size", Op::Eq, "500GiB"), &f));
        assert!(m(cond("seeding_time", Op::Eq, "2d"), &f));
        assert!(m(cond("seeding_time", Op::Gt, "47h"), &f));
        assert!(m(cond("progress", Op::Lt, "100"), &f));
        assert!(!m(cond("progress", Op::Ge, "99.6"), &f));
        for bad in [("progress", "much"), ("total_size", "big"), ("ratio", "x")] {
            assert!(
                matches!(
                    compile(&cond(bad.0, Op::Eq, bad.1)).err(),
                    Some(CompileError::BadValue { .. })
                ),
                "{bad:?}"
            );
        }
        // A flag takes no number.
        assert_eq!(number_for("private", Kind::Bool, "1"), None);
    }

    // ----- delays ----------------------------------------------------------

    #[test]
    fn a_delay_under_a_second_is_no_delay_and_the_rest_is_rounded_to_seconds() {
        let held = |hold: Option<&str>| {
            hold_secs(&Cond {
                field: "seeding_time".into(),
                op: Op::Gt,
                value: "1d".into(),
                hold: hold.map(String::from),
                tag: None,
            })
        };
        assert_eq!(held(None), Ok(None));
        for judged_now in ["", "   ", "0", "0s", "0.5", "0.99s", "-0"] {
            assert_eq!(held(Some(judged_now)), Ok(None), "{judged_now:?}");
        }
        assert_eq!(held(Some("1")), Ok(Some(1)));
        assert_eq!(held(Some("1.4s")), Ok(Some(1)));
        assert_eq!(held(Some("1.5s")), Ok(Some(2)));
        assert_eq!(held(Some(" 90m ")), Ok(Some(5400)));
        assert_eq!(held(Some("2D")), Ok(Some(172_800)));
        assert!(held(Some("soon")).is_err());
    }

    fn timing_at(now: i64, rows: SinceRows) -> Arc<Timing> {
        Arc::new(Timing::new(now, rows))
    }

    fn held_cond(field: &str, op: Op, value: &str, hold: &str) -> Cond {
        Cond {
            field: field.into(),
            op,
            value: value.into(),
            hold: Some(hold.into()),
            tag: None,
        }
    }

    /// `for` on an ordinary condition: it holds once `now - since >= for`, the
    /// since being the recorded row or, without one, the pass itself.
    #[test]
    fn a_for_holds_at_exactly_its_length_and_never_before() {
        const NOW: i64 = 1_000_000;
        let c = held_cond("progress", Op::Ge, "100", "1h");
        let done = Facts {
            info_hash: "h1".into(),
            progress: 100.0,
            ..Default::default()
        };
        let row = |since: i64| {
            let mut rows = SinceRows::new();
            rows.entry(condition_key(&c))
                .or_default()
                .insert("h1".into(), since);
            rows
        };
        let node = Node::Cond(c.clone());
        let judged = |t: &Arc<Timing>, f: &Facts| compile_in(&node, Some(t)).unwrap()(f);

        assert!(
            judged(&timing_at(NOW, row(NOW - 3600)), &done),
            "exactly 1h"
        );
        assert!(
            !judged(&timing_at(NOW, row(NOW - 3599)), &done),
            "a second short"
        );
        assert!(judged(&timing_at(NOW, row(NOW - 7200)), &done));
        // No row: the condition counts from this pass, which is zero seconds.
        assert!(!judged(&timing_at(NOW, SinceRows::new()), &done));
        // Another torrent's row is not this one's.
        let mut other = Facts {
            info_hash: "h2".into(),
            ..done.clone()
        };
        assert!(!judged(&timing_at(NOW, row(NOW - 7200)), &other));
        other.info_hash = "h1".into();
        // The condition itself must hold, however long it has been recorded.
        other.progress = 50.0;
        assert!(!judged(&timing_at(NOW, row(NOW - 7200)), &other));
        // The preview's clock answers "held long enough" ...
        let ungated = Arc::new(timing_at(NOW, SinceRows::new()).ungated());
        assert!(judged(&ungated, &done));
        // ... but still only for a condition that holds.
        assert!(!judged(&ungated, &other));
        // Without a record nothing is known to have held.
        assert!(!compile_in(&node, None).unwrap()(&done));
        // A moved clock counts: a preview asking when the rule will hold.
        let t = timing_at(NOW, SinceRows::new());
        t.set_now(NOW + 3600);
        assert!(judged(&t, &done));
        t.set_now(NOW + 3599);
        assert!(!judged(&t, &done));
    }

    fn tag_cond(op: Op, value: &str, hold: Option<&str>) -> Cond {
        Cond {
            field: "tag_age".into(),
            op,
            value: value.into(),
            hold: hold.map(String::from),
            tag: Some(" old ".into()),
        }
    }

    fn aged(age: f64) -> Facts {
        Facts {
            info_hash: "h1".into(),
            tag_ages: vec![("older".into(), 1.0), ("old".into(), age)],
            ..Default::default()
        }
    }

    /// `tag_age` is judged on the clock of the timing: a tag grows older as a
    /// preview moves the clock forward, and "older than" holds on the
    /// ungated clock for any torrent that wears the tag.
    #[test]
    fn a_tag_age_is_judged_on_the_clock_of_the_pass() {
        const NOW: i64 = 1_000_000;
        let judged = |c: &Cond, f: &Facts, t: &Arc<Timing>| {
            compile_in(&Node::Cond(c.clone()), Some(t)).unwrap()(f)
        };
        let t = timing_at(NOW, SinceRows::new());
        let gt = tag_cond(Op::Gt, "1d", None);
        assert!(judged(&gt, &aged(86_401.0), &t));
        assert!(!judged(&gt, &aged(86_400.0), &t));
        assert!(
            !judged(&gt, &Facts::default(), &t),
            "a tag not worn has no age"
        );
        // Ten thousand seconds later the tag has aged by as much.
        t.set_now(NOW + 10_000);
        assert!(judged(&gt, &aged(76_401.0), &t));
        assert!(!judged(&gt, &aged(76_400.0), &t));
        // Ungated: older-than holds for any torrent that wears the tag, and
        // nothing else does.
        let u = Arc::new(timing_at(NOW, SinceRows::new()).ungated());
        assert!(judged(&gt, &aged(0.0), &u));
        assert!(judged(&tag_cond(Op::Ge, "1d", None), &aged(0.0), &u));
        assert!(!judged(&gt, &Facts::default(), &u));
        assert!(!judged(&tag_cond(Op::Lt, "1d", None), &aged(100_000.0), &u));
        assert!(judged(&tag_cond(Op::Lt, "1d", None), &aged(10.0), &u));
        assert!(!judged(&tag_cond(Op::Le, "1d", None), &aged(86_401.0), &u));
        // No clock at all: the age as read.
        assert!(compile(&Node::Cond(gt.clone())).unwrap()(&aged(86_401.0)));
        assert!(!compile(&Node::Cond(gt)).unwrap()(&aged(86_400.0)));
    }

    /// A tag set on the field of another condition is not that condition's
    /// business: only `tag_age` reads the tag.
    #[test]
    fn a_stray_tag_on_another_field_changes_nothing() {
        let mut c = held_cond("num_peers", Op::Gt, "3", "0");
        c.tag = Some("old".into());
        let t = timing_at(1_000_000, SinceRows::new());
        let peers = Facts {
            num_peers: 4.0,
            tag_ages: vec![("old".into(), 1.0)],
            ..Default::default()
        };
        assert!(compile_in(&Node::Cond(c.clone()), Some(&t)).unwrap()(
            &peers
        ));
        c.hold = None;
        assert!(compile_in(&Node::Cond(c), Some(&t)).unwrap()(&peers));
    }

    /// A `for` on a tag age runs from the moment the tag is old enough, not
    /// from when the pass first looked.
    #[test]
    fn a_for_on_a_tag_age_runs_from_the_moment_the_tag_is_old_enough() {
        const NOW: i64 = 1_000_000;
        let c = tag_cond(Op::Gt, "1d", Some("1h"));
        let node = Node::Cond(c.clone());
        // `due` seconds after the pass, the condition holds and not a second before.
        let first_true = |f: &Facts, rows: SinceRows| {
            let t = timing_at(NOW, rows);
            let judge = compile_in(&node, Some(&t)).unwrap();
            (0..=7200).find(|e| {
                t.set_now(NOW + e);
                judge(f)
            })
        };
        // Old enough for two hours already, no row: one hour from this pass.
        assert_eq!(first_true(&aged(93_600.0), SinceRows::new()), Some(3600));
        // Old enough in half an hour (so the age reads true after 1801 s),
        // then its hour: 1800 + 3600 from this pass; the age is true from 1801 s.
        assert_eq!(first_true(&aged(84_600.0), SinceRows::new()), Some(5400));
        // A recorded row wins: the hour is counted from it.
        let mut rows = SinceRows::new();
        rows.entry(condition_key(&c))
            .or_default()
            .insert("h1".into(), NOW - 100);
        assert_eq!(first_true(&aged(93_600.0), rows), Some(3500));
        // The condition false on this torrent: never, whatever the clock.
        assert_eq!(first_true(&aged(10.0), SinceRows::new()), None);
        // An `<` condition is not waited for until it holds: no `for` of its
        // own to carry, so the row (here: none) alone counts.
        let lt = tag_cond(Op::Lt, "1d", Some("1h"));
        let t = timing_at(NOW, SinceRows::new());
        let judge = compile_in(&Node::Cond(lt), Some(&t)).unwrap();
        assert!(!judge(&aged(10.0)));
        t.set_now(NOW + 3600);
        assert!(judge(&aged(10.0)));
        // On the preview's clock the wait is over.
        let u = Arc::new(timing_at(NOW, SinceRows::new()).ungated());
        assert!(compile_in(&node, Some(&u)).unwrap()(&aged(93_600.0)));
        // With no timing a tag age with a `for` never holds.
        assert!(!compile_in(&node, None).unwrap()(&aged(93_600.0)));
    }

    /// When a `for` on a tag age will have held, read straight: the origin of
    /// the pass plus the `for`, pushed to the moment the tag reaches its age
    /// only for an "older than" the tag has not reached yet.
    #[test]
    fn the_date_a_tag_age_for_comes_due_is_computed_from_the_age_the_tag_reaches() {
        const NOW: i64 = 1_000_000;
        let due = |op, f: &Facts, rows: SinceRows| {
            let t = Timing::new(NOW, rows);
            tag_age_hold_due(&tag_cond(op, "1d", Some("1h")), f, &t, 3600)
        };
        // Reaches 1d in 1800 s: that, plus the hour.
        assert_eq!(
            due(Op::Gt, &aged(84_600.4), SinceRows::new()),
            NOW + 1800 + 3600
        );
        assert_eq!(
            due(Op::Ge, &aged(84_600.4), SinceRows::new()),
            NOW + 1800 + 3600
        );
        // Old enough already: the pass itself, plus the hour.
        assert_eq!(due(Op::Gt, &aged(93_600.0), SinceRows::new()), NOW + 3600);
        // Other operators wait from the pass, whatever the age.
        assert_eq!(due(Op::Lt, &aged(84_600.0), SinceRows::new()), NOW + 3600);
        assert_eq!(due(Op::Le, &aged(84_600.0), SinceRows::new()), NOW + 3600);
        // A tag not worn: from the pass.
        assert_eq!(due(Op::Gt, &Facts::default(), SinceRows::new()), NOW + 3600);
        // A recorded row: from the row.
        let c = tag_cond(Op::Gt, "1d", Some("1h"));
        let mut rows = SinceRows::new();
        rows.entry(condition_key(&c))
            .or_default()
            .insert("h1".into(), NOW - 500);
        assert_eq!(due(Op::Gt, &aged(84_600.0), rows), NOW - 500 + 3600);
        // A value that is no duration: from the pass.
        let mut bad = tag_cond(Op::Gt, "soon", Some("1h"));
        bad.value = "soon".into();
        let t = Timing::new(NOW, SinceRows::new());
        assert_eq!(
            tag_age_hold_due(&bad, &aged(84_600.0), &t, 3600),
            NOW + 3600
        );
    }

    /// What a rule shows next to a condition: the age of ONE tag, trimmed,
    /// and null for a tag the torrent does not wear.
    #[test]
    fn the_value_shown_for_a_tag_age_is_the_age_of_that_tag() {
        let f = aged(123.0);
        assert_eq!(
            current_value(&f, "tag_age", Some(" old ")),
            serde_json::json!(123.0)
        );
        assert_eq!(
            current_value(&f, "tag_age", Some("older")),
            serde_json::json!(1.0)
        );
        assert_eq!(
            current_value(&f, "tag_age", Some("none")),
            serde_json::Value::Null
        );
        assert_eq!(current_value(&f, "tag_age", None), serde_json::Value::Null);
        assert_eq!(
            current_value(
                &Facts {
                    tags: vec!["a".into()],
                    ..Default::default()
                },
                "tags",
                None
            ),
            serde_json::json!(["a"])
        );
        // NEVER shows as null, not as a number.
        let never = Facts {
            added_age: NEVER,
            ..Default::default()
        };
        assert_eq!(
            current_value(&never, "added_age", None),
            serde_json::Value::Null
        );
    }

    /// An empty group matches everything, which as a workflow means "do this
    /// to the entire catalogue". Refused rather than obeyed.
    #[test]
    fn a_workflow_that_would_match_everything_is_refused() {
        assert_eq!(
            compile(&Node::All { of: vec![] }).err(),
            Some(CompileError::Empty)
        );
        assert_eq!(
            compile(&Node::Any { of: vec![] }).err(),
            Some(CompileError::Empty)
        );
    }

    #[test]
    fn unknown_fields_and_bad_values_are_refused_at_compile_time() {
        assert_eq!(
            compile(&cond("nonesuch", Op::Eq, "x")).err(),
            Some(CompileError::UnknownField("nonesuch".into()))
        );
        assert_eq!(
            compile(&cond("completed_age", Op::Ge, "two days")).err(),
            Some(CompileError::BadValue {
                field: "completed_age".into(),
                value: "two days".into()
            })
        );
        assert!(matches!(
            compile(&cond("name", Op::Matches, "([")).err(),
            Some(CompileError::BadRegex(_))
        ));
    }

    /// ⭐ A condition whose value is blank, unrecognised or not a usable number
    /// is refused, not compiled into "true of (almost) every torrent".
    #[test]
    fn blank_or_unusable_condition_values_are_refused_not_matched_to_everything() {
        for (field, op, value) in [
            ("ratio", Op::Ne, "nan"),
            ("ratio", Op::Ge, "-1"),
            ("ratio", Op::Lt, "inf"),
            ("total_size", Op::Ge, "-5gb"),
            ("name", Op::Ne, ""),
            ("name", Op::Contains, ""),
            ("name", Op::StartsWith, ""),
            ("name", Op::EndsWith, ""),
            ("name", Op::NotContains, ""),
            ("name", Op::Matches, ""),
            ("tags", Op::NotHasTag, ""),
            ("tags", Op::Ne, "  "),
            ("private", Op::Eq, ""),
            ("private", Op::Eq, "ture"),
            ("tracker_error", Op::Gt, "true"),
        ] {
            assert!(
                matches!(
                    compile(&cond(field, op, value)).err(),
                    Some(CompileError::BadValue { .. })
                ),
                "{field} {op:?} {value:?} must be refused"
            );
        }
        // Blank stays meaningful where blank is a state: no category.
        assert!(compile(&cond("category", Op::Eq, "")).is_ok());
        assert!(compile(&cond("category", Op::Ne, "")).is_ok());
        // And proper values still compile.
        assert!(compile(&cond("private", Op::Eq, "FALSE")).is_ok());
        assert!(compile(&cond("ratio", Op::Ge, "1.5")).is_ok());
    }

    /// NaN as a target is false for every operator, `ne` included.
    #[test]
    fn a_nan_target_never_matches() {
        for op in [Op::Eq, Op::Ne, Op::Gt, Op::Ge, Op::Lt, Op::Le] {
            assert!(!cmp_num(op, 1.0, f64::NAN), "{op:?}");
        }
    }

    /// A pattern that only compiles by spending the regex crate's default
    /// ten megabytes is refused, as the RSS matcher refuses it at one; and a
    /// workflow cannot hold an unbounded number of conditions.
    #[test]
    fn a_workflow_bounds_its_regex_size_and_its_condition_count() {
        let heavy = r"\w{100}";
        assert!(
            regex::Regex::new(heavy).is_ok(),
            "precondition: the default limit accepts it"
        );
        assert!(matches!(
            compile(&cond("name", Op::Matches, heavy)).err(),
            Some(CompileError::BadRegex(_))
        ));
        assert!(compile(&cond("name", Op::Matches, "^show s0[0-9]e")).is_ok());

        let wf = |n: usize| Workflow {
            id: "x".into(),
            name: "x".into(),
            enabled: false,
            position: 0,
            trigger: Trigger::Schedule,
            interval_secs: DEFAULT_INTERVAL_SECS,
            when: Node::Any {
                of: (0..n)
                    .map(|i| cond("name", Op::Contains, &format!("n{i}")))
                    .collect(),
            },
            then: vec![Action::Pause],
            cap: DEFAULT_CAP,
        };
        assert!(compile_workflow(&wf(MAX_CONDITIONS - 1)).is_ok());
        assert!(matches!(
            compile_workflow(&wf(MAX_CONDITIONS)).err(),
            Some(CompileError::TooManyConditions(_))
        ));
    }

    /// Delete is kept alone so nobody has to reason about ordering against a
    /// torrent that is about to stop existing.
    #[test]
    fn delete_refuses_company_and_an_empty_action_list_is_refused() {
        let base = Workflow {
            id: String::new(),
            name: "x".into(),
            enabled: false,
            position: 0,
            trigger: Trigger::Schedule,
            interval_secs: DEFAULT_INTERVAL_SECS,
            when: cond("ratio", Op::Ge, "2"),
            then: vec![Action::Delete { with_files: true }, Action::Pause],
            cap: DEFAULT_CAP,
        };
        assert_eq!(
            compile_workflow(&base).err(),
            Some(CompileError::DeleteNotAlone)
        );

        let alone = Workflow {
            then: vec![Action::Delete { with_files: true }],
            ..base.clone()
        };
        assert!(compile_workflow(&alone).is_ok());

        let none = Workflow {
            then: vec![],
            ..base
        };
        assert_eq!(compile_workflow(&none).err(), Some(CompileError::NoActions));
    }

    fn on_completion(when: Node) -> Workflow {
        Workflow {
            id: String::new(),
            name: "x".into(),
            enabled: true,
            position: 0,
            trigger: Trigger::Completed,
            interval_secs: DEFAULT_INTERVAL_SECS,
            when,
            then: vec![Action::AddTags {
                tags: vec!["done".into()],
            }],
            cap: DEFAULT_CAP,
        }
    }

    /// "Every download that finishes" is a rule when an event sets it off,
    /// and the whole catalogue when a timer does. Same tree, two answers.
    #[test]
    fn no_condition_means_every_completion_but_never_the_whole_catalogue() {
        let every = on_completion(Node::All { of: vec![] });
        let matcher = compile_workflow(&every).expect("an event needs no condition");
        assert!(matcher(&facts()));

        let scheduled = Workflow {
            trigger: Trigger::Schedule,
            ..every
        };
        assert_eq!(
            compile_workflow(&scheduled).err(),
            Some(CompileError::Empty)
        );
    }

    /// A hardlink condition on a torrent that finished a second ago reads
    /// NEVER and never matches: refused when saved, not discovered later.
    #[test]
    fn a_hardlink_condition_is_refused_on_a_completion() {
        let w = on_completion(Node::All {
            of: vec![cond("external_links", Op::Eq, "0")],
        });
        assert_eq!(
            compile_workflow(&w).err(),
            Some(CompileError::LinkFieldOnEvent("external_links".into()))
        );
        let scheduled = Workflow {
            trigger: Trigger::Schedule,
            ..w
        };
        assert!(
            compile_workflow(&scheduled).is_ok(),
            "a timer reads the index, which is fine"
        );
    }

    /// A webhook needs a real URL; on a timer it needs company that
    /// converges, or it would be called every pass; on a completion it can
    /// stand alone, the event happening once.
    #[test]
    fn a_webhook_is_refused_where_it_would_misfire() {
        let hook = |u: &str| Action::Webhook { url: u.into() };
        let mut w = on_completion(Node::All { of: vec![] });
        w.then = vec![hook("https://hooks.example/x")];
        assert!(
            compile_workflow(&w).is_ok(),
            "alone on a completion is fine"
        );
        w.then = vec![hook("ftp://hooks.example/x")];
        assert_eq!(
            compile_workflow(&w).err(),
            Some(CompileError::BadWebhookUrl("ftp://hooks.example/x".into()))
        );
        w.then = vec![hook("https://")];
        assert!(matches!(
            compile_workflow(&w).err(),
            Some(CompileError::BadWebhookUrl(_))
        ));

        let mut timer = Workflow {
            trigger: Trigger::Schedule,
            when: cond("ratio", Op::Ge, "2"),
            ..w.clone()
        };
        timer.then = vec![hook("https://hooks.example/x")];
        assert_eq!(
            compile_workflow(&timer).err(),
            Some(CompileError::WebhookAlone)
        );
        timer.then = vec![
            Action::AddTags {
                tags: vec!["told".into()],
            },
            hook("https://hooks.example/x"),
        ];
        assert!(
            compile_workflow(&timer).is_ok(),
            "with a tag that converges"
        );
        timer.then = vec![
            Action::Delete { with_files: false },
            hook("https://hooks.example/x"),
        ];
        assert_eq!(
            compile_workflow(&timer).err(),
            Some(CompileError::DeleteNotAlone)
        );
    }

    /// Every workflow saved before triggers existed ran on a timer, and has to
    /// go on doing exactly that.
    #[test]
    fn a_workflow_saved_without_a_trigger_stays_scheduled() {
        let w: Workflow = serde_json::from_str(
            r#"{"name":"old","when":{"kind":"cond","field":"ratio","op":"ge","value":"2"},"then":[{"type":"pause"}]}"#,
        )
        .unwrap();
        assert_eq!(w.trigger, Trigger::Schedule);
        let w: Workflow = serde_json::from_str(
            r#"{"name":"new","trigger":"completed","when":{"kind":"all","of":[]},"then":[{"type":"pause"}]}"#,
        )
        .unwrap();
        assert_eq!(w.trigger, Trigger::Completed);
        let added: Workflow = serde_json::from_str(
            r#"{"name":"new","trigger":"added","when":{"kind":"all","of":[]},"then":[{"type":"pause"}]}"#,
        )
        .unwrap();
        assert_eq!(added.trigger, Trigger::Added);
        assert!(added.trigger.is_event() && !Trigger::Schedule.is_event());
        assert!(
            compile_workflow(&added).is_ok(),
            "no condition: every torrent added"
        );
    }

    /// Without this a workflow rewrites the same tag every fifteen minutes and
    /// the applied count means nothing.
    #[test]
    fn convergence_stops_a_workflow_reapplying_itself() {
        let f = facts();
        assert!(already_satisfied(
            &Action::SetCategory {
                to: "animes".into()
            },
            &f
        ));
        assert!(!already_satisfied(
            &Action::SetCategory { to: "done".into() },
            &f
        ));
        assert!(already_satisfied(
            &Action::AddTags {
                tags: vec!["keep".into()]
            },
            &f
        ));
        assert!(!already_satisfied(
            &Action::AddTags {
                tags: vec!["new".into()]
            },
            &f
        ));
        assert!(!already_satisfied(&Action::Pause, &f));
        assert!(already_satisfied(&Action::Resume, &f));
        // A delete is never "already done".
        assert!(!already_satisfied(
            &Action::Delete { with_files: false },
            &f
        ));
    }

    #[test]
    fn tags_are_a_set_not_a_string() {
        let f = facts();
        assert!(m(cond("tags", Op::HasTag, "keep"), &f));
        assert!(!m(cond("tags", Op::HasTag, "drop"), &f));
        assert!(m(cond("tags", Op::NotHasTag, "drop"), &f));
    }

    #[test]
    fn text_compares_without_regard_to_case() {
        let f = facts();
        assert!(m(cond("category", Op::Eq, "ANIMES"), &f));
        assert!(m(cond("name", Op::Contains, "shirley"), &f));
        assert!(m(cond("name", Op::Matches, r"\.1080p"), &f));
    }
}

#[cfg(test)]
mod editor_delete_tests {
    /// The workflow editor offers delete twice, and each entry says what
    /// happens to the files: "delete the torrent" with a checkbox below left
    /// the label silent on the one thing that matters. The entry that takes
    /// the files is saved as the delete action the engine knows, with
    /// with_files set; the other never sets it.
    #[test]
    fn the_editor_names_both_deletes_and_saves_the_one_that_takes_the_files() {
        let js = include_str!("../../../web/static/app.js");
        let start = js.find("const WF_ACTIONS").expect("app.js has WF_ACTIONS");
        let list = &js[start..start + js[start..].find("];").expect("list ends")];
        assert!(
            list.contains("\"delete the torrent (files stay)\""),
            "the plain delete does not say the files stay"
        );
        assert!(
            list.contains("\"delete the torrent and its files\""),
            "no entry deletes the files"
        );
        let collect = &js[js.find("function _wfCollect").expect("collector")..];
        let collect = &collect[..collect.find("\n}\n").expect("collector ends")];
        assert!(
            collect.contains(
                "if (type === \"delete_with_files\") return { type: \"delete\", with_files: true };"
            ),
            "the entry that takes the files is not saved as a delete with the files"
        );
        assert!(
            collect.contains("if (type === \"delete\") return { type, with_files: false };"),
            "the plain delete can still take the files"
        );
    }

    /// Two top-level functions of one name in app.js: the second replaces the
    /// first everywhere, with no error. The tag picker of "time since a tag
    /// was set" was drawn by the actions' control of the same name, so the
    /// condition had no tag to choose and every save was refused.
    #[test]
    fn app_js_declares_each_function_once() {
        let js = include_str!("../../../web/static/app.js");
        let mut seen = std::collections::HashSet::new();
        for line in js.lines() {
            let rest = line
                .strip_prefix("async function ")
                .or_else(|| line.strip_prefix("function "));
            let Some(rest) = rest else { continue };
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
                .collect();
            assert!(seen.insert(name.clone()), "app.js declares {name} twice");
        }
        assert!(seen.len() > 100, "the scan found no functions");
    }

    /// The tabs of the detail panels were lit by comparing the button's text
    /// with the tab name; the page translation rewrites that text ("Timeline"
    /// becomes "Chronologie"), so in French those tabs never lit up. Each
    /// tab button names its tab in `data-tab`, and the switches read that.
    #[test]
    fn detail_tabs_are_lit_by_their_key_not_their_translated_text() {
        let html = include_str!("../../../web/templates/index.html");
        let mut buttons = 0;
        for class in ["detail-tab", "h-detail-tab"] {
            let open = format!("<button class=\"{class}");
            for (at, _) in html.match_indices(&open) {
                let tag = &html[at..at + html[at..].find('>').expect("tag ends")];
                assert!(
                    tag.contains("data-tab=\""),
                    "tab button without data-tab: {tag}"
                );
                buttons += 1;
            }
        }
        assert_eq!(buttons, 7, "expected 4 race tabs and 3 hoard tabs");
        let js = include_str!("../../../web/static/app.js");
        for name in ["switchDetailTab", "switchHoardDetailTab"] {
            let body = &js[js
                .find(&format!("function {name}("))
                .expect("switch exists")..];
            let body = &body[..body.find("\n}\n").expect("switch ends")];
            assert!(
                !body.contains("textContent"),
                "{name} lights a tab by its text, which is translated"
            );
            assert!(
                body.contains("dataset.tab"),
                "{name} does not read data-tab"
            );
        }
    }

    /// The body of the JS function `name`, up to its closing brace at column 0.
    fn js_function<'a>(js: &'a str, name: &str) -> &'a str {
        let from = js
            .find(&format!("function {name}("))
            .unwrap_or_else(|| panic!("app.js has no function {name}"));
        let body = &js[from..];
        &body[..body.find("\n}\n").expect("function ends")]
    }

    /// The Workflows tab of a torrent's detail, in both panels: a button that
    /// names its tab, a div the switch shows and hides, a load that happens
    /// when the tab opens, never on a timer, and a rule's name -- text the user
    /// typed -- escaped on its way into the page.
    #[test]
    fn the_workflows_tab_is_wired_in_both_panels() {
        let html = include_str!("../../../web/templates/index.html");
        let js = include_str!("../../../web/static/app.js");
        for (class, panel, switch, show, body) in [
            (
                "detail-tab",
                "detail-tab-workflows",
                "switchDetailTab",
                "selectedTorrent",
                "detail-workflows-body",
            ),
            (
                "h-detail-tab",
                "h-detail-tab-workflows",
                "switchHoardDetailTab",
                "selectedHoardTorrent",
                "h-detail-workflows-body",
            ),
        ] {
            assert!(
                html.contains(&format!(
                    "<button class=\"{class}\" data-tab=\"workflows\" data-on-click=\"{switch}('workflows')\">"
                )),
                "no Workflows button in the {class} panel"
            );
            assert!(
                html.contains(&format!("<div id=\"{panel}\" style=\"display:none\">")),
                "no {panel} div, hidden at first"
            );
            assert!(html.contains(&format!("id=\"{body}\"")), "no {body}");
            // The load below spans two lines; a CRLF checkout must match too.
            let f = js_function(js, switch).replace("\r\n", "\n");
            assert!(
                f.contains(&format!(
                    "getElementById(\"{panel}\").style.display = tab === \"workflows\""
                )),
                "{switch} does not show and hide {panel}"
            );
            assert!(
                f.contains(&format!(
                    "if (tab === \"workflows\" && {show}) {{\n        loadWorkflowsTab({show}, \"{body}\""
                )),
                "{switch} does not load the tab when it opens"
            );
        }

        // Loaded on opening and on the Recalculate button, nothing else: no
        // timer, and no call from the periodic refresh of the panel.
        let load = js_function(js, "loadWorkflowsTab");
        assert!(!load.contains("setInterval") && !load.contains("setTimeout"));
        assert!(!js_function(js, "refreshDetail").contains("loadWorkflowsTab"));
        assert!(
            js_function(js, "renderWorkflowsTab").contains(
                "data-on-click=\"loadWorkflowsTab(this.dataset.hash, this.dataset.body)\""
            ),
            "the Recalculate button reads its arguments from data attributes"
        );

        // Everything the API sends goes through the escaping helper.
        let row = js_function(js, "_wfTabRow");
        assert!(
            row.contains("esc(w.name)"),
            "the rule's name is not escaped"
        );
        assert!(
            !row.contains("${w.name}"),
            "the rule's name is written raw into the page"
        );
        assert!(js_function(js, "_wfTabCondRow").contains("esc(_wfTabCondText(c))"));
        assert!(js_function(js, "_wfTabRow").contains("esc(acts)"));
    }
}

#[cfg(test)]
#[path = "rules_lot5_tests.rs"]
mod rules_lot5_tests;
