//! Export of the user's data to a file and import of one: the pickers, the export dialog, and
//! the import preview with its result and undo. Also the imports of requests and of SSH hosts.

mod export;
mod http_import;
mod import;
mod ssh_config_import;

use std::path::PathBuf;

use carapace_core::data_transfer::plan::ItemKind;
use carapace_core::error::CommandError;
#[cfg(not(feature = "e2e-pickers"))]
use gpui_kit::PathPromptOptions;
use gpui_kit::{App, SharedString};

use crate::i18n::{error_text, t, tf};
use crate::ui::{notice, notify};

pub use export::open as export_data;
pub use http_import::{import_curl, import_postman};
pub use import::start as import_data;
pub use ssh_config_import::{init, menu_item as import_ssh_config_item};

fn notify_error(title: SharedString, e: &CommandError, cx: &mut App) {
    notify(notice::error(error_text(e)).title(title), cx);
}

/// Documents when it exists, else the home folder.
#[cfg(not(feature = "e2e-pickers"))]
fn start_dir() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    let documents = home.join("Documents");
    if documents.is_dir() { documents } else { home }
}

/// Debug end-to-end builds skip the native dialogs: `CARAPACE_E2E_PICKED_FILE` is the answer
/// (unset or empty = cancelled).
#[cfg(feature = "e2e-pickers")]
fn e2e_pick() -> Option<PathBuf> {
    std::env::var_os("CARAPACE_E2E_PICKED_FILE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The save dialog; `then` gets `None` when cancelled.
fn pick_save(
    suggested: String,
    then: impl FnOnce(Option<PathBuf>, &mut App) + 'static,
    cx: &mut App,
) {
    #[cfg(feature = "e2e-pickers")]
    {
        let _ = suggested;
        then(e2e_pick(), cx);
    }
    #[cfg(not(feature = "e2e-pickers"))]
    {
        let picked = cx.prompt_for_new_path(&start_dir(), Some(&suggested));
        cx.spawn(async move |cx| {
            let path = picked.await.ok().and_then(Result::ok).flatten();
            cx.update(|cx| then(path, cx));
        })
        .detach();
    }
}

/// The open dialog; `then` gets `None` when cancelled.
fn pick_open(
    prompt: SharedString,
    then: impl FnOnce(Option<PathBuf>, &mut App) + 'static,
    cx: &mut App,
) {
    #[cfg(feature = "e2e-pickers")]
    {
        let _ = prompt;
        then(e2e_pick(), cx);
    }
    #[cfg(not(feature = "e2e-pickers"))]
    {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt),
        });
        cx.spawn(async move |cx| {
            let path = picked
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|paths| paths.into_iter().next());
            cx.update(|cx| then(path, cx));
        })
        .detach();
    }
}

/// "3 hosts", "1 SSH key".
fn count_text(kind: ItemKind, n: usize) -> SharedString {
    let n = n.to_string();
    let args = [("count", n.as_str())];
    match kind {
        ItemKind::Project => tf(
            "dataTransfer.count.project",
            "{count, plural, one {# project} other {# projects}}",
            &args,
        ),
        ItemKind::Environment => tf(
            "dataTransfer.count.environment",
            "{count, plural, one {# environment} other {# environments}}",
            &args,
        ),
        ItemKind::Collection => tf(
            "dataTransfer.count.collection",
            "{count, plural, one {# collection} other {# collections}}",
            &args,
        ),
        ItemKind::Host => tf(
            "dataTransfer.count.host",
            "{count, plural, one {# host} other {# hosts}}",
            &args,
        ),
        ItemKind::Request => tf(
            "dataTransfer.count.request",
            "{count, plural, one {# request} other {# requests}}",
            &args,
        ),
        ItemKind::Command => tf(
            "dataTransfer.count.command",
            "{count, plural, one {# command} other {# commands}}",
            &args,
        ),
        ItemKind::Variable => tf(
            "dataTransfer.count.variable",
            "{count, plural, one {# variable} other {# variables}}",
            &args,
        ),
        ItemKind::Key => tf(
            "dataTransfer.count.key",
            "{count, plural, one {# SSH key} other {# SSH keys}}",
            &args,
        ),
    }
}

fn kind_label(kind: ItemKind) -> SharedString {
    match kind {
        ItemKind::Project => t("dataTransfer.kinds.project", "Projects"),
        ItemKind::Environment => t("dataTransfer.kinds.environment", "Environments"),
        ItemKind::Collection => t("dataTransfer.kinds.collection", "Collections"),
        ItemKind::Host => t("dataTransfer.kinds.host", "Hosts"),
        ItemKind::Request => t("dataTransfer.kinds.request", "Requests"),
        ItemKind::Command => t("dataTransfer.kinds.command", "Commands"),
        ItemKind::Variable => t("dataTransfer.kinds.variable", "Variables"),
        ItemKind::Key => t("dataTransfer.kinds.key", "SSH keys"),
    }
}

/// "a, b and c".
fn join(parts: &[SharedString]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.to_string(),
        [head @ .., last] => {
            let head = head
                .iter()
                .map(SharedString::as_ref)
                .collect::<Vec<&str>>()
                .join(", ");
            tf(
                "dataTransfer.and",
                "{head} and {last}",
                &[("head", &head), ("last", last)],
            )
            .to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_read_as_sentences() {
        assert_eq!(join(&[]), "");
        assert_eq!(join(&["a".into()]), "a");
        assert_eq!(join(&["a".into(), "b".into(), "c".into()]), "a, b and c");
        assert_eq!(count_text(ItemKind::Host, 1), "1 host");
        assert_eq!(count_text(ItemKind::Key, 2), "2 SSH keys");
    }
}
