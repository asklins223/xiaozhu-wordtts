use super::{input_value_control_left, tag};
use crate::components::material::{Surface, surface};
use crate::components::motion::revealing;
use crate::components::segmented::Segmented;
use crate::components::{Icon, Palette, Tone, caption, icon, title};
use crate::system_input::{BatchField, SystemInputField};
use crate::{Desktop, Overlay};
use gpui::{Anchor, Context, Div, Stateful, anchored, deferred, div, list, point, prelude::*, px};

impl Desktop {
    pub(crate) fn textbook_batch_panel(
        &mut self,
        roomy: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let total = self
            .system_input
            .textbook
            .as_ref()
            .map_or(0, |draft| draft.units.len().min(draft.config.units.len()));
        let selected_count = self
            .system_input
            .batch
            .selected
            .iter()
            .take(total)
            .filter(|&&selected| selected)
            .count();
        if self.system_input.batch_records.item_count() != total {
            self.system_input.batch_records.reset(total);
        }
        let entity = cx.entity();
        let rows = list(
            self.system_input.batch_records.clone(),
            move |index, _, app| {
                entity.update(app, |this, cx| this.textbook_batch_row(index, palette, cx))
            },
        )
        .size_full()
        .pr(px(9.));
        let all_selected = total > 0 && selected_count == total;
        let toggle_all = self.control(
            "batch-select-all",
            if all_selected { "清空" } else { "全选" },
            Tone::Quiet,
            total > 0,
            palette,
            cx,
            move |this, _, cx| {
                this.system_input.select_all_batch_units(!all_selected);
                cx.notify();
            },
        );
        let mut field_rows = Vec::new();
        for (field, _, _) in self.system_input.batch_fields() {
            if let SystemInputField::TextbookBatch(field) = field {
                field_rows.push(self.batch_field_row(field, palette, cx));
            }
        }
        let fill_empty = self.system_input.batch.fill_empty;
        let mode_rail = Segmented::new(
            if fill_empty {
                "batch-mode-fill-empty"
            } else {
                "batch-mode-overwrite"
            },
            self.view_motion.batch_mode.clone(),
            palette,
            !self.appearance.reduced_motion && !self.keyboard_focus && !cx.reduce_motion(),
        );
        let mode = mode_rail
            .track()
            .w_full()
            .child(
                self.sheet_tab(
                    &mode_rail,
                    "batch-mode-fill-empty",
                    "只补空值",
                    palette,
                    cx,
                    |this, _, cx| {
                        this.system_input.batch.fill_empty = true;
                        cx.notify();
                    },
                )
                .flex_1(),
            )
            .child(
                self.sheet_tab(
                    &mode_rail,
                    "batch-mode-overwrite",
                    "替换已有",
                    palette,
                    cx,
                    |this, _, cx| {
                        this.system_input.batch.fill_empty = false;
                        cx.notify();
                    },
                )
                .flex_1(),
            );
        let fields = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .pr(px(9.))
                    .child(title("修改字段", 14.).flex_1())
                    .child(caption("留空不修改", palette.muted)),
            )
            .child(mode)
            .child(
                div().relative().flex_1().min_h_0().flex().flex_col().child(
                    div()
                        .id("batch-field-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.system_input.batch_fields_scroll)
                        .pr(px(9.))
                        .child(div().flex().flex_col().gap(px(2.)).children(field_rows)),
                ),
            );
        let records = div()
            .min_h_0()
            .min_w_0()
            .when(roomy, |row| row.w(px(320.)).flex_none())
            .when(!roomy, |row| row.flex_1())
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .pr(px(9.))
                    .child(title("应用到", 14.).flex_1())
                    .child(caption(
                        format!("已选 {selected_count} / {total}"),
                        palette.muted,
                    ))
                    .child(toggle_all.h(px(26.)).px(px(7.))),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(rows),
            );
        div().size_full().min_h_0().child(
            div()
                .id("textbook-batch-panel")
                .w_full()
                .h_full()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(px(12.))
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.system_input.expanded_catalog.take().is_some() {
                        cx.notify();
                    }
                }))
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape"
                        && !event.is_held
                        && this.system_input.expanded_catalog.take().is_some()
                    {
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .gap(px(18.))
                        .when(!roomy, |layout| layout.flex_col())
                        .child(fields)
                        .child(records),
                )
                .children(
                    self.system_input
                        .error
                        .clone()
                        .map(|error| caption(error, palette.error).flex_none()),
                )
                .child(
                    div()
                        .flex_none()
                        .pt(px(5.))
                        .pr(px(9.))
                        .flex()
                        .justify_end()
                        .child(self.control(
                            "batch-apply",
                            "应用修改",
                            Tone::Primary,
                            selected_count > 0
                                && self.system_input.batch.has_values()
                                && self.busy.is_none(),
                            palette,
                            cx,
                            |this, window, cx| {
                                match this.system_input.apply_batch_edit() {
                                    Ok(()) => {
                                        this.persist_input_choice("textbook:batch", cx);
                                        this.system_input.error = None;
                                        this.system_input.expanded_catalog = None;
                                        this.overlay = Some(Overlay::SystemInput);
                                        window.focus(&this.focus_item("system-input", cx), cx);
                                    }
                                    Err(error) => {
                                        eprintln!("保存批量录入设置失败：{error:#}");
                                        this.system_input.error =
                                            Some("无法保存批量修改，请重试".into());
                                    }
                                }
                                cx.notify();
                            },
                        )),
                ),
        )
    }

    fn textbook_batch_row(
        &mut self,
        index: usize,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(draft) = self.system_input.textbook.as_ref() else {
            return div().into_any_element();
        };
        let (Some(unit), Some(target)) = (draft.units.get(index), draft.config.units.get(index))
        else {
            return div().into_any_element();
        };
        let selected = self
            .system_input
            .batch
            .selected
            .get(index)
            .copied()
            .unwrap_or(false);
        let label = unit.title.replace(" / ", " › ");
        let summary = format!(
            "{} · {}",
            target.form.label(),
            self.system_input.batch_unit_summary(index)
        );
        let marker = div()
            .size(px(15.))
            .flex_none()
            .rounded_full()
            .when(selected, |marker| {
                marker
                    .bg(palette.action)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(Icon::Check, palette.on_action, 12.))
            })
            .when(!selected, |marker| {
                marker.border_1().border_color(palette.outline)
            });
        let body = div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(marker)
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().truncate().child(label))
                    .child(caption(summary, palette.muted).truncate()),
            );
        self.selectable_control_flush(
            &format!("batch-unit-{index}"),
            body,
            selected,
            true,
            palette,
            cx,
            move |this, _, cx| {
                this.system_input.toggle_batch_unit(index);
                cx.notify();
            },
        )
        .h(px(46.))
        .justify_start()
        .into_any_element()
    }

    fn batch_field_row(
        &mut self,
        field: BatchField,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let system_field = SystemInputField::TextbookBatch(field);
        let value = self.system_input.batch_field_value(field);
        let choices = self.system_input.batch_choices(field);
        let hint = self.system_input.batch_parent_hint(field);
        let active = self.system_input.expanded_catalog == Some(system_field);
        let reveal = self.menu_reveal(format!("batch-menu-{field:?}"), active);
        let empty = value.trim().is_empty();
        let display = if empty {
            if let Some(hint) = hint {
                hint.to_owned()
            } else if choices.is_empty() {
                "请先同步目录".to_owned()
            } else {
                "请选择".to_owned()
            }
        } else {
            value.clone()
        };
        let enabled = hint.is_none() && self.busy.is_none() && (!choices.is_empty() || !empty);
        let button = self
            .selectable_control(
                &format!("batch-field-{field:?}"),
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(caption(field.label().to_owned(), palette.ink).flex_none())
                    .child(input_value_control_left(
                        display,
                        empty,
                        reveal.progress,
                        palette,
                    )),
                active,
                enabled,
                palette,
                cx,
                move |this, _, cx| {
                    this.system_input.expanded_catalog =
                        if active { None } else { Some(system_field) };
                    cx.notify();
                },
            )
            .h(px(43.))
            .px_0()
            .when(empty, |row| row.bg(palette.field))
            .justify_start();
        let popover = (active || reveal.visible()).then(|| {
            let menu = self.batch_field_menu(field, palette, cx);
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
        div().relative().w_full().child(button).children(popover)
    }

    fn batch_field_menu(
        &mut self,
        field: BatchField,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let system_field = SystemInputField::TextbookBatch(field);
        let selected = self.system_input.batch_field_value(field);
        let mut choices = self.system_input.batch_choices(field);
        let current_listed = choices.contains(&selected);
        if !selected.trim().is_empty() && !current_listed {
            choices.insert(0, selected.clone());
        }
        let mut list = div()
            .id("batch-field-options")
            .flex()
            .flex_col()
            .gap(px(2.))
            .max_h(px(220.))
            .overflow_y_scroll()
            .pr(px(4.));
        for choice in choices {
            let is_selected = choice == selected;
            let stale = is_selected && !current_listed;
            let value = choice.clone();
            list = list.child(
                self.selectable_control(
                    &format!("batch-choice-{field:?}-{choice}"),
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().flex_1().truncate().child(choice))
                        .children(stale.then(|| caption("当前值", palette.warning)))
                        .children(
                            (is_selected && !stale)
                                .then(|| icon(Icon::Check, palette.selected_text, 14.)),
                        ),
                    is_selected && !stale,
                    !stale,
                    palette,
                    cx,
                    move |this, _, cx| {
                        this.apply_inline_catalog_value(system_field, value.clone(), cx)
                    },
                )
                .justify_start(),
            );
        }
        let hint = self.system_input.batch_parent_hint(field);
        let content = if let Some(hint) = hint {
            list.child(caption(hint, palette.muted).px(px(6.)).py(px(8.)))
        } else if self.system_input.batch_choices(field).is_empty() {
            list.child(
                caption("暂无可选项，请先同步教材目录", palette.muted)
                    .px(px(6.))
                    .py(px(8.)),
            )
        } else {
            list
        };
        surface(Surface::Popover, palette)
            .id("batch-field-menu")
            .occlude()
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .flex()
            .flex_col()
            .gap(px(3.))
            .w(px(236.))
            .p(px(5.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(caption(field.label(), palette.muted).flex_1())
                    .child(tag("选择", palette.selected, palette.selected_text)),
            )
            .child(content)
    }
}
