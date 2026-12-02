//! Explicit, process-wide identity override. Never inferred from a tracker.
//! Restarting is required: a live switch would invalidate existing peer ids.

use std::sync::OnceLock;

#[derive(Debug, PartialEq, Eq)]
pub struct ClientIdentity {
    pub fingerprint: String,
    pub user_agent: String,
}

static OVERRIDE: OnceLock<Option<ClientIdentity>> = OnceLock::new();

pub fn current() -> Option<&'static ClientIdentity> {
    OVERRIDE.get().and_then(Option::as_ref)
}

/// Only a bounded preset is accepted; arbitrary header or peer-id bytes are
/// not configuration. Three single decimal digits match qBittorrent's stable
/// release fingerprint, including its trailing build digit (zero).
pub fn parse(value: &str) -> Result<Option<ClientIdentity>, &'static str> {
    if value.is_empty() || value == "native" {
        return Ok(None);
    }
    let version = value
        .strip_prefix("qBittorrent/")
        .ok_or("expected native or qBittorrent/X.Y.Z (single-digit stable version components)")?;
    let bytes = version.as_bytes();
    if bytes.len() != 5
        || bytes[1] != b'.'
        || bytes[3] != b'.'
        || ![bytes[0], bytes[2], bytes[4]]
            .iter()
            .all(u8::is_ascii_digit)
    {
        return Err("qBittorrent version must be X.Y.Z with single decimal digits");
    }
    Ok(Some(ClientIdentity {
        fingerprint: format!(
            "-qB{}{}{}0-",
            bytes[0] as char, bytes[2] as char, bytes[4] as char
        ),
        user_agent: format!("qBittorrent/{version}"),
    }))
}

/// Called once, before listeners, HTTP clients or engines are constructed.
pub fn configure(value: &str) -> Result<(), &'static str> {
    OVERRIDE
        .set(parse(value)?)
        .map_err(|_| "client identity already initialized")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_is_the_default_and_legacy_freeform_values_are_rejected() {
        assert_eq!(parse(""), Ok(None));
        assert_eq!(parse("native"), Ok(None));
        for invalid in [
            "qBittorrent/5.12.2",
            "qBittorrent/5.2.2beta",
            "qBittorrent/5.2.2\r\nX: y",
            "-qB5220-",
            "Transmission/4.0.6",
            "qBittorrent/é.2.2",
        ] {
            assert!(parse(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn preset_keeps_the_fingerprint_and_http_version_together() {
        let id = parse("qBittorrent/5.2.2").unwrap().unwrap();
        assert_eq!(id.fingerprint, "-qB5220-");
        assert_eq!(id.user_agent, "qBittorrent/5.2.2");
    }

    #[test]
    fn configured_identity_reaches_engine_peer_ids_and_shared_user_agent() {
        // A subprocess keeps the process-wide startup setting out of parallel
        // native-identity tests. This also tests the actual Config defaults.
        const CHILD: &str = "HYDRANOS_IDENTITY_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            configure("qBittorrent/5.2.2").unwrap();
            let config = toml::from_str::<crate::config::EngineConfig>("").unwrap();
            assert_eq!(&config.peer_id()[..8], b"-qB5220-");
            assert_eq!(config.peer_id(), config.peer_id());
            assert_eq!(config.user_agent, "qBittorrent/5.2.2");
            // Both the HTTP announcer and BEP 10 handshake use this function.
            assert_eq!(crate::config::user_agent(), config.user_agent);
            let handshake = crate::peer::extension::build_extension_handshake(
                59864,
                None,
                &crate::peer::extension::PeerPolicy::default(),
            );
            let decoded = crate::peer::bencode::decode(&handshake).unwrap();
            assert_eq!(
                decoded.dict_get(b"v").unwrap().as_bytes().unwrap(),
                b"qBittorrent/5.2.2"
            );
            assert!(configure("native").is_err());
            return;
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "client_identity::tests::configured_identity_reaches_engine_peer_ids_and_shared_user_agent"])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
    }
}
