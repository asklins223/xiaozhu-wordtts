use std::sync::Arc;
use std::time::Instant;

use gpui::{
    AnyElement, Context, Div, FontWeight, ObjectFit, ParentElement, Pixels, Stateful, Styled,
    Window, div, img, prelude::*, px,
};
use wordtts_protocol::{
    GROUP_DISCOURSE_READING, GROUP_SENTENCE_READING, ReviewCounts, ReviewFigure,
    ReviewFigureContent, ReviewGroup, ReviewIssue, ReviewKind, SourceSpan, Stage,
};

use crate::Desktop;
use crate::components::document_mark;
use crate::components::material::{Surface, surface};
use crate::components::motion::{revealing, translated};
use crate::components::{Icon, Palette, Tone, caption, disclosure_arrow, icon, title};
use crate::review::{FigureAsset, ReviewModel};

use super::{row_with_disclosure, row_with_icon};

mod compare;
mod motion;
mod page;
mod question;
mod reading;
mod sheet;
mod source;

pub(super) use motion::ReviewPaperMotion;
use motion::{ReviewMode, ReviewPanelSnapshot};

fn audio_line(body: Div, tag: Option<AnyElement>) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(8.))
        .child(body)
        .children(tag.map(|tag| div().flex_none().pt(px(2.)).child(tag)))
}

fn room(width: f32) -> f32 {
    ((width - 660.) / 292.).clamp(0., 1.)
}

impl Desktop {
    fn can_browse_paper(&self) -> bool {
        self.overlay.is_none()
    }

    pub(super) fn review_workspace(
        &mut self,
        viewport_width: f32,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let model = self.review.model.clone().unwrap();
        let compact = viewport_width < 800.;
        let has_entry = self.review.entry_open && self.workflow_input().is_some();
        let source_open = self.review.source_open;
        let show_audio = matches!(self.visible_stage(), Stage::Ready | Stage::Accepted);
        let mode = if has_entry {
            ReviewMode::Entry
        } else if self.review.audio_open && show_audio {
            ReviewMode::Audio
        } else if source_open {
            ReviewMode::Source
        } else {
            ReviewMode::Result
        };
        let inset = 12. + 16. * room(viewport_width);
        let target_width = (viewport_width - 2. * inset).min(if mode == ReviewMode::Source {
            1240.
        } else {
            952.
        });
        let now = Instant::now();
        if self.view_motion.split.resizing {
            self.view_motion
                .review_paper
                .follow_split(target_width, now);
        }
        let frame = self.view_motion.review_paper.sample(
            self.job.as_ref().unwrap().id,
            mode,
            target_width,
            !self.appearance.reduced_motion && !cx.reduce_motion() && !self.keyboard_focus,
            now,
        );
        if frame.moving {
            window.request_animation_frame();
        }
        let width = frame.width;
        let stage = self.visible_stage();
        let active =
            self.overlay.is_none() && self.busy.is_none() && self.workflow.allows_manual_changes();
        let flow = self.flow_entry(palette, cx);
        let action = match stage {
            Stage::Draft | Stage::Failed => None,
            Stage::Ready => Some(
                self.control(
                    "adjust-voice",
                    "调整朗读",
                    Tone::Quiet,
                    active,
                    palette,
                    cx,
                    |this, window, cx| this.adjust(window, cx),
                )
                .h(px(30.))
                .rounded_full(),
            ),
            _ => None,
        };
        let progress = (stage == Stage::Generating).then(|| self.generating(palette, window));
        let delivery = (stage == Stage::Accepted && mode != ReviewMode::Entry)
            .then(|| self.delivery_panel(palette));
        let mode_bar = self.review_mode_bar(palette, cx);
        let saved = ReviewPanelSnapshot::capture(self, mode);
        let saved_player = self.player.clone();
        let has_outgoing = frame.outgoing.is_some();
        let outgoing_paper = frame.outgoing.map(|(snapshot, opacity)| {
            snapshot.apply(self);
            let paper =
                self.review_paper(snapshot.mode, &model, width, compact, palette, window, cx);
            saved.restore(self);
            self.player = saved_player;
            (paper, opacity)
        });
        let current_paper = self.review_paper(mode, &model, width, compact, palette, window, cx);
        self.view_motion.review_paper.finish(saved);
        let incoming_offset = frame.direction * (1. - frame.incoming_opacity) * 12.;
        let paper = div()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .children(outgoing_paper.map(|(paper, opacity)| {
                let offset = -frame.direction * (1. - opacity) * 8.;
                div()
                    .id("review-paper-outgoing")
                    .absolute()
                    .inset_0()
                    .flex()
                    .opacity(opacity)
                    .child(translated(paper, gpui::point(px(offset), px(0.))))
            }))
            .child(
                div()
                    .id("review-paper-current")
                    .absolute()
                    .inset_0()
                    .flex()
                    .opacity(frame.incoming_opacity)
                    .when(has_outgoing, |layer| layer.occlude())
                    .child(translated(
                        current_paper,
                        gpui::point(px(incoming_offset), px(0.)),
                    )),
            );
        let accessory = progress.or(delivery).map(|panel| {
            surface(Surface::Dock, palette)
                .p(px(12.))
                .flex_none()
                .child(panel)
        });
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .justify_center()
            .px(px(inset))
            .pb(px(12.))
            .child(
                div()
                    .size_full()
                    .max_w(px(width))
                    .flex()
                    .flex_col()
                    .gap(px(9.))
                    .child(
                        div()
                            .h(px(36.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(7.))
                            .child(mode_bar)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .children(action)
                                    .child(flow),
                            ),
                    )
                    .children(accessory)
                    .child(paper),
            )
            .into_any_element()
    }

    fn review_paper(
        &mut self,
        mode: ReviewMode,
        model: &ReviewModel,
        width: f32,
        compact: bool,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        match mode {
            ReviewMode::Entry => self.review_input_view(compact, palette, cx),
            ReviewMode::Audio => self.audio_review(palette, cx),
            ReviewMode::Source
                if self.review.layout_status().is_none() && model.has_source_layout() =>
            {
                // The comparison must not jump from horizontal to vertical mid-slide.
                self.comparison(
                    model,
                    width,
                    window.viewport_size().width < px(800.),
                    palette,
                    window,
                    cx,
                )
            }
            _ => {
                let comparing = mode == ReviewMode::Source;
                let header = self.review_header(model, room(width), palette, cx);
                let directory =
                    (!comparing).then(|| self.review_directory(model, room(width), palette, cx));
                let player = (!comparing && (self.loading_audio || self.player.is_some()))
                    .then(|| self.scrubber(palette, cx))
                    .flatten();
                let scroll_inset = player.as_ref().map_or(px(0.), |dock| dock.scroll_inset);
                let detail = self.review_detail(model, width, comparing, scroll_inset, palette, cx);
                surface(Surface::Paper, palette)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .p(px(19. + 7. * room(width)))
                    .child(header)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .gap(px(16. + 13. * room(width)))
                            .children(directory)
                            .child(detail),
                    )
                    .children(player.map(|dock| dock.element))
            }
        }
    }

    fn review_header(
        &mut self,
        model: &ReviewModel,
        space: f32,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let document = &model.document;
        let paper = document.kind == ReviewKind::Paper;
        let suite = paper
            .then(|| self.review.path.first().copied().unwrap_or_default())
            .and_then(|index| document.groups.get(index));
        let counts = suite.map_or_else(|| document.counts(), |suite| suite.counts(document.kind));
        let major_count = suite.map_or(document.groups.len(), |root| root.groups.len());
        let metadata = if suite.is_some_and(|suite| is_practice(suite, &counts)) {
            vec![format!("{} 份朗读稿", counts.materials)]
        } else {
            review_summary(document.kind, &counts, major_count)
        };
        let title_text = self.job.as_ref().unwrap().manuscript.title.clone();
        let kind = match document.kind {
            ReviewKind::Paper => "试卷",
            ReviewKind::Textbook => "课文",
            ReviewKind::Vocabulary => "词表",
        };
        let roles = self.review.role_count;
        let analysis = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(document_mark::mark(palette.selected_text, 14.))
            .child(
                caption(format!("已识别{kind}"), palette.selected_text)
                    .font_weight(FontWeight::MEDIUM),
            )
            .when(roles > 0, |row| {
                row.child(caption(
                    format!("·  全文 {roles} 个朗读角色"),
                    palette.muted,
                ))
            });
        let scope_picker = (paper && document.groups.len() > 1).then(|| {
            let scope = self.review.path.first().copied();
            div().flex().flex_wrap().gap(px(5.)).children(
                document
                    .groups
                    .iter()
                    .enumerate()
                    .map(|(index, root)| {
                        let count = root.counts(document.kind);
                        let label = format!(
                            "{} · {} {}",
                            root.title,
                            count.entries,
                            if is_practice(root, &count) {
                                "稿"
                            } else {
                                "题"
                            }
                        );
                        self.control(
                            &format!("review-suite-{index}"),
                            div().truncate().child(label),
                            if Some(index) == scope {
                                Tone::Selected
                            } else {
                                Tone::Quiet
                            },
                            self.can_browse_paper(),
                            palette,
                            cx,
                            move |this, _, cx| this.review_group(vec![index], cx),
                        )
                        .h(px(29.))
                        .max_w_full()
                        .rounded_full()
                    })
                    .collect::<Vec<_>>(),
            )
        });
        let mut issues: Vec<_> = document
            .issues
            .iter()
            .filter(|issue| {
                issue.kind == wordtts_protocol::ReviewIssueKind::MissingPaperSection
                    || suite.and_then(|suite| suite.source).is_none_or(|span| {
                        issue
                            .source
                            .is_none_or(|location| span.contains(location.first))
                    })
            })
            .collect();
        issues.sort_by_key(|issue| {
            issue.kind != wordtts_protocol::ReviewIssueKind::MissingPaperSection
        });
        let issue_list = if let [issue] = issues.as_slice() {
            Some(div().child(self.review_issue(issue, palette, cx)))
        } else if !issues.is_empty() {
            let expanded = self.review.issues_open;
            let reveal = self.reveal("review-issues-list", expanded);
            Some(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        self.control(
                            "review-issues",
                            row_with_disclosure(
                                if document.paper_input_issue().is_some() {
                                    format!("有大题无法录入 · {} 处待核对", issues.len())
                                } else {
                                    format!("{} 处待核对", issues.len())
                                },
                                reveal.progress,
                                palette.warning,
                            ),
                            if expanded {
                                Tone::Selected
                            } else {
                                Tone::Quiet
                            },
                            self.can_browse_paper(),
                            palette,
                            cx,
                            |this, _, _| this.review.issues_open = !this.review.issues_open,
                        )
                        .h(px(26.))
                        .px(px(5.))
                        .justify_start()
                        .max_w_full(),
                    )
                    .when(reveal.visible(), |pane| {
                        pane.child(revealing(
                            div()
                                .id("review-issue-list")
                                .overflow_y_scroll()
                                .max_h(px(83.))
                                .children(
                                    issues
                                        .into_iter()
                                        .map(|issue| self.review_issue(issue, palette, cx))
                                        .collect::<Vec<_>>(),
                                ),
                            reveal,
                            4.,
                        ))
                    }),
            )
        } else {
            None
        };
        div()
            .w_full()
            .min_w_0()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pb(px(15.))
            .child(analysis)
            .child(
                title(title_text, 23. + 5. * space)
                    .w_full()
                    .line_height(px(29. + 5. * space))
                    .line_clamp(2),
            )
            .children(scope_picker)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(13.))
                    .gap_y(px(3.))
                    .children(
                        metadata
                            .into_iter()
                            .map(|label| caption(label, palette.muted)),
                    ),
            )
            .children(issue_list)
    }

    fn review_issue(
        &mut self,
        issue: &ReviewIssue,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = issue.entry_id;
        let source = issue.source;
        self.control(
            &format!(
                "review-issue-{}-{}",
                source.map_or(0, |s| s.first),
                issue.message
            ),
            div()
                .truncate()
                .text_color(palette.warning)
                .child(source.map_or_else(
                    || issue.message.clone(),
                    |s| format!("{} · 查看原文 {}–{} 段", issue.message, s.first, s.last),
                )),
            Tone::Quiet,
            self.can_browse_paper(),
            palette,
            cx,
            move |this, _, cx| {
                if let Some(id) = id {
                    this.review_entry(id, cx);
                }
                if let Some(source) = source {
                    this.show_review_source(Some(source), cx);
                }
                this.review.issues_open = false;
            },
        )
        .max_w_full()
        .px(px(5.))
        .h(px(26.))
        .justify_start()
    }

    fn review_directory(
        &mut self,
        model: &ReviewModel,
        space: f32,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let kind = model.document.kind;
        let path = self.review.path.clone();
        let mut entries = Vec::new();
        if kind == ReviewKind::Paper {
            if let Some(index) = path.first().copied()
                && let Some(suite) = model.document.groups.get(index)
            {
                for (next, group) in suite.groups.iter().enumerate() {
                    entries.push((vec![index, next], group, 0));
                }
            }
        } else {
            for (index, group) in model.document.groups.iter().enumerate() {
                entries.push((vec![index], group, 0));
            }
        }
        let label = match kind {
            ReviewKind::Paper => "题型",
            ReviewKind::Textbook => "章节",
            ReviewKind::Vocabulary => "工作表",
        };
        let mut list = surface(Surface::Well, palette)
            .id("review-directory")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(138. + 38. * space))
            .h_full()
            .overflow_y_scroll()
            .gap(px(2.))
            .p(px(5.))
            .child(
                caption(label, palette.muted)
                    .pl(px(7.))
                    .pt(px(3.))
                    .pb(px(5.)),
            );
        for (key, group, depth) in entries {
            list = self.directory_branch(list, key, group, depth, kind, &path, palette, cx);
        }
        list
    }

    fn directory_branch<E>(
        &mut self,
        mut list: E,
        key: Vec<usize>,
        group: &ReviewGroup,
        depth: usize,
        kind: ReviewKind,
        path: &[usize],
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> E
    where
        E: ParentElement + Styled,
    {
        let current = path == key;
        let expanded = path.starts_with(&key) && !self.review.collapsed.contains(&key);
        let reveal = self.reveal(format!("review-branch-{key:?}"), expanded);
        let counts = group.counts(kind);
        let article_title = (kind == ReviewKind::Textbook && key.len() > 2)
            .then(|| group.entries.first()?.reading.as_ref())
            .flatten()
            .filter(|reading| reading.standalone_heading)
            .map(|reading| reading.text.as_str());
        let chapter = (kind == ReviewKind::Textbook && depth == 0)
            .then(|| group.title.split_once(" / "))
            .flatten();
        let branch_title = article_title
            .or(chapter.map(|(_, label)| label))
            .unwrap_or(&group.title)
            .to_owned();
        let meta = match kind {
            ReviewKind::Paper if !counts.numbers.is_empty() => {
                let range = number_range(&counts).unwrap();
                if counts.recordings != counts.entries && counts.recordings > 0 {
                    format!("{range} · {} 题 · {} 稿", counts.entries, counts.recordings)
                } else {
                    format!("{range} · {} 题", counts.entries)
                }
            }
            ReviewKind::Paper if group.is_information_retelling() && counts.entries > 0 => {
                format!("{} 题", counts.entries)
            }
            ReviewKind::Paper => {
                if counts.entries > 0 {
                    format!("{} 份稿件", counts.entries)
                } else {
                    "待核对".into()
                }
            }
            ReviewKind::Textbook if group.title == GROUP_SENTENCE_READING => {
                format!("{} 句", counts.entries)
            }
            ReviewKind::Textbook if group.title == GROUP_DISCOURSE_READING => {
                format!("{} 篇", group.groups.len())
            }
            ReviewKind::Textbook if !group.entries.is_empty() => {
                let paragraphs = group
                    .entries
                    .iter()
                    .filter(|entry| {
                        entry
                            .reading
                            .as_ref()
                            .is_none_or(|reading| !reading.standalone_heading)
                    })
                    .count();
                format!("{paragraphs} 段")
            }
            ReviewKind::Textbook => chapter
                .and_then(|(unit, _)| {
                    self.job
                        .as_ref()
                        .filter(|job| job.manuscript.title != unit)
                        .map(|_| unit.to_owned())
                })
                .unwrap_or_default(),
            ReviewKind::Vocabulary => {
                format!("{} 个单词 · {} 个例句", counts.words, counts.examples)
            }
        };
        let content = div()
            .flex()
            .flex_col()
            .items_start()
            .min_w_0()
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .w_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(depth == 0, |label| label.font_weight(FontWeight::SEMIBOLD))
                            .child(branch_title),
                    )
                    .when(!group.groups.is_empty(), |row| {
                        row.child(disclosure_arrow(reveal.progress, palette.muted, 10.))
                    }),
            )
            .when(!meta.is_empty(), |content| {
                content.child(
                    caption(
                        meta,
                        if current {
                            palette.selected_text
                        } else {
                            palette.muted
                        },
                    )
                    .truncate()
                    .text_size(px(11.)),
                )
            });
        let target = key.clone();
        list = list.child(
            self.control(
                &format!("review-group-{key:?}"),
                content,
                if current { Tone::Selected } else { Tone::Quiet },
                self.can_browse_paper(),
                palette,
                cx,
                move |this, _, cx| this.review_group(target.clone(), cx),
            )
            .w_full()
            .h(px(
                if kind == ReviewKind::Textbook
                    && group.entries.is_empty()
                    && group.title != GROUP_DISCOURSE_READING
                {
                    33.
                } else {
                    45.
                },
            ))
            .px(px(7.))
            .pl(px(7. + depth as f32 * 11.))
            .justify_start()
            .when(expanded && !current, |row| row.text_color(palette.ink)),
        );
        if expanded || reveal.visible() {
            let mut children = div().w_full().flex().flex_col().gap(px(2.));
            for (index, child) in group.groups.iter().enumerate() {
                let mut branch = key.clone();
                branch.push(index);
                children = self.directory_branch(
                    children,
                    branch,
                    child,
                    depth + 1,
                    kind,
                    path,
                    palette,
                    cx,
                );
            }
            list = list.child(revealing(children, reveal, 4.));
        }
        list
    }

    fn review_detail(
        &mut self,
        model: &ReviewModel,
        width: f32,
        comparing: bool,
        scroll_inset: Pixels,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let compact = width < 760.;
        let mut detail = div().flex_1().min_w_0().min_h_0().flex().flex_col();
        let group = model.group(&self.review.path);
        if !comparing
            && model.document.kind != ReviewKind::Paper
            && let Some(group) = group
        {
            return self.reading_section(model, group, room(width), scroll_inset, palette, cx);
        }
        let entry = group.and_then(|group| {
            group
                .entries
                .iter()
                .find(|entry| Some(entry.id) == self.review.entry)
        });
        if let Some(group) = group.filter(|group| group.entries.len() > 1) {
            detail = detail.child(self.entry_rail(group, comparing, palette, cx));
        }
        if comparing {
            return detail.child(self.source_comparison(model, compact, palette, cx));
        }
        let scroll = self.review.detail_scroll.clone();
        let body = if let Some(entry) = entry {
            self.entry_detail(model, entry, compact, palette, cx)
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(9.))
                .child(title(
                    group.map_or_else(|| String::from("解析核对"), |group| group.title.clone()),
                    19.,
                ))
                .child(caption("这部分的结构需要核对。", palette.muted))
                .children(
                    group
                        .and_then(|group| group.source)
                        .map(|source| self.source_button(source, "原文对照", palette, cx)),
                )
        };
        detail.child(
            div()
                .id("review-details")
                .flex_1()
                .w_full()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&scroll)
                .pr(px(4.))
                .child(body.pb(scroll_inset)),
        )
    }

    fn entry_rail(
        &mut self,
        group: &ReviewGroup,
        comparing: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let select = if comparing {
            Self::review_entry_from_source
        } else {
            Self::review_entry
        };
        let current = group
            .entries
            .iter()
            .position(|entry| Some(entry.id) == self.review.entry)
            .unwrap_or_default();
        let label = if group.entries.iter().any(|entry| entry.number.is_some()) {
            "题号"
        } else {
            "朗读稿"
        };
        let length = group.entries.len();
        let (start, end) = if length > 24 {
            let start = current.saturating_sub(4).min(length - 9);
            (start, start + 9)
        } else {
            (0, length)
        };
        let permitted = self.can_browse_paper();
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(3.))
            .pb(px(9.))
            .child(caption(label, palette.muted).mr(px(4.)));
        if start > 0 {
            let entry = group.entries[start - 1].id;
            row = row.child(
                self.control(
                    "review-prev",
                    "‹",
                    Tone::Quiet,
                    permitted,
                    palette,
                    cx,
                    move |this, _, cx| select(this, entry, cx),
                )
                .h(px(27.))
                .px(px(7.)),
            );
        }
        for (relative, entry) in group.entries[start..end].iter().enumerate() {
            let id = entry.id;
            let index = start + relative;
            let name = entry.number.map(|n| n.to_string()).unwrap_or_else(|| {
                if label == "题号" {
                    "?".into()
                } else {
                    (index + 1).to_string()
                }
            });
            row = row.child(
                self.control(
                    &format!("review-item-{id}"),
                    name,
                    if current == index {
                        Tone::Selected
                    } else {
                        Tone::Quiet
                    },
                    permitted,
                    palette,
                    cx,
                    move |this, _, cx| select(this, id, cx),
                )
                .h(px(27.))
                .min_w(px(29.))
                .px(px(5.))
                .rounded(px(7.)),
            );
        }
        if end < length {
            let entry = group.entries[end].id;
            row = row.child(
                self.control(
                    "review-next",
                    "›",
                    Tone::Quiet,
                    permitted,
                    palette,
                    cx,
                    move |this, _, cx| select(this, entry, cx),
                )
                .h(px(27.))
                .px(px(7.)),
            );
        }
        row
    }

    pub(super) fn audio_tag(
        &mut self,
        id: u32,
        purpose: &str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let number = *self.review.audio_numbers.get(&id)?;
        let label = if purpose.is_empty() {
            format!("音频 {number:02}")
        } else {
            format!("{purpose} {number:02}")
        };
        let duration = self
            .job
            .as_ref()
            .and_then(|job| crate::review::clip_at(job, &self.review.audio_slots, id))
            .map(|clip| clip.duration_ms as f64 / 1000.);
        let Some(duration) = duration else {
            return Some(
                div()
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .flex_none()
                    .px(px(6.))
                    .rounded(px(5.))
                    .bg(palette.selected)
                    .child(caption(label, palette.selected_text).text_size(px(11.)))
                    .into_any_element(),
            );
        };
        let selected = self.selected == Some(id);
        let player = self.player.as_ref().filter(|_| selected);
        let playing = player.is_some_and(|player| player.playing());
        let progress = player.filter(|_| duration > 0.).map(|player| {
            self.inline_progress.update(cx, |progress, cx| {
                progress.set_player(
                    player,
                    duration,
                    palette,
                    self.appearance.reduced_motion || cx.reduce_motion(),
                    cx,
                );
            });
            gpui::AnyView::from(self.inline_progress.clone()).cached(
                div()
                    .absolute()
                    .left(px(6.))
                    .right(px(6.))
                    .bottom(px(2.))
                    .h(px(2.))
                    .style()
                    .clone(),
            )
        });
        Some(
            self.control(
                &format!("review-audio-tag-{id}"),
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(icon(
                        if playing { Icon::Pause } else { Icon::Play },
                        palette.blue,
                        11.,
                    ))
                    .child(label),
                Tone::Selected,
                self.overlay.is_none() && !(selected && self.loading_audio),
                palette,
                cx,
                move |this, _, cx| {
                    this.select_segment(id, cx);
                    this.play(cx);
                },
            )
            .h(px(24.))
            .px(px(6.))
            .flex_none()
            .text_size(px(11.))
            .rounded(px(5.))
            .relative()
            .children(progress)
            .into_any_element(),
        )
    }

    fn source_button(
        &mut self,
        source: SourceSpan,
        label: &'static str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.word_source_button(source, None, label, palette, cx)
    }

    fn word_source_button(
        &mut self,
        source: SourceSpan,
        figure: Option<u32>,
        label: &'static str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.control(
            &format!("review-source-{label}-{}", source.first),
            row_with_icon(label, Icon::Paper, palette.blue),
            Tone::Quiet,
            self.can_browse_paper(),
            palette,
            cx,
            move |this, _, cx| {
                if let Some(figure) = figure {
                    this.show_review_figure(source, figure, cx);
                } else {
                    this.show_review_source(Some(source), cx);
                }
            },
        )
        .h(px(28.))
        .px(px(6.))
    }

    fn figure(
        &mut self,
        figure: &ReviewFigure,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.figure_with_size(figure, FigureSize::Thumbnail, palette, cx)
    }

    fn figure_with_size(
        &mut self,
        figure: &ReviewFigure,
        size: FigureSize,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match &figure.content {
            ReviewFigureContent::Image { format } => {
                self.ensure_review_image(figure.id, *format, cx);
                match self.review.gallery.get(figure.id) {
                    Some(FigureAsset::Ready(image)) => figure_image(image.clone(), size, 122.),
                    Some(FigureAsset::Missing(_)) => {
                        caption("配图读取失败", palette.error).into_any_element()
                    }
                    _ => caption("正在读取配图", palette.muted).into_any_element(),
                }
            }
            ReviewFigureContent::Unavailable => {
                caption("配图无法预览", palette.error).into_any_element()
            }
            ReviewFigureContent::Diagram { rows } => {
                self.ensure_review_figure(figure.id, cx);
                match self.review.gallery.get(figure.id) {
                    Some(FigureAsset::Ready(image)) => figure_image(image.clone(), size, 200.),
                    Some(FigureAsset::Missing(_)) => diagram(rows, palette).into_any_element(),
                    _ => caption("正在读取思维导图", palette.muted).into_any_element(),
                }
            }
            ReviewFigureContent::Table { rows } => table(rows, palette).into_any_element(),
            ReviewFigureContent::ParagraphRange { .. } => {
                self.ensure_review_figure(figure.id, cx);
                match self.review.gallery.get(figure.id) {
                    Some(FigureAsset::Ready(image)) => figure_image(image.clone(), size, 200.),
                    Some(FigureAsset::Missing(_)) => {
                        caption("转述提示图读取失败", palette.error).into_any_element()
                    }
                    _ => caption("正在读取转述提示图", palette.muted).into_any_element(),
                }
            }
        }
    }

    fn figure_preview(
        &mut self,
        figure: &ReviewFigure,
        size: FigureSize,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_review_figure(figure.id, cx);
        match self.review.gallery.get(figure.id) {
            Some(FigureAsset::Ready(image)) => figure_image(image.clone(), size, 200.),
            Some(FigureAsset::Missing(_)) => {
                caption("配图读取失败", palette.error).into_any_element()
            }
            _ => caption("正在读取思维导图", palette.muted).into_any_element(),
        }
    }
}

#[derive(Clone, Copy)]
enum FigureSize {
    Thumbnail,
    FullWidth,
}

fn figure_image(image: Arc<gpui::RenderImage>, size: FigureSize, height: f32) -> AnyElement {
    let natural = image.size(0);
    let element = img(image).w_full().object_fit(ObjectFit::Contain);
    match size {
        FigureSize::Thumbnail => element
            .max_w(px(455.))
            .h(px(height))
            .rounded(px(9.))
            .into_any_element(),
        FigureSize::FullWidth => div()
            .relative()
            .w_full()
            .aspect_ratio(natural.width.0 as f32 / natural.height.0 as f32)
            .overflow_hidden()
            .rounded(px(8.))
            .child(element.absolute().inset_0().h_full().rounded(px(8.)))
            .into_any_element(),
    }
}

fn is_practice(group: &ReviewGroup, counts: &ReviewCounts) -> bool {
    counts.entries > 0
        && counts.numbers.is_empty()
        && group.groups.first().is_some_and(ReviewGroup::is_imitation)
}

fn number_range(counts: &ReviewCounts) -> Option<String> {
    let (first, last) = (*counts.numbers.first()?, *counts.numbers.last()?);
    Some(if first == last {
        first.to_string()
    } else {
        format!("{first}–{last}")
    })
}

fn review_summary(kind: ReviewKind, count: &ReviewCounts, roots: usize) -> Vec<String> {
    match kind {
        ReviewKind::Paper => {
            let mut totals = vec![format!("{roots} 大题"), format!("{} 小题", count.entries)];
            if let Some(numbers) = number_range(count) {
                totals.push(format!("题号 {numbers}"));
            }
            if count.recordings > 0 {
                totals.push(format!("{} 份录音稿", count.recordings));
            }
            if count.materials != count.recordings {
                totals.push(format!("{} 段音频", count.materials));
            }
            if count.figures > 0 {
                totals.push(format!("{} 张配图", count.figures));
            }
            totals
        }
        ReviewKind::Textbook => vec![
            format!("{roots} 个章节"),
            format!("{} 段朗读内容", count.materials),
        ],
        ReviewKind::Vocabulary => vec![
            format!("{} 个单词", count.words),
            format!("{} 个例句", count.examples),
        ],
    }
}

fn diagram(rows: &[Vec<String>], palette: Palette) -> Div {
    let mut diagram = div()
        .px(px(11.))
        .py(px(9.))
        .flex()
        .flex_col()
        .gap(px(7.))
        .rounded(px(9.))
        .bg(palette.field);
    if let [headline, labels, values] = rows
        && let [headline] = headline.as_slice()
        && labels.len() == values.len()
    {
        return diagram
            .child(title(headline.clone(), 15.).text_align(gpui::TextAlign::Center))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(labels.iter().zip(values).map(|(label, value)| {
                        div()
                            .flex_1()
                            .min_w(px(106.))
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .rounded(px(6.))
                            .p(px(4.))
                            .bg(palette.paper)
                            .child(caption(label.clone(), palette.selected_text))
                            .child(caption(value.clone(), palette.ink))
                    })),
            );
    }
    for row in rows {
        diagram = diagram.child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .children(row.iter().map(|label| caption(label.clone(), palette.ink))),
        );
    }
    diagram
}

fn table(rows: &[Vec<String>], palette: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(1.))
        .rounded(px(8.))
        .overflow_hidden()
        .children(rows.iter().enumerate().map(|(index, cells)| {
            div().flex().gap(px(1.)).children(cells.iter().map(|cell| {
                div()
                    .flex_1()
                    .min_w_0()
                    .p(px(7.))
                    .bg(if index == 0 {
                        palette.selected
                    } else {
                        palette.field
                    })
                    .child(caption(cell.clone(), palette.ink))
            }))
        }))
}
