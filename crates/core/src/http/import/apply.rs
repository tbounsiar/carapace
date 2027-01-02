//! Writing an [`Imported`] into the store and the keychain.

use secrecy::{ExposeSecret, SecretString};

use super::{Imported, VarState};
use crate::config::{ConfigFile, ConfigStore, Node, Variable, VariableKind, VariableScope};
use crate::edit::{VariableInput, save_variables_over};
use crate::error::CommandError;
use crate::secrets::{SecretStore, fits_keychain};

#[derive(Debug, Clone, Copy)]
pub struct ApplyOptions {
    /// Add the variables of the import (plain ones with their values, secret ones empty).
    pub variables: bool,
    /// Store the literal credentials found in the source in the keychain. Needs `variables`.
    pub credentials: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Applied {
    pub requests: usize,
    pub collections: usize,
    pub variables: usize,
    pub credentials: usize,
    /// Credentials too long for the keychain, left empty.
    pub credentials_too_long: usize,
    /// The first request created, in tree order.
    pub first_request: Option<String>,
}

/// The variables of the scope a location belongs to: its project's, else the global ones.
pub fn scope_variables(config: &ConfigFile, project_id: Option<&str>) -> Vec<Variable> {
    match project_id.and_then(|p| config.project(p)) {
        Some(project) => project.variables.clone(),
        None => config.variables.clone(),
    }
}

/// Variables first, then the tree in one write. A failure after the variables leaves them in
/// place; nothing refers to them yet.
pub fn apply(
    store: &ConfigStore,
    secrets: &SecretStore,
    project_id: Option<&str>,
    parent_id: Option<&str>,
    imported: &Imported,
    options: ApplyOptions,
) -> Result<Applied, CommandError> {
    let mut done = Applied::default();
    if options.variables && imported.new_variables() > 0 {
        let scope = match project_id {
            Some(id) => VariableScope::Project {
                project_id: id.to_owned(),
            },
            None => VariableScope::Global,
        };
        let config = store.snapshot()?;
        let existing = scope_variables(&config, project_id);
        let mut inputs: Vec<VariableInput> = existing
            .iter()
            .cloned()
            .map(|v| VariableInput {
                name: v.name,
                kind: v.kind,
                value: v.value,
                secret_value: None,
            })
            .collect();
        for v in imported
            .variables
            .iter()
            .filter(|v| v.state == VarState::New)
        {
            let secret_value = match (&v.secret, v.kind) {
                (Some(s), VariableKind::Secret) if options.credentials => {
                    let value = SecretString::from(s.expose_secret().to_owned());
                    if fits_keychain(&value) {
                        done.credentials += 1;
                        Some(value)
                    } else {
                        done.credentials_too_long += 1;
                        None
                    }
                }
                _ => None,
            };
            inputs.push(VariableInput {
                name: v.name.clone(),
                kind: v.kind,
                value: v.value.clone(),
                secret_value,
            });
            done.variables += 1;
        }
        save_variables_over(store, secrets, &scope, &existing, inputs)?;
    }
    let created: Vec<Node> = store.add_tree(project_id, parent_id, &imported.tree)?;
    for node in &created {
        match node {
            Node::Collection(_) => done.collections += 1,
            Node::Request(r) => {
                done.requests += 1;
                done.first_request.get_or_insert_with(|| r.id.clone());
            }
            Node::Host(_) | Node::Command(_) => {}
        }
    }
    Ok(done)
}
