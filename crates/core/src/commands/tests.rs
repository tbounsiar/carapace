use super::template::Segment::{Escaped, Literal, Reference};
use super::*;
use crate::config::model::{AuthMethod, Environment, EnvironmentKind, Host, Node, Project};
use crate::config::validate::{MAX_COMMAND_CHARS, MAX_COMMAND_DESCRIPTION_CHARS};
use crate::config::{ConfigError, VariableScope};

fn plain(name: &str, value: &str) -> Variable {
    Variable {
        name: name.into(),
        kind: VariableKind::Plain,
        value: Some(value.into()),
    }
}

fn secret(name: &str) -> Variable {
    Variable {
        name: name.into(),
        kind: VariableKind::Secret,
        value: None,
    }
}

fn environment(id: &str, variables: Vec<Variable>) -> Environment {
    Environment {
        id: id.into(),
        name: id.into(),
        kind: EnvironmentKind::Other,
        variables,
    }
}

fn host(id: &str, project_id: Option<&str>) -> Node {
    Node::Host(Host {
        id: id.into(),
        name: id.into(),
        project_id: project_id.map(str::to_owned),
        parent_id: None,
        hostname: "h".into(),
        port: "22".into(),
        username: "u".into(),
        auth: AuthMethod::Agent,
        jump_host_id: None,
        tunnels: Vec::new(),
    })
}

/// Global `place`, `service` and `home_only`; the project `shop` has `service`, its
/// environment `prod` too, and `mixed` is secret in `staging` only.
fn config() -> ConfigFile {
    let mut shop = Project::new("shop".into(), "Shop".into(), vec![plain("service", "web")]);
    shop.environments = vec![
        environment(
            "prod",
            vec![plain("service", "web-prod"), plain("mixed", "m")],
        ),
        environment("staging", vec![secret("mixed")]),
    ];
    ConfigFile {
        variables: vec![
            plain("service", "global"),
            plain("place", "here"),
            plain("empty", ""),
            secret("token"),
        ],
        projects: vec![shop],
        nodes: vec![host("web-1", Some("shop")), host("nas", None)],
        ..ConfigFile::default()
    }
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|n| (*n).to_owned()).collect()
}

fn text_of(config: &ConfigFile, host: &str, environment: Option<&str>, text: &str) -> String {
    resolve(config, host, environment, text).unwrap().text
}

#[test]
fn only_a_valid_name_between_double_braces_is_a_reference() {
    let longest = "a".repeat(64);
    let (fits, too_long) = (format!("{{{{{longest}}}}}"), format!("{{{{{longest}a}}}}"));
    for (text, expected) in [
        ("df -h", vec![Literal("df -h")]),
        ("{{x}}", vec![Reference("x")]),
        (
            "a {{x}}{{y.z}} b",
            vec![
                Literal("a "),
                Reference("x"),
                Reference("y.z"),
                Literal(" b"),
            ],
        ),
        ("{{{x}}}", vec![Literal("{"), Reference("x"), Literal("}")]),
        ("{{a{{b}}", vec![Literal("{{a"), Reference("b")]),
        ("${{x}}", vec![Literal("$"), Reference("x")]),
        (r"\{{end}}", vec![Escaped("end", "{{end}}")]),
        (
            r"{{x}}\{{else}}",
            vec![Reference("x"), Escaped("else", "{{else}}")],
        ),
        (r"\\{{x}}", vec![Literal(r"\"), Reference("x")]),
        (r"\\\{{x}}", vec![Literal(r"\"), Escaped("x", "{{x}}")]),
        (
            r"a\\b\\\\{{x}}\\c",
            vec![Literal(r"a\\b\\"), Reference("x"), Literal(r"\\c")],
        ),
        (&fits, vec![Reference(&longest)]),
        (&too_long, vec![Literal(&too_long)]),
    ] {
        assert_eq!(segments(text), expected, "{text}");
    }
    for literal in [
        "{{.Names}}",
        "{{json .}}",
        "{{ x }}",
        "{{9}}",
        "{{é}}",
        "{{x}",
        "{{x",
        "{{",
        "{{}}",
        "${HOME}",
        "${1:-x}",
        "$$",
        r"\{{ x }}",
        r"\\{{ x }}",
        r"a\b",
    ] {
        assert_eq!(segments(literal), vec![Literal(literal)], "{literal}");
    }
    assert!(segments("").is_empty());
    assert_eq!(references("{{b}} {{a}} {{b}}"), vec!["b", "a"]);
}

#[test]
fn a_long_run_of_braces_is_read_in_linear_time() {
    let braces = "{".repeat(4 * 1024 * 1024);
    assert_eq!(segments(&braces).len(), 1);
    assert!(references(&"{{a".repeat(1024 * 1024)).is_empty());
}

#[test]
fn cleaning_leaves_what_is_shown() {
    for (text, expected) in [
        ("a\r\nb\rc\nd", "a\nb\nc\nd"),
        ("a\u{2028}b\u{2029}c", "a\nb\nc"),
        ("a\tb", "a\tb"),
        ("  a\n\n b", "  a\n\n b"),
        ("a \t\n \n\n", "a"),
        (" \n\t", ""),
        ("x\u{1b}[201~y\0\u{7}\u{7f}\u{85}\u{9b}z", "x[201~yz"),
        ("été ✓ \u{a0}x", "été ✓ \u{a0}x"),
        ("👩\u{200d}💻 ❤\u{fe0f}", "👩\u{200d}💻 ❤\u{fe0f}"),
    ] {
        let cleaned = clean(text);
        assert_eq!(cleaned, expected, "{text:?}");
        assert_eq!(clean(&cleaned), cleaned);
    }
    let hidden = [
        '\u{61c}',
        '\u{200e}',
        '\u{200f}',
        '\u{202a}',
        '\u{202b}',
        '\u{202c}',
        '\u{202d}',
        '\u{202e}',
        '\u{2066}',
        '\u{2067}',
        '\u{2068}',
        '\u{2069}',
        '\u{200b}',
        '\u{2060}',
        '\u{feff}',
        '\u{ad}',
        '\u{e0041}',
    ];
    for c in (0..0x20)
        .chain(0x7f..0xa0)
        .filter_map(char::from_u32)
        .chain(hidden)
    {
        if !matches!(c, '\t' | '\n' | '\r') {
            assert_eq!(clean(&format!("a{c}b")), "ab", "U+{:04X}", c as u32);
        }
    }
    assert_eq!(template::clean_line(" a\r\nb\tc\u{202e} "), "a b c");
}

#[test]
fn a_secret_in_one_environment_is_enough() {
    let config = config();
    let found = check(
        &config,
        Some("shop"),
        "{{mixed}} {{service}} {{token}} {{mixed}}",
    );
    assert_eq!(found.secret, names(&["mixed", "token"]));
    assert!(found.undefined.is_empty() && found.dollar.is_empty());

    let home = check(&config, None, "{{mixed}} {{token}}");
    assert_eq!(home.secret, names(&["token"]));
    assert_eq!(home.undefined, names(&["mixed"]), "not seen from Home");
}

#[test]
fn a_plain_definition_does_not_hide_a_secret_one() {
    let mut config = config();
    config.projects[0].variables.push(plain("token", "x"));
    let found = check(&config, Some("shop"), "{{token}}");
    assert_eq!(found.secret, names(&["token"]));
}

#[test]
fn the_shell_syntax_is_noted_for_known_variables_only() {
    let config = config();
    let found = check(
        &config,
        Some("shop"),
        r"${service} ${HOME} ${service} ${token:-x} ${{service}} \{{gone}} {{nope}} ${mixed}",
    );
    assert_eq!(found.dollar, names(&["service", "mixed"]));
    assert_eq!(found.undefined, names(&["nope"]));
    assert!(found.secret.is_empty());
}

#[test]
fn an_escaped_variable_is_noted_when_it_exists() {
    let config = config();
    let text = r"C:\{{service}}\{{service}} \{{end}} \\{{place}} \{{mixed}} \{{token}}";
    let found = check(&config, Some("shop"), text);
    assert_eq!(found.escaped, names(&["service", "mixed", "token"]));
    assert!(found.secret.is_empty() && found.undefined.is_empty());
    assert_eq!(
        check(&config, None, text).escaped,
        names(&["service", "token"])
    );
    assert_eq!(
        text_of(
            &config,
            "nas",
            None,
            r"C:\\{{place}}\x \\\{{place}} \{{end}}"
        ),
        r"C:\here\x \{{place}} {{end}}"
    );
}

#[test]
fn variables_without_a_value_are_listed() {
    let mut config = config();
    config.variables.extend([
        plain("blank", " \t\n"),
        plain("hidden", "\u{200b}\u{202e}"),
        Variable {
            value: None,
            ..plain("none", "")
        },
    ]);
    let run = |text| resolve(&config, "nas", None, text).unwrap();
    let out = run("rm -rf {{none}}/{{empty}}/{{place}}/{{blank}}{{hidden}}{{empty}}*");
    assert_eq!(out.empty, names(&["none", "empty", "blank", "hidden"]));
    assert!(run(r"{{place}} \{{empty}}").empty.is_empty());
    assert!(run("df -h").empty.is_empty());
}

#[test]
fn a_draft_is_checked_as_it_will_be_saved() {
    let config = config();
    let found = check(&config, None, "{{to\u{200b}ken}}");
    assert_eq!(found.secret, names(&["token"]));
}

#[test]
fn values_come_from_the_host_and_the_environment_of_the_terminal() {
    let config = config();
    let text = "{{service}} {{place}}";
    assert_eq!(
        text_of(&config, "web-1", Some("prod"), text),
        "web-prod here"
    );
    assert_eq!(text_of(&config, "web-1", Some("staging"), text), "web here");
    assert_eq!(text_of(&config, "web-1", None, text), "web here");
    assert_eq!(text_of(&config, "nas", None, text), "global here");
}

#[test]
fn resolved_text_keeps_shell_syntax_and_never_resolves_values_again() {
    let mut config = config();
    config.variables.push(plain("nested", "{{place}} ${HOME}"));
    let out = resolve(
        &config,
        "nas",
        None,
        r"docker ps --format '{{.Names}}' \{{end}} {{nested}} $$ [{{empty}}]",
    )
    .unwrap();
    assert_eq!(
        out.text,
        "docker ps --format '{{.Names}}' {{end}} {{place}} ${HOME} $$ []"
    );
    assert!(out.uses_variables);
    assert_eq!(out.lines, 1);
}

#[test]
fn values_are_cleaned_with_the_text_and_their_lines_counted() {
    let mut config = config();
    config.variables.push(plain(
        "lines",
        "one\r\ntwo\u{202e}\u{1b}[201~\u{2028}three\n\n",
    ));
    let out = resolve(&config, "nas", None, "echo {{lines}}").unwrap();
    assert_eq!(out.text, "echo one\ntwo[201~\nthree");
    assert_eq!(out.lines, 3);
    let empty = resolve(&config, "nas", None, "{{empty}}").unwrap();
    assert_eq!((empty.text.as_str(), empty.lines), ("", 1));
}

#[test]
fn a_problem_gives_names_and_secrets_come_first() {
    let config = config();
    let run = |env, text| resolve(&config, "web-1", env, text).unwrap_err();
    assert_eq!(
        run(None, "{{token}} {{a}} {{token}}"),
        Problem::Secret(names(&["token"]))
    );
    assert_eq!(
        run(None, "{{b}} {{a}} {{b}} {{service}}"),
        Problem::Missing(names(&["b", "a"]))
    );
    assert_eq!(
        run(Some("staging"), "{{mixed}}"),
        Problem::Secret(names(&["mixed"]))
    );
    assert_eq!(text_of(&config, "web-1", Some("prod"), "{{mixed}}"), "m");
}

#[test]
fn a_gone_environment_or_host_never_falls_back() {
    let config = config();
    for (host, env) in [
        ("web-1", Some("gone")),
        ("nas", Some("prod")),
        ("gone", None),
    ] {
        assert_eq!(
            resolve(&config, host, env, "{{service}}"),
            Err(Problem::EnvironmentDeleted),
            "{host}"
        );
        let out = resolve(&config, host, env, r"df -h \{{service}}").unwrap();
        assert_eq!(out.text, "df -h {{service}}");
        assert!(!out.uses_variables);
    }
}

#[test]
fn the_resolved_size_is_bounded() {
    let mut config = config();
    config.variables.push(plain("big", &"x".repeat(4096)));
    config
        .variables
        .push(plain("huge", &"x".repeat(1024 * 1024)));
    let out = resolve(&config, "nas", None, &"{{big}}".repeat(16)).unwrap();
    assert_eq!(out.text.len(), MAX_RESOLVED_BYTES);
    for text in ["{{big}}".repeat(16) + "x", "{{huge}}".repeat(1000)] {
        assert_eq!(resolve(&config, "nas", None, &text), Err(Problem::TooLong));
    }
}

fn store() -> (tempfile::TempDir, ConfigStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    (dir, store)
}

fn input(name: &str, text: &str) -> CommandInput {
    CommandInput {
        name: name.into(),
        text: text.into(),
        description: None,
    }
}

fn key_of<T: std::fmt::Debug>(r: Res<T>) -> &'static str {
    r.unwrap_err().key.unwrap()
}

#[test]
fn a_command_is_cleaned_when_it_is_saved() {
    let (_d, store) = store();
    let made = create(
        &store,
        None,
        None,
        &CommandInput {
            name: " Dis\u{202e}k ".into(),
            text: "df -h\r\ndu\u{200b} -s \n\n".into(),
            description: Some(" two\nlines ".into()),
        },
    )
    .unwrap();
    assert_eq!(made.name, "Disk");
    assert_eq!(made.text, "df -h\ndu -s");
    assert_eq!(made.description.as_deref(), Some("two lines"));
    assert_eq!(store.snapshot().unwrap().command(&made.id), Some(&made));
    let edited = update(
        &store,
        &made.id,
        &CommandInput {
            description: Some(" \n".into()),
            ..input("Disk", "df\r")
        },
    )
    .unwrap();
    assert_eq!((edited.text.as_str(), edited.description), ("df", None));
}

#[test]
fn limits_count_characters_after_cleaning() {
    let (_d, store) = store();
    let most = "é".repeat(MAX_COMMAND_CHARS);
    create(&store, None, None, &input("a", &format!("{most}\n\n"))).unwrap();
    for text in [format!("{most}x"), String::new(), " \n\u{200b}".into()] {
        let refused = create(&store, None, None, &input("b", &text));
        assert_eq!(key_of(refused), "errors.config.commandText");
    }
    let described = |n: usize| CommandInput {
        description: Some("é".repeat(n)),
        ..input("c", "x")
    };
    create(
        &store,
        None,
        None,
        &described(MAX_COMMAND_DESCRIPTION_CHARS),
    )
    .unwrap();
    let refused = create(
        &store,
        None,
        None,
        &described(MAX_COMMAND_DESCRIPTION_CHARS + 1),
    );
    assert_eq!(key_of(refused), "errors.config.commandDescription");
    assert_eq!(
        key_of(create(&store, None, None, &input("\u{200b} ", "x"))),
        "errors.config.nameLength"
    );
}

#[test]
fn a_secret_is_refused_by_every_save_and_the_error_holds_no_text() {
    let (_d, store) = store();
    let p = store.create_project("Shop").unwrap().id;
    let text = "mysql --password={{pw}} unique-text";
    let made = create(&store, Some(&p), None, &input("a", text)).unwrap();
    let env = store
        .create_environment(&p, "Production", EnvironmentKind::Production)
        .unwrap()
        .id;
    let scope = VariableScope::Environment {
        project_id: p.clone(),
        environment_id: env,
    };
    store.set_variables(&scope, &[secret("pw")]).unwrap();

    let errors = [
        create(&store, Some(&p), None, &input("b", text)).unwrap_err(),
        update(&store, &made.id, &input("a", text)).unwrap_err(),
        duplicate(&store, &made.id, "c").unwrap_err(),
    ];
    for e in errors {
        assert_eq!(e.code, "invalid_input");
        assert_eq!(e.key, Some("errors.config.commandSecret"));
        assert_eq!(e.params["names"], "pw");
        assert!(!serde_json::to_string(&e).unwrap().contains("unique-text"));
    }
    create(&store, None, None, &input("home", text)).unwrap();
    let fixed = update(&store, &made.id, &input("a", "mysql -p")).unwrap();
    assert_eq!(fixed.text, "mysql -p");
}

#[test]
fn a_copy_gets_a_free_name_that_fits() {
    let (_d, store) = store();
    let long = "é".repeat(100);
    let a = create(&store, None, None, &input("Logs", "x")).unwrap();
    let b = create(&store, None, None, &input(&long, "x")).unwrap();
    let free = |id: &str| {
        free_name(
            &store.snapshot().unwrap(),
            id,
            |name| format!("{name} copy"),
            |name, n| format!("{name} copy {n}"),
        )
    };
    assert_eq!(free(&a.id).as_deref(), Some("Logs copy"));
    create(&store, None, None, &input("LOGS COPY", "x")).unwrap();
    assert_eq!(free(&a.id).as_deref(), Some("Logs copy 2"));
    let name = free(&b.id).unwrap();
    assert_eq!(name, format!("{} copy", "é".repeat(95)));
    let copy = duplicate(&store, &b.id, &name).unwrap();
    assert_eq!((copy.name, copy.text), (name, b.text));
    assert_ne!(copy.id, b.id);
    assert_eq!(free("gone"), None);
}

#[test]
fn blank_and_unknown_ids_are_refused() {
    let (_d, store) = store();
    assert_eq!(key_of(delete(&store, " ")), "errors.config.required");
    assert_eq!(
        key_of(create(&store, Some(""), None, &input("a", "x"))),
        "errors.config.required"
    );
    for refused in [
        delete(&store, "gone").unwrap_err(),
        update(&store, "gone", &input("a", "x")).unwrap_err(),
        duplicate(&store, "gone", "a").unwrap_err(),
    ] {
        assert_eq!(refused.code, "not_found");
    }
    assert!(matches!(
        store.delete_command("gone"),
        Err(ConfigError::NotFound("command"))
    ));
}
