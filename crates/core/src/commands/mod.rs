//! Saved commands: create, edit, duplicate, delete, the checks of a draft and the text a
//! terminal gets. A command's text is never put in an error or a log.

mod template;

use std::collections::{HashMap, HashSet};

use crate::config::model::{CommandInput, SavedCommand, Variable, VariableKind};
use crate::config::validate::{MAX_NAME_CHARS, MAX_NODES, same_name};
use crate::config::{ConfigFile, ConfigStore};
use crate::edit::given;
use crate::error::CommandError;
use crate::resolve::required;
use crate::vars::Layers;

use template::{Segment, is_blank, leading_name, segments};

pub(crate) use template::clean_line;
pub use template::{clean, references};

/// Limit of the resolved text.
pub const MAX_RESOLVED_BYTES: usize = 64 * 1024;

type Res<T> = Result<T, CommandError>;

pub fn create(
    store: &ConfigStore,
    project_id: Option<&str>,
    parent_id: Option<&str>,
    input: &CommandInput,
) -> Res<SavedCommand> {
    let project_id = given("projectId", project_id)?;
    let parent_id = given("parentId", parent_id)?;
    Ok(store.create_command(project_id, parent_id, input)?)
}

pub fn update(store: &ConfigStore, command_id: &str, input: &CommandInput) -> Res<SavedCommand> {
    required("commandId", command_id)?;
    Ok(store.update_command(command_id, input)?)
}

pub fn duplicate(store: &ConfigStore, command_id: &str, name: &str) -> Res<SavedCommand> {
    required("commandId", command_id)?;
    Ok(store.duplicate_command(command_id, name)?)
}

pub fn delete(store: &ConfigStore, command_id: &str) -> Res<()> {
    required("commandId", command_id)?;
    store.delete_command(command_id)?;
    Ok(())
}

/// The name of a copy that no sibling of the command uses: `copy(name)`, then `copy_n(name, 2)`,
/// `copy_n(name, 3)`... The name passed is cut when the result would be too long. `None` when
/// the command does not exist.
pub fn free_name(
    config: &ConfigFile,
    command_id: &str,
    copy: impl Fn(&str) -> String,
    copy_n: impl Fn(&str, usize) -> String,
) -> Option<String> {
    let source = config.command(command_id)?;
    let fit = |make: &dyn Fn(&str) -> String| {
        let full = make(&source.name);
        let over = full.chars().count().saturating_sub(MAX_NAME_CHARS);
        if over == 0 {
            return full;
        }
        let keep = source.name.chars().count().saturating_sub(over);
        let cut: String = source.name.chars().take(keep).collect();
        make(cut.trim_end())
    };
    let taken: Vec<&str> = config
        .nodes
        .iter()
        .filter_map(|n| n.as_command())
        .filter(|c| c.project_id == source.project_id && c.parent_id == source.parent_id)
        .map(|c| c.name.as_str())
        .collect();
    std::iter::once(fit(&copy))
        .chain((2..=MAX_NODES + 1).map(|n| fit(&|name| copy_n(name, n))))
        .find(|name| !taken.iter().any(|t| same_name(t, name)))
}

/// What to tell about a draft, as lists of distinct names in the order of the text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Check {
    /// `{{x}}` where x is secret at one level at least: the save is refused.
    pub secret: Vec<String>,
    /// `{{x}}` no level defines.
    pub undefined: Vec<String>,
    /// `${x}` where x is a variable of the app: the shell gets it as it is.
    pub dollar: Vec<String>,
    /// `\{{x}}` where x is a variable of the app: kept as text. Meant in a template, a mistake
    /// in a Windows path such as `C:\{{x}}`.
    pub escaped: Vec<String>,
}

/// Every variable seen from a place, with whether one of its definitions is secret: the global
/// ones and, in a project, its own and those of each environment.
fn seen_from<'a>(config: &'a ConfigFile, project_id: Option<&str>) -> HashMap<&'a str, bool> {
    let mut out: HashMap<&str, bool> = HashMap::new();
    let mut add = |list: &'a [Variable]| {
        for v in list {
            *out.entry(v.name.as_str()).or_default() |= v.kind == VariableKind::Secret;
        }
    };
    add(&config.variables);
    if let Some(project) = project_id.and_then(|id| config.project(id)) {
        add(&project.variables);
        for environment in &project.environments {
            add(&environment.variables);
        }
    }
    out
}

/// The checks of a command of `project_id` (Home: `None`), on its cleaned text.
pub fn check(config: &ConfigFile, project_id: Option<&str>, text: &str) -> Check {
    let text = clean(text);
    let segments = segments(&text);
    let mut dollars = text
        .match_indices("${")
        .filter_map(|(i, open)| leading_name(&text[i + open.len()..], "}"))
        .peekable();
    let mut out = Check::default();
    if dollars.peek().is_none() && segments.iter().all(|s| matches!(s, Segment::Literal(_))) {
        return out;
    }
    let seen = seen_from(config, project_id);
    let (mut used, mut kept) = (HashSet::new(), HashSet::new());
    for segment in segments {
        match segment {
            Segment::Reference(name) if used.insert(name) => match seen.get(name) {
                Some(true) => out.secret.push(name.to_owned()),
                Some(false) => {}
                None => out.undefined.push(name.to_owned()),
            },
            Segment::Escaped(name, _) if seen.contains_key(name) && kept.insert(name) => {
                out.escaped.push(name.to_owned());
            }
            _ => {}
        }
    }
    let mut listed = HashSet::new();
    out.dollar = dollars
        .filter(|name| seen.contains_key(name) && listed.insert(*name))
        .map(str::to_owned)
        .collect();
    out
}

/// What a terminal gets, and shows before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub text: String,
    /// At least 1. Counted on the resolved text: a value can hold line breaks.
    pub lines: usize,
    pub uses_variables: bool,
    /// Variables used whose value is empty or blank, in the order of the text: `rm -rf {{dir}}/*`
    /// is then another command.
    pub empty: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The environment of the terminal, or its host, is gone. Never falls back to the values of
    /// the project: the text could then target the wrong machine.
    EnvironmentDeleted,
    Secret(Vec<String>),
    Missing(Vec<String>),
    /// Longer than [`MAX_RESOLVED_BYTES`].
    TooLong,
}

/// The text of a command for a terminal on `host_id`, whose connection was made under
/// `environment_id`. Variables come from that environment, the host's project, then the global
/// ones, wherever the command is saved.
pub fn resolve(
    config: &ConfigFile,
    host_id: &str,
    environment_id: Option<&str>,
    text: &str,
) -> Result<Resolved, Problem> {
    let text = clean(text);
    let segments = segments(&text);
    let uses_variables = segments.iter().any(|s| matches!(s, Segment::Reference(_)));
    let (mut secret, mut missing, mut empty) = (Vec::new(), Vec::new(), Vec::new());
    let mut parts: Vec<&str> = Vec::with_capacity(segments.len());
    if uses_variables {
        let layers = layers_of(config, host_id, environment_id)?;
        let mut values: HashMap<&str, Option<&str>> = HashMap::new();
        for segment in segments {
            let name = match segment {
                Segment::Literal(literal) | Segment::Escaped(_, literal) => {
                    parts.push(literal);
                    continue;
                }
                Segment::Reference(name) => name,
            };
            let value = values
                .entry(name)
                .or_insert_with(|| match layers.lookup(name) {
                    None => {
                        missing.push(name.to_owned());
                        None
                    }
                    Some((_, v)) if v.kind == VariableKind::Secret => {
                        secret.push(name.to_owned());
                        None
                    }
                    Some((_, v)) => {
                        let value = v.value.as_deref().unwrap_or_default();
                        if is_blank(value) {
                            empty.push(name.to_owned());
                        }
                        Some(value)
                    }
                });
            parts.extend(*value);
        }
    } else {
        parts.extend(segments.iter().map(|s| match s {
            Segment::Literal(part) | Segment::Reference(part) | Segment::Escaped(_, part) => *part,
        }));
    }
    if !secret.is_empty() {
        return Err(Problem::Secret(secret));
    }
    if !missing.is_empty() {
        return Err(Problem::Missing(missing));
    }
    // Measured before anything is built: many references to a long value could ask for far more.
    if parts.iter().map(|p| p.len()).sum::<usize>() > MAX_RESOLVED_BYTES {
        return Err(Problem::TooLong);
    }
    let text = clean(&parts.concat());
    Ok(Resolved {
        lines: text.matches('\n').count() + 1,
        text,
        uses_variables,
        empty,
    })
}

fn layers_of<'a>(
    config: &'a ConfigFile,
    host_id: &str,
    environment_id: Option<&str>,
) -> Result<Layers<'a>, Problem> {
    let host = config.host(host_id).ok_or(Problem::EnvironmentDeleted)?;
    let project = host.project_id.as_deref().and_then(|id| config.project(id));
    let environment = match environment_id {
        None => None,
        Some(id) => Some(
            project
                .and_then(|p| p.environment(id))
                .ok_or(Problem::EnvironmentDeleted)?,
        ),
    };
    Ok(Layers::of(config, project, environment))
}

#[cfg(test)]
mod tests;
