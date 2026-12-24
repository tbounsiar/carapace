//! The "Jump host" field of the host editor: the hosts of the scope it can go through, the
//! resulting route, and why some hosts are not offered.

use carapace_core::config::jump::{self, MAX_JUMPS, Routes};
use carapace_core::config::{Host, Node};
use gpui_kit::assets::IconName;
use gpui_kit::component::form::{Field, field as form_field};
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectItem, SelectState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Entity, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};

use crate::i18n::{t, tf};
use crate::model::AppModel;

pub type Picker = Entity<SelectState<SearchableVec<Choice>>>;

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    /// Empty for a direct connection.
    id: String,
    title: SharedString,
}

impl SelectItem for Choice {
    type Value = String;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &String {
        &self.id
    }
}

/// What the field shows under the select.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    /// The jump hosts by name, the first one connected first.
    jumps: Vec<String>,
    pub missing: bool,
    left_out: bool,
    no_hosts: Option<SharedString>,
}

impl State {
    /// `host_id` is empty for a host not saved yet.
    pub fn of(
        model: &AppModel,
        project_id: Option<&str>,
        host_id: &str,
        jump_host_id: Option<&str>,
    ) -> Self {
        let Some(config) = &model.config else {
            return Self::default();
        };
        let (offered, left_out) = jump::candidates(config, project_id, host_id);
        let jumps = Routes::of(config)
            .jumps_from(host_id, project_id, jump_host_id)
            .unwrap_or_default();
        Self {
            jumps: jumps.iter().map(|h| h.name.clone()).collect(),
            missing: jump_host_id.is_some_and(|id| chosen(model, project_id, id).is_none()),
            left_out,
            no_hosts: (offered.is_empty() && !left_out).then(|| {
                if project_id.is_some() {
                    t("jumpHost.noHosts", "No other hosts in this project")
                } else {
                    t("jumpHost.noHostsHome", "No other hosts in Home")
                }
            }),
        }
    }
}

fn chosen<'a>(model: &'a AppModel, project_id: Option<&str>, id: &str) -> Option<&'a Host> {
    model
        .host(id)
        .filter(|h| h.project_id.as_deref() == project_id)
}

pub fn missing_help() -> SharedString {
    t(
        "jumpHost.missingHelp",
        "The jump host was deleted or moved. Choose another or None.",
    )
}

/// "Gateways / app-gw": the collections of the host, then its name.
fn label(model: &AppModel, host: &Host) -> String {
    let mut parts = vec![host.name.clone()];
    let mut next = host.parent_id.clone();
    while let Some(Node::Collection(c)) = next.as_deref().and_then(|id| model.node(id)) {
        parts.push(c.name.clone());
        next = c.parent_id.clone();
    }
    parts.reverse();
    parts.join(" / ")
}

/// None first, then the hosts that can be chosen by label. The current choice is always listed,
/// so opening the editor never changes it.
fn choices(
    model: &AppModel,
    project_id: Option<&str>,
    host_id: &str,
    current: Option<&str>,
) -> Vec<Choice> {
    let mut hosts: Vec<Choice> = model
        .config
        .iter()
        .flat_map(|c| jump::candidates(c, project_id, host_id).0)
        .chain(current.and_then(|id| chosen(model, project_id, id)))
        .map(|h| Choice {
            id: h.id.clone(),
            title: label(model, h).into(),
        })
        .collect();
    hosts.sort_by_cached_key(|c| (c.title.to_lowercase(), c.id.clone()));
    hosts.dedup();
    let mut out = vec![Choice {
        id: String::new(),
        title: t("jumpHost.none", "None (direct connection)"),
    }];
    if let Some(id) = current.filter(|id| chosen(model, project_id, id).is_none()) {
        out.push(Choice {
            id: id.to_owned(),
            title: t("jumpHost.missing", "Host missing"),
        });
    }
    out.append(&mut hosts);
    out
}

pub fn picker(
    project_id: Option<&str>,
    host_id: &str,
    current: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) -> Picker {
    let items = choices(AppModel::global(cx).read(cx), project_id, host_id, current);
    let value = current.unwrap_or_default().to_owned();
    cx.new(|cx| {
        let mut state =
            SelectState::new(SearchableVec::new(items), None, window, cx).searchable(true);
        state.set_selected_value(&value, window, cx);
        state
    })
}

/// The list after a change of the configuration, on the same choice.
pub fn refresh(
    picker: &Picker,
    project_id: Option<&str>,
    host_id: &str,
    current: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) {
    let items = choices(AppModel::global(cx).read(cx), project_id, host_id, current);
    let value = current.unwrap_or_default().to_owned();
    picker.update(cx, |state, cx| {
        state.set_items(SearchableVec::new(items), window, cx);
        state.set_selected_value(&value, window, cx);
    });
}

/// `name`: the host's name as typed.
pub fn field(picker: &Picker, state: State, name: &str) -> Field {
    let mut route = state.jumps.clone();
    if !route.is_empty() {
        route.push(if name.is_empty() {
            t("jumpHost.thisHost", "this host").to_string()
        } else {
            name.to_owned()
        });
    }
    let route_text = |sep: &str| {
        tf(
            "jumpHost.route",
            "Route: {route}",
            &[("route", &route.join(sep))],
        )
    };
    let shown = (!route.is_empty()).then(|| (route_text(" → "), route_text(", ")));
    let missing = state.missing;
    let note = if missing {
        Some(missing_help())
    } else if state.left_out {
        Some(tf(
            "jumpHost.leftOut",
            "Hosts that would make a loop or a route of more than {max} jump hosts are not listed.",
            &[("max", &MAX_JUMPS.to_string())],
        ))
    } else {
        state.no_hosts
    };
    let label = t("jumpHost.label", "Jump host");
    form_field()
        .label(label.clone())
        .child(
            Select::new(picker)
                .id("host-jump")
                .accessibility_label(label),
        )
        .description_fn(move |_, cx| {
            let danger = cx.theme().danger;
            v_flex()
                .gap_0p5()
                .when_some(shown.clone(), |d, (text, spoken)| {
                    d.child(
                        div()
                            .id("host-jump-route")
.role(gpui_kit::Role::Label)
                            .aria_value(spoken)
                            .child(text),
                    )
                    .child(t(
                        "jumpHost.help",
                        "Connects through this host, which never receives this host's password or key.",
                    ))
                })
                .children(note.clone().map(|note| {
                    h_flex()
                        .id("host-jump-note")
                        .role(gpui_kit::Role::Label)
                        .aria_value(note.clone())
                        .gap_1()
                        .when(missing, |d| {
                            d.text_color(danger)
                                .child(Icon::new(IconName::CircleX).small())
                        })
                        .child(note)
                }))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(jumps: &[(&str, Option<&str>)]) -> AppModel {
        let mut nodes = vec![serde_json::json!({
            "kind": "collection", "id": "c", "name": "Gateways",
            "projectId": null, "parentId": null
        })];
        nodes.extend(jumps.iter().map(|(id, jump)| {
            serde_json::json!({
                "kind": "host", "id": id, "name": id, "projectId": null, "parentId": "c",
                "hostname": "h", "port": "22", "username": "u",
                "auth": { "kind": "agent" }, "jumpHostId": jump
            })
        }));
        AppModel::for_tests(
            serde_json::from_value(serde_json::json!({ "version": 6, "nodes": nodes })).unwrap(),
        )
    }

    fn titles(model: &AppModel, host: &str, current: Option<&str>) -> Vec<String> {
        choices(model, None, host, current)
            .iter()
            .map(|c| c.title.to_string())
            .collect()
    }

    #[test]
    fn the_list_offers_neither_the_host_nor_what_is_behind_it() {
        let m = model(&[("db", Some("gw")), ("gw", None), ("bastion", None)]);
        assert_eq!(
            titles(&m, "gw", None),
            ["None (direct connection)", "Gateways / bastion"]
        );
        assert!(State::of(&m, None, "gw", None).left_out);
        assert_eq!(
            titles(&m, "db", Some("gw")),
            [
                "None (direct connection)",
                "Gateways / bastion",
                "Gateways / gw"
            ]
        );
    }

    #[test]
    fn a_fifth_jump_host_is_not_offered() {
        let m = model(&[
            ("a", None),
            ("b", Some("a")),
            ("c4", Some("b")),
            ("d", Some("c4")),
            ("e", Some("d")),
        ]);
        let offered = titles(&m, "", None);
        assert!(offered.contains(&"Gateways / d".to_owned()));
        assert!(!offered.contains(&"Gateways / e".to_owned()));
        assert_eq!(
            State::of(&m, None, "", Some("d")).jumps,
            ["a", "b", "c4", "d"]
        );
    }

    #[test]
    fn a_missing_jump_host_stays_chosen_and_is_named_missing() {
        let m = model(&[("db", Some("gone"))]);
        assert_eq!(
            titles(&m, "db", Some("gone")),
            ["None (direct connection)", "Host missing"]
        );
        let state = State::of(&m, None, "db", Some("gone"));
        assert!(state.missing && state.jumps.is_empty());
        assert_eq!(state.no_hosts.as_deref(), Some("No other hosts in Home"));
    }

    #[test]
    fn a_loop_in_the_file_shows_no_route() {
        let m = model(&[("a", Some("b")), ("b", Some("a"))]);
        let state = State::of(&m, None, "a", Some("b"));
        assert!(!state.missing && state.jumps.is_empty() && state.left_out);
        assert!(titles(&m, "a", Some("b")).contains(&"Gateways / b".to_owned()));
    }
}
