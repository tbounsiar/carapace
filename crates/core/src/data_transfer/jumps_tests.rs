use super::*;
use crate::config::jump::{RouteError, Routes};
use crate::data_transfer::plan::tests::{host, id, local};

fn chain(links: &[(u32, Option<u32>)]) -> ConfigFile {
    let nodes = links
        .iter()
        .map(|(n, jump)| {
            let mut node = host(*n, &format!("h{n}"), None, None);
            if let Node::Host(h) = &mut node {
                h.jump_host_id = jump.map(id);
            }
            node
        })
        .collect();
    local(vec![], vec![], nodes)
}

fn messages(before: &ConfigFile, after: &ConfigFile) -> Vec<String> {
    blocking(before, after)
        .into_iter()
        .map(|t| t.message)
        .collect()
}

#[test]
fn routes_agree_with_the_ones_used_to_connect() {
    let cfg = chain(&[
        (1, None),
        (2, Some(1)),
        (3, Some(2)),
        (4, Some(3)),
        (5, Some(4)),
        (6, Some(5)),
        (7, Some(99)),
        (8, Some(7)),
        (9, Some(10)),
        (10, Some(9)),
        (11, Some(9)),
        (12, Some(12)),
    ]);
    let (links, routes) = (Links::of(&cfg), Routes::of(&cfg));
    for h in cfg.nodes.iter().filter_map(Node::as_host) {
        assert_eq!(links.route(h), routes.jumps(h).ok(), "{}", h.name);
        let looping = matches!(routes.jumps(h), Err(RouteError::Loop { .. }));
        assert_eq!(links.walk(h, usize::MAX).1 == End::Loop, looping);
    }
}

#[test]
fn a_loop_names_only_its_hosts() {
    let before = chain(&[(1, Some(2)), (2, Some(3)), (3, None)]);
    let after = chain(&[(1, Some(2)), (2, Some(3)), (3, Some(2))]);
    assert_eq!(
        messages(&before, &after),
        ["these hosts would connect through each other: h2, h3"]
    );
}

#[test]
fn broken_routes_that_exist_here_do_not_block() {
    let here = chain(&[
        (1, Some(2)),
        (2, Some(1)),
        (11, None),
        (12, Some(11)),
        (13, Some(12)),
        (14, Some(13)),
        (15, Some(14)),
        (16, Some(15)),
    ]);
    assert!(blocking(&here, &here).is_empty());
    assert_eq!(
        messages(&ConfigFile::default(), &here),
        ["these hosts would connect through each other: h1, h2"]
    );
}

#[test]
fn a_crafted_chain_lists_a_few_names_only() {
    let links: Vec<(u32, Option<u32>)> = (1..=5000).map(|n| (n, (n > 1).then(|| n - 1))).collect();
    assert_eq!(
        messages(&ConfigFile::default(), &chain(&links)),
        ["the route of h6, h7, h8, h9, h10, … would have more than 4 jump hosts"]
    );
}
