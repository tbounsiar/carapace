//! The registered keys as the screens show them, read from the core with their keychain and
//! file state. Reloaded after every key action.

use carapace_core::error::CommandError;
use carapace_core::key_edit::{self, FoundKey, KeyView};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};

use crate::backend::BackendExt;

pub struct KeyStore {
    pub keys: Vec<KeyView>,
    /// Unregistered private keys of the keys folder or of hosts, offered for import.
    pub found: Vec<FoundKey>,
    /// Set when the last load failed, so an empty list is not shown as "no keys".
    pub error: Option<CommandError>,
    pub loading: bool,
    pub loaded: bool,
    /// The read in progress. A newer one replaces it, so an older list never lands last.
    read: Option<Task<()>>,
}

struct GlobalKeys(Entity<KeyStore>);

impl Global for GlobalKeys {}

impl KeyStore {
    /// The store, created on first use with its first read started.
    pub fn global(cx: &mut App) -> Entity<KeyStore> {
        if let Some(g) = cx.try_global::<GlobalKeys>() {
            return g.0.clone();
        }
        let store = cx.new(|_| KeyStore {
            keys: Vec::new(),
            found: Vec::new(),
            error: None,
            loading: false,
            loaded: false,
            read: None,
        });
        cx.set_global(GlobalKeys(store.clone()));
        store.update(cx, |s, cx| s.reload(cx));
        store
    }

    pub fn names(&self) -> Vec<String> {
        self.keys.iter().map(|k| k.key.name.clone()).collect()
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let backend = cx.backend();
        let (store, secrets) = (backend.store.clone(), backend.secrets.clone());
        let read = backend.blocking(move || {
            // A failed scan only hides the suggestions; the list itself is what must load.
            key_edit::list(&store, &secrets).map(|keys| {
                let found = key_edit::found(&store).unwrap_or_else(|e| {
                    // The code only: the message may name a path.
                    log::warn!("keys folder scan failed: {}", e.code);
                    Vec::new()
                });
                (keys, found)
            })
        });
        self.loading = true;
        cx.notify();
        self.read = Some(cx.spawn(async move |this, cx| {
            let result = read.await.unwrap_or_else(|| {
                Err(CommandError::new(
                    "unknown",
                    "the operation stopped before it finished",
                ))
            });
            let _ = this.update(cx, |s, cx| {
                s.loading = false;
                match result {
                    Ok((keys, found)) => {
                        s.keys = keys;
                        s.found = found;
                        s.error = None;
                        s.loaded = true;
                    }
                    Err(e) => s.error = Some(e),
                }
                cx.notify();
            });
        }));
    }
}

/// Reloads the list, when it was ever read.
pub fn refresh(cx: &mut App) {
    if let Some(g) = cx.try_global::<GlobalKeys>() {
        g.0.clone().update(cx, |s, cx| s.reload(cx));
    }
}
