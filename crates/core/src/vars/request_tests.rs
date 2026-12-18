use super::*;
use crate::config::Variable;
use crate::vars::Level;

fn var(name: &str, kind: VariableKind, value: Option<&str>) -> Variable {
    Variable {
        name: name.into(),
        kind,
        value: value.map(str::to_owned),
    }
}

fn plain(name: &str, value: &str) -> Variable {
    var(name, VariableKind::Plain, Some(value))
}

fn secret(name: &str) -> Variable {
    var(name, VariableKind::Secret, None)
}

fn row(name: &str, value: &str, enabled: bool) -> Row {
    Row {
        name: name.into(),
        value: value.into(),
        enabled,
    }
}

struct Scope {
    global: Vec<Variable>,
    project: Vec<Variable>,
    environment: Vec<Variable>,
}

impl Scope {
    fn new() -> Self {
        Self {
            global: vec![plain("host", "global.example"), secret("gkey")],
            project: vec![plain("host", "project.example"), secret("pkey")],
            environment: vec![
                plain("host", "env.example"),
                secret("ekey"),
                plain("plainpw", "x"),
            ],
        }
    }

    fn layers(&self, env: bool) -> Layers<'_> {
        Layers {
            global: &self.global,
            project: Some(("p1", &self.project)),
            environment: env.then_some(("e1", self.environment.as_slice())),
        }
    }
}

fn definition(url: &str) -> RequestDefinition {
    RequestDefinition {
        via_host_id: None,
        url: url.into(),
        ..RequestDefinition::default()
    }
}

fn reference(level: Level, name: &str) -> SecretRef {
    SecretRef {
        level,
        name: name.into(),
    }
}

#[test]
fn resolves_with_the_environment_first_and_keeps_secrets_as_references() {
    let s = Scope::new();
    let mut d = definition("https://${host}/api");
    d.query = vec![row("k", "${ekey}", true), row("g", "${gkey}", true)];
    d.headers = vec![row("X-${host}", "v-${pkey}", true)];
    d.body = RequestBody::Form {
        fields: vec![row("a", "${host}", true)],
    };
    d.auth = RequestAuth::Bearer {
        token: Some("${ekey}".into()),
    };
    let r = resolve_request(&d, s.layers(true)).unwrap();
    assert_eq!(r.url, "https://env.example/api");
    assert_eq!(
        r.query[0].value,
        Value(vec![Piece::Secret(reference(
            Level::Environment("e1".into()),
            "ekey"
        ))])
    );
    assert_eq!(r.headers[0].name, "X-env.example");
    assert_eq!(
        r.headers[0].value,
        Value(vec![
            Piece::Text("v-".into()),
            Piece::Secret(reference(Level::Project("p1".into()), "pkey"))
        ])
    );
    assert_eq!(
        r.body,
        ResolvedBody::Form {
            fields: vec![ResolvedRow {
                name: "a".into(),
                value: Value(vec![Piece::Text("env.example".into())]),
            }]
        }
    );
    let refs: Vec<&str> = r.secret_refs().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(refs, vec!["ekey", "gkey", "pkey"]);

    let without_env = resolve_request(&definition("https://${host}/"), s.layers(false)).unwrap();
    assert_eq!(without_env.url, "https://project.example/");
}

#[test]
fn a_secret_in_the_url_is_refused_and_listed() {
    let s = Scope::new();
    let err = resolve_request(
        &definition("https://${gkey}/${pkey}/${gkey}"),
        s.layers(false),
    )
    .unwrap_err();
    assert_eq!(
        err,
        RequestResolveError::SecretInUrl(vec!["gkey".into(), "pkey".into()])
    );
    assert_eq!(err.text().key, Some("errors.http.secretInUrl"));
}

#[test]
fn a_secret_in_a_name_or_a_plain_in_a_secret_field_is_invalid() {
    let s = Scope::new();
    let mut d = definition("https://a.example/");
    d.headers = vec![row("${gkey}", "x", true)];
    let RequestResolveError::Invalid(errors) = resolve_request(&d, s.layers(false)).unwrap_err()
    else {
        panic!("invalid expected");
    };
    assert_eq!(errors[0].key, Some("errors.config.secretInPlainField"));

    let mut d = definition("https://a.example/");
    d.auth = RequestAuth::Basic {
        username: "u".into(),
        password: Some("${plainpw}".into()),
    };
    let RequestResolveError::Invalid(errors) = resolve_request(&d, s.layers(true)).unwrap_err()
    else {
        panic!("invalid expected");
    };
    assert_eq!(errors[0].key, Some("errors.config.plainInSecretField"));

    let mut d = definition("https://a.example/");
    d.auth = RequestAuth::Basic {
        username: "${gkey}".into(),
        password: None,
    };
    assert!(matches!(
        resolve_request(&d, s.layers(false)),
        Err(RequestResolveError::Invalid(_))
    ));
}

#[test]
fn missing_names_come_first_and_disabled_rows_are_ignored() {
    let s = Scope::new();
    let mut d = definition("https://${nope}/");
    d.headers = vec![
        row("X", "${also_missing}", true),
        row("Y", "${off}", false),
        row("${gkey}", "x", true),
    ];
    let err = resolve_request(&d, s.layers(false)).unwrap_err();
    assert_eq!(
        err,
        RequestResolveError::Missing(vec!["nope".into(), "also_missing".into()])
    );
    assert_eq!(err.text().params["count"], 2);
}

#[test]
fn null_auth_secrets_resolve_to_nothing() {
    let s = Scope::new();
    let mut d = definition("https://a.example/");
    d.auth = RequestAuth::Basic {
        username: "${host}".into(),
        password: None,
    };
    let r = resolve_request(&d, s.layers(false)).unwrap();
    assert_eq!(
        r.auth,
        ResolvedRequestAuth::Basic {
            username: "project.example".into(),
            password: None
        }
    );
    d.auth = RequestAuth::Bearer { token: None };
    let r = resolve_request(&d, s.layers(false)).unwrap();
    assert_eq!(r.auth, ResolvedRequestAuth::Bearer { token: None });
}

#[test]
fn lists_the_references_once_each() {
    let mut d = definition("https://${host}/");
    d.query = vec![row("a", "${x}", true), row("b", "${off}", false)];
    d.body = RequestBody::Raw {
        text: "${host} ${y}".into(),
        content_type: "${ct}".into(),
    };
    d.auth = RequestAuth::Bearer {
        token: Some("${tok}".into()),
    };
    assert_eq!(
        request_references(&d, false),
        vec!["host", "x", "y", "ct", "tok"]
    );
    assert_eq!(
        request_references(&d, true),
        vec!["host", "x", "off", "y", "ct", "tok"]
    );
}
