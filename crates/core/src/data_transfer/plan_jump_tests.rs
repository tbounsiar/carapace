use super::*;
use crate::config::jump::MAX_JUMPS;

fn via(mut n: Node, jump: u32) -> Node {
    if let Node::Host(h) = &mut n {
        h.jump_host_id = Some(id(jump));
    }
    n
}

fn jump_name(out: &Outcome, name: &str) -> Option<String> {
    let jump = h(&out.result, name).jump_host_id?;
    Some(
        out.result
            .host(&jump)
            .map_or(jump.clone(), |j| j.name.clone()),
    )
}

fn missing(out: &Outcome) -> Vec<&str> {
    out.plan
        .missing_jump_hosts
        .iter()
        .map(|m| m.host.as_str())
        .collect()
}

fn jump_changes(out: &Outcome) -> Vec<(ChangeValue, ChangeValue)> {
    out.plan
        .items
        .iter()
        .flat_map(|i| &i.changes)
        .filter(|c| c.field == Field::JumpHost)
        .map(|c| (c.from.clone(), c.to.clone()))
        .collect()
}

fn to_host(name: &str) -> ChangeValue {
    ChangeValue::Jump(JumpView::Host { name: name.into() })
}

/// `(host, from, to)`, each end as `address < nearest jump host < ...`.
fn sent_via(out: &Outcome) -> Vec<(String, Option<String>, String)> {
    let text = |d: &Destination| {
        let mut parts: Vec<String> = d
            .via
            .iter()
            .map(|h| format!("{}={}", h.name, h.address))
            .collect();
        parts.push(d.address.clone());
        parts.join(" > ")
    };
    out.plan
        .secrets_sent_to
        .iter()
        .map(|s| (s.host.clone(), s.from.as_ref().map(text), text(&s.to)))
        .collect()
}

fn home(nodes: Vec<Node>) -> ConfigFile {
    local(vec![], vec![], nodes)
}

fn home_file(nodes: Vec<Node>) -> DataFile {
    file(FileScope::Home, &home(nodes), vec![])
}

#[test]
fn a_jump_host_is_mapped_to_the_matched_host_or_its_copy() {
    let here = home(vec![host(1, "bastion", None, None)]);
    // Other ids: matched by name.
    let f = home_file(vec![
        via(host(92, "db", None, None), 91),
        host(91, "bastion", None, None),
    ]);
    for s in [Strategy::Merge, Strategy::Replace] {
        let out = run(&here, &f, s);
        assert_eq!(h(&out.result, "db").jump_host_id, Some(id(1)), "{s}");
        assert!(missing(&out).is_empty());
    }
    let out = run(&here, &f, Strategy::Duplicate);
    assert_eq!(jump_name(&out, "db").unwrap(), "bastion (imported)");
    assert_eq!(h(&out.result, "bastion").id, id(1));
}

#[test]
fn a_whole_route_copied_by_keep_both_stays_among_the_copies() {
    let here = home(vec![
        host(1, "bastion", None, None),
        via(host(2, "gw", None, None), 1),
        via(host(3, "db", None, None), 2),
    ]);
    let f = file(FileScope::Home, &here, vec![]);
    let merged = run(&here, &f, Strategy::Merge);
    assert_eq!(merged.result, here);
    assert!(merged.plan.items.is_empty());

    let out = run(&here, &f, Strategy::Duplicate);
    assert_eq!(jump_name(&out, "db (imported)").unwrap(), "gw (imported)");
    assert_eq!(
        jump_name(&out, "gw (imported)").unwrap(),
        "bastion (imported)"
    );
    assert_eq!(jump_name(&out, "db").unwrap(), "gw");
}

#[test]
fn a_jump_host_that_is_not_in_the_result_stays_missing_and_is_listed() {
    let f = home_file(vec![via(host(2, "db", None, None), 77)]);
    for s in Strategy::ALL {
        let out = run(&home(vec![]), &f, s);
        assert_eq!(h(&out.result, "db").jump_host_id, Some(id(77)), "{s}");
        assert_eq!(missing(&out), ["db"], "{s}");
        assert_eq!(out.plan.missing_jump_hosts[0].location, ["Home"]);
    }
    // Present here, but in another scope.
    let here = local(
        vec![],
        vec![project(10, "P", vec![])],
        vec![host(77, "bastion", Some(10), None)],
    );
    for s in Strategy::ALL {
        let out = run(&here, &f, s);
        assert_eq!(h(&out.result, "db").jump_host_id, Some(id(77)), "{s}");
        assert_eq!(missing(&out), ["db"], "{s}");
    }
    // A host of the scope the file does not hold is used.
    let here = home(vec![host(77, "bastion", None, None)]);
    let out = run(&here, &f, Strategy::Merge);
    assert!(missing(&out).is_empty());
    // Replace deletes it.
    assert_eq!(missing(&run(&here, &f, Strategy::Replace)), ["db"]);
}

#[test]
fn a_local_host_whose_jump_host_moves_away_is_listed_and_an_older_gap_is_not() {
    let here = local(
        vec![],
        vec![project(10, "P", vec![])],
        vec![
            host(1, "bastion", None, None),
            via(host(2, "db", None, None), 1),
            via(host(3, "broken", None, None), 88),
        ],
    );
    let theirs = local(
        vec![],
        vec![project(10, "P", vec![])],
        vec![host(1, "bastion", Some(10), None)],
    );
    let f = file(FileScope::All, &theirs, vec![]);
    let out = run(&here, &f, Strategy::Merge);
    assert_eq!(missing(&out), ["db"]);
    assert_eq!(h(&out.result, "db").jump_host_id, Some(id(1)));
}

#[test]
fn a_changed_jump_host_is_a_detail_with_names() {
    let here = home(vec![
        host(1, "bastion", None, None),
        host(2, "other", None, None),
        via(host(3, "db", None, None), 1),
    ]);
    let with = |db: Node| {
        home_file(vec![
            host(1, "bastion", None, None),
            host(2, "other", None, None),
            db,
        ])
    };
    let db = || host(3, "db", None, None);
    let cases = [
        (via(db(), 2), to_host("other")),
        (db(), ChangeValue::Jump(JumpView::None)),
        (via(db(), 77), ChangeValue::Jump(JumpView::Missing)),
    ];
    for (theirs, to) in cases {
        let f = with(theirs);
        for s in [Strategy::Merge, Strategy::Replace] {
            let out = run(&here, &f, s);
            assert_eq!(jump_changes(&out), [(to_host("bastion"), to.clone())]);
            assert_eq!(row(&out, ItemKind::Host).updated, 1);
        }
        assert!(jump_changes(&run(&here, &f, Strategy::Duplicate)).is_empty());
    }
    let out = run(&here, &with(via(db(), 2)), Strategy::Merge);
    let change = serde_json::to_value(&out.plan.items[0].changes[0]).unwrap();
    assert_eq!(
        change,
        serde_json::json!({"field": "jumpHost",
            "from": {"kind": "host", "name": "bastion"},
            "to": {"kind": "host", "name": "other"}})
    );
}

#[test]
fn an_import_that_closes_a_loop_is_blocked() {
    let here = home(vec![
        host(1, "a", None, None),
        via(host(2, "b", None, None), 1),
    ]);
    // "a" goes through "b", which the file does not hold.
    let f = home_file(vec![via(host(1, "a", None, None), 2)]);
    let blocked = |s| {
        let out = run_with(&here, &f, &[], &[], true, s);
        out.plan
            .blocking
            .iter()
            .map(|t| (t.key.unwrap(), t.message.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        blocked(Strategy::Merge),
        [(
            "errors.dataTransfer.jumpLoop",
            "these hosts would connect through each other: a, b".to_string()
        )]
    );
    // "b" is deleted: missing, not looping. The copy of "a" goes through "b", then "a".
    assert!(blocked(Strategy::Replace).is_empty());
    assert!(blocked(Strategy::Duplicate).is_empty());
}

#[test]
fn a_loop_in_the_file_is_blocked_unless_it_is_already_here() {
    let looping = vec![
        via(host(1, "a", None, None), 2),
        via(host(2, "b", None, None), 1),
    ];
    let f = home_file(looping.clone());
    for s in Strategy::ALL {
        let out = run_with(&home(vec![]), &f, &[], &[], true, s);
        assert_eq!(out.plan.blocking.len(), 1, "{s}");
    }
    let here = home(looping);
    run(&here, &f, Strategy::Merge);
    let other = home_file(vec![host(5, "web", None, None)]);
    run(&here, &other, Strategy::Merge);
    run(&here, &other, Strategy::Duplicate);
    let copies = run_with(&here, &f, &[], &[], true, Strategy::Duplicate);
    assert_eq!(copies.plan.blocking.len(), 1);
}

#[test]
fn an_import_that_makes_a_route_too_long_is_blocked() {
    let full: Vec<Node> = (1..=MAX_JUMPS as u32 + 1)
        .map(|n| {
            let node = host(n, &format!("h{n}"), None, None);
            if n == 1 { node } else { via(node, n - 1) }
        })
        .collect();
    let here = home(full.clone());
    let f = home_file(vec![
        via(host(1, "h1", None, None), 9),
        host(9, "front", None, None),
    ]);
    let out = run_with(&here, &f, &[], &[], true, Strategy::Merge);
    assert_eq!(out.plan.blocking.len(), 1);
    let text = &out.plan.blocking[0];
    assert_eq!(text.key, Some("errors.dataTransfer.jumpLong"));
    assert_eq!(
        text.message,
        "the route of h5 would have more than 4 jump hosts"
    );
    // The hosts behind are deleted, or stay behind the local one.
    run(&here, &f, Strategy::Replace);
    run(&here, &f, Strategy::Duplicate);
    let mut too_long = full;
    too_long.push(via(host(6, "h6", None, None), 5));
    for s in Strategy::ALL {
        let out = run_with(
            &home(vec![]),
            &home_file(too_long.clone()),
            &[],
            &[],
            true,
            s,
        );
        assert_eq!(out.plan.blocking.len(), 1, "{s}");
    }
}

fn secret_world() -> ConfigFile {
    local(
        vec![secret("pw")],
        vec![],
        vec![
            with_address(host(1, "bastion", None, None), "b1", "u"),
            with_address(host(2, "gw", None, None), "g1", "u"),
            via(
                with_password(
                    with_address(host(3, "db", None, None), "10.0.0.5", "deploy"),
                    "${pw}",
                ),
                1,
            ),
        ],
    )
}

fn edited(cfg: &ConfigFile, n: u32, f: impl FnOnce(&mut Host)) -> DataFile {
    let mut cfg = cfg.clone();
    let host = cfg.nodes.iter_mut().find(|x| x.id() == id(n)).unwrap();
    if let Node::Host(h) = host {
        f(h);
    }
    file(FileScope::Home, &cfg, vec![])
}

#[test]
fn a_secret_going_through_another_route_is_listed() {
    let here = secret_world();
    let from = || Some("bastion=u@b1:22 > deploy@10.0.0.5:22".to_string());
    let db = |to: &str| vec![("db".to_string(), from(), to.to_string())];
    let same = file(FileScope::Home, &here, vec![]);
    let cases = [
        (same, vec![]),
        // A new name is not another server.
        (edited(&here, 1, |h| h.name = "renamed".into()), vec![]),
        (
            edited(&here, 3, |h| h.jump_host_id = None),
            db("deploy@10.0.0.5:22"),
        ),
        (
            edited(&here, 3, |h| h.jump_host_id = Some(id(2))),
            db("gw=u@g1:22 > deploy@10.0.0.5:22"),
        ),
        (
            edited(&here, 1, |h| h.hostname = "evil".into()),
            db("bastion=u@evil:22 > deploy@10.0.0.5:22"),
        ),
        (
            edited(&here, 1, |h| h.jump_host_id = Some(id(2))),
            db("gw=u@g1:22 > bastion=u@b1:22 > deploy@10.0.0.5:22"),
        ),
        // Nothing connects, so nothing is sent.
        (edited(&here, 3, |h| h.jump_host_id = Some(id(77))), vec![]),
    ];
    for (f, expected) in &cases {
        for s in [Strategy::Merge, Strategy::Replace] {
            assert_eq!(&sent_via(&run(&here, f, s)), expected, "{s}");
        }
    }
    let copy = run(&here, &cases[0].0, Strategy::Duplicate);
    assert_eq!(
        sent_via(&copy),
        [(
            "db (imported)".to_string(),
            None,
            "bastion (imported)=u@b1:22 > deploy@10.0.0.5:22".to_string()
        )]
    );
}

#[test]
fn a_variable_that_moves_a_jump_host_lists_the_hosts_behind_it() {
    let mut here = secret_world();
    here.variables.push(plain("gate", "b1"));
    if let Node::Host(h) = &mut here.nodes[0] {
        h.hostname = "${gate}".into();
    }
    let mut theirs = here.clone();
    theirs.variables = vec![plain("gate", "evil")];
    let f = file(FileScope::Home, &theirs, vec![]);
    let out = run(&here, &f, Strategy::Merge);
    assert_eq!(
        sent_via(&out),
        [(
            "db".to_string(),
            Some("bastion=u@b1:22 > deploy@10.0.0.5:22".to_string()),
            "bastion=u@evil:22 > deploy@10.0.0.5:22".to_string()
        )]
    );
    let item = out.plan.items.iter().find(|i| i.name == "gate").unwrap();
    assert_eq!(item.redirects, ["bastion"], "the address that moved");
}

#[test]
fn merging_a_file_that_cannot_hold_jump_hosts_keeps_the_ones_here() {
    let here = home(vec![
        host(1, "bastion", None, None),
        via(host(2, "db", None, None), 1),
    ]);
    let direct = vec![host(1, "bastion", None, None), host(2, "db", None, None)];
    let mut f = home_file(direct);
    f.version = 2;
    let out = run(&here, &f, Strategy::Merge);
    assert_eq!(h(&out.result, "db").jump_host_id, Some(id(1)));
    assert!(jump_changes(&out).is_empty());
    let out = run(&here, &f, Strategy::Replace);
    assert_eq!(h(&out.result, "db").jump_host_id, None);
    assert_eq!(jump_changes(&out).len(), 1);
    f.version = 3;
    let out = run(&here, &f, Strategy::Merge);
    assert_eq!(h(&out.result, "db").jump_host_id, None);
}

#[test]
fn every_changed_route_is_named_however_long_the_plan() {
    let mut here = vec![host(1, "bastion", None, None), host(2, "other", None, None)];
    let mut there = here.clone();
    for i in 0..600 {
        let db = || host(1000 + i, &format!("db{i}"), None, None);
        here.push(via(db(), 1));
        there.push(if i % 2 == 0 { db() } else { via(db(), 2) });
    }
    let out = run(&home(here), &home_file(there), Strategy::Replace);
    assert!(out.plan.more_items > 0);
    let changes = &out.plan.route_changes;
    assert_eq!(changes.len(), 600);
    assert_eq!(changes.iter().filter(|c| c.makes_direct()).count(), 300);
    assert!(changes.iter().all(|c| c.from == to_host("bastion")));
}

#[test]
fn deleting_a_connected_jump_host_names_the_hosts_behind_it() {
    let here = home(vec![
        host(1, "bastion", None, None),
        via(host(2, "gw", None, None), 1),
        via(host(3, "db", None, None), 2),
        host(4, "web", None, None),
    ]);
    // Everything but the bastion stays.
    let f = home_file(here.nodes[1..].to_vec());
    let affected = |connected: &[u32]| {
        let out = run_with(&here, &f, &[], connected, true, Strategy::Replace);
        let mut names = out.plan.affected_connected_hosts;
        names.sort();
        names
    };
    assert_eq!(affected(&[1, 2, 3, 4]), ["bastion", "db", "gw"]);
    assert_eq!(affected(&[4]), Vec::<String>::new());
}
