use secrecy::ExposeSecret;

use super::*;
use crate::config::model::{RequestAuth, RequestBody, RequestDefinition};
use crate::config::{ConfigStore, Node, TreeNode, Variable, VariableKind};
use crate::secrets::{MemoryBackend, VarKey};

fn request(imported: &Imported) -> &RequestDefinition {
    match &imported.tree[0] {
        TreeNode::Request { definition, .. } => definition,
        other => panic!("not a request: {other:?}"),
    }
}

fn all_definitions<'a>(nodes: &'a [TreeNode], out: &mut Vec<&'a RequestDefinition>) {
    for n in nodes {
        match n {
            TreeNode::Request { definition, .. } => out.push(definition),
            TreeNode::Folder { children, .. } => all_definitions(children, out),
        }
    }
}

/// Every definition of the tree, as it would be saved.
fn saved_text(imported: &Imported) -> String {
    let mut defs = Vec::new();
    all_definitions(&imported.tree, &mut defs);
    serde_json::to_string(&defs).unwrap()
}

fn secret_value<'a>(imported: &'a Imported, name: &str) -> &'a str {
    imported
        .variables
        .iter()
        .find(|v| v.name == name)
        .and_then(|v| v.secret.as_ref())
        .map(|s| s.expose_secret())
        .unwrap_or_else(|| panic!("no credential {name}"))
}

#[test]
fn curl_bash_post_with_json_and_bearer() {
    let cmd = r#"curl -X POST 'https://api.example.com/v1/users?page=2&q=a%20b' \
        -H 'Content-Type: application/json' \
        -H "Authorization: Bearer abc.def.ghi" \
        --data-raw '{"name":"Ada","price":"$5"}' --compressed -L"#;
    let imp = parse_curl(cmd, &[]).unwrap();
    let d = request(&imp);
    assert_eq!(d.method.as_str(), "POST");
    assert_eq!(d.url, "https://api.example.com/v1/users");
    assert_eq!(d.query[0].name, "page");
    assert_eq!(d.query[1].value, "a b");
    assert_eq!(
        d.body,
        RequestBody::Json {
            text: r#"{"name":"Ada","price":"$$5"}"#.into()
        }
    );
    assert!(d.headers.is_empty(), "content type and auth are not rows");
    assert_eq!(
        d.auth,
        RequestAuth::Bearer {
            token: Some("${bearer_token}".into())
        }
    );
    assert_eq!(secret_value(&imp, "bearer_token"), "abc.def.ghi");
    assert!(!saved_text(&imp).contains("abc.def.ghi"));
    assert!(imp.notices.is_empty());
}

#[test]
fn curl_insecure_is_reported_not_applied() {
    let imp = parse_curl("curl -k https://localhost:8443/x", &[]).unwrap();
    assert_eq!(imp.notices[0].kind, NoticeKind::InsecureTls);
    assert_eq!(request(&imp).method.as_str(), "GET");
}

#[test]
fn curl_basic_auth_from_flag_url_and_header() {
    let a = parse_curl("curl -u ada:s3cret https://x.test/a", &[]).unwrap();
    let b = parse_curl("curl https://ada:s3cret@x.test/a", &[]).unwrap();
    let c = parse_curl(
        "curl https://x.test/a -H 'Authorization: Basic YWRhOnMzY3JldA=='",
        &[],
    )
    .unwrap();
    for imp in [a, b, c] {
        let d = request(&imp);
        assert_eq!(d.url, "https://x.test/a");
        assert_eq!(
            d.auth,
            RequestAuth::Basic {
                username: "ada".into(),
                password: Some("${basic_password}".into())
            }
        );
        assert_eq!(secret_value(&imp, "basic_password"), "s3cret");
        assert!(!saved_text(&imp).contains("s3cret"));
    }
}

#[test]
fn curl_sensitive_header_query_and_form_fields_become_secret_variables() {
    let imp = parse_curl(
        "curl 'https://x.test/p?api_key=K123&page=1' -H 'X-Api-Key: H456' -d 'password=P789&user=ada'",
        &[],
    )
    .unwrap();
    let d = request(&imp);
    assert_eq!(d.query[0].value, "${api_key}");
    assert_eq!(d.query[1].value, "1");
    assert_eq!(d.headers[0].value, "${x_api_key}");
    match &d.body {
        RequestBody::Form { fields } => {
            assert_eq!(fields[0].value, "${password}");
            assert_eq!(fields[1].value, "ada");
        }
        other => panic!("{other:?}"),
    }
    let text = saved_text(&imp);
    for secret in ["K123", "H456", "P789"] {
        assert!(!text.contains(secret));
    }
    assert!(imp.variables.iter().all(|v| v.kind == VariableKind::Secret));
    assert_eq!(imp.variables.len(), 3);
}

#[test]
fn curl_names_avoid_existing_variables() {
    let existing = vec![Variable {
        name: "bearer_token".into(),
        kind: VariableKind::Plain,
        value: Some("x".into()),
    }];
    let imp = parse_curl(
        "curl -H 'Authorization: Bearer t0k' https://x.test",
        &existing,
    )
    .unwrap();
    assert_eq!(
        request(&imp).auth,
        RequestAuth::Bearer {
            token: Some("${bearer_token_2}".into())
        }
    );
}

#[test]
fn curl_windows_cmd_quoting() {
    let cmd = "curl ^\"https://api.example.com/items^\" ^\r\n  -X POST ^\r\n  -H ^\"Content-Type: application/json^\" ^\r\n  --data-raw ^\"^{^\\^\"a^\\^\":1^}^\"";
    let imp = parse_curl(cmd, &[]).unwrap();
    let d = request(&imp);
    assert_eq!(d.url, "https://api.example.com/items");
    assert_eq!(
        d.body,
        RequestBody::Json {
            text: "{\"a\":1}".into()
        }
    );
}

#[test]
fn curl_powershell_quoting() {
    let cmd = "curl.exe -X PUT \"https://x.test/a\" `\n  -H \"Accept: text/plain\" `\n  -d 'it''s'";
    let imp = parse_curl(cmd, &[]).unwrap();
    let d = request(&imp);
    assert_eq!(d.method.as_str(), "PUT");
    assert_eq!(d.headers[0].name, "Accept");
    match &d.body {
        RequestBody::Raw { text, .. } => assert_eq!(text, "it's"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn curl_ansi_c_string_and_attached_flags() {
    let imp = parse_curl(
        "curl -XPOST -H$'X-A: b\\x21' https://x.test/ -d $'l1\\nl2'",
        &[],
    )
    .unwrap();
    let d = request(&imp);
    assert_eq!(d.method.as_str(), "POST");
    assert_eq!(d.headers[0].value, "b!");
}

#[test]
fn curl_multipart_and_files() {
    let imp = parse_curl(
        "curl https://x.test/up -F 'title=Hi' -F 'file=@/tmp/a.png' -F 'token=abc;type=text/plain'",
        &[],
    )
    .unwrap();
    match &request(&imp).body {
        RequestBody::Multipart { parts } => {
            assert_eq!(parts.len(), 2);
            assert_eq!(parts[0].value, "Hi");
            assert_eq!(parts[1].value, "${token}");
        }
        other => panic!("{other:?}"),
    }
    assert!(imp.notices.iter().any(|n| n.kind == NoticeKind::FilePart));
    assert_eq!(secret_value(&imp, "token"), "abc");
}

#[test]
fn curl_get_flag_moves_data_to_the_query() {
    let imp = parse_curl("curl -G https://x.test/s -d 'q=rust&n=2'", &[]).unwrap();
    let d = request(&imp);
    assert_eq!(d.method.as_str(), "GET");
    assert_eq!(d.query.len(), 2);
    assert_eq!(d.body, RequestBody::None);
}

#[test]
fn curl_rejects_what_is_not_a_command() {
    assert_eq!(parse_curl("", &[]).unwrap_err(), ImportError::Empty);
    assert_eq!(
        parse_curl("wget https://x", &[]).unwrap_err(),
        ImportError::NotCurl
    );
    assert_eq!(
        parse_curl("curl -X POST", &[]).unwrap_err(),
        ImportError::NoUrl
    );
    assert_eq!(
        parse_curl("curl 'https://x", &[]).unwrap_err(),
        ImportError::UnbalancedQuote
    );
    assert_eq!(
        parse_curl("curl -X TRACE https://x", &[]).unwrap_err(),
        ImportError::UnsupportedMethod("TRACE".into())
    );
}

#[test]
fn curl_hostile_input_is_capped() {
    let big = format!("curl https://x.test/ -d '{}'", "a".repeat(MAX_CURL_BYTES));
    assert_eq!(parse_curl(&big, &[]).unwrap_err(), ImportError::TooLarge);
    let many = format!("curl https://x.test/ {}", "-H 'A: b' ".repeat(150));
    assert_eq!(
        parse_curl(&many, &[]).unwrap_err(),
        ImportError::InvalidRequest
    );
    let tokens = format!("curl https://x.test/ {}", "-s ".repeat(6000));
    assert_eq!(parse_curl(&tokens, &[]).unwrap_err(), ImportError::TooLarge);
}

#[test]
fn curl_dollar_signs_stay_literal() {
    let imp = parse_curl("curl 'https://x.test/${HOME}' -H 'X-Note: $a ${b'", &[]).unwrap();
    let d = request(&imp);
    assert_eq!(d.url, "https://x.test/$${HOME}");
    assert_eq!(d.headers[0].value, "$$a $${b");
    assert!(crate::config::validate::request_definition(d).is_ok());
}

const COLLECTION: &str = r#"{
  "info": {"name": "Shop API", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
  "auth": {"type": "bearer", "bearer": [{"key": "token", "value": "tok-literal-123", "type": "string"}]},
  "variable": [
    {"key": "baseUrl", "value": "https://shop.example.com"},
    {"key": "apiKey", "value": "key-literal-456"},
    {"key": "region", "value": "eu"},
    {"key": "bearerSecret", "value": "typed", "type": "secret"}
  ],
  "event": [{"listen": "prerequest", "script": {"exec": ["console.log(1)"]}}],
  "item": [
    {"name": "Users", "auth": {"type": "basic", "basic": [{"key": "username", "value": "ada"}, {"key": "password", "value": "{{bearerSecret}}"}]},
     "item": [
       {"name": "List", "event": [{"listen": "test", "script": {"exec": ["pm.test()"]}}],
        "request": {"method": "GET",
          "header": [{"key": "X-Api-Key", "value": "{{apiKey}}"}, {"key": "X-Off", "value": "1", "disabled": true}],
          "url": {"raw": "{{baseUrl}}/users/:id?page=1&region={{region}}&token=qq-literal-789",
                  "query": [{"key": "page", "value": "1"}, {"key": "region", "value": "{{region}}"}, {"key": "token", "value": "qq-literal-789"}],
                  "variable": [{"key": "id", "value": "42"}]}}},
       {"name": "Create", "request": {"method": "POST",
          "header": [{"key": "Content-Type", "value": "application/json"}],
          "body": {"mode": "raw", "raw": "{\"id\": \"{{region}}\", \"cost\": \"$9\"}", "options": {"raw": {"language": "json"}}},
          "url": "{{baseUrl}}/users"}}
     ]},
    {"name": "Upload", "request": {"method": "POST",
       "auth": {"type": "noauth"},
       "body": {"mode": "formdata", "formdata": [{"key": "title", "value": "x", "type": "text"}, {"key": "f", "type": "file", "src": "a.png"}]},
       "url": {"raw": "{{baseUrl}}/up"}}},
    {"name": "Oauth", "request": {"method": "GET", "auth": {"type": "oauth2"}, "url": "{{baseUrl}}/o"}},
    {"name": "Dyn", "request": {"method": "GET", "url": "{{baseUrl}}/{{$guid}}/{{missing}}"}},
    {"name": "Odd", "request": {"method": "TRACE", "url": "{{baseUrl}}"}}
  ]
}"#;

fn find<'a>(nodes: &'a [TreeNode], path: &[&str]) -> &'a TreeNode {
    let (first, rest) = path.split_first().unwrap();
    let node = nodes
        .iter()
        .find(|n| match n {
            TreeNode::Folder { name, .. } | TreeNode::Request { name, .. } => name == first,
        })
        .unwrap_or_else(|| panic!("no {first}"));
    if rest.is_empty() {
        return node;
    }
    match node {
        TreeNode::Folder { children, .. } => find(children, rest),
        TreeNode::Request { .. } => panic!("{first} is a request"),
    }
}

fn definition<'a>(imp: &'a Imported, path: &[&str]) -> &'a RequestDefinition {
    match find(&imp.tree, path) {
        TreeNode::Request { definition, .. } => definition,
        other => panic!("{other:?}"),
    }
}

#[test]
fn postman_collection_becomes_a_tree() {
    let imp = parse_postman(COLLECTION.as_bytes(), &[]).unwrap();
    assert_eq!(imp.requests, 5);
    assert_eq!(imp.folders, 2);
    let list = definition(&imp, &["Shop API", "Users", "List"]);
    assert_eq!(list.url, "${baseUrl}/users/42");
    assert_eq!(list.query.len(), 3);
    assert_eq!(list.query[1].value, "${region}");
    assert_eq!(list.query[2].value, "${token}");
    assert_eq!(list.headers[0].value, "${apiKey}");
    assert!(!list.headers[1].enabled);
    assert_eq!(
        list.auth,
        RequestAuth::Basic {
            username: "ada".into(),
            password: Some("${bearerSecret}".into())
        }
    );
    let create = definition(&imp, &["Shop API", "Users", "Create"]);
    assert_eq!(create.url, "${baseUrl}/users");
    assert!(create.headers.is_empty());
    assert_eq!(
        create.body,
        RequestBody::Json {
            text: r#"{"id": "${region}", "cost": "$$9"}"#.into()
        }
    );
    let up = definition(&imp, &["Shop API", "Upload"]);
    assert_eq!(up.auth, RequestAuth::None, "noauth stops the inheritance");
    match &up.body {
        RequestBody::Multipart { parts } => assert_eq!(parts.len(), 1),
        other => panic!("{other:?}"),
    }
    let dynamic = definition(&imp, &["Shop API", "Dyn"]);
    assert_eq!(dynamic.url, "${baseUrl}/{{$$guid}}/${missing}");
    assert_eq!(imp.undefined, vec!["missing".to_owned()]);
}

#[test]
fn postman_credentials_never_reach_requests() {
    let imp = parse_postman(COLLECTION.as_bytes(), &[]).unwrap();
    let text = saved_text(&imp);
    for secret in [
        "tok-literal-123",
        "key-literal-456",
        "qq-literal-789",
        "typed",
    ] {
        assert!(!text.contains(secret), "{secret} leaked into a request");
    }
    let kind = |n: &str| imp.variables.iter().find(|v| v.name == n).map(|v| v.kind);
    assert_eq!(kind("baseUrl"), Some(VariableKind::Plain));
    assert_eq!(kind("region"), Some(VariableKind::Plain));
    assert_eq!(kind("apiKey"), Some(VariableKind::Secret));
    assert_eq!(kind("bearerSecret"), Some(VariableKind::Secret));
    assert_eq!(secret_value(&imp, "apiKey"), "key-literal-456");
    assert_eq!(secret_value(&imp, "token"), "qq-literal-789");
    assert!(
        imp.variables
            .iter()
            .filter(|v| v.kind == VariableKind::Secret)
            .all(|v| v.value.is_none())
    );
    let debug = format!("{imp:?}");
    for secret in ["tok-literal-123", "key-literal-456", "qq-literal-789"] {
        assert!(!debug.contains(secret), "{secret} shows in Debug output");
    }
}

#[test]
fn postman_collection_auth_is_inherited() {
    let imp = parse_postman(COLLECTION.as_bytes(), &[]).unwrap();
    let dynamic = definition(&imp, &["Shop API", "Dyn"]);
    match &dynamic.auth {
        RequestAuth::Bearer { token: Some(t) } => {
            assert!(t.starts_with("${") && t.ends_with('}'));
            let name = &t[2..t.len() - 1];
            assert_eq!(secret_value(&imp, name), "tok-literal-123");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn postman_reports_what_it_leaves_out() {
    let imp = parse_postman(COLLECTION.as_bytes(), &[]).unwrap();
    let has = |kind: NoticeKind, detail: &str| {
        imp.notices
            .iter()
            .any(|n| n.kind == kind && n.detail == detail)
    };
    assert!(has(NoticeKind::PreRequestScript, ""));
    assert!(has(NoticeKind::TestScript, ""));
    assert!(has(NoticeKind::FilePart, "f"));
    assert!(has(NoticeKind::UnsupportedAuth, "oauth2"));
    assert!(has(NoticeKind::DynamicVariable, "$guid"));
    assert!(has(NoticeKind::UnsupportedMethod, "TRACE"));
}

#[test]
fn postman_variables_already_in_the_scope_are_left_alone() {
    let existing = vec![
        Variable {
            name: "baseUrl".into(),
            kind: VariableKind::Plain,
            value: Some("http://localhost".into()),
        },
        Variable {
            name: "apiKey".into(),
            kind: VariableKind::Plain,
            value: Some("old".into()),
        },
    ];
    let imp = parse_postman(COLLECTION.as_bytes(), &existing).unwrap();
    let state = |n: &str| imp.variables.iter().find(|v| v.name == n).unwrap().state;
    assert_eq!(state("baseUrl"), VarState::Exists);
    assert_eq!(state("apiKey"), VarState::Conflict);
    assert_eq!(state("region"), VarState::New);
    assert!(imp.undefined.contains(&"missing".to_owned()));
    assert!(!imp.undefined.contains(&"baseUrl".to_owned()));
}

#[test]
fn postman_environment_file_gives_variables_only() {
    let env = r#"{"name":"Dev","_postman_variable_scope":"environment","values":[
        {"key":"host","value":"dev.example.com","enabled":true},
        {"key":"pw","value":"hunter2","type":"secret","enabled":true},
        {"key":"off","value":"1","enabled":false}]}"#;
    let imp = parse_postman(env.as_bytes(), &[]).unwrap();
    assert!(imp.tree.is_empty());
    assert_eq!(imp.variables.len(), 2);
    assert_eq!(secret_value(&imp, "pw"), "hunter2");
}

#[test]
fn postman_rejects_other_input() {
    assert_eq!(
        parse_postman(b"nope", &[]).unwrap_err(),
        ImportError::NotJson
    );
    assert_eq!(
        parse_postman(b"[1]", &[]).unwrap_err(),
        ImportError::NotPostman
    );
    assert_eq!(
        parse_postman(b"{}", &[]).unwrap_err(),
        ImportError::NotPostman
    );
    let v1 = r#"{"info":{"name":"x","schema":"https://schema.getpostman.com/json/collection/v1.0.0/collection.json"},"item":[]}"#;
    assert_eq!(
        parse_postman(v1.as_bytes(), &[]).unwrap_err(),
        ImportError::UnsupportedVersion
    );
}

#[test]
fn postman_hostile_files_are_capped() {
    let huge = vec![b' '; MAX_POSTMAN_BYTES + 1];
    assert_eq!(
        parse_postman(&huge, &[]).unwrap_err(),
        ImportError::TooLarge
    );

    // JSON nested far past the parser's own limit.
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    assert_eq!(
        parse_postman(deep.as_bytes(), &[]).unwrap_err(),
        ImportError::NotJson
    );
    let deep_obj = format!(
        "{{\"item\":{}{}}}",
        "{\"a\":".repeat(5000),
        "1}".repeat(5000)
    );
    assert!(parse_postman(deep_obj.as_bytes(), &[]).is_err());

    // Folders nested past the folder cap are skipped and reported, not followed.
    let mut folder =
        r#"{"name":"leaf","request":{"method":"GET","url":"https://x.test"}}"#.to_owned();
    for i in 0..40 {
        folder = format!(r#"{{"name":"f{i}","item":[{folder}]}}"#);
    }
    let file = format!(r#"{{"info":{{"name":"deep"}},"item":[{folder}]}}"#);
    let imp = parse_postman(file.as_bytes(), &[]).unwrap();
    assert!(imp.notices.iter().any(|n| n.kind == NoticeKind::TooDeep));
    assert_eq!(imp.requests, 0);

    // More items than a data file may hold.
    let items = (0..crate::config::validate::MAX_NODES + 1)
        .map(|i| {
            format!(r#"{{"name":"r{i}","request":{{"method":"GET","url":"https://x.test"}}}}"#)
        })
        .collect::<Vec<_>>()
        .join(",");
    let file = format!(r#"{{"info":{{"name":"many"}},"item":[{items}]}}"#);
    assert_eq!(
        parse_postman(file.as_bytes(), &[]).unwrap_err(),
        ImportError::TooManyItems
    );
}

#[test]
fn postman_notices_are_capped() {
    let items = (0..400)
        .map(|i| {
            format!(r#"{{"name":"r{i}","request":{{"method":"TRACE","url":"https://x.test"}}}}"#)
        })
        .collect::<Vec<_>>()
        .join(",");
    let file = format!(r#"{{"info":{{"name":"n"}},"item":[{items}]}}"#);
    let imp = parse_postman(file.as_bytes(), &[]).unwrap();
    assert_eq!(imp.notices.len(), MAX_NOTICES);
    assert_eq!(imp.notices_more, 200);
}

#[test]
fn postman_invalid_requests_are_dropped_with_a_notice() {
    let long_url = "a".repeat(9000);
    let file = format!(
        r#"{{"info":{{"name":"c"}},"item":[
            {{"name":"ok","request":{{"method":"GET","url":"https://x.test"}}}},
            {{"name":"long","request":{{"method":"GET","url":"https://x.test/{long_url}"}}}}]}}"#
    );
    let imp = parse_postman(file.as_bytes(), &[]).unwrap();
    assert_eq!(imp.requests, 1);
    assert!(
        imp.notices
            .iter()
            .any(|n| n.kind == NoticeKind::InvalidRequest)
    );
}

struct World {
    dir: tempfile::TempDir,
    store: ConfigStore,
    secrets: crate::secrets::SecretStore,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let (secrets, _) = MemoryBackend::store();
    World {
        dir,
        store,
        secrets,
    }
}

const NO_VARIABLES: ApplyOptions = ApplyOptions {
    variables: false,
    credentials: false,
};

#[test]
fn apply_writes_the_tree_and_stores_credentials_only_when_confirmed() {
    let w = world();
    let project = w.store.create_project("Shop").unwrap();
    let imp = parse_postman(COLLECTION.as_bytes(), &[]).unwrap();

    let done = apply(
        &w.store,
        &w.secrets,
        Some(&project.id),
        None,
        &imp,
        ApplyOptions {
            variables: true,
            credentials: false,
        },
    )
    .unwrap();
    assert_eq!(done.requests, 5);
    assert_eq!(done.collections, 2);
    assert_eq!(done.credentials, 0);
    assert!(done.first_request.is_some());

    let cfg = w.store.snapshot().unwrap();
    let project_vars = &cfg.project(&project.id).unwrap().variables;
    let region = project_vars.iter().find(|v| v.name == "region").unwrap();
    assert_eq!(region.value.as_deref(), Some("eu"));
    let api = project_vars.iter().find(|v| v.name == "apiKey").unwrap();
    assert_eq!(api.kind, VariableKind::Secret);
    assert_eq!(api.value, None);
    let key = VarKey::project(&project.id, "apiKey").unwrap();
    assert!(w.secrets.get_var(&key).unwrap().is_none(), "left empty");
    let file = std::fs::read_to_string(w.dir.path().join("data.json")).unwrap();
    for secret in ["tok-literal-123", "key-literal-456", "qq-literal-789"] {
        assert!(!file.contains(secret));
    }

    // Confirmed: the values go to the keychain, still not to the data file.
    let again = parse_postman(COLLECTION.as_bytes(), &[]).unwrap();
    let done = apply(
        &w.store,
        &w.secrets,
        None,
        None,
        &again,
        ApplyOptions {
            variables: true,
            credentials: true,
        },
    )
    .unwrap();
    assert!(done.credentials >= 3);
    let key = VarKey::global("apiKey").unwrap();
    assert_eq!(
        w.secrets.get_var(&key).unwrap().unwrap().expose_secret(),
        "key-literal-456"
    );
    let file = std::fs::read_to_string(w.dir.path().join("data.json")).unwrap();
    assert!(!file.contains("key-literal-456"));
}

#[test]
fn apply_renames_a_collection_that_already_exists_and_checks_the_depth() {
    let w = world();
    let imp = parse_postman(COLLECTION.as_bytes(), &[]).unwrap();
    apply(&w.store, &w.secrets, None, None, &imp, NO_VARIABLES).unwrap();
    apply(&w.store, &w.secrets, None, None, &imp, NO_VARIABLES).unwrap();
    let cfg = w.store.snapshot().unwrap();
    let names: Vec<&str> = cfg
        .nodes
        .iter()
        .filter(|n| n.is_collection() && n.parent_id().is_none())
        .map(Node::name)
        .collect();
    assert_eq!(names, vec!["Shop API", "Shop API 2"]);

    // A tree too tall for its location changes nothing.
    let mut tall = TreeNode::Request {
        name: "r".into(),
        definition: Default::default(),
    };
    for i in 0..crate::config::validate::MAX_DEPTH + 1 {
        tall = TreeNode::Folder {
            name: format!("f{i}"),
            children: vec![tall],
        };
    }
    let before = w.store.snapshot().unwrap().nodes.len();
    assert!(w.store.add_tree(None, None, &[tall]).is_err());
    assert_eq!(w.store.snapshot().unwrap().nodes.len(), before);
}

#[test]
fn apply_gives_a_suffix_to_a_name_used_twice() {
    let w = world();
    let file = r#"{"info":{"name":"c"},"item":[
        {"name":"a","request":{"method":"GET","url":"https://x.test/1"}},
        {"name":"a","request":{"method":"GET","url":"https://x.test/2"}}]}"#;
    let imp = parse_postman(file.as_bytes(), &[]).unwrap();
    apply(&w.store, &w.secrets, None, None, &imp, NO_VARIABLES).unwrap();
    let cfg = w.store.snapshot().unwrap();
    let mut names: Vec<&str> = cfg
        .nodes
        .iter()
        .filter_map(Node::as_request)
        .map(|r| r.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, vec!["a", "a 2"]);
}

#[test]
fn a_curl_import_applies_as_one_request() {
    let w = world();
    let imp = parse_curl(
        "curl -H 'Authorization: Bearer live-token-1' https://api.example.com/me",
        &[],
    )
    .unwrap();
    let done = apply(
        &w.store,
        &w.secrets,
        None,
        None,
        &imp,
        ApplyOptions {
            variables: true,
            credentials: true,
        },
    )
    .unwrap();
    assert_eq!(
        (done.requests, done.collections, done.credentials),
        (1, 0, 1)
    );
    let key = VarKey::global("bearer_token").unwrap();
    assert_eq!(
        w.secrets.get_var(&key).unwrap().unwrap().expose_secret(),
        "live-token-1"
    );
    let file = std::fs::read_to_string(w.dir.path().join("data.json")).unwrap();
    assert!(!file.contains("live-token-1"));
}

#[test]
fn more_credential_names_are_recognised() {
    for name in [
        "Ocp-Apim-Subscription-Key",
        "x-functions-key",
        "app_key",
        "auth_key",
        "license_key",
        "pwd",
        "pass",
        "passphrase",
        "X-Jwt",
        "session",
        "X-Auth",
        "client_secret",
        "refresh_token",
        "credentials",
    ] {
        assert!(names::is_sensitive_name(name), "{name}");
    }
    for name in [
        "Accept",
        "Content-Type",
        "page",
        "q",
        "user",
        "passage",
        "X-Request-Id",
    ] {
        assert!(!names::is_sensitive_name(name), "{name}");
    }
    let imp = parse_curl(
        "curl 'https://x.test/?license_key=L1' -H 'Ocp-Apim-Subscription-Key: S2' -H 'x-functions-key: F3'",
        &[],
    )
    .unwrap();
    let text = saved_text(&imp);
    for secret in ["L1", "S2", "F3"] {
        assert!(!text.contains(&format!("\"{secret}\"")), "{secret}");
    }
    assert_eq!(imp.variables.len(), 3);
}

#[test]
fn five_thousand_siblings_with_one_name_are_placed_fast() {
    let w = world();
    let nodes: Vec<TreeNode> = (0..4000)
        .map(|_| TreeNode::Request {
            name: "same".into(),
            definition: Default::default(),
        })
        .collect();
    let start = std::time::Instant::now();
    let created = w.store.add_tree(None, None, &nodes).unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(created.len(), 4000);
    let mut names: Vec<&str> = created.iter().map(Node::name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 4000);
}

#[test]
fn a_long_run_of_braces_is_read_in_linear_time() {
    let text = "{{".repeat(MAX_POSTMAN_BYTES / 2 - 200);
    let file = format!(
        r#"{{"info":{{"name":"b"}},"item":[{{"name":"r","request":{{"method":"GET","url":"https://x.test/","body":{{"mode":"raw","raw":"{text}"}}}}}}]}}"#
    );
    let start = std::time::Instant::now();
    let _ = parse_postman(file.as_bytes(), &[]);
    assert!(start.elapsed() < std::time::Duration::from_secs(30));
}

#[test]
fn a_long_cluster_of_flags_is_read_in_linear_time() {
    let cmd = format!("curl https://x.test/ -{}", "s".repeat(200_000));
    let start = std::time::Instant::now();
    parse_curl(&cmd, &[]).unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
}
