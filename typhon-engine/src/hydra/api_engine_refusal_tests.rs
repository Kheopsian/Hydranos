use super::testing::*;
use super::*;

const KEY: &str = "0123456789abcdef0123456789abcdef";

/// ⭐⭐ Every engine-addressed route must name the engine it could not find.
///
/// Caught by the :8399 bench, not by a unit test: `get_engine_torrents` had
/// kept a bare `not_found()` and answered `{"error":"torrent not found"}` for
/// an engine that does not exist. The status was right and the sentence was
/// about the wrong noun -- an operator who mistyped a tunnel name would go
/// looking for a missing torrent.
///
/// Pinned as a table so a route added later without the shared lookup fails
/// here instead of shipping its own wording.
#[tokio::test]
async fn an_unknown_engine_is_refused_by_name_on_every_route() {
    let s = state_from(
        "unknown-engine",
        &format!("[daemon]\napi_key = \"{KEY}\"\n"),
    );
    let sel = "no-such-tunnel".to_string();

    let responses = vec![
        (
            "torrents",
            super::get_engine_torrents(
                State(s.state.clone()),
                axum::extract::Path(sel.clone()),
                RawQuery(None),
                keyed(KEY),
            )
            .await,
        ),
        (
            "page",
            super::get_engine_page_by_id(
                State(s.state.clone()),
                axum::extract::Path(sel.clone()),
                RawQuery(None),
                keyed(KEY),
            )
            .await,
        ),
        (
            "pinned",
            super::get_engine_pinned_by_id(
                State(s.state.clone()),
                axum::extract::Path(sel.clone()),
                RawQuery(None),
                keyed(KEY),
            )
            .await,
        ),
        (
            "pause-all",
            super::engine_pause_all_by_id(
                State(s.state.clone()),
                axum::extract::Path(sel.clone()),
                RawQuery(None),
                keyed(KEY),
            )
            .await,
        ),
        (
            "resume-all",
            super::engine_resume_all_by_id(
                State(s.state.clone()),
                axum::extract::Path(sel.clone()),
                RawQuery(None),
                keyed(KEY),
            )
            .await,
        ),
        (
            "bulk",
            super::engine_bulk_by_id(
                State(s.state.clone()),
                axum::extract::Path(sel.clone()),
                RawQuery(None),
                keyed(KEY),
                "{}".to_string(),
            )
            .await,
        ),
    ];

    for (name, resp) in responses {
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "{name}: an unknown engine must be a 404"
        );
        let body = body_json(resp).await;
        let err = body["error"].as_str().unwrap_or_default().to_string();
        assert!(
            err.contains(&sel),
            "{name}: the refusal must name the engine asked for, said {err:?}"
        );
    }
}

#[tokio::test]
async fn i2p_engine_creation_validates_and_persists_sam_for_both_roles() {
    for role in ["race", "hoard"] {
        let s = state_from(
            &format!("i2p-create-{role}"),
            &format!("[daemon]\napi_key = \"{KEY}\"\n"),
        );
        let response = post_engine_create(State(s.state.clone()),RawQuery(None),keyed(KEY),
            serde_json::json!({"id":format!("i2p-{role}"),"role":role,"listen_port":19999,"i2p_sam":"127.0.0.1:7656"}).to_string()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let cfg = crate::config::Config::load(&s.state.config_path).unwrap();
        let engines = cfg.local_engines();
        let engine = engines
            .iter()
            .find(|e| e.id == format!("i2p-{role}"))
            .unwrap();
        assert_eq!(engine.role, role);
        assert_eq!(engine.session.i2p_sam, "127.0.0.1:7656");
        assert!(
            !engine.session.enable_dht
                && !engine.session.enable_pex
                && !engine.session.enable_webseed
        );
    }
    for sam in ["router:7656", "127.0.0.1:0", "127.0.0.1:7656\nINJECT"] {
        let s = state_from("i2p-refuse", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
        let response = post_engine_create(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            serde_json::json!({"id":"i2p","role":"hoard","listen_port":19999,"i2p_sam":sam})
                .to_string(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}

#[test]
fn i2p_engine_is_isolated_from_inherited_network_settings_and_other_engines() {
    let s = state_from(
        "i2p-profile",
        r#"
[network]
mode="wireguard"
[race]
socks5_outbound_host="127.0.0.1"
announce_proxy="http://127.0.0.1:9999"
enable_dht=true
enable_pex=true
enable_webseed=true
bind_interface="missing-vpn"
[[engine]]
name="i2p-race"
role="race"
[engine.session]
i2p_sam="127.0.0.1:7656"
"#,
    );
    let a = s.engines.get("i2p-race").unwrap();
    let b = s.engines.get("race").unwrap();
    assert!(!crate::engines::same_swarm_network(a, b));
    assert!(crate::engines::same_swarm_network(a, a));
    assert!(
        a.session.bind_interface.is_empty()
            && a.session.socks5_outbound_host.is_empty()
            && a.session.announce_proxy.is_empty()
    );
    assert!(!a.session.enable_dht && !a.session.enable_pex && !a.session.enable_webseed);
    for mode in ["direct", "wireguard", "gluetun", "socks5"] {
        let local = crate::config::LocalEngine {
            id: a.id.clone(),
            role: a.role.clone(),
            session: a.session.clone(),
        };
        let v = crate::killswitch::engine_verdict(mode, true, &local, None, None);
        assert_eq!(v.state, crate::killswitch::Coverage::Covered);
        assert!(
            !v.exit.route.unwrap().refusal.is_empty(),
            "not a daemon egress"
        );
    }
}
