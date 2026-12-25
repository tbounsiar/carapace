use super::*;
use crate::config::model::{RequestAuth, Row};
use crate::config::{EnvironmentKind, Variable, VariableKind, VariableScope};

struct World {
    _dir: tempfile::TempDir,
    store: ConfigStore,
    project: String,
    env: String,
}

fn var(name: &str, kind: VariableKind, value: Option<&str>) -> Variable {
    Variable {
        name: name.into(),
        kind,
        value: value.map(str::to_owned),
    }
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let project = store.create_project("Api").unwrap().id;
    let env = store
        .create_environment(&project, "Staging", EnvironmentKind::Staging)
        .unwrap()
        .id;
    store
        .set_variables(
            &VariableScope::Global,
            &[
                var("tok", VariableKind::Secret, None),
                var("base", VariableKind::Plain, Some("https://global.example")),
            ],
        )
        .unwrap();
    store
        .set_variables(
            &VariableScope::Environment {
                project_id: project.clone(),
                environment_id: env.clone(),
            },
            &[var(
                "base",
                VariableKind::Plain,
                Some("http://staging.example"),
            )],
        )
        .unwrap();
    World {
        _dir: dir,
        store,
        project,
        env,
    }
}

fn draft(url: &str) -> RequestDefinition {
    RequestDefinition {
        via_host_id: None,
        url: url.into(),
        ..RequestDefinition::default()
    }
}

#[test]
fn crud_goes_through_the_store_and_reports_codes() {
    let w = world();
    let r = create(&w.store, Some(&w.project), None, "Get user", None).unwrap();
    let e = create(&w.store, Some(&w.project), None, "get user", None).unwrap_err();
    assert_eq!(e.code, "conflict");
    let e = create(&w.store, Some(""), None, "x", None).unwrap_err();
    assert_eq!(e.code, "invalid_input");

    let updated = update(&w.store, &r.id, &draft("https://a.example/")).unwrap();
    assert_eq!(updated.definition.url, "https://a.example/");
    assert_eq!(rename(&w.store, &r.id, "Users").unwrap().name, "Users");

    let cfg = w.store.snapshot().unwrap();
    let name = free_name(
        &cfg,
        &r.id,
        || "Users copy".into(),
        |n| format!("Users copy {n}"),
    )
    .unwrap();
    assert_eq!(name, "Users copy");
    let copy = duplicate(&w.store, &r.id, &name).unwrap();
    assert_eq!(copy.definition.url, "https://a.example/");
    let cfg = w.store.snapshot().unwrap();
    let next = free_name(
        &cfg,
        &r.id,
        || "Users copy".into(),
        |n| format!("Users copy {n}"),
    );
    assert_eq!(next.as_deref(), Some("Users copy 2"));

    delete(&w.store, &copy.id).unwrap();
    assert_eq!(delete(&w.store, &copy.id).unwrap_err().code, "not_found");
    assert_eq!(
        rename(&w.store, " ", "x").unwrap_err().code,
        "invalid_input"
    );
}

#[test]
fn preview_resolves_the_url_with_the_environment_and_masks_secrets() {
    let w = world();
    let cfg = w.store.snapshot().unwrap();
    let mut d = draft("${base}/users#top");
    d.query = vec![
        Row {
            name: "key".into(),
            value: "${tok}".into(),
            enabled: true,
        },
        Row {
            name: "off".into(),
            value: "1".into(),
            enabled: false,
        },
    ];
    let p = preview(&cfg, Some(&w.project), Some(&w.env), &d);
    assert_eq!(p.state, PreviewState::Ok);
    assert_eq!(
        p.url,
        format!("http://staging.example/users?key={MASK}#top")
    );
    assert_eq!(p.secrets, vec!["tok".to_owned()]);
    assert_eq!(p.plain_http_host.as_deref(), Some("staging.example"));

    let p = preview(&cfg, Some(&w.project), None, &d);
    assert_eq!(
        p.url,
        format!("https://global.example/users?key={MASK}#top")
    );
    assert_eq!(p.plain_http_host, None);

    assert_eq!(
        preview(&cfg, None, None, &draft("  ")).state,
        PreviewState::Empty
    );
}

#[test]
fn preview_reports_what_a_send_would_refuse() {
    let w = world();
    let cfg = w.store.snapshot().unwrap();
    let p = preview(&cfg, None, None, &draft("https://${zeta}/${alpha}"));
    assert_eq!(
        p.state,
        PreviewState::Missing(vec!["alpha".into(), "zeta".into()])
    );
    let p = preview(&cfg, None, None, &draft("https://${tok}/"));
    assert_eq!(
        p.state,
        PreviewState::Error(Problem::SecretInUrl(vec!["tok".into()]))
    );
    let p = preview(&cfg, None, None, &draft("ftp://a.example/"));
    assert!(matches!(
        p.state,
        PreviewState::Error(Problem::InvalidUrl(_))
    ));
    let mut d = draft("https://a.example/");
    d.auth = RequestAuth::Bearer {
        token: Some("plain-token".into()),
    };
    let p = preview(&cfg, None, None, &d);
    assert!(matches!(p.state, PreviewState::Error(Problem::Invalid(_))));
}

#[test]
fn hints_name_the_layer_and_never_a_secret_value() {
    let w = world();
    let cfg = w.store.snapshot().unwrap();
    let hints = reference_hints(
        &cfg,
        Some(&w.project),
        Some(&w.env),
        "${base}${tok}${nope}${base}",
    );
    assert_eq!(hints.len(), 3);
    assert_eq!(hints[0].value.as_deref(), Some("http://staging.example"));
    assert_eq!(
        hints[0].level,
        Some(crate::vars::Level::Environment(w.env.clone()))
    );
    assert!(hints[1].secret && hints[1].value.is_none());
    assert_eq!(hints[1].level, Some(crate::vars::Level::Global));
    assert_eq!(hints[2].level, None);
}

#[test]
fn the_preview_shows_a_query_api_key_masked() {
    use crate::config::model::ApiKeyPlace;
    let w = world();
    let cfg = w.store.snapshot().unwrap();
    let mut d = draft("https://a.example/x");
    d.auth = RequestAuth::ApiKey {
        place: ApiKeyPlace::Query,
        name: "key".into(),
        value: Some("${tok}".into()),
    };
    let p = preview(&cfg, None, None, &d);
    assert_eq!(p.state, PreviewState::Ok);
    assert_eq!(p.url, format!("https://a.example/x?key={MASK}"));
    assert_eq!(p.secrets, ["tok"]);
}

#[test]
fn plain_text_uses_the_layers_and_never_a_secret() {
    let w = world();
    let cfg = w.store.snapshot().unwrap();
    let text = |env, t: &str| plain_text(&cfg, Some(&w.project), env, t);
    assert_eq!(
        text(Some(&w.env), "${base}/$$1").as_deref(),
        Some("http://staging.example/$1")
    );
    assert_eq!(
        text(None, "${base}").as_deref(),
        Some("https://global.example")
    );
    for t in ["${tok}", "${nope}", "${"] {
        assert_eq!(text(None, t), None, "{t}");
    }
}
