use std::rc::Rc;
use std::time::Instant;

use gpui::{
    Anchor, Context, Div, ListSizingBehavior, Stateful, Window, anchored, deferred, div, list,
    point, prelude::*, px,
};
use wordtts_protocol::{TextbookForm, TextbookTitleOrigin};

use super::{field_frame, form_row, tag};
use crate::components::material::{Surface, surface};
use crate::components::motion::revealing;
use crate::components::{Icon, Palette, Tone, caption, disclosure_chevron, icon, title};
use crate::system_input::{ClassificationField, SystemInputField, TitleLookupStatus};
use crate::{Desktop, Overlay};

enum TextbookRow {
    Chapter(String),
    Record { index: usize },
}

impl Desktop {
    pub(super) fn textbook_setup(
        &mut self,
        roomy: bool,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = self
            .system_input
            .textbook
            .as_ref()
            .map_or(0, |draft| draft.units.len());
        if count < 2 {
            let fields = if count == 0 {
                div()
            } else {
                self.textbook_record_fields(0, true, roomy, palette, cx)
            };
            return self.scroll_setup_fields(fields, cx);
        }

        let selected = self.system_input.selected_textbook_record;
        let navigation = self.textbook_navigation(selected, roomy, palette, cx);
        let fields = match selected {
            Some(index) => self.textbook_record_fields(index, false, roomy, palette, cx),
            None => self.textbook_shared_fields(roomy, palette, cx),
        };
        let frame = self.view_motion.textbook_record.sample(
            "textbook-record",
            selected.map_or(0, |index| index as u64 + 1),
            0,
            !self.appearance.reduced_motion && !self.keyboard_focus && !cx.reduce_motion(),
            Instant::now(),
        );
        if frame.moving {
            window.request_animation_frame();
        }
        let fields = self.scroll_setup_fields(div().opacity(frame.opacity).child(fields), cx);
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap(px(if roomy { 18. } else { 12. }))
            .child(navigation)
            .child(fields)
    }

    fn textbook_navigation(
        &mut self,
        selected: Option<usize>,
        roomy: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let common = self.system_input.common_book_summary();
        let common = self
            .selectable_control(
                "textbook-shared-book",
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().child("共同教材"))
                    .children(
                        (!common.is_empty()).then(|| caption(common, palette.muted).truncate()),
                    ),
                selected.is_none(),
                self.busy.is_none(),
                palette,
                cx,
                |this, _, cx| {
                    this.select_textbook_record(None, cx);
                },
            )
            .h(px(46.));
        let mut rows = Vec::new();
        let per_record = self.system_input.textbook_uses_record_units();
        for (chapter, records) in self.system_input.textbook_groups() {
            rows.push(TextbookRow::Chapter(chapter));
            for index in records {
                rows.push(TextbookRow::Record { index });
            }
        }
        if self.textbook_nav.item_count() != rows.len() {
            self.textbook_nav.reset(rows.len());
        }
        let rows = Rc::new(rows);
        let entity = cx.entity();
        let records = list(self.textbook_nav.clone(), move |index, _, app| {
            let row = &rows[index];
            entity.update(app, |this, cx| match row {
                TextbookRow::Chapter(chapter) => caption(chapter.clone(), palette.muted)
                    .flex_none()
                    .h(px(22.))
                    .text_size(px(11.))
                    .pt(px(2.))
                    .pb(px(2.))
                    .px(px(10.))
                    .when(!per_record, |label| label.truncate())
                    .into_any_element(),
                TextbookRow::Record { index } => {
                    let index = *index;
                    let label = this.system_input.unit_row_label(index);
                    let label = label.rsplit(" › ").next().unwrap_or(&label).to_owned();
                    let clips = this.system_input.unit_clip_count(index);
                    let content = div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        .child(
                            caption(format!("{clips} 段"), palette.muted)
                                .flex_none()
                                .text_size(px(11.)),
                        );
                    this.selectable_control(
                        &format!("textbook-record-{index}"),
                        content,
                        selected == Some(index),
                        this.busy.is_none(),
                        palette,
                        cx,
                        move |this, _, cx| {
                            this.select_textbook_record(Some(index), cx);
                        },
                    )
                    .h(px(30.))
                    .into_any_element()
                }
            })
        })
        .with_sizing_behavior(ListSizingBehavior::Infer)
        .w_full()
        .flex_1()
        .min_h_0();
        let records_scroll = div()
            .id("textbook-record-navigation")
            .flex()
            .flex_1()
            .min_h_0()
            .flex_col()
            .gap(px(2.))
            .overflow_y_scroll()
            .child(records);
        surface(Surface::Well, palette)
            .flex()
            .flex_col()
            .flex_none()
            .w(px(if roomy { 198. } else { 150. }))
            .min_h_0()
            .p(px(5.))
            .child(common)
            .child(div().mx(px(8.)).h(px(1.)).flex_none().bg(palette.border))
            .child(records_scroll)
    }

    fn textbook_shared_fields(
        &mut self,
        roomy: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let fields = self.textbook_book_fields(None, None, roomy, palette, cx);
        let units = self
            .system_input
            .textbook_unit_summary()
            .map(|(units, missing)| {
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(7.))
                    .border_t_1()
                    .border_color(palette.border)
                    .pt(px(10.))
                    .child(caption("教材单元", palette.muted))
                    .children(
                        units
                            .into_iter()
                            .map(|unit| tag(unit, palette.track, palette.ink)),
                    )
                    .children((missing > 0).then(|| {
                        tag(
                            format!("{missing} 条待选"),
                            palette.warning_fill,
                            palette.warning,
                        )
                    }))
            });
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(title("共同教材", 16.))
            .child(fields)
            .children(units)
    }

    fn textbook_record_fields(
        &mut self,
        index: usize,
        single: bool,
        roomy: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let heading = if single {
            "课文名称".to_owned()
        } else {
            self.system_input.unit_row_label(index)
        };
        let form = self
            .system_input
            .unit_form(index)
            .map(|form| tag(TextbookForm::label(form), palette.track, palette.ink));
        let zh = SystemInputField::TextbookNameZh(index);
        let en = SystemInputField::TextbookNameEn(index);
        let names = [("中文名称", zh), ("英文名称", en)]
            .into_iter()
            .map(|(label, field)| {
                let value = self.system_input.textbook_field_value(field);
                field_frame(
                    label,
                    self.inline_value_field(
                        &format!("textbook-name-{field:?}"),
                        field,
                        value,
                        "",
                        palette,
                        cx,
                    ),
                    palette,
                )
            })
            .collect();
        let suggestion = self.textbook_title_suggestion(index, palette, cx);
        let placement = self.textbook_placement(index, single, roomy, palette, cx);
        div()
            .flex()
            .flex_col()
            .gap(px(13.))
            .pb(px(4.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(title(heading, 16.).min_w_0().truncate())
                    .children(form),
            )
            .child(form_row(names))
            .children(suggestion)
            .child(placement)
    }

    fn textbook_title_suggestion(
        &mut self,
        index: usize,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let request = self
            .system_input
            .title_request(index, self.job.as_ref()?.version)?;
        let enabled =
            self.busy.is_none() && !self.workflow.active() && !self.system_input.catalog.busy();
        let state = self.system_input.title_lookup_status(&request);
        let line = div().flex().flex_wrap().items_center().gap(px(8.));
        if let Some(TitleLookupStatus::Ready(suggestion)) = state {
            let source = match suggestion.origin {
                TextbookTitleOrigin::Published => "乐学已发布课名",
                TextbookTitleOrigin::LocalTranslation => "本机译稿 · 请核对",
            };
            let title = suggestion.title.clone();
            let adopt = self
                .control(
                    "accept-textbook-title",
                    "采用译名",
                    Tone::Secondary,
                    enabled,
                    palette,
                    cx,
                    move |this, _, cx| this.adopt_textbook_title(index, cx),
                )
                .h(px(30.))
                .flex_none();
            return Some(
                line.child(caption(source, palette.muted))
                    .child(div().min_w_0().child(title))
                    .child(adopt),
            );
        }
        let error = match state {
            Some(TitleLookupStatus::Failed(message)) => Some(message.clone()),
            _ => None,
        };
        let loading = matches!(state, Some(TitleLookupStatus::Loading));
        let lookup = self
            .control(
                "lookup-textbook-title",
                if loading {
                    "正在查找…"
                } else {
                    "查找译名"
                },
                Tone::Secondary,
                enabled && !self.system_input.title_lookup_in_progress(),
                palette,
                cx,
                move |this, _, cx| this.request_textbook_title(index, cx),
            )
            .h(px(30.))
            .flex_none();
        Some(
            line.child(lookup)
                .children(error.map(|message| caption(message, palette.warning))),
        )
    }

    fn textbook_placement(
        &mut self,
        index: usize,
        single: bool,
        roomy: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let own = self.system_input.unit_classification_is_own(index);
        let per_record = self.system_input.textbook_uses_record_units();
        let lesson_field = SystemInputField::TextbookLesson(index);
        let lesson = self.system_input.textbook_field_value(lesson_field);
        let unit = self
            .system_input
            .textbook_field_value(SystemInputField::TextbookClass(
                Some(index),
                ClassificationField::Unit,
            ));
        let summary = [unit.as_str(), lesson.as_str()]
            .into_iter()
            .filter(|value| !value.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let scope = own.then_some(index);
        let open = self.system_input.textbook_placement_open;
        let reveal = self.reveal("textbook-placement-body", open);
        let header = self.setup_disclosure(
            "textbook-placement",
            "教材位置",
            summary,
            reveal.progress,
            palette,
            cx,
            |this, _, cx| {
                if this.finish_active_field(cx) {
                    this.system_input.textbook_placement_open =
                        !this.system_input.textbook_placement_open;
                    this.system_input.expanded_catalog = None;
                    cx.notify();
                }
            },
        );
        let fields = if open || reveal.visible() {
            let form = if single || own {
                self.textbook_book_fields(scope, Some(index), roomy, palette, cx)
            } else {
                field_frame(
                    "课时",
                    self.textbook_choice_field(lesson_field, palette, cx),
                    palette,
                )
            };
            let override_book = (!single
                && (!per_record || self.system_input.record_book_overrides_shared_fields(index)))
            .then(|| {
                self.control(
                    "textbook-record-destination",
                    if own {
                        "使用共同教材"
                    } else {
                        "单独选教材"
                    },
                    Tone::Secondary,
                    self.busy.is_none(),
                    palette,
                    cx,
                    move |this, _, cx| this.toggle_textbook_unit_classification(index, cx),
                )
                .h(px(28.))
            });
            Some(revealing(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(form)
                    .children(override_book.map(|action| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(
                                caption(
                                    if own {
                                        "本记录单独使用教材"
                                    } else {
                                        "使用共同教材"
                                    },
                                    palette.muted,
                                )
                                .flex_1(),
                            )
                            .child(action)
                    })),
                reveal,
                4.,
            ))
        } else {
            let pending = ClassificationField::ALL
                .into_iter()
                .filter(|_| single || own)
                .map(|field| SystemInputField::TextbookClass(scope, field))
                .chain([lesson_field])
                .filter(|field| self.system_input.textbook_catalog_needs_choice(*field))
                .collect::<Vec<_>>();
            (!pending.is_empty()).then(|| self.textbook_field_grid(pending, roomy, palette, cx))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(7.))
            .border_t_1()
            .border_color(palette.border)
            .pt(px(5.))
            .child(header)
            .children(fields)
    }

    fn textbook_book_fields(
        &mut self,
        scope: Option<usize>,
        lesson: Option<usize>,
        roomy: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let show_unit = lesson.is_some() || !self.system_input.textbook_uses_record_units();
        let fields = ClassificationField::ALL
            .into_iter()
            .filter(|field| show_unit || *field != ClassificationField::Unit)
            .map(|field| SystemInputField::TextbookClass(scope, field))
            .chain(lesson.map(SystemInputField::TextbookLesson));
        self.textbook_field_grid(fields, roomy, palette, cx)
    }

    fn textbook_field_grid(
        &mut self,
        fields: impl IntoIterator<Item = SystemInputField>,
        roomy: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let columns = if roomy { 3 } else { 2 };
        let mut grid = div().flex().flex_col().gap(px(9.));
        let mut row = Vec::with_capacity(columns);
        for field in fields {
            row.push(field_frame(
                field.title(),
                self.textbook_choice_field(field, palette, cx),
                palette,
            ));
            if row.len() == columns {
                grid = grid.child(form_row(std::mem::take(&mut row)));
            }
        }
        if !row.is_empty() {
            grid = grid.child(form_row(row));
        }
        grid
    }

    fn textbook_choice_field(
        &mut self,
        field: SystemInputField,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let value = self.system_input.textbook_field_value(field);
        let empty = value.trim().is_empty();
        let mismatch = !empty && self.system_input.textbook_catalog_needs_choice(field);
        let (label, color) = if empty {
            ("请选择".into(), palette.muted)
        } else if mismatch {
            (value, palette.warning)
        } else {
            (value, palette.ink)
        };
        let open = self.system_input.expanded_catalog == Some(field);
        let reveal = self.menu_reveal(format!("catalog-menu-{field:?}"), open);
        let button = self.selectable_control(
            &format!("inline-catalog-{field:?}"),
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(5.))
                .child(div().truncate().text_color(color).child(label))
                .child(div().flex_none().child(disclosure_chevron(
                    reveal.progress,
                    palette.muted,
                    12.,
                ))),
            open,
            self.busy.is_none(),
            palette,
            cx,
            move |this, _, cx| this.toggle_inline_catalog(field, cx),
        );
        let popover = (open || reveal.visible()).then(|| {
            let menu = self.textbook_catalog_menu(field, palette, cx);
            div().absolute().left_0().top_full().child(
                deferred(
                    anchored()
                        .anchor(Anchor::TopLeft)
                        .offset(point(px(0.), px(4.)))
                        .snap_to_window_with_margin(px(20.))
                        .child(revealing(menu, reveal, -4.)),
                )
                .priority(1),
            )
        });
        div()
            .relative()
            .w_full()
            .rounded(px(10.))
            .bg(palette.field)
            .child(button)
            .children(popover)
    }

    fn textbook_catalog_menu(
        &mut self,
        field: SystemInputField,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let menu = surface(Surface::Popover, palette)
            .id("inline-catalog-menu")
            .occlude()
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .flex()
            .flex_col()
            .gap(px(4.))
            .w(px(222.))
            .p(px(6.))
            .child(caption(field.title(), palette.muted).px(px(6.)).py(px(3.)));
        if !self.system_input.catalog.has_data() {
            return menu
                .child(caption("同步教材目录后可选择", palette.muted).px(px(6.)))
                .child(self.textbook_sync_button(
                    "textbook-field-sync",
                    Tone::Secondary,
                    palette,
                    cx,
                ));
        }
        if let Some(parent) = self.system_input.textbook_choice_prerequisite(field) {
            return menu.child(self.control(
                "textbook-field-prerequisite",
                format!("先选{}", parent.title()),
                Tone::Secondary,
                self.busy.is_none(),
                palette,
                cx,
                move |this, _, cx| this.open_textbook_prerequisite(parent, cx),
            ));
        }
        let selected = self.system_input.textbook_field_value(field);
        let choices = self.system_input.textbook_choices(field);
        if choices.is_empty() {
            return menu
                .child(caption("当前教材没有匹配的目录项", palette.muted).px(px(6.)))
                .child(self.textbook_sync_button(
                    "textbook-field-sync",
                    Tone::Secondary,
                    palette,
                    cx,
                ));
        }
        let mut list = div()
            .id("inline-catalog-list")
            .flex()
            .flex_col()
            .gap(px(2.))
            .max_h(px(210.))
            .overflow_y_scroll();
        for value in choices {
            let checked = value == selected;
            let label = div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().flex_1().min_w_0().truncate().child(value.clone()))
                .children(checked.then(|| icon(Icon::Check, palette.selected_text, 13.)));
            list = list.child(
                self.selectable_control(
                    &format!("inline-choice-{field:?}-{value}"),
                    label,
                    checked,
                    true,
                    palette,
                    cx,
                    move |this, _, cx| this.apply_inline_catalog_value(field, value.clone(), cx),
                )
                .flex_none(),
            );
        }
        menu.child(list)
    }

    pub(super) fn textbook_sync_button(
        &mut self,
        id: &'static str,
        tone: Tone,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let busy = self.system_input.catalog.busy();
        let label = if busy {
            "正在同步…"
        } else if self.system_input.catalog.has_data() {
            "同步目录"
        } else {
            "同步教材目录"
        };
        let color = match tone {
            Tone::Primary => palette.on_action,
            Tone::Selected => palette.selected_text,
            Tone::Secondary => palette.ink,
            Tone::Quiet | Tone::Neutral | Tone::Plain | Tone::Bare => palette.muted,
        };
        self.control(
            id,
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .child(icon(Icon::Download, color, 13.))
                .child(label),
            tone,
            !busy && self.busy.is_none(),
            palette,
            cx,
            |this, _, cx| {
                this.sync_textbook_catalog(cx);
            },
        )
        .h(px(30.))
    }

    pub(super) fn textbook_batch_button(
        &mut self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.control(
            "system-input-textbook-batch",
            "批量修改",
            Tone::Quiet,
            self.busy.is_none(),
            palette,
            cx,
            |this, window, cx| {
                if this.finish_active_field(cx) {
                    this.system_input.expanded_catalog = None;
                    this.system_input.open_batch_edit();
                    this.overlay = Some(Overlay::SystemInputBatch);
                    window.focus(&this.focus_item("overlay-close", cx), cx);
                    cx.notify();
                }
            },
        )
        .h(px(32.))
    }
}
