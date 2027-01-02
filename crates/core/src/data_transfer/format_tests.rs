use serde_json::json;

use super::*;

fn id(n: u32) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

fn base() -> Value {
    json!({
        "format": "carapace-data",
        "version": 1,
        "exportedAt": "2026-11-05T10:12:00Z",
        "appVersion": "0.2.0",
        "scope": {"kind": "all"},
        "variables": [
            {"name": "user", "kind": "plain", "value": "deploy"},
            {"name": "db_pw", "kind": "secret"}
        ],
        "projects": [
            {"id": id(1), "name": "Payments",
             "variables": [{"name": "db_host", "kind": "plain", "value": "10.0.1.9"}]}
        ],
        "nodes": [
            {"kind": "collection", "id": id(2), "name": "Backend", "projectId": id(1), "parentId": null},
            {"kind": "host", "id": id(3), "name": "api-1", "projectId": id(1), "parentId": id(2),
             "hostname": "${db_host}", "port": "22", "username": "${user}",
             "auth": {"kind": "password", "password": "${db_pw}"}}
        ],
        "keys": [
            {"id": id(4), "name": "Work laptop", "path": "~/.ssh/id_ed25519", "algorithm": "ed25519", "bits": null}
        ]
    })
}

fn parse_value(v: &Value) -> Result<DataFile, ParseError> {
    parse(&serde_json::to_vec(v).unwrap())
}

fn err(v: &Value) -> ParseError {
    parse_value(v).unwrap_err()
}

fn edit(f: impl FnOnce(&mut Value)) -> Value {
    let mut v = base();
    f(&mut v);
    v
}

fn invalid_messages(v: &Value) -> Vec<String> {
    match err(v) {
        ParseError::Invalid(m) => m.into_iter().map(|t| t.message).collect(),
        other => panic!("expected invalid, got {other:?}"),
    }
}

#[test]
fn the_spec_example_parses_and_writes_back_the_same() {
    let file = parse_value(&base()).unwrap();
    assert_eq!(
        file.projects[0].variables[0].value.as_deref(),
        Some("10.0.1.9")
    );
    assert_eq!(file.variables[1].value, None);
    let bytes = to_bytes(&file);
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(
        text.starts_with("{\n  \"format\""),
        "pretty-printed with two spaces"
    );
    assert_eq!(parse(&bytes).unwrap(), file);
    let written: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        written["variables"][1].get("value").is_none(),
        "a secret has no value key"
    );
    assert_eq!(written["keys"][0], base()["keys"][0]);
}

#[test]
fn an_export_past_the_import_cap_is_not_produced() {
    let file = parse_value(&base()).unwrap();
    let len = to_bytes(&file).len() as u64;
    assert_eq!(to_bytes_within(&file, len), Some(to_bytes(&file)));
    assert_eq!(to_bytes_within(&file, len - 1), None);
}

#[test]
fn unknown_keys_and_a_bom_are_accepted() {
    let v = edit(|v| {
        v["future"] = json!({"x": 1});
        v["nodes"][1]["color"] = json!("red");
    });
    let mut raw = "\u{feff}".as_bytes().to_vec();
    raw.extend(serde_json::to_vec(&v).unwrap());
    assert!(parse(&raw).is_ok());
}

#[test]
fn encoding_syntax_format_and_version_errors() {
    assert_eq!(parse(&[0xff, 0xfe, 0x00]).unwrap_err(), ParseError::NotUtf8);
    let syntax = parse(b"{\n  \"format\": \"carapace-data\",\n  oops\n}").unwrap_err();
    assert_eq!(syntax, ParseError::Syntax { line: 3, column: 3 });
    assert!(syntax.text().message.contains("line 3, column 3"));
    assert_eq!(syntax.code(), "import_malformed");

    for v in [
        json!([1, 2]),
        json!({"version": 1}),
        json!({"format": "other", "version": 1}),
        json!({"format": "carapace-data"}),
        json!({"format": "carapace-data", "version": 0}),
        json!({"format": "carapace-data", "version": "1"}),
        json!({"format": "carapace-data", "version": 1.5}),
        json!({"format": "carapace-data", "version": -1}),
    ] {
        assert_eq!(err(&v), ParseError::Format, "{v}");
    }
    assert_eq!(ParseError::Format.code(), "import_format");
    assert!(parse_value(&edit(|v| v["version"] = json!(2))).is_ok());
    let newer = err(&edit(|v| v["version"] = json!(6)));
    assert_eq!(newer, ParseError::Version(6));
    assert_eq!(newer.code(), "import_version");
    assert!(newer.text().message.contains("format version 6"));
    let t = newer.text();
    assert_eq!(t.key, Some("errors.dataTransfer.newerVersion"));
    assert_eq!(t.params["version"], 6);
    assert_eq!(t.params["supported"], VERSION);
    let t = syntax.text();
    assert_eq!(
        (t.params["line"].as_u64(), t.params["column"].as_u64()),
        (Some(3), Some(3))
    );
}

#[test]
fn invalid_files_list_each_message_as_a_text() {
    let v = edit(|v| {
        v["nodes"][1]["port"] = json!("0");
        v["projects"][0]["id"] = json!("not-an-id");
    });
    let e = err(&v);
    let t = e.text();
    assert_eq!(t.key, Some("errors.dataTransfer.invalidFile"));
    let list = t.params["errors"].as_array().unwrap();
    assert_eq!(list.len(), t.message.lines().count());
    let invalid_id = list
        .iter()
        .find(|l| l["key"] == "errors.dataTransfer.invalidId")
        .unwrap();
    assert_eq!(
        invalid_id["params"]["who"]["key"],
        "errors.dataTransfer.itemNamed"
    );
    assert_eq!(invalid_id["params"]["who"]["params"]["kind"], "project");
    let host = err(&edit(|v| {
        v["nodes"][1]["auth"]["password"] = json!("hunter2")
    }))
    .text();
    assert_eq!(host.key, Some("errors.dataTransfer.authHasSecret"));
    assert_eq!(host.params["field"], "password");
    assert_eq!(host.params["host"]["params"]["kind"], "host");
    assert!(!serde_json::to_string(&host).unwrap().contains("hunter2"));
}

#[test]
fn secret_values_are_refused_without_being_echoed() {
    let cases = [
        edit(|v| v["variables"][1]["value"] = json!("hunter2")),
        edit(|v| {
            v["projects"][0]["variables"] =
                json!([{"name": "db_pw", "kind": "secret", "value": "hunter2"}])
        }),
    ];
    for v in &cases {
        let e = err(v);
        assert_eq!(e.code(), "import_secret_value");
        assert!(
            e.text()
                .message
                .contains("secret variable “db_pw” has a value"),
            "{}",
            e.text().message
        );
        assert!(!e.text().message.contains("hunter2"));
    }
    let host = err(&edit(|v| {
        v["nodes"][1]["auth"]["password"] = json!("hunter2")
    }));
    assert_eq!(host.code(), "import_secret_value");
    assert!(host.text().message.starts_with("host “api-1”"));
    assert!(!host.text().message.contains("hunter2"));
    let pass = edit(|v| {
        v["nodes"][1]["auth"] = json!({"kind": "key", "keyPath": "~/k", "passphrase": 42});
    });
    assert_eq!(err(&pass).code(), "import_secret_value");
    let mixed = err(&edit(|v| {
        v["nodes"][1]["auth"]["password"] = json!("x${db_pw}")
    }));
    assert_eq!(mixed.code(), "import_secret_value");
    let null_ok = edit(|v| v["variables"][1]["value"] = Value::Null);
    assert!(parse_value(&null_ok).is_ok());
}

#[test]
fn shape_errors_never_quote_values() {
    let v = edit(|v| v["nodes"][1]["port"] = json!({"secret": "hunter2"}));
    let m = invalid_messages(&v);
    assert_eq!(m.len(), 1);
    assert!(!m[0].contains("hunter2"));
    let unknown_kind = edit(|v| v["nodes"][0]["kind"] = json!("folder"));
    assert_eq!(err(&unknown_kind).code(), "import_invalid");
}

#[test]
fn every_rule_of_the_data_file_applies() {
    let cases: Vec<(Value, &str)> = vec![
        (
            edit(|v| v["nodes"][1]["port"] = json!("70000")),
            "host “api-1”: port must be between 1 and 65535.",
        ),
        (
            edit(|v| v["nodes"][1]["hostname"] = json!("a b")),
            "host “api-1”: hostname must not contain whitespace or control characters.",
        ),
        (
            edit(|v| v["nodes"][1]["username"] = json!("${user")),
            "host “api-1”: username has a malformed",
        ),
        (
            edit(|v| v["nodes"][1]["id"] = json!("ABC")),
            "host “api-1”: the id is not valid.",
        ),
        (
            edit(|v| v["nodes"][1]["id"] = json!(id(2))),
            "host “api-1”: the id is used twice.",
        ),
        (
            edit(|v| v["nodes"][1]["parentId"] = json!(id(9))),
            "host “api-1”: its parent collection is not in the file.",
        ),
        (
            edit(|v| v["nodes"][0]["parentId"] = json!(id(2))),
            "collection “Backend” is its own parent.",
        ),
        (
            edit(|v| v["nodes"][0]["projectId"] = json!(id(9))),
            "collection “Backend”: its project is not in the file.",
        ),
        (
            edit(|v| v["nodes"][0]["name"] = json!(" ")),
            "a collection has an invalid name",
        ),
        (
            edit(|v| v["projects"][0]["id"] = json!("x")),
            "project “Payments”: the id is not valid.",
        ),
        (
            edit(|v| {
                v["projects"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"id": id(8), "name": "PAYMENTS"}))
            }),
            "project “PAYMENTS” is in the file twice.",
        ),
        (
            edit(|v| {
                v["variables"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"name": "USER", "kind": "plain", "value": ""}))
            }),
            "global variables: variable USER is defined twice.",
        ),
        (
            edit(|v| v["variables"][0]["name"] = json!("1bad")),
            "global variables: variable names start with",
        ),
        (
            edit(|v| v["keys"][0]["path"] = json!("relative/k")),
            "SSH key “Work laptop”: the path must be absolute or start with ~/.",
        ),
        (
            edit(|v| v["keys"][0]["bits"] = json!(0)),
            "SSH key “Work laptop”: the key size is not valid.",
        ),
        (
            edit(|v| v["scope"] = json!({"kind": "home"})),
            "A Home export cannot hold projects.",
        ),
        (
            edit(|v| {
                v["scope"] = json!({"kind": "project", "projectId": id(7), "includeShared": true})
            }),
            "A project export must hold exactly its project.",
        ),
    ];
    for (v, expected) in cases {
        let m = invalid_messages(&v);
        assert!(
            m.iter().any(|x| x.starts_with(expected)),
            "{expected:?} not in {m:?}"
        );
    }
    let dup = edit(|v| {
        let mut other = v["nodes"][1].clone();
        other["id"] = json!(id(5));
        other["name"] = json!("API-1");
        v["nodes"].as_array_mut().unwrap().push(other);
    });
    assert!(
        invalid_messages(&dup).contains(&"host “API-1” is twice in the same place.".to_string())
    );
}

#[test]
fn hosts_may_share_a_name_outside_their_siblings() {
    let v = edit(|v| {
        let nodes = v["nodes"].as_array_mut().unwrap();
        let mut frontend = nodes[0].clone();
        frontend["id"] = json!(id(5));
        frontend["name"] = json!("Frontend");
        let mut in_frontend = nodes[1].clone();
        in_frontend["id"] = json!(id(6));
        in_frontend["parentId"] = json!(id(5));
        in_frontend["name"] = json!("API-1");
        let mut at_root = nodes[1].clone();
        at_root["id"] = json!(id(7));
        at_root["parentId"] = json!(null);
        let mut named_like_collection = nodes[1].clone();
        named_like_collection["id"] = json!(id(8));
        named_like_collection["parentId"] = json!(null);
        named_like_collection["name"] = json!("Backend");
        nodes.extend([frontend, in_frontend, at_root, named_like_collection]);
    });
    let file = parse_value(&v).unwrap();
    assert_eq!(file.nodes.len(), 6);
}

#[test]
fn cycles_depth_and_size_are_checked() {
    let cycle = edit(|v| {
        v["nodes"] = json!([
            {"kind": "collection", "id": id(2), "name": "A", "projectId": null, "parentId": id(3)},
            {"kind": "collection", "id": id(3), "name": "B", "projectId": null, "parentId": id(2)}
        ]);
        v["projects"] = json!([]);
    });
    assert!(
        invalid_messages(&cycle)
            .iter()
            .any(|m| m.contains("inside itself"))
    );

    let deep = edit(|v| {
        let chain: Vec<Value> = (0..33)
            .map(|i| json!({"kind": "collection", "id": id(100 + i), "name": format!("c{i}"),
                "projectId": null, "parentId": if i == 0 { Value::Null } else { json!(id(99 + i)) }}))
            .collect();
        v["nodes"] = Value::Array(chain);
        v["projects"] = json!([]);
    });
    assert!(
        invalid_messages(&deep)
            .iter()
            .any(|m| m.contains("nested deeper than 32"))
    );

    let many = edit(|v| {
        let hosts: Vec<Value> = (0..5001)
            .map(|i| json!({"kind": "host", "id": id(1000 + i), "name": format!("h{i}"), "projectId": null,
                "parentId": null, "hostname": "h", "port": "22", "username": "u", "auth": {"kind": "agent"}}))
            .collect();
        v["nodes"] = Value::Array(hosts);
    });
    assert!(
        invalid_messages(&many)
            .iter()
            .any(|m| m.contains("5001 hosts, requests, commands and collections"))
    );
}

#[test]
fn at_most_five_messages() {
    let v = edit(|v| {
        let hosts: Vec<Value> = (0..20)
            .map(|i| json!({"kind": "host", "id": format!("bad{i}"), "name": format!("h{i}"), "projectId": null,
                "parentId": null, "hostname": "h", "port": "0", "username": "u", "auth": {"kind": "agent"}}))
            .collect();
        v["nodes"] = Value::Array(hosts);
    });
    let e = err(&v);
    assert_eq!(invalid_messages(&v).len(), 5);
    assert_eq!(e.text().message.lines().count(), 5);
}

#[test]
fn counts_are_capped_before_any_per_item_check() {
    let projects = edit(|v| {
        let list: Vec<Value> = (0..1001)
            .map(|i| json!({"id": id(10_000 + i), "name": format!("p{i}")}))
            .collect();
        v["projects"] = Value::Array(list);
        v["nodes"] = json!([]);
    });
    assert_eq!(
        invalid_messages(&projects),
        vec!["The file holds 1001 projects (max 1000).".to_string()]
    );
    let keys = edit(|v| {
        let list: Vec<Value> = (0..501)
            .map(|i| json!({"name": format!("k{i}"), "path": "~/k", "algorithm": "ed25519"}))
            .collect();
        v["keys"] = Value::Array(list);
    });
    assert_eq!(
        invalid_messages(&keys),
        vec!["The file holds 501 SSH keys (max 500).".to_string()]
    );
    let vars = edit(|v| {
        let list: Vec<Value> = (0..201)
            .map(|i| json!({"name": format!("v{i}"), "kind": "plain", "value": ""}))
            .collect();
        v["projects"][0]["variables"] = Value::Array(list);
    });
    assert_eq!(
        invalid_messages(&vars),
        vec!["A scope of the file holds more than 200 variables.".to_string()]
    );
}

fn with_environments(envs: Value) -> Value {
    edit(|v| v["projects"][0]["environments"] = envs)
}

#[test]
fn environments_parse_without_ids_and_older_files_have_none() {
    let old = parse_value(&base()).unwrap();
    assert!(old.projects[0].environments.is_none());
    let out = String::from_utf8(to_bytes(&old)).unwrap();
    assert!(!out.contains("environments"));

    let v = with_environments(json!([
        {"id": id(9), "name": "Prod", "kind": "production",
         "variables": [{"name": "db_host", "kind": "plain", "value": "10.9.9.9"},
                       {"name": "db_pw", "kind": "secret"}]},
        {"name": "Dev", "kind": "development"}
    ]));
    let file = parse_value(&v).unwrap();
    let envs = file.projects[0].envs();
    assert_eq!(envs.len(), 2);
    assert_eq!(envs[0].kind, EnvironmentKind::Production);
    assert_eq!(envs[0].variables[1].value, None);
    let out = String::from_utf8(to_bytes(&file)).unwrap();
    assert!(!out.contains(&id(9)), "an environment id is never written");
}

#[test]
fn environment_secret_values_are_refused() {
    let v = with_environments(json!([
        {"name": "Prod", "kind": "production",
         "variables": [{"name": "db_pw", "kind": "secret", "value": "hunter2"}]}
    ]));
    let e = err(&v);
    assert_eq!(e.code(), "import_secret_value");
    assert!(!e.text().message.contains("hunter2"));
}

#[test]
fn environment_rules_apply() {
    let twice = with_environments(json!([
        {"name": "Prod", "kind": "production"},
        {"name": "prod", "kind": "staging"}
    ]));
    assert_eq!(
        invalid_messages(&twice),
        vec!["environment “prod” is in the file twice.".to_string()]
    );
    let untrimmed = with_environments(json!([{"name": " Prod", "kind": "production"}]));
    assert_eq!(invalid_messages(&untrimmed).len(), 1);
    let kind = with_environments(json!([{"name": "Prod", "kind": "live"}]));
    assert_eq!(err(&kind).code(), "import_invalid");
    let vars = with_environments(json!([
        {"name": "Prod", "kind": "production",
         "variables": [{"name": "a", "kind": "plain"}, {"name": "A", "kind": "plain"}]}
    ]));
    assert!(invalid_messages(&vars)[0].starts_with("environment “Prod”: "));
    let many: Vec<Value> = (0..=MAX_ENVIRONMENTS)
        .map(|i| json!({"name": format!("e{i}"), "kind": "other"}))
        .collect();
    assert_eq!(
        invalid_messages(&with_environments(Value::Array(many))),
        vec![format!(
            "a project holds at most {MAX_ENVIRONMENTS} environments"
        )]
    );
}

#[test]
fn requests_in_a_version_1_file_are_refused() {
    let request = json!({"kind": "request", "id": id(9), "name": "r", "projectId": null,
        "parentId": null, "method": "GET", "url": "https://a.example/", "query": [],
        "headers": [], "body": {"kind": "none"}, "auth": {"kind": "none"},
        "settings": {"followRedirects": true, "timeoutSecs": 30}});
    let v1 = edit(|v| v["nodes"].as_array_mut().unwrap().push(request.clone()));
    match err(&v1) {
        e @ ParseError::Invalid(_) => {
            assert_eq!(e.code(), "import_invalid");
            let ParseError::Invalid(m) = e else {
                unreachable!()
            };
            assert_eq!(m[0].key, Some("errors.dataTransfer.requestsNeedVersion"));
            assert_eq!(m[0].params["needed"], 2);
        }
        other => panic!("{other:?}"),
    }
    let v2 = edit(|v| {
        v["version"] = json!(2);
        v["nodes"].as_array_mut().unwrap().push(request);
    });
    assert_eq!(parse_value(&v2).unwrap().nodes.len(), 3);
}

#[test]
fn jump_hosts_need_version_3_and_a_valid_id() {
    let with = |version: u64, jump: Value| {
        edit(|v| {
            v["version"] = json!(version);
            v["nodes"][1]["jumpHostId"] = jump;
        })
    };
    for version in [1, 2] {
        for jump in [json!(id(9)), json!(""), json!(7)] {
            let ParseError::Invalid(m) = err(&with(version, jump)) else {
                panic!("accepted in version {version}");
            };
            assert_eq!(m[0].key, Some("errors.dataTransfer.jumpHostsNeedVersion"));
            assert_eq!(m[0].params["needed"], 3);
        }
    }
    let file = parse_value(&with(3, json!(id(9)))).unwrap();
    let host = file.nodes[1].as_host().unwrap();
    assert_eq!(host.jump_host_id, Some(id(9)));
    for jump in ["", " ", "bastion"] {
        let ParseError::Invalid(m) = err(&with(3, json!(jump))) else {
            panic!("{jump:?} accepted");
        };
        assert_eq!(m[0].key, Some("errors.dataTransfer.invalidJumpHost"));
    }
    assert!(matches!(err(&with(3, json!(7))), ParseError::Invalid(_)));
    // Without one, every version reads as before.
    for version in 1..=VERSION {
        assert!(parse_value(&edit(|v| v["version"] = json!(version))).is_ok());
    }
    assert_eq!(err(&with(6, json!(id(9)))), ParseError::Version(6));
}

#[test]
fn api_keys_need_version_4_and_a_secret_reference() {
    let with = |version: u64, value: &str| {
        let request = json!({"kind": "request", "id": id(9), "name": "r", "projectId": null,
            "parentId": null, "method": "GET", "url": "https://a.example/", "query": [],
            "headers": [], "body": {"kind": "none"},
            "auth": {"kind": "apiKey", "place": "header", "name": "X-API-Key", "value": value},
            "settings": {"followRedirects": true, "timeoutSecs": 30}});
        edit(|v| {
            v["version"] = json!(version);
            v["nodes"].as_array_mut().unwrap().push(request);
        })
    };
    for version in [2, 3] {
        let ParseError::Invalid(m) = err(&with(version, "${token}")) else {
            panic!("accepted in version {version}");
        };
        assert_eq!(m[0].key, Some("errors.dataTransfer.apiKeysNeedVersion"));
        assert_eq!(m[0].params["needed"], 4);
    }
    assert!(parse_value(&with(4, "${token}")).is_ok());
    let refused = err(&with(4, "typed-key"));
    assert!(matches!(refused, ParseError::SecretValue(_)));
    assert!(!format!("{:?}", refused.text()).contains("typed-key"));
}

fn with_command(version: u64, text: &str) -> Value {
    edit(|v| {
        v["version"] = json!(version);
        v["nodes"].as_array_mut().unwrap().push(json!({
            "kind": "command", "id": id(9), "name": "Logs", "projectId": id(1),
            "parentId": id(2), "text": text, "description": "Follow\u{202e}\nthem"
        }));
    })
}

#[test]
fn commands_need_their_version_and_are_cleaned() {
    let e = err(&with_command(4, "x"));
    let ParseError::Invalid(m) = e else {
        panic!("{e:?}")
    };
    assert_eq!(m[0].key, Some("errors.dataTransfer.commandsNeedVersion"));

    let file = parse_value(&with_command(
        5,
        "tail\r\n\u{1b}[201~\u{202e}-f {{db_pw}} \n",
    ))
    .unwrap();
    let c = file.nodes.last().and_then(Node::as_command).unwrap();
    assert_eq!(
        c.text, "tail\n[201~-f {{db_pw}}",
        "a secret variable does not block the import"
    );
    assert_eq!(c.description.as_deref(), Some("Follow them"));
}

#[test]
fn commands_are_bounded_and_named_once_per_place() {
    for text in [String::new(), " \u{200b}".into(), "unique".repeat(2000)] {
        let m = invalid_messages(&with_command(5, &text));
        assert_eq!(
            m,
            ["command “Logs”: the command is empty or longer than 8192 characters."]
        );
    }
    let mut v = with_command(5, "x");
    let mut twin = v["nodes"][2].clone();
    twin["id"] = json!(id(10));
    twin["name"] = json!("LO\u{200b}GS");
    v["nodes"].as_array_mut().unwrap().push(twin);
    assert_eq!(
        invalid_messages(&v),
        ["command “LOGS” is twice in the same place."]
    );
}
