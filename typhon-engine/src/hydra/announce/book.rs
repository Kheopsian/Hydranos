//! What each tracker is owed, and what to send it now.
//!
//! BEP 3 events belong to a (torrent, tracker) pair, not to a torrent:
//! `started` opens a session with ONE tracker, and `completed` and `stopped`
//! are said to a tracker that heard `started`. The announcer used to keep one
//! event per torrent and spend it on whichever tracker came first, so a
//! fail-over tracker heard a periodic announce without ever hearing `started`,
//! a second tracker never heard `completed`, and an event that met a tracker
//! that was down was simply lost.
//!
//! Pure functions over `TrackerSlot`, so every rule below is a unit test and
//! not a network scenario.

use std::time::Duration;

use typhon_engine::torrent::meta::{
    class_code, other_family_key, tracker_family_key, TrackerSlot, ANNOUNCE_EVENT_COMPLETED,
    ANNOUNCE_EVENT_STOPPED,
};
use typhon_engine::tracker::http::{retry_hint, AnnounceResponse, Family, RetryHint};

/// The interval of a tracker that states none: the runner's default wait.
const DEFAULT_PACE: u32 = 30 * 60;

/// What to do with one tracker on this pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Announce, with this BEP 3 event ("" = periodic, no event key at all).
    Send(&'static str),
    Skip(Why),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// BEP 31 `retry in: never`.
    Disabled,
    /// Inside `min interval` (unless forced), `retry in` or `Retry-After`.
    Floor,
    /// Hoard: an earlier tracker of the tier list already has us.
    TierDone,
    /// Paused, and nothing is owed to this tracker.
    Quiet,
}

/// The v4 slot for a tracker URL, created on first contact.
#[cfg(test)]
pub fn slot_mut<'a>(book: &'a mut Vec<TrackerSlot>, url: &str) -> &'a mut TrackerSlot {
    slot_mut_family(book, url, Family::V4)
}

/// The slot of one address family for a tracker URL, created on first
/// contact. Each family keeps its own events, floors and tracker id.
pub fn slot_mut_family<'a>(
    book: &'a mut Vec<TrackerSlot>,
    url: &str,
    family: Family,
) -> &'a mut TrackerSlot {
    let key = tracker_family_key(url, family);
    if let Some(i) = book.iter().position(|s| s.key == key) {
        return &mut book[i];
    }
    book.push(TrackerSlot {
        key,
        ..Default::default()
    });
    book.last_mut().expect("just pushed")
}

/// Drop what a tracker said over a family we no longer announce to it -- the
/// host pinned to the other one, a proxy added: nothing will update that slot
/// again, and its last word would count in the torrent's error for good.
pub fn forget_other_families(book: &mut Vec<TrackerSlot>, url: &str, announced: &[Family]) {
    for family in [Family::V4, Family::V6] {
        if !announced.contains(&family) {
            let key = tracker_family_key(url, family);
            book.retain(|s| s.key != key);
        }
    }
}

/// File the events the engine raised onto the trackers they are owed to.
///
/// Only a tracker that heard `started` is owed `completed` or `stopped`: one
/// that never heard of us has nothing to be told. A stop whose torrent is no
/// longer paused was undone before we got here; the resume already opened a
/// new session, so there is no departure to send.
pub fn file_owed(book: &mut [TrackerSlot], owed: u8, paused: bool) {
    for slot in book.iter_mut().filter(|s| s.started) {
        if owed & ANNOUNCE_EVENT_COMPLETED != 0 {
            slot.completed_owed = true;
        }
        if owed & ANNOUNCE_EVENT_STOPPED != 0 && paused {
            slot.stopped_owed = true;
        }
    }
}

/// What to send this tracker now.
///
/// Order matters and is the whole of the rule set:
/// - events already owed go out first and are exempt from the floor and the
///   tier: they are one-shot, and `completed` before `stopped` so a download
///   finished and stopped in one breath still counts as a snatch. An owed
///   `completed` still waits out `retry in` and `Retry-After`: it is kept;
/// - a paused torrent says nothing else;
/// - in hoard mode, a tracker behind one that already has us is left alone;
/// - BEP 31 `retry in` and `Retry-After` are a floor nothing crosses;
/// - a tracker is not asked again inside its own `interval` (`pace`) unless a
///   person forced it: a pass brought back early by another tracker's shorter
///   interval leaves it alone;
/// - `min interval` is one that only a re-announce a person forced crosses,
///   as qBittorrent's "Force reannounce" does (`ignore_min_interval`);
/// - the first announce of a session is `started`, every later one carries
///   no event at all.
pub fn step(slot: &TrackerSlot, now: i64, tier_done: bool, paused: bool, forced: bool) -> Step {
    if slot.disabled {
        return Step::Skip(Why::Disabled);
    }
    let completed_owed = slot.completed_owed && slot.started;
    if completed_owed && now >= slot.hint_until {
        return Step::Send("completed");
    }
    if slot.stopped_owed {
        return Step::Send("stopped");
    }
    if completed_owed {
        return Step::Skip(Why::Floor);
    }
    if paused {
        return Step::Skip(Why::Quiet);
    }
    if tier_done {
        return Step::Skip(Why::TierDone);
    }
    if now < slot.hint_until
        || (!forced && (now < slot.not_before || now < slot.last_ok + i64::from(slot.pace)))
    {
        return Step::Skip(Why::Floor);
    }
    if !slot.started {
        return Step::Send("started");
    }
    Step::Send("")
}

/// Whether a due family goes out while the other one of its tracker does not:
/// `held` by a floor that will end, or `retired` by `retry in: never`.
///
/// One the tracker answered last time does. One that failed waits for the held
/// one: a v6 half with no AAAA record or no route would otherwise go out alone
/// at every pass, and charge its failures to a tracker that answers fine over
/// v4. Beside a retired one there is no time to wait for, so only a family that
/// never answered stays quiet.
///
/// Read from the two slots and never written to `not_before`: that is what the
/// TRACKER asked for, and `all_open` makes a port change wait for it.
pub fn goes_alone(slot: &TrackerSlot, held: bool, retired: bool) -> bool {
    if slot.last_ok == 0 {
        !held && !retired
    } else {
        !held || slot.last_class == 0
    }
}

/// Record what one announce to this tracker achieved.
pub fn record(
    slot: &mut TrackerSlot,
    event: &str,
    result: &Result<AnnounceResponse, String>,
    now: i64,
) {
    match result {
        Ok(resp) => {
            slot.last_ok = now;
            slot.last_class = 0;
            slot.refusals = 0;
            slot.not_before = now + resp.min_interval as i64;
            // Its own interval is its own pace: another tracker's shorter one
            // brings the pass back sooner, not this tracker with it. Same rule
            // as the runner's `tracker_wait`.
            let stated = if resp.interval == 0 {
                DEFAULT_PACE
            } else {
                resp.interval
            };
            slot.pace = stated.max(resp.min_interval).min(u32::from(u16::MAX)) as u16;
            if let Some(id) = &resp.tracker_id {
                slot.tracker_id = Some(id.as_str().into());
            }
            match event {
                "started" => slot.started = true,
                "completed" => slot.completed_owed = false,
                "stopped" => {
                    slot.started = false;
                    slot.stopped_owed = false;
                    slot.completed_owed = false;
                    // The tracker id belongs to the session that just ended,
                    // and so does the floor: `min interval` paces a registered
                    // peer's re-announces, and we are no longer registered. A
                    // resume opens a new session at once, as libtorrent does.
                    slot.tracker_id = None;
                    slot.not_before = 0;
                    slot.pace = 0;
                }
                _ => {}
            }
        }
        Err(e) => {
            // An error nobody could classify is still an error, never "ok".
            // `classify` gives `dead` only to an answer of the tracker.
            let class = crate::errclass::classify(e);
            slot.last_class = match class_code(class) {
                0 => class_code("other"),
                c => c,
            };
            match retry_hint(e) {
                Some(RetryHint::After(d)) => slot.hint_until = now + d.as_secs() as i64,
                Some(RetryHint::Never) => slot.disabled = true,
                None => {}
            }
            if !slot.started && is_refusal(e) {
                if is_permanent_refusal(e) {
                    // Waiting does not change this answer: no race to retry,
                    // and a window already open is closed.
                    slot.refusals = 0;
                } else {
                    slot.refusals = slot.refusals.saturating_add(1);
                }
            }
            // A departure is attempted once, as every client does: a tracker
            // that is down when we leave times the entry out on its own, and
            // retrying a stop for a torrent that no longer runs would keep it
            // announcing indefinitely. `completed` stays owed and is retried:
            // it is the snatch, and nothing else records it.
            if event == "stopped" {
                slot.stopped_owed = false;
                slot.started = false;
                slot.completed_owed = false;
            }
        }
    }
}

/// The breaker would not let an announce go to this tracker: it is down as far
/// as we know, which is not the same as dead. Marked so that a torrent whose
/// other trackers said "unregistered" is not read as dead on the strength of a
/// tracker that was never asked.
pub fn record_cut(slot: &mut TrackerSlot) {
    slot.last_class = class_code("unreachable");
}

/// The tracker answered, and the answer was no (`failure reason`) -- as
/// opposed to not answering at all. Before a torrent is registered this is
/// the "unregistered torrent" a race retries through.
pub fn is_refusal(err: &str) -> bool {
    err.contains("tracker: ")
}

/// A refusal that time will not change: the tracker has said no to us, not
/// "not yet" to the torrent. Retrying it every few seconds would only hammer a
/// tracker that has already made its decision, so it never opens a race.
///
/// Matched case-insensitively on the message, by family:
/// - passkey: any message naming the passkey ("invalid passkey", "passkey not
///   found", "unknown passkey");
/// - client: a message about the client ("client not allowed / approved /
///   whitelisted / authorized / accepted / supported", "banned client",
///   "unsupported client", "blacklisted client");
/// - account: a message about the account or user ("account disabled / banned
///   / suspended / deleted / inactive", "user not found").
///
/// A message that says the torrent is not registered stays a race, whatever
/// else it mentions, and so does anything not recognised here.
pub fn is_permanent_refusal(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    if e.contains("unregistered") || e.contains("not registered") {
        return false;
    }
    let any = |words: &[&str]| words.iter().any(|w| e.contains(w));
    // A refusal about the torrent is a torrent the tracker has not taken yet,
    // whatever else it names: "torrent not found for this passkey", "unknown
    // torrent (user ...)". Ruled out before the three families below, which
    // would otherwise read the passkey, the user or the client it quotes.
    if any(&["torrent", "infohash", "info hash", "info_hash"])
        && any(&[
            "not found",
            "does not exist",
            "doesn't exist",
            "no such",
            "unknown",
        ])
    {
        return false;
    }
    // The passkey refused, not merely named.
    if e.contains("passkey")
        && any(&[
            "invalid",
            "incorrect",
            "unknown",
            "wrong",
            "not valid",
            "not found",
            "disabled",
            "banned",
            "revoked",
            "expired",
            "missing",
            "required",
        ])
    {
        return true;
    }
    if any(&["client", "user agent", "user-agent", "peer id", "peer_id"])
        && any(&[
            "not allowed",
            "not approved",
            "not whitelisted",
            "whitelist",
            "not authorized",
            "not authorised",
            "not accepted",
            "not supported",
            "unsupported",
            "banned",
            "blacklisted",
            "blocked",
            "forbidden",
        ])
    {
        return true;
    }
    any(&["account", "user"])
        && any(&[
            "disabled",
            "banned",
            "suspended",
            "deleted",
            "inactive",
            "not found",
        ])
}

/// How often a race retries a tracker that has not registered the torrent
/// yet, and for how long by default. Read from the code of the clients
/// trackers already accept: libtorrent 1.2 with `tracker_backoff = 0` retries
/// a refusing tracker every 5 s with no limit; autobrr retries qBittorrent
/// every 7 s for 50 attempts (~6 min). Hydranos takes the shorter interval and
/// the bounded window. Only refusals that time can change are retried (see
/// `is_permanent_refusal`). Configurable per engine (`registration_retry_minutes`).
pub const REGISTRATION_RETRY: Duration = Duration::from_secs(5);
pub const REGISTRATION_WINDOW: Duration = Duration::from_secs(6 * 60);

/// How many refusals fit in a retry window.
pub fn registration_attempts(window: Duration) -> u8 {
    (window.as_secs() / REGISTRATION_RETRY.as_secs()).clamp(1, u8::MAX as u64) as u8
}

/// Whether a race should come back in seconds: some tracker is still refusing
/// a torrent it has not registered, it has not refused `max_attempts` times,
/// and no tracker has registered us (then peers arrive by themselves).
pub fn registration_pending(book: &[TrackerSlot], max_attempts: u8) -> bool {
    !book.iter().any(|s| s.started)
        && book
            .iter()
            .any(|s| !s.disabled && s.refusals > 0 && s.refusals < max_attempts)
}

/// Whether a skipped tracker still counts as "the tier has us" in hoard mode.
///
/// A tracker we are registered with and that asked for quiet is up: moving
/// to the next tier would register us twice. One that never answered is not
/// holding us, and the next tier is exactly what it is for.
pub fn holds_us(slot: &TrackerSlot, why: Why) -> bool {
    why == Why::Floor && slot.started
}

/// How long before a tracker held back by a floor (`min interval`, `retry
/// in`, its own `pace`) is sent to again; `None` when nothing holds it. An owed
/// `completed` waits for the tracker's `retry in` alone.
pub fn due_in(slot: &TrackerSlot, now: i64) -> Option<Duration> {
    if slot.completed_owed && slot.started && slot.hint_until > now {
        return Some(Duration::from_secs((slot.hint_until - now) as u64));
    }
    let until = (slot.last_ok + i64::from(slot.pace))
        .max(slot.not_before)
        .max(slot.hint_until);
    (until > now).then(|| Duration::from_secs((until - now) as u64))
}

/// How long before the first tracker that has us, and whose own interval is
/// still running, is due again. A tracker that refused or throttled an
/// announce still expects the next one at the time its last accepted answer
/// set, not after a default it never asked for.
pub fn earliest_due(book: &[TrackerSlot], now: i64) -> Option<Duration> {
    book.iter()
        .filter(|s| !s.disabled && s.started && s.last_ok + i64::from(s.pace) > now)
        .filter_map(|s| due_in(s, now))
        .min()
}

/// Unix seconds until which a floor of the tracker holds this family, or, when
/// it failed, the other family it waits for (`goes_alone`).
fn floor_with_other(book: &[TrackerSlot], slot: &TrackerSlot) -> i64 {
    let floor = |s: &TrackerSlot| s.not_before.max(s.hint_until);
    let other = book
        .iter()
        .find(|s| s.key == other_family_key(slot.key) && !s.disabled);
    match other {
        Some(other) if slot.last_class != 0 => floor(slot).max(floor(other)),
        _ => floor(slot),
    }
}

/// The earliest moment any live tracker of this torrent will accept an
/// announce, as a delay from `now`. Zero when one already does.
pub fn earliest_open(book: &[TrackerSlot], now: i64) -> Duration {
    book.iter()
        .filter(|s| !s.disabled)
        .map(|s| (floor_with_other(book, s) - now).max(0) as u64)
        .min()
        .map(Duration::from_secs)
        .unwrap_or(Duration::ZERO)
}

/// How long before every live tracker that has us accepts a periodic
/// announce again, as a delay from `now`: the wait that respects each one's
/// `min interval`. Zero when none holds us yet.
///
/// The latest, not the earliest (`earliest_open`): in a hoard the tier that
/// holds us ends the pass, so a pass sent while the first tracker's floor
/// still holds tells nobody anything, and comes back an interval later.
pub fn all_open(book: &[TrackerSlot], now: i64) -> Duration {
    book.iter()
        .filter(|s| !s.disabled && s.started)
        .map(|s| (s.not_before.max(s.hint_until) - now).max(0) as u64)
        .max()
        .map(Duration::from_secs)
        .unwrap_or(Duration::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(min_interval: u32, tracker_id: Option<&str>) -> Result<AnnounceResponse, String> {
        Ok(AnnounceResponse {
            interval: 1800,
            min_interval,
            peers: vec![],
            complete: 0,
            incomplete: 0,
            failure: None,
            tracker_id: tracker_id.map(String::from),
            warning: None,
        })
    }

    fn started() -> TrackerSlot {
        TrackerSlot {
            key: 1,
            started: true,
            last_ok: 1,
            ..Default::default()
        }
    }

    /// The next pass follows the soonest tracker still inside its interval,
    /// and leaves out one that is not ours, retired, or already due.
    #[test]
    fn the_earliest_due_is_the_soonest_running_interval() {
        let slot = |pace: u16| TrackerSlot {
            started: true,
            last_ok: 1_000,
            pace,
            ..Default::default()
        };
        let not_ours = TrackerSlot {
            started: false,
            ..slot(700)
        };
        let retired = TrackerSlot {
            disabled: true,
            ..slot(700)
        };
        let book = [slot(3_600), slot(900), slot(100), not_ours, retired];
        assert_eq!(earliest_due(&book, 1_200), Some(Duration::from_secs(700)));
        assert_eq!(earliest_due(&book[2..], 1_200), None);
    }

    // --- the sequence of one session ---------------------------------------

    /// BEP 3: the first announce of a session to a tracker is `started`, and
    /// every later one carries no event.
    #[test]
    fn a_session_opens_with_started_and_continues_without_an_event() {
        let mut s = TrackerSlot::default();
        assert_eq!(step(&s, 100, false, false, false), Step::Send("started"));
        record(&mut s, "started", &ok(0, None), 100);
        // One answered interval (1800 s) later: a tracker keeps its own pace.
        assert_eq!(step(&s, 1900, false, false, false), Step::Send(""));
    }

    /// A `started` the tracker never acknowledged is sent again, not assumed.
    #[test]
    fn an_unanswered_started_is_sent_again() {
        let mut s = TrackerSlot::default();
        record(
            &mut s,
            "started",
            &Err("http request: connect refused".into()),
            100,
        );
        assert_eq!(step(&s, 200, false, false, false), Step::Send("started"));
    }

    /// ⭐ `completed` goes to every tracker that saw us leeching -- not only
    /// the first one on the list.
    #[test]
    fn completed_is_owed_to_every_tracker_that_heard_started() {
        let mut book = vec![
            started(),
            TrackerSlot {
                key: 2,
                started: true,
                ..Default::default()
            },
        ];
        file_owed(&mut book, ANNOUNCE_EVENT_COMPLETED, false);
        for s in &book {
            assert_eq!(
                step(s, 0, true, false, false),
                Step::Send("completed"),
                "tier or not"
            );
        }
    }

    /// A tracker that never heard `started` is never told `completed` -- BEP 3
    /// forbids it for a download that was complete when the session began, and
    /// a tracker joining now joins a seed.
    #[test]
    fn a_tracker_that_never_heard_started_is_not_told_completed() {
        let mut book = vec![TrackerSlot {
            key: 3,
            ..Default::default()
        }];
        file_owed(&mut book, ANNOUNCE_EVENT_COMPLETED, false);
        assert_eq!(
            step(&book[0], 0, false, false, false),
            Step::Send("started")
        );
    }

    /// ⭐ A `completed` that meets a tracker that is down stays owed. It used
    /// to be taken before the send, and one failure lost the snatch for good.
    #[test]
    fn a_completed_that_fails_is_retried() {
        let mut s = started();
        s.completed_owed = true;
        record(
            &mut s,
            "completed",
            &Err("http request: timed out".into()),
            10,
        );
        assert_eq!(step(&s, 20, false, false, false), Step::Send("completed"));
        record(&mut s, "completed", &ok(0, None), 20);
        // The tracker answered 1800 s: the periodic announce is due then.
        assert_eq!(step(&s, 1820, false, false, false), Step::Send(""));
    }

    /// A `completed` refused with a wait stays owed and goes out when the wait
    /// ends, before the periodic announce is due.
    #[test]
    fn an_owed_completed_waits_out_a_retry_hint() {
        let mut s = started();
        s.last_ok = 1_000;
        s.pace = 1_800;
        s.completed_owed = true;
        let refused = Err("http 429 Too Many Requests [retry-after 600s]".into());
        record(&mut s, "completed", &refused, 1_100);
        assert_eq!(step(&s, 1_699, false, false, true), Step::Skip(Why::Floor));
        assert_eq!(due_in(&s, 1_100), Some(Duration::from_secs(600)));
        assert_eq!(
            step(&s, 1_700, false, false, false),
            Step::Send("completed")
        );
    }

    /// A stop is owed to every tracker that heard `started`, and only to them.
    #[test]
    fn stopped_is_owed_to_the_trackers_that_had_us() {
        let mut book = vec![
            started(),
            TrackerSlot {
                key: 9,
                ..Default::default()
            },
        ];
        file_owed(&mut book, ANNOUNCE_EVENT_STOPPED, true);
        assert_eq!(step(&book[0], 0, true, true, false), Step::Send("stopped"));
        assert_eq!(
            step(&book[1], 0, false, true, false),
            Step::Skip(Why::Quiet),
            "never told started, nothing to take back"
        );
    }

    /// Finished and stopped in one breath: the snatch first, then the
    /// departure. The stop used to overwrite the completion.
    #[test]
    fn completed_goes_out_before_stopped() {
        let mut s = started();
        let mut book = vec![s.clone()];
        file_owed(
            &mut book,
            ANNOUNCE_EVENT_COMPLETED | ANNOUNCE_EVENT_STOPPED,
            true,
        );
        s = book.remove(0);
        assert_eq!(step(&s, 0, false, true, false), Step::Send("completed"));
        record(&mut s, "completed", &ok(0, None), 0);
        assert_eq!(step(&s, 0, false, true, false), Step::Send("stopped"));
        record(&mut s, "stopped", &ok(0, None), 0);
        assert_eq!(step(&s, 0, false, true, false), Step::Skip(Why::Quiet));
    }

    /// A departure is attempted once whatever the answer: retrying it would
    /// keep a stopped torrent announcing.
    #[test]
    fn a_failed_stopped_is_not_retried() {
        let mut s = started();
        s.stopped_owed = true;
        record(&mut s, "stopped", &Err("http request: timed out".into()), 0);
        assert_eq!(step(&s, 10, false, true, false), Step::Skip(Why::Quiet));
        assert!(!s.started);
    }

    /// A stop undone before the announcer ran owes nothing: the resume opened
    /// a new session already.
    #[test]
    fn a_stop_already_undone_owes_no_departure() {
        let mut book = vec![started()];
        file_owed(&mut book, ANNOUNCE_EVENT_STOPPED, false);
        assert!(!book[0].stopped_owed);
    }

    /// After a stop the next session starts with `started` again -- at once:
    /// the floor paced the session that ended, not the one that begins.
    #[test]
    fn after_a_stop_the_next_announce_is_started() {
        let mut s = started();
        s.stopped_owed = true;
        record(&mut s, "stopped", &ok(900, None), 0);
        assert_eq!(step(&s, 10, false, false, false), Step::Send("started"));
    }

    // --- floors ------------------------------------------------------------

    /// ⭐ `min interval` is a floor nothing crosses: not the periodic announce,
    /// not a bump, not a race.
    #[test]
    fn min_interval_is_a_hard_floor() {
        let mut s = TrackerSlot::default();
        // An interval shorter than the floor, so that the floor is what holds.
        let mut r = ok(300, None).unwrap();
        r.interval = 60;
        record(&mut s, "started", &Ok(r), 1000);
        assert_eq!(step(&s, 1299, false, false, false), Step::Skip(Why::Floor));
        assert_eq!(step(&s, 1300, false, false, false), Step::Send(""));
    }

    /// ⭐ Each tracker keeps its own interval: A answers 60 s, B 1800 s with no
    /// `min interval`. The pass A brings back at +60 s does not ask B again,
    /// and nothing that is owed or forced is held back.
    #[test]
    fn a_tracker_is_not_asked_again_inside_its_own_interval() {
        fn answer(interval: u32) -> Result<AnnounceResponse, String> {
            let mut r = ok(0, None).unwrap();
            r.interval = interval;
            Ok(r)
        }
        let (mut a, mut b) = (TrackerSlot::default(), TrackerSlot::default());
        record(&mut a, "started", &answer(60), 1000);
        record(&mut b, "started", &answer(1800), 1000);
        assert_eq!(step(&a, 1060, false, false, false), Step::Send(""));
        assert_eq!(step(&b, 1060, false, false, false), Step::Skip(Why::Floor));
        assert_eq!(step(&b, 2799, false, false, false), Step::Skip(Why::Floor));
        assert_eq!(step(&b, 2800, false, false, false), Step::Send(""));
        // A person's re-announce and the events owed cross it.
        assert_eq!(step(&b, 1060, false, false, true), Step::Send(""));
        b.completed_owed = true;
        assert_eq!(step(&b, 1060, false, false, false), Step::Send("completed"));
        // Hoard: a tracker that holds us on its pace still ends the tier.
        assert!(holds_us(&started(), Why::Floor));
        // No interval stated: the default, and a `min interval` above it wins.
        let mut c = TrackerSlot::default();
        record(&mut c, "started", &answer(0), 1000);
        assert_eq!(step(&c, 2799, false, false, false), Step::Skip(Why::Floor));
        assert_eq!(step(&c, 2800, false, false, false), Step::Send(""));
        let mut d = TrackerSlot::default();
        let mut r = ok(3600, None).unwrap();
        r.interval = 60;
        record(&mut d, "started", &Ok(r), 1000);
        assert_eq!(step(&d, 4599, false, false, false), Step::Skip(Why::Floor));
        // A departure ends the session and the pace with it.
        record(&mut b, "stopped", &answer(1800), 1100);
        assert_eq!(step(&b, 1101, false, false, false), Step::Send("started"));
    }

    /// ⭐ A re-announce a person forces crosses `min interval`, as qBittorrent's
    /// does -- but never a floor the tracker asked for with `retry in` or
    /// `Retry-After`.
    #[test]
    fn a_forced_reannounce_crosses_min_interval_but_not_a_retry_hint() {
        let mut s = TrackerSlot::default();
        record(&mut s, "started", &ok(900, None), 1000);
        assert_eq!(step(&s, 1001, false, false, false), Step::Skip(Why::Floor));
        assert_eq!(
            step(&s, 1001, false, false, true),
            Step::Send(""),
            "forced: past min interval"
        );
        record(
            &mut s,
            "",
            &Err("http 429 Too Many Requests: slow [retry-after 120s]".into()),
            1001,
        );
        assert_eq!(
            step(&s, 1002, false, false, true),
            Step::Skip(Why::Floor),
            "the tracker's own request holds"
        );
        assert_eq!(step(&s, 1121, false, false, true), Step::Send(""));
    }

    /// A race retries a tracker that refuses an unregistered torrent, 50 times
    /// at most, and stops as soon as any tracker registers it.
    #[test]
    fn registration_retries_are_bounded_and_end_on_registration() {
        let refused = || Err::<AnnounceResponse, String>("tracker: Unregistered torrent".into());
        let max = registration_attempts(REGISTRATION_WINDOW);
        assert_eq!(max, 72, "six minutes at five seconds");
        let mut book = vec![TrackerSlot::default()];
        assert!(!registration_pending(&book, max), "nothing refused yet");
        record(&mut book[0], "started", &refused(), 0);
        assert!(registration_pending(&book, max));
        for i in 1..max as i64 {
            record(&mut book[0], "started", &refused(), i);
        }
        assert!(
            !registration_pending(&book, max),
            "the window is spent, then the ordinary schedule"
        );

        let mut book = vec![TrackerSlot::default()];
        record(&mut book[0], "started", &refused(), 0);
        record(&mut book[0], "started", &ok(0, None), 7);
        assert!(
            !registration_pending(&book, max),
            "registered: the swarm finds us"
        );
        assert_eq!(book[0].refusals, 0);
    }

    /// A refusal that will not change opens no race: the tracker has decided
    /// about the passkey, the client or the account, not about the torrent.
    /// What is only "not yet" (or not recognised) keeps the retry.
    #[test]
    fn a_permanent_refusal_opens_no_race() {
        let max = registration_attempts(REGISTRATION_WINDOW);
        let pending_after = |msg: &str| {
            let mut book = vec![TrackerSlot::default()];
            let refused = Err::<AnnounceResponse, String>(format!("tracker: {msg}"));
            record(&mut book[0], "started", &refused, 0);
            (registration_pending(&book, max), book[0].refusals)
        };
        assert_eq!(pending_after("Invalid passkey"), (false, 0));
        assert_eq!(pending_after("Passkey not found"), (false, 0));
        assert_eq!(pending_after("Client not whitelisted"), (false, 0));
        assert_eq!(pending_after("Banned client: foo/1.0"), (false, 0));
        assert_eq!(pending_after("This client is not allowed"), (false, 0));
        assert_eq!(pending_after("Account disabled"), (false, 0));
        assert_eq!(pending_after("User not found"), (false, 0));
        // Still a race: not yet registered, or not recognised.
        assert_eq!(pending_after("Unregistered torrent"), (true, 1));
        assert_eq!(
            pending_after("Torrent not registered with this tracker"),
            (true, 1)
        );
        assert_eq!(pending_after("Torrent not found"), (true, 1));
        assert_eq!(pending_after("Torrent does not exist"), (true, 1));
        // A refusal about the torrent that happens to name the passkey is
        // still a torrent the tracker has not taken yet.
        assert_eq!(
            pending_after("Torrent not found for this passkey"),
            (true, 1)
        );
        assert_eq!(
            pending_after("torrent not found (passkey 0123abcd)"),
            (true, 1)
        );
        assert_eq!(pending_after("Passkey: torrent does not exist"), (true, 1));
        // The same for the account and client families: a refusal about the
        // torrent that names the user or the client is still about the torrent.
        assert_eq!(pending_after("Torrent not found for this user"), (true, 1));
        assert_eq!(
            pending_after("Unknown torrent (passkey 0123abcd)"),
            (true, 1)
        );
        assert_eq!(pending_after("Unknown infohash for this client"), (true, 1));
        // The passkey itself refused stays permanent, whatever the wording.
        assert_eq!(pending_after("Incorrect passkey"), (false, 0));
        assert_eq!(pending_after("Your passkey has been disabled"), (false, 0));
        assert_eq!(pending_after("Unknown passkey"), (false, 0));
    }

    /// A race already open is closed by a refusal that will not change.
    #[test]
    fn a_permanent_refusal_closes_a_race_already_open() {
        let max = registration_attempts(REGISTRATION_WINDOW);
        let mut book = vec![TrackerSlot::default()];
        let err = |m: &str| Err::<AnnounceResponse, String>(format!("tracker: {m}"));
        record(&mut book[0], "started", &err("Unregistered torrent"), 0);
        assert!(registration_pending(&book, max));
        record(&mut book[0], "started", &err("Invalid passkey"), 5);
        assert!(!registration_pending(&book, max));
    }

    /// The class of the last answer is kept per tracker: a refusal that says
    /// "not registered" is dead, a success puts it right, and a tracker the
    /// breaker cut is unreachable, never dead.
    #[test]
    fn a_tracker_keeps_the_class_of_its_last_answer() {
        let mut s = TrackerSlot::default();
        assert_eq!(s.last_class, 0);
        record(
            &mut s,
            "started",
            &Err("tracker: Torrent not registered with this tracker".into()),
            1,
        );
        assert_eq!(s.last_class, class_code("dead"));
        record_cut(&mut s);
        assert_eq!(s.last_class, class_code("unreachable"));
        record(&mut s, "", &Err("http request: timed out".into()), 2);
        assert_eq!(s.last_class, class_code("unreachable"));
        record(
            &mut s,
            "",
            &Err("tracker: Torrent not registered with this tracker".into()),
            3,
        );
        assert_eq!(s.last_class, class_code("dead"));
        record(&mut s, "", &ok(0, None), 4);
        assert_eq!(s.last_class, 0, "a success puts it right");
        assert_eq!(s.last_ok, 4);
        // An error nobody can classify is still an error.
        record(&mut s, "", &Err("???".into()), 5);
        assert_eq!(s.last_class, class_code("other"));
    }

    /// The longest a race can retry is the window a reader without the engine
    /// assumes: 255 attempts, whatever minutes are configured.
    #[test]
    fn the_longest_retry_is_the_window_the_engine_assumes() {
        let longest = registration_attempts(Duration::from_secs(u32::MAX as u64));
        assert_eq!(
            longest as i64 * REGISTRATION_RETRY.as_secs() as i64,
            typhon_engine::torrent::meta::REGISTRATION_WINDOW_MAX_SECS
        );
    }

    /// `dead` only comes from an ANSWER of the tracker. The same words in a
    /// transport error (an HTTP 404 from a proxy, a front page) are not one.
    #[test]
    fn dead_is_only_ever_an_answer_of_the_tracker() {
        let mut s = TrackerSlot::default();
        record(&mut s, "", &Err("http 404 Not Found".into()), 1);
        assert_eq!(s.last_class, class_code("unreachable"));
        record(
            &mut s,
            "",
            &Err(
                "v4: tracker: Torrent not registered on this tracker | v6: http 404 Not Found"
                    .into(),
            ),
            2,
        );
        assert_eq!(s.last_class, class_code("dead"), "a refusal still counts");
    }

    /// Not answering is not refusing: a tracker that is down is the breaker's
    /// business, not something to hammer every 7 seconds.
    #[test]
    fn a_tracker_that_does_not_answer_is_not_retried_in_seconds() {
        let mut book = vec![TrackerSlot::default()];
        record(
            &mut book[0],
            "started",
            &Err("http request: connect refused".into()),
            0,
        );
        assert!(!registration_pending(
            &book,
            registration_attempts(REGISTRATION_WINDOW)
        ));
    }

    /// Events are exempt: `completed` and `stopped` are one-shot, and every
    /// client sends them when they happen.
    #[test]
    fn events_are_not_held_by_the_floor() {
        let mut s = started();
        s.not_before = 10_000;
        s.completed_owed = true;
        assert_eq!(step(&s, 0, false, false, false), Step::Send("completed"));
        s.completed_owed = false;
        s.stopped_owed = true;
        assert_eq!(step(&s, 0, false, true, false), Step::Send("stopped"));
    }

    /// BEP 31: `retry in` minutes sets the floor, `never` retires the tracker.
    #[test]
    fn bep31_retry_in_is_obeyed() {
        // (and a forced re-announce does not cross it either: see
        // a_forced_reannounce_crosses_min_interval_but_not_a_retry_hint)
        let mut s = TrackerSlot::default();
        record(
            &mut s,
            "started",
            &Err("tracker: busy [retry-in 5m]".into()),
            1000,
        );
        assert_eq!(step(&s, 1299, false, false, false), Step::Skip(Why::Floor));
        assert_eq!(step(&s, 1300, false, false, false), Step::Send("started"));
        record(
            &mut s,
            "started",
            &Err("tracker: banned client [retry-in never]".into()),
            1300,
        );
        assert_eq!(
            step(&s, 99_999, false, false, false),
            Step::Skip(Why::Disabled)
        );
    }

    /// An HTTP `Retry-After` is the same floor, from the transport.
    #[test]
    fn retry_after_is_obeyed() {
        let mut s = started();
        record(
            &mut s,
            "",
            &Err("http 429 Too Many Requests: slow [retry-after 90s]".into()),
            1000,
        );
        assert_eq!(step(&s, 1089, false, false, false), Step::Skip(Why::Floor));
        assert_eq!(step(&s, 1090, false, false, false), Step::Send(""));
    }

    // --- tracker id and tiers ------------------------------------------------

    /// BEP 3: a `tracker id` is kept for the session and dropped with it.
    #[test]
    fn a_tracker_id_lives_as_long_as_the_session() {
        let mut s = TrackerSlot::default();
        record(&mut s, "started", &ok(0, Some("xyz")), 0);
        assert_eq!(s.tracker_id.as_deref(), Some("xyz"));
        record(&mut s, "", &ok(0, None), 10);
        assert_eq!(
            s.tracker_id.as_deref(),
            Some("xyz"),
            "an answer without one keeps the old one"
        );
        s.stopped_owed = true;
        record(&mut s, "stopped", &ok(0, None), 20);
        assert_eq!(s.tracker_id, None);
    }

    /// Hoard: a tracker that has us and asked for quiet still holds the tier,
    /// so the next tier is not registered with twice. One that never answered
    /// does not, and failing over to the next tier is what tiers are for.
    #[test]
    fn a_quiet_tracker_holds_its_tier_and_a_dead_one_does_not() {
        assert!(holds_us(&started(), Why::Floor));
        assert!(!holds_us(&TrackerSlot::default(), Why::Floor));
        assert_eq!(
            step(&started(), 0, true, false, false),
            Step::Skip(Why::TierDone)
        );
    }

    #[test]
    fn slots_are_found_again_by_url() {
        let mut book = Vec::new();
        slot_mut(&mut book, "https://a/announce").started = true;
        slot_mut(&mut book, "https://b/announce");
        assert!(slot_mut(&mut book, "https://a/announce").started);
        assert_eq!(book.len(), 2);
    }

    #[test]
    fn the_earliest_open_tracker_sets_the_wait() {
        let book = vec![
            TrackerSlot {
                key: 1,
                not_before: 500,
                ..Default::default()
            },
            TrackerSlot {
                key: 2,
                not_before: 200,
                ..Default::default()
            },
            TrackerSlot {
                key: 3,
                not_before: 50,
                disabled: true,
                ..Default::default()
            },
        ];
        assert_eq!(earliest_open(&book, 100), Duration::from_secs(100));
        assert_eq!(earliest_open(&book, 300), Duration::ZERO);
    }

    /// Every tracker that has us must be past its floor; one that never
    /// registered us or that is switched off has no say.
    #[test]
    fn every_tracker_that_has_us_must_be_open_again() {
        let book = vec![
            TrackerSlot {
                key: 1,
                started: true,
                not_before: 500,
                ..Default::default()
            },
            TrackerSlot {
                key: 2,
                started: true,
                not_before: 200,
                hint_until: 700,
                ..Default::default()
            },
            TrackerSlot {
                key: 3,
                not_before: 900,
                ..Default::default()
            },
            TrackerSlot {
                key: 4,
                started: true,
                not_before: 900,
                disabled: true,
                ..Default::default()
            },
        ];
        assert_eq!(all_open(&book, 100), Duration::from_secs(600));
        assert_eq!(all_open(&book, 800), Duration::ZERO);
        assert_eq!(all_open(&[], 100), Duration::ZERO);
    }
}
