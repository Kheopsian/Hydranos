//! What KIND of tracker error a torrent is in, so a library can be triaged by
//! the gesture each error calls for rather than by the string a tracker wrote.
//!
//! Measured on the production library: 1931 torrents in tracker_error carried
//! only 13 distinct messages, and those 13 collapse to the four classes below.
//! Grouping by raw message would split the one class that matters -- the dead
//! torrents -- across five spellings in two languages ("torrent introuvable",
//! "Unregistered torrent", "Torrent not registered on this tracker", "...with
//! this tracker", "not found"), which is precisely the split the operator is
//! trying to undo.
//!
//! The keys are stable machine names. The UI translates them; nothing here is
//! shown to anyone.

/// The classes, in order of how ACTIONABLE they are. The order is the tie-break
/// below, not decoration.
///
/// Defined in the engine (`ERROR_CLASSES`): the announce book keeps a tracker's
/// class as a code into that list, and the two must be one list.
pub const CLASSES: [&str; 5] = typhon_engine::torrent::meta::ERROR_CLASSES;

fn rank(class: &str) -> usize {
    CLASSES
        .iter()
        .position(|c| *c == class)
        .unwrap_or(CLASSES.len())
}

/// Classify the response, not words or status numbers inside its announce URL.
/// A DNS error for `?passkey=...` must not become an authentication failure.
fn without_urls(message: &str) -> String {
    let mut result = String::new();
    let mut rest = message;
    while let Some(marker) = rest.find("://") {
        let start = rest[..marker]
            .char_indices()
            .rev()
            .find(|(_, c)| !c.is_ascii_alphanumeric() && !matches!(c, '+' | '-' | '.'))
            .map_or(0, |(i, c)| i + c.len_utf8());
        result.push_str(&rest[..start]);
        result.push_str("<url>");
        let tail = &rest[marker + 3..];
        let end = tail
            .find(|c: char| c.is_whitespace() || c == ')' || c == '"')
            .unwrap_or(tail.len());
        rest = &tail[end..];
    }
    result.push_str(rest);
    result
}

/// Classify ONE half of a tracker error message.
fn class_of_part(part: &str) -> &'static str {
    let s = without_urls(part).to_ascii_lowercase();

    // Credentials. Checked first because a tracker that rejects the passkey
    // often says so in the same breath as "unregistered", and the passkey is
    // the fixable half: one edit clears every torrent on that tracker.
    if s.contains("passkey")
        || s.contains("unauthorized")
        || s.contains("authentication")
        || s.contains("invalid user")
        || s.contains(" 401")
        || s.contains(" 403")
    {
        return "auth";
    }

    // Gone from the tracker's side. This is the class worth acting on: the
    // torrent will never announce again, whatever we do.
    if s.contains("not registered")
        || s.contains("unregistered")
        || s.contains("introuvable")
        || s.contains("not found")
        || s.contains("has been deleted")
        || s.contains("inactif")
    {
        return "dead";
    }

    // Transient by construction: a quota, a rate limit, a per-torrent peer cap.
    // Nothing to do but wait, which is exactly why it deserves its own chip --
    // so it stops padding the list of things that look broken.
    if s.contains("429")
        || s.contains("too many requests")
        || s.contains("peers on this torrent")
        || s.contains("unsatisfied")
        || s.contains("rate limit")
        || s.contains("slow down")
    {
        return "throttled";
    }

    // The tracker, not us: DNS, routing, TCP, timeouts.
    if s.contains("timed out")
        || s.contains("timeout")
        || s.contains("unreachable")
        || s.contains("dns error")
        || s.contains("dns lookup")
        || s.contains("connect error")
        || s.contains("connection refused")
        || s.contains("no route")
        || s.contains("client error (connect)")
    {
        return "unreachable";
    }

    "other"
}

/// One half's class, with `dead` kept for what the tracker itself said.
///
/// `dead` is what a rule or a bulk delete acts on, and "not found" is also
/// what a proxy's 404 or a failed lookup says: without a `failure reason` in
/// this same half, we only know that the tracker could not be reached. The
/// other half's refusal does not count, since it is a different answer.
fn class_of_answer(part: &str) -> &'static str {
    let said = part
        .strip_prefix("v4: ")
        .or_else(|| part.strip_prefix("v6: "))
        .unwrap_or(part);
    match class_of_part(part) {
        "dead" if !said.starts_with("tracker: ") => "unreachable",
        class => class,
    }
}

/// The class of a whole tracker error message. `""` for no error at all, so a
/// caller can use the empty string as "not in error" without a second check.
///
/// A tracker error carries BOTH stacks, as `v4: ... | v6: ...`, and the two
/// halves disagree often enough to matter: a torrent can be unregistered over
/// v4 while v6 merely failed to connect. Each half is classified and the most
/// actionable wins. The operator asks "what do I have to do about this", and
/// "fix the passkey" or "delete it" is an answer, while "the tracker was
/// unreachable over one of two stacks" is not.
pub fn classify(msg: &str) -> &'static str {
    if msg.trim().is_empty() {
        return "";
    }
    msg.split(" | ")
        .map(class_of_answer)
        .min_by_key(|c| rank(c))
        .unwrap_or("other")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_error_is_not_a_class() {
        assert_eq!(classify(""), "");
        assert_eq!(classify("   "), "");
    }

    /// A tracker nobody answers from is `unreachable`, in the words the HTTP
    /// client and the UDP one really use: an IPv6 half in any other class would
    /// hide that the tracker said `dead` over IPv4.
    #[tokio::test]
    async fn a_tracker_that_never_answers_is_unreachable() {
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/announce", silent.local_addr().unwrap());
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_millis(200))
            .build()
            .unwrap();
        let error = client.get(url).send().await.unwrap_err();
        let mut message = format!("http request: {error}");
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            message.push_str(&format!(": {cause}"));
            source = cause.source();
        }
        assert_eq!(classify(&message), "unreachable", "{message}");
        for message in [
            "udp: [2001:db8::1]:6969 timed out",
            "udp: t.example has no IPv6 address (unreachable)",
            "udp: dns lookup of t.example failed: no record found",
        ] {
            assert_eq!(classify(message), "unreachable", "{message}");
        }
    }

    /// One family refusing for its own reason does not turn the other
    /// family's 404 into the tracker saying the torrent is gone.
    #[test]
    fn dead_comes_only_from_the_half_that_is_a_refusal() {
        let throttled = "tracker: You already have 3 peers on this torrent. Ignoring.";
        for (message, class) in [
            (
                format!("v4: {throttled} | v6: http 404 Not Found"),
                "throttled",
            ),
            (
                format!("v4: http 404 Not Found | v6: {throttled}"),
                "throttled",
            ),
            (
                "v4: tracker: busy | v6: http 404 Not Found".into(),
                "unreachable",
            ),
            (
                "http 404 Not Found: tracker: unregistered".into(),
                "unreachable",
            ),
            (
                "v4: tracker: Unregistered torrent | v6: http 404 Not Found".into(),
                "dead",
            ),
            (
                "v4: http 404 Not Found | v6: tracker: Unregistered torrent".into(),
                "dead",
            ),
        ] {
            assert_eq!(classify(&message), class, "{message}");
        }
    }

    /// The messages the production library actually carries, verbatim.
    #[test]
    fn the_real_messages() {
        let cases = [
            ("v4: <url>): operation timed out | v6: <url>): client error (Connect): tcp connect error: Network unreachable", "unreachable"),
            ("v4: tracker: torrent introuvable ou inactif | v6: tracker: torrent introuvable ou inactif", "dead"),
            ("v4: <url> 429 Too Many Requests:  | v6: <url> 429 Too Many Requests: ", "throttled"),
            ("tracker: You already have 3 peers on this torrent. Ignoring.", "throttled"),
            ("v4: tracker: invalid passkey | v6: tracker: invalid passkey", "auth"),
            ("v4: tracker: Unregistered torrent: supprime ou introuvable sur tracker-c | v6: tracker: Unregistered torrent: supprime ou introuvable sur tracker-c", "dead"),
            ("v4: tracker: torrent introuvable | v6: tracker: torrent introuvable", "dead"),
            ("v4: tracker: Torrent not registered on this tracker | v6: tracker: Torrent not registered on this tracker", "dead"),
            ("v4: tracker: Torrent not registered with this tracker | v6: tracker: Torrent not registered with this tracker", "dead"),
            ("v4: <url>): client error (Connect): dns error: failed to lookup address information: Name or service not known", "unreachable"),
            ("v4: tracker: User currently at unsatisfied limit, you have 150 unsatisfied torrents. | v6: <url>): client error (Connect): tcp connect error", "throttled"),
            ("tracker: Torrent has been deleted.", "dead"),
        ];
        for (msg, want) in cases {
            assert_eq!(classify(msg), want, "misclassified: {msg}");
        }
    }

    /// The half that can be acted on decides, whichever stack it came from.
    #[test]
    fn the_actionable_half_wins() {
        assert_eq!(
            classify("v4: tracker: torrent not registered with this tracker | v6: <url>): client error (Connect): tcp connect error"),
            "dead",
        );
        assert_eq!(
            classify("v4: <url>): operation timed out | v6: tracker: invalid passkey"),
            "auth",
        );
    }

    #[test]
    fn url_credentials_and_paths_cannot_change_the_error_class() {
        for url in [
            "https://tracker.example/announce?passkey=FAKE",
            "http://unregistered.example/403/429",
            "udp://tracker.example/passkey/FAKE",
        ] {
            assert_eq!(
                classify(&format!("url ({url}): dns error: no address")),
                "unreachable"
            );
            assert_eq!(
                classify(&format!("url ({url}): operation timed out")),
                "unreachable"
            );
            assert_eq!(
                classify(&format!("url ({url}): tracker: invalid passkey")),
                "auth"
            );
        }
        assert_eq!(
            classify("éhttps://tracker.example/?passkey=FAKE dns error"),
            "unreachable"
        );
        assert_eq!(
            classify("url (https://tracker.example/announce): HTTP 403"),
            "auth"
        );
    }

    #[test]
    fn anything_else_is_other() {
        assert_eq!(classify("tracker: the sky is falling"), "other");
    }
}
