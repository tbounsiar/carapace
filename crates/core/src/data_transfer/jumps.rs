//! Jump hosts in an import: the routes before and after it, the hosts left without their jump
//! host, and the loops and too long routes it would cause.

use std::collections::{HashMap, HashSet};

use crate::config::jump::MAX_JUMPS;
use crate::config::model::{ConfigFile, Host, Node};
use crate::text::Text;

/// Names listed in one message; the rest is counted.
const MAX_LISTED: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Direct,
    Missing,
    Loop,
    /// The walk stopped at its limit.
    Cut,
}

enum Next<'a> {
    Direct,
    Missing,
    Host(&'a Host),
}

pub(super) struct Links<'a> {
    hosts: HashMap<&'a str, &'a Host>,
}

impl<'a> Links<'a> {
    pub(super) fn of(cfg: &'a ConfigFile) -> Self {
        Self {
            hosts: cfg
                .nodes
                .iter()
                .filter_map(Node::as_host)
                .map(|h| (h.id.as_str(), h))
                .collect(),
        }
    }

    fn next(&self, h: &Host) -> Next<'a> {
        let Some(id) = h.jump_host_id.as_deref() else {
            return Next::Direct;
        };
        match self.hosts.get(id) {
            Some(j) if j.project_id == h.project_id => Next::Host(j),
            _ => Next::Missing,
        }
    }

    /// The jump host of `h`, `None` when it is missing or `h` connects directly.
    pub(super) fn jump_of(&self, h: &Host) -> Option<&'a Host> {
        match self.next(h) {
            Next::Host(j) => Some(j),
            Next::Direct | Next::Missing => None,
        }
    }

    pub(super) fn is_missing(&self, h: &Host) -> bool {
        matches!(self.next(h), Next::Missing)
    }

    /// `h`, then its jump hosts from the nearest one; at most `limit` jump hosts. With
    /// `End::Loop` the last host is the one the walk came back to.
    fn walk(&self, h: &'a Host, limit: usize) -> (Vec<&'a Host>, End) {
        let mut seen: HashSet<&str> = HashSet::from([h.id.as_str()]);
        let mut out = vec![h];
        let mut at = h;
        loop {
            match self.next(at) {
                Next::Direct => return (out, End::Direct),
                Next::Missing => return (out, End::Missing),
                Next::Host(_) if out.len() > limit => return (out, End::Cut),
                Next::Host(j) => {
                    out.push(j);
                    if !seen.insert(j.id.as_str()) {
                        return (out, End::Loop);
                    }
                    at = j;
                }
            }
        }
    }

    /// The jump hosts of `h` in connect order, `None` when connecting is refused.
    pub(super) fn route(&self, h: &'a Host) -> Option<Vec<&'a Host>> {
        let (mut path, end) = self.walk(h, MAX_JUMPS);
        if end != End::Direct {
            return None;
        }
        path.reverse();
        path.pop();
        Some(path)
    }

    /// Whether every step of `path` is already the one the same host takes here.
    fn has_all(&self, path: &[&Host]) -> bool {
        path.windows(2).all(|step| {
            self.hosts
                .get(step[0].id.as_str())
                .and_then(|h| self.jump_of(h))
                .is_some_and(|j| j.id == step[1].id)
        })
    }
}

fn listed(names: &[&str]) -> String {
    let shown = names[..names.len().min(MAX_LISTED)].join(", ");
    if names.len() > MAX_LISTED {
        format!("{shown}, …")
    } else {
        shown
    }
}

/// The first loop and the too long routes of `after` that `before` does not have. A broken
/// route made only of steps that exist here is not the import's doing. The search stops as soon
/// as the message is full, so a crafted chain of thousands of hosts is not walked from each one.
pub(super) fn blocking(before: &ConfigFile, after: &ConfigFile) -> Vec<Text> {
    let (old, new) = (Links::of(before), Links::of(after));
    let mut long: Vec<&str> = Vec::new();
    let mut looping: Option<Vec<&str>> = None;
    for h in after.nodes.iter().filter_map(Node::as_host) {
        let (path, end) = new.walk(h, usize::MAX);
        let broken = end == End::Loop || path.len() > MAX_JUMPS + 1;
        if !broken || old.has_all(&path) {
            continue;
        }
        if end == End::Loop {
            let back_to = path[path.len() - 1].id.as_str();
            looping = Some(
                path[..path.len() - 1]
                    .iter()
                    .skip_while(|h| h.id != back_to)
                    .map(|h| h.name.as_str())
                    .collect(),
            );
            break;
        }
        long.push(&h.name);
        if long.len() > MAX_LISTED {
            break;
        }
    }
    let mut out = Vec::new();
    if let Some(names) = looping {
        out.push(crate::text!(
            "errors.dataTransfer.jumpLoop",
            "these hosts would connect through each other: {names}",
            names = listed(&names)
        ));
    }
    if !long.is_empty() {
        out.push(crate::text!(
            "errors.dataTransfer.jumpLong",
            "the route of {names} would have more than {max} jump hosts",
            names = listed(&long),
            max = MAX_JUMPS
        ));
    }
    out
}

#[cfg(test)]
#[path = "jumps_tests.rs"]
mod tests;
