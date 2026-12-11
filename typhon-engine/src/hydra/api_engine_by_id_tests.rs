use super::testing::*;
use super::*;

const KEY: &str = "0123456789abcdef0123456789abcdef";

/// An install with a THIRD engine whose ID is not its role. Two engines
/// prove nothing here: every role-as-ID fault is invisible until an engine
/// is spelt differently from the behaviour it carries.
fn three_engines(tag: &str) -> TestState {
    state_from(
        tag,
        &format!(
            "[daemon]\napi_key = \"{KEY}\"\n\n\
             [race]\nlisten_port = 16371\n\n\
             [hoard]\nlisten_port = 16372\n\n\
             [[engine]]\nengine_id = \"vpn1\"\nrole = \"race\"\n\
             [engine.session]\nlisten_port = 26991\n"
        ),
    )
}

/// ⚠ The fixture is the first thing under test. A config that quietly fails
/// to start `vpn1` would make every assertion below pass for the wrong
/// reason -- the engine would be absent because it never existed, not
/// because the lookup missed it.
#[tokio::test]
async fn the_fixture_really_starts_a_third_engine() {
    let s = three_engines("fixture-3");
    let ids: Vec<&str> = s
        .state
        .engines
        .engines()
        .iter()
        .map(|e| e.id.as_str())
        .collect();
    assert!(
        ids.contains(&"vpn1"),
        "the fixture must start vpn1, got {ids:?}"
    );
    let vpn1 = s.state.engines.get("vpn1").expect("vpn1 present");
    assert_eq!(vpn1.role, "race", "vpn1 carries the race behaviour");
}

/// ⭐⭐ ID first, role second, and the order is the assertion. An ID
/// resolves to itself even when some other engine's role is spelt the same.
#[tokio::test]
async fn an_id_resolves_before_a_role() {
    let s = three_engines("resolve-order");
    assert_eq!(
        resolve_engine(&s.state, "vpn1").as_deref(),
        Some("vpn1"),
        "an ID resolves to itself"
    );
    assert_eq!(
        resolve_engine(&s.state, "race").as_deref(),
        Some("race"),
        "the stock engine is found by its own ID, not by the role fallback"
    );
    assert_eq!(
        resolve_engine(&s.state, "no-such-engine"),
        None,
        "an unknown selector resolves to nothing, rather than to a default"
    );
}

/// ⭐⭐ Why the resolver needs no role fallback, pinned as a fact about the
/// model rather than a choice: `race` and `hoard` are pushed by
/// `local_engines` before any `[[engine]]` block is read, so NO config can
/// produce an install without them. This test failed when it asserted the
/// opposite, which is how the fact was found.
#[tokio::test]
async fn the_stock_engine_ids_exist_even_when_the_config_omits_them() {
    let s = state_from(
        "stock-ids",
        &format!(
            "[daemon]\napi_key = \"{KEY}\"\n\n\
             [[engine]]\nengine_id = \"vpn1\"\nrole = \"race\"\n\
             [engine.session]\nlisten_port = 26991\n"
        ),
    );
    let ids: Vec<&str> = s
        .state
        .engines
        .engines()
        .iter()
        .map(|e| e.id.as_str())
        .collect();
    assert!(
        ids.contains(&"race") && ids.contains(&"hoard"),
        "race and hoard exist without being configured, got {ids:?}"
    );
    // So the deprecated spelling resolves as an ID, with no role lookup.
    assert_eq!(resolve_engine(&s.state, "race").as_deref(), Some("race"));
    assert_eq!(resolve_engine(&s.state, "hoard").as_deref(), Some("hoard"));
}

/// A role is NOT a selector. `vpn1` carries the race behaviour, and asking
/// for `race` must still mean the engine called race -- never "some engine
/// that behaves like one", which would differ between installs.
#[tokio::test]
async fn a_role_is_not_a_selector() {
    let s = three_engines("role-not-selector");
    assert_eq!(
        resolve_engine(&s.state, "race").as_deref(),
        Some("race"),
        "race means the engine called race, not whichever engine races"
    );
    let vpn1 = s.state.engines.get("vpn1").expect("vpn1 present");
    assert_eq!(vpn1.role, "race", "even though vpn1 races too");
}

#[tokio::test]
async fn default_add_folders_are_persistent_live_and_per_engine() {
    let s = three_engines("default-add-folders");
    let dir = s.dir.join("downloads");
    std::fs::create_dir_all(&dir).unwrap();
    for id in ["race", "hoard", "vpn1"] {
        let folder = dir.join(id).display().to_string();
        let response = post_engine_default_save_path(
            State(s.state.clone()),
            Path(id.into()),
            RawQuery(None),
            keyed(KEY),
            serde_json::json!({"default_save_path": folder}).to_string(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let payload = engine_payload(&s.state);
        assert_eq!(
            payload.iter().find(|e| e["id"] == id).unwrap()["default_save_path"],
            folder
        );
        if id != "vpn1" {
            assert_eq!(
                payload.iter().find(|e| e["id"] == "vpn1").unwrap()["default_save_path"],
                "",
                "an extra engine must not inherit another engine's folder"
            );
        }
    }
    let saved = std::fs::read_to_string(&s.state.config_path).unwrap();
    let cfg: Config = toml::from_str(&saved).unwrap();
    for engine in cfg.local_engines() {
        assert_eq!(
            engine.session.default_save_path,
            dir.join(&engine.id).display().to_string()
        );
    }
    let response = post_engine_default_save_path(
        State(s.state.clone()),
        Path("vpn1".into()),
        RawQuery(None),
        keyed(KEY),
        r#"{"default_save_path":""}"#.into(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        engine_payload(&s.state)
            .iter()
            .find(|e| e["id"] == "vpn1")
            .unwrap()["default_save_path"],
        ""
    );
}

#[tokio::test]
async fn default_add_folders_refuse_invalid_requests_without_writing() {
    let s = three_engines("default-folder-refusals");
    let before = std::fs::read_to_string(&s.state.config_path).unwrap();
    for (id, body, expected) in [
        (
            "missing",
            r#"{"default_save_path":"/tmp"}"#,
            StatusCode::NOT_FOUND,
        ),
        (
            "vpn1",
            r#"{"default_save_path":"relative"}"#,
            StatusCode::BAD_REQUEST,
        ),
        ("vpn1", r#"{}"#, StatusCode::BAD_REQUEST),
        (
            "vpn1",
            r#"{"default_save_path":true}"#,
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let response = post_engine_default_save_path(
            State(s.state.clone()),
            Path(id.into()),
            RawQuery(None),
            keyed(KEY),
            body.into(),
        )
        .await;
        assert_eq!(response.status(), expected);
    }
    let response = post_engine_default_save_path(
        State(s.state.clone()),
        Path("vpn1".into()),
        RawQuery(None),
        HeaderMap::new(),
        r#"{"default_save_path":"/tmp"}"#.into(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        std::fs::read_to_string(&s.state.config_path).unwrap(),
        before
    );
}

#[tokio::test]
async fn default_add_folders_respect_download_roots() {
    let mut s = three_engines("default-folder-roots");
    let allowed = s.dir.join("downloads");
    std::fs::create_dir_all(&allowed).unwrap();
    let roots = crate::pathroots::BootRoots {
        download_roots: vec![allowed.clone()],
        ..Default::default()
    };
    s.state.boot_roots = std::sync::Arc::new(roots);
    for (folder, expected) in [
        (allowed.display().to_string(), StatusCode::OK),
        (
            s.dir.join("outside").display().to_string(),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let response = post_engine_default_save_path(
            State(s.state.clone()),
            Path("vpn1".into()),
            RawQuery(None),
            keyed(KEY),
            serde_json::json!({"default_save_path": folder}).to_string(),
        )
        .await;
        assert_eq!(response.status(), expected);
    }
    assert_eq!(
        engine_payload(&s.state)
            .iter()
            .find(|e| e["id"] == "vpn1")
            .unwrap()["default_save_path"],
        allowed.display().to_string()
    );
}

#[tokio::test]
async fn default_add_folders_refuse_controls_before_trimming() {
    let s = three_engines("default-folder-controls");
    let before = std::fs::read_to_string(&s.state.config_path).unwrap();
    for id in ["race", "vpn1"] {
        for control in ['\n', '\r', '\t', '\0', '\u{7f}', '\u{85}'] {
            let folder = format!("{}/quoted\"#folder{control}", s.dir.display());
            let response = post_engine_default_save_path(
                State(s.state.clone()),
                Path(id.into()),
                RawQuery(None),
                keyed(KEY),
                serde_json::json!({"default_save_path": folder}).to_string(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(
                std::fs::read_to_string(&s.state.config_path).unwrap(),
                before
            );
        }
    }
    // A refused newline/quote/hash request must not poison the next edit.
    for id in ["race", "vpn1"] {
        let folder = s.dir.join("recovered").display().to_string();
        let response = post_engine_default_save_path(
            State(s.state.clone()),
            Path(id.into()),
            RawQuery(None),
            keyed(KEY),
            serde_json::json!({"default_save_path": folder}).to_string(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let doc = std::fs::read_to_string(&s.state.config_path).unwrap();
        let parsed: Config = toml::from_str(&doc).unwrap();
        assert_eq!(parsed.engine_default_save_path(id), folder);
    }
}

#[tokio::test]
async fn default_add_folders_with_quotes_and_hash_survive_a_second_write() {
    let s = three_engines("default-folder-quoted");
    for id in ["race", "vpn1"] {
        // Literal backslash-n is a valid path, unlike an actual newline.
        let quoted = s.dir.join(r#"folder\n"quoted#part"#).display().to_string();
        let second = s.dir.join("second").display().to_string();
        for folder in [&quoted, &second] {
            let response = post_engine_default_save_path(
                State(s.state.clone()),
                Path(id.into()),
                RawQuery(None),
                keyed(KEY),
                serde_json::json!({"default_save_path": folder}).to_string(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let doc = std::fs::read_to_string(&s.state.config_path).unwrap();
            let parsed: Config = toml::from_str(&doc).unwrap();
            assert_eq!(parsed.engine_default_save_path(id), folder);
            assert_eq!(parsed.daemon.api_key, KEY);
            assert_eq!(parsed.hoard.listen_port, 16372);
            assert_eq!(parsed.race.listen_port, 16371);
            assert_eq!(parsed.local_engines().len(), 3);
            assert!(
                !doc.contains("'''"),
                "all edited values must remain single-line"
            );
            assert!(!doc.contains("\"\"\""));
        }
    }
}
