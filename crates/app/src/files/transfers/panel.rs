//! The transfers of one connection, under its files tab: a bar with the counts, collapsible,
//! and a row per job (newest first) with its progress, cancel and a context menu.

use std::collections::HashSet;

use carapace_core::transfer::{Direction, TransferState, TransferView};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::{
    Context, Entity, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};

use super::{TransferQueue, view};
use crate::files::path::{Side, child_path};
use crate::i18n::{t, tf};
use crate::ui::TransferRow;

/// Asks the files tab to list `dir` in the pane of `side` and select `path` there.
pub struct Reveal {
    pub side: Side,
    pub dir: String,
    pub path: Option<String>,
}

pub struct TransferPanel {
    queue: Entity<TransferQueue>,
    connection_id: Option<String>,
    connected: bool,
    pub expanded: bool,
    seen: HashSet<String>,
}

impl EventEmitter<Reveal> for TransferPanel {}

impl TransferPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let queue = TransferQueue::global(cx);
        cx.observe(&queue, |this, _, cx| this.on_queue(cx)).detach();
        Self {
            queue,
            connection_id: None,
            connected: false,
            expanded: false,
            seen: HashSet::new(),
        }
    }

    pub fn set_connection(&mut self, id: Option<String>, connected: bool, cx: &mut Context<Self>) {
        if self.connection_id != id {
            self.connection_id = id;
            self.seen.clear();
            self.on_queue(cx);
        }
        self.connected = connected;
        cx.notify();
    }

    /// Opens when a job of this connection appears.
    fn on_queue(&mut self, cx: &mut Context<Self>) {
        let Some(id) = &self.connection_id else {
            return;
        };
        let queue = self.queue.read(cx);
        let mut opened = false;
        for job in queue.jobs_of(id) {
            if self.seen.insert(job.id.clone()) && !job.state.finished() {
                opened = true;
            }
        }
        if opened {
            self.expanded = true;
        }
        cx.notify();
    }

    fn jobs(&self, cx: &Context<Self>) -> Vec<TransferView> {
        match &self.connection_id {
            Some(id) => self.queue.read(cx).jobs_of(id).rev().cloned().collect(),
            None => Vec::new(),
        }
    }

    fn row(
        &self,
        ix: usize,
        job: TransferView,
        can_clear: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let queue = self.queue.clone();
        let cancel = (!job.state.finished()).then(|| {
            let id = job.id.clone();
            let queue = queue.clone();
            Button::new(("transfer-cancel", ix))
                .ghost()
                .xsmall()
                .icon(IconName::X)
                .tooltip(tf(
                    "transfers.panel.cancel",
                    "Cancel {name}",
                    &[("name", &job.name)],
                ))
                .on_click(move |_, _, cx| queue.update(cx, |q, cx| q.cancel(&id, cx)))
        });
        let row = TransferRow::new(
            ("transfer-progress", ix),
            view::icon(job.direction),
            job.dest_name.clone(),
        )
        .target(job.target_dir.clone())
        .progress(view::progress(&job))
        .state(view::state_text(&job), view::tone(&job))
        .children(cancel);
        let panel = cx.entity();
        let connected = self.connected;
        div()
            .id(("transfer", ix))
            .child(row)
            .context_menu(move |menu, _, cx| {
                let job = job.clone();
                let upload = job.direction == Direction::Upload;
                let mut menu = menu;
                if !job.state.finished() {
                    let (queue, id) = (queue.clone(), job.id.clone());
                    menu = menu.item(
                        PopupMenuItem::new(t("common.cancel", "Cancel"))
                            .icon(IconName::X)
                            .on_click(move |_, _, cx| queue.update(cx, |q, cx| q.cancel(&id, cx))),
                    );
                } else if job.state != TransferState::Done {
                    let (queue, job) = (queue.clone(), job.clone());
                    menu = menu.item(
                        PopupMenuItem::new(t("transfers.menu.retry", "Retry"))
                            .icon(IconName::RotateCcw)
                            .disabled(!connected)
                            .on_click(move |_, _, cx| {
                                queue.update(cx, |q, cx| {
                                    q.enqueue(
                                        job.connection_id.clone(),
                                        job.direction,
                                        vec![job.source.clone()],
                                        job.target_dir.clone(),
                                        cx,
                                    )
                                })
                            }),
                    );
                }
                let side = if upload { Side::Remote } else { Side::Local };
                let path = queue
                    .read(cx)
                    .written_name(&job)
                    .map(|name| child_path(&job.target_dir, &name, side));
                let dir = job.target_dir.clone();
                let panel = panel.clone();
                menu = menu.item(
                    PopupMenuItem::new(if upload {
                        t("transfers.menu.showRemote", "Show in Remote pane")
                    } else {
                        t("transfers.menu.showLocal", "Show in Local pane")
                    })
                    .icon(IconName::FolderOpen)
                    .disabled(upload && !connected)
                    .on_click(move |_, _, cx| {
                        let reveal = Reveal {
                            side,
                            dir: dir.clone(),
                            path: path.clone(),
                        };
                        panel.update(cx, |_, cx| cx.emit(reveal));
                    }),
                );
                if can_clear {
                    let queue = queue.clone();
                    menu = menu.separator().item(
                        PopupMenuItem::new(t("transfers.panel.clear", "Clear finished"))
                            .icon(IconName::ListX)
                            .on_click(move |_, _, cx| {
                                queue.update(cx, |q, cx| q.clear_finished(cx))
                            }),
                    );
                }
                menu
            })
    }
}

fn count_tag(label: SharedString, count: usize, tag: Tag) -> Option<Tag> {
    (count > 0).then(|| tag.small().child(label))
}

impl Render for TransferPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let jobs = self.jobs(cx);
        let count = |state: TransferState| jobs.iter().filter(|j| j.state == state).count();
        let plural = |key: &'static str, english: &'static str, n: usize| {
            tf(key, english, &[("count", &n.to_string())])
        };
        let (running, waiting, queued, done, failed) = (
            count(TransferState::Running),
            count(TransferState::WaitingConflict),
            count(TransferState::Queued),
            count(TransferState::Done),
            count(TransferState::Failed),
        );
        let can_clear = jobs.iter().any(|j| j.state.finished());
        let tags = [
            count_tag(
                plural(
                    "transfers.panel.running",
                    "{count, plural, other {# running}}",
                    running,
                ),
                running,
                Tag::info(),
            ),
            count_tag(
                plural(
                    "transfers.panel.waiting",
                    "{count, plural, other {# waiting}}",
                    waiting,
                ),
                waiting,
                Tag::warning(),
            ),
            count_tag(
                plural(
                    "transfers.panel.queued",
                    "{count, plural, other {# queued}}",
                    queued,
                ),
                queued,
                Tag::secondary(),
            ),
            count_tag(
                plural(
                    "transfers.panel.done",
                    "{count, plural, other {# done}}",
                    done,
                ),
                done,
                Tag::success(),
            ),
            count_tag(
                plural(
                    "transfers.panel.failed",
                    "{count, plural, other {# failed}}",
                    failed,
                ),
                failed,
                Tag::danger(),
            ),
        ];
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let expanded = self.expanded;
        let bar = div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .child(
                Button::new("transfer-toggle")
                    .ghost()
                    .xsmall()
                    .icon(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronUp
                    })
                    .label(t("transfers.panel.toggle", "Transfers"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.expanded = !this.expanded;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .flex_1()
                    .children(tags.into_iter().flatten()),
            )
            .child(
                Button::new("transfer-clear")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ListX)
                    .label(t("transfers.panel.clear", "Clear finished"))
                    .disabled(!can_clear)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.queue.update(cx, |q, cx| q.clear_finished(cx))
                    })),
            );
        let rows: Vec<_> = jobs
            .into_iter()
            .enumerate()
            .map(|(ix, job)| self.row(ix, job, can_clear, cx).into_any_element())
            .collect();
        div()
            .flex()
            .flex_col()
            .w_full()
            .border_t_1()
            .border_color(border)
            .child(bar)
            .when(expanded, |d| {
                d.child(
                    div()
                        .id("transfer-list")
                        .h_40()
                        .overflow_y_scroll()
                        .when(rows.is_empty(), |d| {
                            d.child(div().p_3().text_sm().text_color(muted).child(t(
                                "transfers.panel.empty",
                                "No transfers yet. Select files and use Upload or Download, or drag them to the other pane.",
                            )))
                        })
                        .children(rows),
                )
            })
    }
}
