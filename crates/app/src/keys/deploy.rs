//! "Deploy to host…": appends a key's public line to `~/.ssh/authorized_keys` on a host. The
//! host is connected first through the usual connect flow (host key and secret prompts).

use std::rc::Rc;

use carapace_core::config::model::AuthMethod;
use carapace_core::config::{HostInput, Node};
use carapace_core::edit;
use carapace_core::key_edit::{self, DeployResult, KeyView};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::searchable_list::{SearchableGroup, SearchableVec};
use gpui_kit::component::select::{Select, SelectItem, SelectState};
use gpui_kit::component::{ActiveTheme as _, IndexPath};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window, div,
};

use crate::backend::BackendExt;
use crate::i18n::{t, tf};
use crate::manage::form_dialog::{self, Closer};
use crate::manage::notify_error;
use crate::model::AppModel;

#[derive(Clone)]
pub struct HostItem {
    id: String,
    label: SharedString,
}

impl SelectItem for HostItem {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &String {
        &self.id
    }
}

/// The host's path inside its scope: `Backend / UI`, or `UI` at the scope's top level.
pub fn target_label(nodes: &[Node], host_id: &str) -> String {
    let mut parts = Vec::new();
    let mut at = nodes.iter().find(|n| n.id() == host_id);
    while let Some(node) = at {
        parts.push(node.name().to_owned());
        at = node
            .parent_id()
            .and_then(|p| nodes.iter().find(|n| n.id() == p));
    }
    parts.reverse();
    parts.join(" / ")
}

fn by_name(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase())
}

/// Home first, then each project with hosts; hosts sorted by name.
pub fn host_groups(model: &AppModel) -> Vec<(SharedString, Vec<HostItem>)> {
    let Some(config) = &model.config else {
        return Vec::new();
    };
    let mut projects: Vec<_> = config.projects.iter().collect();
    projects.sort_by(|a, b| by_name(&a.name, &b.name));
    let scopes = std::iter::once((None, t("common.home", "Home"))).chain(
        projects
            .iter()
            .map(|p| (Some(p.id.as_str()), p.name.clone().into())),
    );
    scopes
        .filter_map(|(project, title)| {
            let mut hosts: Vec<_> = config
                .nodes
                .iter()
                .filter(|n| matches!(n, Node::Host(_)) && n.project_id() == project)
                .collect();
            hosts.sort_by(|a, b| by_name(a.name(), b.name()));
            let items: Vec<HostItem> = hosts
                .into_iter()
                .map(|h| HostItem {
                    id: h.id().to_owned(),
                    label: target_label(&config.nodes, h.id()).into(),
                })
                .collect();
            (!items.is_empty()).then_some((title, items))
        })
        .collect()
}

type HostList = SearchableVec<SearchableGroup<HostItem>>;

pub struct DeployForm {
    key: KeyView,
    host: Entity<SelectState<HostList>>,
    use_key: bool,
    tried: bool,
    busy: bool,
}

impl DeployForm {
    fn new(key: KeyView, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let groups = host_groups(AppModel::global(cx).read(cx));
        let list: HostList = SearchableVec::new(
            groups
                .into_iter()
                .map(|(title, items)| SearchableGroup::new(title).items(items))
                .collect::<Vec<_>>(),
        );
        let host = cx.new(|cx| SelectState::new(list, None::<IndexPath>, window, cx));
        cx.observe(&host, |_, _, cx| cx.notify()).detach();
        Self {
            key,
            host,
            use_key: false,
            tried: false,
            busy: false,
        }
    }

    fn submit(&mut self, closer: &Closer, cx: &mut Context<Self>) {
        self.tried = true;
        cx.notify();
        let Some(host_id) = self.host.read(cx).selected_value().cloned() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        let (key, use_key, closer) = (self.key.clone(), self.use_key, closer.clone());
        cx.spawn(async move |this, cx| {
            let deployed = deploy_to(key, host_id, use_key, closer.window(), cx).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                cx.notify();
                if deployed {
                    closer.close(cx);
                }
            });
        })
        .detach();
    }
}

impl Render for DeployForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let missing = self.tried && self.host.read(cx).selected_value().is_none();
        let this = cx.entity().downgrade();
        let mut host = field().label(t("keys.deploy.host", "Host")).child(
            Select::new(&self.host)
                .placeholder(t("keys.deploy.pickHost", "Pick a host"))
                .empty(|_, _| div().p_2().child(t("keys.deploy.noHosts", "No hosts yet"))),
        );
        if missing {
            host = host.error(t("keys.deploy.pickHost", "Pick a host"));
        }
        v_form()
            .child(field().child(div().text_sm().text_color(muted).child(tf(
                "keys.deploy.intro",
                "Appends the public key of {name} to {file} on the host. You connect first, as usual.",
                &[("name", &self.key.key.name), ("file", "~/.ssh/authorized_keys")],
            ))))
            .child(host)
            .child(
                field()
                    .description(tf(
                        "keys.deploy.useKeyNote",
                        "Sets the host's authentication to this key ({path}).",
                        &[("path", &self.key.key.path)],
                    ))
                    .child(
                        Checkbox::new("deploy-use")
                            .self_start()
                            .label(t("keys.deploy.useKey", "Use this key for the host"))
                            .checked(self.use_key)
                            .on_click(move |checked, _, cx| {
                                let _ = this.update(cx, |f, cx| {
                                    f.use_key = *checked;
                                    cx.notify();
                                });
                            }),
                    ),
            )
    }
}

fn notify(note: Notification, cx: &mut App) {
    if let Some(window) = cx.active_window() {
        let _ = window.update(cx, |_, window, cx| window.push_notification(note, cx));
    }
}

/// What the user is told about a deploy result on `host`.
pub fn result_note(result: DeployResult, host: &str) -> Notification {
    if result.restricted {
        // Only lines with options (command=, restrict...) hold the key: it cannot log in normally.
        return Notification::warning(tf(
            "keys.actions.restrictedText",
            "Key present with restrictions (options) on {host}; not changed. Edit authorized_keys by hand to allow normal logins.",
            &[("host", host)],
        ))
        .title(t("keys.actions.restricted", "Key restricted"));
    }
    if result.added {
        Notification::success(tf(
            "keys.actions.deployedText",
            "Key added to authorized_keys on {host}",
            &[("host", host)],
        ))
        .title(t("keys.actions.deployed", "Key deployed"))
    } else {
        Notification::info(tf(
            "keys.actions.presentText",
            "Key already present on {host}",
            &[("host", host)],
        ))
        .title(t("keys.actions.nothingToDo", "Nothing to do"))
    }
}

/// Connects through the usual prompts when needed; `true` once the key is on the host.
async fn deploy_to(
    key: KeyView,
    host_id: String,
    use_key: bool,
    window: gpui_kit::AnyWindowHandle,
    cx: &mut gpui_kit::AsyncApp,
) -> bool {
    let failed = || t("keys.actions.deployFailed", "Deploy failed");
    let connecting = window.update(cx, |_, window, cx| {
        let model = AppModel::global(cx);
        let model = model.read(cx);
        let host = model.host(&host_id)?;
        let label = model
            .config
            .as_ref()
            .map(|c| target_label(&c.nodes, &host_id))
            .unwrap_or_else(|| host.name.clone());
        let host = host.clone();
        let env = model.active_environment(&host_id);
        Some((
            crate::connect::connect(host_id.clone(), env, window, cx),
            label,
            host,
        ))
    });
    let Ok(Some((connecting, label, host))) = connecting else {
        cx.update(|cx| {
            notify(
                Notification::error(t("keys.actions.hostGone", "The host no longer exists."))
                    .title(failed()),
                cx,
            )
        });
        return false;
    };
    // The connect flow tells the user why it failed.
    let Ok(info) = connecting.await else {
        return false;
    };
    let run = cx.update(|cx| {
        let b = cx.backend();
        let (store, ssh, sftp) = (b.store.clone(), b.ssh.clone(), b.sftp.clone());
        let key_id = key.key.id.clone();
        let run = b.spawn(async move {
            key_edit::deploy(&store, &ssh, &sftp, &info.connection_id, &key_id).await
        });
        cx.spawn(async move |_| run.await)
    });
    let result = run.await.unwrap_or_else(|| Err(super::stopped()));
    let result = match result {
        Ok(r) => r,
        Err(e) => {
            cx.update(|cx| notify_error(failed(), &e, cx));
            return false;
        }
    };
    cx.update(|cx| notify(result_note(result, &label), cx));
    if use_key && !result.restricted {
        let input = HostInput {
            name: host.name.clone(),
            hostname: host.hostname.clone(),
            port: host.port.clone(),
            username: host.username.clone(),
            auth: AuthMethod::Key {
                key_path: key.key.path.clone(),
                passphrase: None,
            },
            jump_host_id: host.jump_host_id.clone(),
        };
        cx.update(|cx| {
            let b = cx.backend();
            let (store, secrets) = (b.store.clone(), b.secrets.clone());
            let id = host_id.clone();
            crate::manage::apply(
                t("keys.actions.hostNotUpdated", "Host not updated"),
                async move { edit::update_host(&store, &secrets, &id, &input).map(|_| ()) },
                cx,
            );
        });
    }
    true
}

pub fn open(key: KeyView, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| DeployForm::new(key, window, cx));
    let focus = form.read(cx).host.focus_handle(cx);
    let submit: form_dialog::Submit = {
        let form = form.clone();
        Rc::new(move |closer: &Closer, cx: &mut App| {
            form.update(cx, |f, cx| f.submit(closer, cx));
        })
    };
    form_dialog::open(
        form_dialog::Spec {
            title: t("keys.actions.deployTitle", "Deploy public key"),
            submit_label: t("keys.deploy.submit", "Deploy"),
            danger: false,
        },
        form,
        focus,
        submit,
        window,
        cx,
    );
}

#[cfg(test)]
mod tests {
    use carapace_core::config::Host;
    use carapace_core::config::model::Collection;

    use super::*;

    fn collection(id: &str, name: &str, parent: Option<&str>) -> Node {
        Node::Collection(Collection {
            id: id.into(),
            name: name.into(),
            project_id: None,
            parent_id: parent.map(str::to_owned),
        })
    }

    #[test]
    fn labels_follow_the_collections_of_the_scope() {
        let host = Node::Host(Host {
            id: "h".into(),
            name: "UI".into(),
            project_id: None,
            parent_id: Some("c2".into()),
            hostname: "x".into(),
            port: "22".into(),
            username: "u".into(),
            auth: AuthMethod::Agent,
            jump_host_id: None,
            tunnels: Vec::new(),
        });
        let nodes = vec![
            collection("c1", "Backend", None),
            collection("c2", "Web", Some("c1")),
            host,
        ];
        assert_eq!(target_label(&nodes, "h"), "Backend / Web / UI");
        assert_eq!(target_label(&nodes, "c1"), "Backend");
    }
}
