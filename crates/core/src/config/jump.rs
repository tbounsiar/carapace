//! Jump hosts: the route of a host (its jump hosts in connect order), and the rules a jump host
//! must follow. A host stores only the next step; everything else is computed here.

use std::collections::{HashMap, HashSet};

use super::model::{ConfigFile, Host, Node};
use super::store::ConfigError;
use crate::text;

/// Jump hosts in one route, the host itself not counted.
pub const MAX_JUMPS: usize = 4;

/// Why a host has no usable route. A broken route is never a direct connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteError {
    /// `host_id` names a jump host that does not exist in its scope.
    Missing {
        host_id: String,
    },
    /// The route comes back to `via`.
    Loop {
        via: String,
    },
    TooLong,
}

/// The hosts of a config by id, for walking routes.
pub struct Routes<'a> {
    hosts: HashMap<&'a str, &'a Host>,
}

impl<'a> Routes<'a> {
    pub fn of(config: &'a ConfigFile) -> Self {
        Self::over(config.nodes.iter())
    }

    pub fn over(nodes: impl Iterator<Item = &'a Node>) -> Self {
        Self {
            hosts: nodes
                .filter_map(Node::as_host)
                .map(|h| (h.id.as_str(), h))
                .collect(),
        }
    }

    /// The jump host `id` as seen from the scope `project_id`: a host of another scope counts as
    /// missing.
    fn step(&self, project_id: Option<&str>, id: &str) -> Option<&'a Host> {
        self.hosts
            .get(id)
            .copied()
            .filter(|h| h.project_id.as_deref() == project_id)
    }

    /// The jump hosts of `host` in connect order, empty for a direct connection.
    pub fn jumps(&self, host: &Host) -> Result<Vec<&'a Host>, RouteError> {
        self.jumps_from(
            &host.id,
            host.project_id.as_deref(),
            host.jump_host_id.as_deref(),
        )
    }

    /// Like [`Self::jumps`] for a host as edited: `host_id` may be empty (not saved yet).
    pub fn jumps_from(
        &self,
        host_id: &str,
        project_id: Option<&str>,
        jump_host_id: Option<&str>,
    ) -> Result<Vec<&'a Host>, RouteError> {
        match self.walk(host_id, project_id, jump_host_id) {
            (_, Some(e)) => Err(e),
            (mut jumps, None) => {
                jumps.reverse();
                Ok(jumps)
            }
        }
    }

    /// The jump hosts from the nearest to the farthest, and why the walk stopped early.
    fn walk(
        &self,
        host_id: &str,
        project_id: Option<&str>,
        jump_host_id: Option<&str>,
    ) -> (Vec<&'a Host>, Option<RouteError>) {
        let mut out: Vec<&Host> = Vec::new();
        let mut seen = HashSet::from([host_id]);
        let mut from = host_id;
        let mut next = jump_host_id;
        while let Some(id) = next {
            let Some(jump) = self.step(project_id, id) else {
                let host_id = from.to_owned();
                return (out, Some(RouteError::Missing { host_id }));
            };
            // Before the limit, so a loop is reported as one whatever its length.
            if !seen.insert(id) {
                return (out, Some(RouteError::Loop { via: id.to_owned() }));
            }
            out.push(jump);
            from = &jump.id;
            next = jump.jump_host_id.as_deref();
        }
        let too_long = (out.len() > MAX_JUMPS).then_some(RouteError::TooLong);
        (out, too_long)
    }

    /// How many hosts the longest chain connecting through `host_id` counts.
    fn behind(&self, host_id: &str) -> usize {
        let mut seen = HashSet::from([host_id.to_owned()]);
        let mut level = vec![host_id.to_owned()];
        let mut depth = 0;
        loop {
            level = self
                .hosts
                .values()
                .filter(|h| {
                    h.jump_host_id
                        .as_ref()
                        .is_some_and(|j| level.iter().any(|l| l == j))
                })
                .filter(|h| seen.insert(h.id.clone()))
                .map(|h| h.id.clone())
                .collect();
            if level.is_empty() {
                return depth;
            }
            depth += 1;
        }
    }

    /// Whether `host_id` may use `jump_host_id`: its own route and the one of every host behind
    /// it must stay valid.
    pub fn check(
        &self,
        host_id: &str,
        project_id: Option<&str>,
        jump_host_id: &str,
    ) -> Result<(), RouteError> {
        self.check_with(host_id, project_id, jump_host_id, self.behind(host_id))
    }

    /// [`Self::check`] with `behind` known, for checking many hosts: it reads every host.
    fn check_with(
        &self,
        host_id: &str,
        project_id: Option<&str>,
        jump_host_id: &str,
        behind: usize,
    ) -> Result<(), RouteError> {
        // A jump host whose own route is incomplete can still be chosen: connecting is refused and
        // names the host to repair.
        let jumps = match self.walk(host_id, project_id, Some(jump_host_id)) {
            (jumps, Some(RouteError::Missing { .. })) if !jumps.is_empty() => jumps.len(),
            (_, Some(e)) => return Err(e),
            (jumps, None) => jumps.len(),
        };
        if jumps + behind > MAX_JUMPS {
            return Err(RouteError::TooLong);
        }
        Ok(())
    }
}

/// The hosts `host_id` (empty: a new host) of `project_id` can use as jump host, in file order,
/// and whether some hosts of the scope were left out because of a loop or a too long route.
pub fn candidates<'a>(
    config: &'a ConfigFile,
    project_id: Option<&str>,
    host_id: &str,
) -> (Vec<&'a Host>, bool) {
    let routes = Routes::of(config);
    let behind = routes.behind(host_id);
    let mut left_out = false;
    let out = config
        .nodes
        .iter()
        .filter_map(Node::as_host)
        .filter(|h| h.project_id.as_deref() == project_id && h.id != host_id)
        .filter(
            |h| match routes.check_with(host_id, project_id, &h.id, behind) {
                Ok(()) => true,
                Err(_) => {
                    left_out = true;
                    false
                }
            },
        )
        .collect();
    (out, left_out)
}

/// The hosts outside `removed` whose jump host is one of `removed`.
pub fn users_of<'a>(config: &'a ConfigFile, removed: &[String]) -> Vec<&'a Host> {
    let removed: HashSet<&str> = removed.iter().map(String::as_str).collect();
    config
        .nodes
        .iter()
        .filter_map(Node::as_host)
        .filter(|h| !removed.contains(h.id.as_str()))
        .filter(|h| {
            h.jump_host_id
                .as_deref()
                .is_some_and(|j| removed.contains(j))
        })
        .collect()
}

/// The hosts that lose their jump host when `node_id` and what is below it move to the scope
/// `project_id`. A link already broken is not counted.
pub fn broken_by_move<'a>(
    config: &'a ConfigFile,
    node_id: &str,
    project_id: Option<&str>,
) -> Vec<&'a Host> {
    let moved: HashSet<&str> = config.subtree(node_id).into_iter().map(Node::id).collect();
    let routes = Routes::of(config);
    config
        .nodes
        .iter()
        .filter_map(Node::as_host)
        .filter(|h| {
            let Some(jump) = h
                .jump_host_id
                .as_deref()
                .and_then(|j| routes.step(h.project_id.as_deref(), j))
            else {
                return false;
            };
            let after = |id: &str, now: Option<&str>| {
                if moved.contains(id) {
                    project_id.map(str::to_owned)
                } else {
                    now.map(str::to_owned)
                }
            };
            after(&h.id, h.project_id.as_deref()) != after(&jump.id, jump.project_id.as_deref())
        })
        .collect()
}

/// The jump host of a host as saved: checked when it is set or changed, so a host whose jump
/// host was deleted since still saves its other edits (connecting is refused).
pub(super) fn validate(
    config: &ConfigFile,
    project_id: Option<&str>,
    host_id: &str,
    jump_host_id: &str,
) -> Result<(), ConfigError> {
    Routes::of(config)
        .check(host_id, project_id, jump_host_id)
        .map_err(|e| {
            ConfigError::InvalidInput(match e {
                RouteError::Missing { .. } => text!(
                    "errors.config.jumpHostScope",
                    "the jump host must be a host of the same project"
                ),
                RouteError::Loop { .. } => text!(
                    "errors.config.jumpHostLoop",
                    "a host cannot be reached through itself"
                ),
                RouteError::TooLong => text!(
                    "errors.config.jumpHostTooLong",
                    "a route holds at most {max} jump hosts",
                    max = MAX_JUMPS
                ),
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Project;
    use crate::config::model::AuthMethod;

    fn host(id: &str, project: Option<&str>, jump: Option<&str>) -> Node {
        Node::Host(Host {
            id: id.into(),
            name: id.to_uppercase(),
            project_id: project.map(str::to_owned),
            parent_id: None,
            hostname: "h".into(),
            port: "22".into(),
            username: "u".into(),
            auth: AuthMethod::Agent,
            jump_host_id: jump.map(str::to_owned),
            tunnels: Vec::new(),
        })
    }

    fn config(hosts: &[(&str, Option<&str>)]) -> ConfigFile {
        ConfigFile {
            projects: vec![Project::new("p".into(), "P".into(), Vec::new())],
            nodes: hosts.iter().map(|(id, j)| host(id, None, *j)).collect(),
            ..ConfigFile::default()
        }
    }

    fn route(c: &ConfigFile, id: &str) -> Result<Vec<String>, RouteError> {
        Ok(Routes::of(c)
            .jumps(c.host(id).unwrap())?
            .iter()
            .map(|h| h.id.clone())
            .collect())
    }

    #[test]
    fn a_route_lists_the_jump_hosts_in_connect_order() {
        let c = config(&[
            ("db", Some("gw")),
            ("bastion", None),
            ("gw", Some("bastion")),
        ]);
        assert_eq!(route(&c, "db").unwrap(), ["bastion", "gw"]);
        assert!(route(&c, "bastion").unwrap().is_empty());
    }

    #[test]
    fn broken_routes_say_why() {
        let c = config(&[("db", Some("gw")), ("gw", Some("gone"))]);
        assert_eq!(
            route(&c, "db"),
            Err(RouteError::Missing {
                host_id: "gw".into()
            })
        );
        let c = config(&[("a", Some("b")), ("b", Some("a")), ("s", Some("s"))]);
        assert_eq!(route(&c, "a"), Err(RouteError::Loop { via: "a".into() }));
        assert_eq!(route(&c, "s"), Err(RouteError::Loop { via: "s".into() }));
        // A loop the host is not part of.
        let c = config(&[("x", Some("a")), ("a", Some("b")), ("b", Some("a"))]);
        assert_eq!(route(&c, "x"), Err(RouteError::Loop { via: "a".into() }));
    }

    #[test]
    fn four_jump_hosts_are_allowed_and_a_fifth_is_not() {
        let c = config(&[
            ("1", None),
            ("2", Some("1")),
            ("3", Some("2")),
            ("4", Some("3")),
            ("5", Some("4")),
            ("6", Some("5")),
        ]);
        assert_eq!(route(&c, "5").unwrap().len(), MAX_JUMPS);
        assert_eq!(route(&c, "6"), Err(RouteError::TooLong));
    }

    #[test]
    fn a_jump_host_of_another_scope_is_missing() {
        let mut c = config(&[("db", Some("gw"))]);
        c.nodes.push(host("gw", Some("p"), None));
        assert!(matches!(route(&c, "db"), Err(RouteError::Missing { .. })));
    }

    #[test]
    fn a_change_must_keep_the_hosts_behind_within_the_limit() {
        let c = config(&[
            ("1", None),
            ("2", Some("1")),
            ("3", Some("2")),
            ("a", None),
            ("b", Some("a")),
            ("c", Some("b")),
        ]);
        let r = Routes::of(&c);
        // 1, 2, 3 before "a" and "c" two behind it: "c" would count five.
        assert_eq!(r.check("a", None, "3"), Err(RouteError::TooLong));
        assert_eq!(r.check("a", None, "2"), Ok(()));
        assert!(matches!(
            r.check("a", None, "c"),
            Err(RouteError::Loop { .. })
        ));
    }

    #[test]
    fn candidates_leave_out_loops_and_say_so() {
        let c = config(&[("a", None), ("b", Some("a")), ("c", None)]);
        let ids = |(hosts, left): (Vec<&Host>, bool)| {
            (hosts.iter().map(|h| h.id.clone()).collect::<Vec<_>>(), left)
        };
        assert_eq!(ids(candidates(&c, None, "a")), (vec!["c".into()], true));
        assert_eq!(
            ids(candidates(&c, None, "c")),
            (vec!["a".into(), "b".into()], false)
        );
        assert_eq!(candidates(&c, None, "").0.len(), 3);
        assert!(candidates(&c, Some("p"), "").0.is_empty());
    }

    #[test]
    fn a_jump_host_with_a_broken_route_can_be_chosen_but_not_used() {
        let c = config(&[("db", None), ("gw", Some("gone"))]);
        let r = Routes::of(&c);
        assert_eq!(r.check("db", None, "gw"), Ok(()));
        assert!(matches!(
            r.jumps_from("db", None, Some("gw")),
            Err(RouteError::Missing { host_id }) if host_id == "gw"
        ));
        assert!(matches!(
            r.check("db", None, "gone"),
            Err(RouteError::Missing { .. })
        ));
    }

    #[test]
    fn deletes_and_moves_name_the_hosts_they_break() {
        let mut c = config(&[("gw", None), ("db", Some("gw")), ("web", Some("gw"))]);
        let names = |hosts: Vec<&Host>| hosts.iter().map(|h| h.id.clone()).collect::<Vec<_>>();
        assert_eq!(names(users_of(&c, &["gw".into()])), ["db", "web"]);
        assert_eq!(names(users_of(&c, &["gw".into(), "db".into()])), ["web"]);
        assert_eq!(names(broken_by_move(&c, "gw", Some("p"))), ["db", "web"]);
        assert_eq!(names(broken_by_move(&c, "db", Some("p"))), ["db"]);
        assert!(broken_by_move(&c, "gw", None).is_empty());

        // A collection holding both ends keeps the link.
        c.nodes
            .push(Node::Collection(crate::config::model::Collection {
                id: "col".into(),
                name: "col".into(),
                project_id: None,
                parent_id: None,
            }));
        for n in &mut c.nodes[..2] {
            n.set_location(None, Some("col".into()));
        }
        assert_eq!(names(broken_by_move(&c, "col", Some("p"))), ["web"]);
    }
}
