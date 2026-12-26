use std::sync::Arc;

use gpui::{Context, Div, FontWeight, Rgba, Stateful, div, list, prelude::*, px};
use wordtts_protocol::{
    EntryKind, EntryLookup, InputRunStatus, InputUnitState, InputUnitStatus, SystemInputConfig,
    SystemInputPlan, SystemInputState,
};

use crate::Desktop;
use crate::app::config_clipboard::ConfigCopy;
use crate::components::material::{Surface, alpha, surface};
use crate::components::timeline::progress_track;
use crate::components::{Icon, Palette, Tone, caption, icon, title};
use crate::system_input::InputCopy;

impl Desktop {
    pub(in crate::view) fn review_input_view(
        &mut self,
        compact: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        self.system_input.state.clone().map_or_else(
            || div().child(caption("正在读取录入状态…", palette.muted)),
            |state| self.input_receipt(state, compact, palette, cx),
        )
    }

    pub(super) fn system_input_progress(
        &mut self,
        state: Arc<SystemInputState>,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        self.input_receipt(state, true, palette, cx)
    }

    fn input_receipt(
        &mut self,
        state: Arc<SystemInputState>,
        compact: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let running = state.status.is_active();
        let confirmed = state
            .units
            .iter()
            .filter(|unit| unit.status == InputUnitStatus::Confirmed)
            .count();
        let total = state.units.len();
        let (symbol, color) = match state.status {
            InputRunStatus::Succeeded => (Icon::Check, palette.success),
            InputRunStatus::Failed => (Icon::Close, palette.error),
            InputRunStatus::Partial | InputRunStatus::Ambiguous => (Icon::History, palette.warning),
            _ => (Icon::Paper, palette.selected_text),
        };
        let action = if running {
            div().child(self.control(
                "system-input-stop",
                if state.status == InputRunStatus::Cancelling {
                    "正在停止"
                } else {
                    "停止录入"
                },
                Tone::Secondary,
                state.status == InputRunStatus::Running && self.busy.is_none(),
                palette,
                cx,
                |this, _, cx| this.stop_system_input(cx),
            ))
        } else {
            let copy = self.receipt_copy(
                "system-input-copy-config",
                ConfigCopy::Entry.label(),
                InputCopy::Config,
                palette,
                cx,
            );
            let revise = state.can_revise_paper().then(|| {
                self.control(
                    "system-input-revise",
                    "修改配置",
                    Tone::Secondary,
                    self.busy.is_none() && !self.workflow.active(),
                    palette,
                    cx,
                    |this, _, cx| this.open_paper_input_revision(cx),
                )
                .h(px(30.))
                .rounded_full()
            });
            div().flex().gap(px(6.)).children(revise).child(copy)
        };
        let heading = surface(Surface::Dock, palette)
            .flex_none()
            .flex()
            .items_center()
            .gap(px(12.))
            .p(px(14.))
            .child(
                div()
                    .size(px(42.))
                    .rounded_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(alpha(color, 0.12))
                    .child(icon(symbol, color, 22.)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(title(state.status.label(), 21.))
                    .child(caption(
                        format!("乐学 · 已核对 {confirmed}/{total} 条"),
                        palette.muted,
                    ))
                    .children(running.then(|| {
                        progress_track(confirmed as f32 / total.max(1) as f32, palette).mt(px(5.))
                    })),
            )
            .child(action.flex_none());
        let bulk_copy = (!running && total > 1).then(|| {
            self.receipt_copy(
                "system-input-copy-names",
                "复制全部名称",
                InputCopy::Names,
                palette,
                cx,
            )
        });
        let indexed = state.units.iter().enumerate();
        let indices = indexed
            .clone()
            .filter(|(_, unit)| unit.status == InputUnitStatus::NeedsReconcile)
            .chain(indexed.filter(|(_, unit)| unit.status != InputUnitStatus::NeedsReconcile))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if self.system_input.progress_records.item_count() != total {
            self.system_input.progress_records.reset(total);
        }
        let snapshot = state.clone();
        let entity = cx.entity();
        let rows = list(
            self.system_input.progress_records.clone(),
            move |row, _, app| {
                let index = indices[row];
                entity
                    .update(app, |this, cx| {
                        this.input_receipt_row(
                            index,
                            &snapshot.units[index],
                            &snapshot.plan,
                            running,
                            palette,
                            cx,
                        )
                    })
                    .into_any_element()
            },
        )
        .size_full()
        .pr(px(6.));
        let records = surface(Surface::Paper, palette)
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .when(compact, |card| card.w_full().flex_1())
            .when(!compact, |card| card.flex_1())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(7.))
                    .min_h(px(30.))
                    .px(px(16.))
                    .pt(px(16.))
                    .pb(px(7.))
                    .child(title("平台检索名称", 15.))
                    .children(bulk_copy),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .px(px(16.))
                    .pb(px(16.))
                    .child(rows),
            );
        let config = surface(Surface::Paper, palette)
            .flex_none()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .when(compact, |card| card.w_full().flex_1())
            .when(!compact, |card| card.w(px(278.)))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .min_h(px(30.))
                    .px(px(16.))
                    .pt(px(16.))
                    .pb(px(7.))
                    .child(title("本次录入配置", 15.)),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .px(px(16.))
                    .pb(px(16.))
                    .child(
                        div()
                            .id("system-input-config-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.system_input.progress_config_scroll)
                            .pr(px(6.))
                            .child(receipt_config_fields(&state.plan.config, palette)),
                    ),
            );
        div()
            .w_full()
            .h_full()
            .mx_auto()
            .max_w(px(890.))
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(14.))
            .p(px(if compact { 5. } else { 9. }))
            .child(heading)
            .children(
                self.system_input
                    .error
                    .clone()
                    .map(|error| caption(error, palette.error).px(px(10.)).flex_none()),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap(px(12.))
                    .when(compact, |layout| layout.flex_col())
                    .child(records)
                    .child(config),
            )
    }

    fn receipt_copy(
        &mut self,
        id: &str,
        label: &'static str,
        target: InputCopy,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let copied = self.system_input.copied.as_ref() == Some(&target);
        let width = match &target {
            InputCopy::Config | InputCopy::Names => 108.,
            InputCopy::Unit(_) => 80.,
        };
        self.control(
            id,
            if copied { "已复制" } else { label },
            Tone::Secondary,
            true,
            palette,
            cx,
            move |this, _, cx| this.copy_system_input_result(target.clone(), cx),
        )
        .h(px(30.))
        .min_w(px(width))
        .rounded_full()
    }

    fn input_receipt_row(
        &mut self,
        index: usize,
        unit: &InputUnitState,
        plan: &SystemInputPlan,
        running: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let (status, color) = match unit.status {
            InputUnitStatus::Pending => ("待录入", palette.muted),
            InputUnitStatus::InFlight => ("录入中", palette.selected_text),
            InputUnitStatus::Submitted => ("核对中", palette.selected_text),
            InputUnitStatus::Confirmed => ("已确认", palette.success),
            InputUnitStatus::FailedRetryable => ("待重试", palette.warning),
            InputUnitStatus::NeedsReconcile => ("待核对", palette.warning),
        };
        let name = plan
            .searchable_name(&unit.unit)
            .filter(|name| !name.trim().is_empty());
        let copy = (!running && name.is_some()).then(|| {
            self.receipt_copy(
                &format!("system-input-copy-name-{index}"),
                "复制名称",
                InputCopy::Unit(unit.unit.id.clone()),
                palette,
                cx,
            )
            .flex_none()
        });
        let platform_id = unit
            .receipt
            .as_ref()
            .map(|receipt| format!("平台编号 {}", receipt.external_record_id))
            .or_else(|| {
                unit.observed_record_id
                    .as_ref()
                    .map(|id| format!("待核对编号 {id}"))
            });
        let control = (unit.status == InputUnitStatus::NeedsReconcile && !running).then(|| {
            self.control(
                &format!("system-input-reconcile-{index}"),
                "核对",
                Tone::Secondary,
                self.busy.is_none(),
                palette,
                cx,
                move |this, window, cx| this.show_input_reconciliation(index, window, cx),
            )
            .h(px(29.))
        });
        let name = name.map_or_else(|| unit.unit.title.clone(), |name| name.into_owned());
        let detail = match &plan.config {
            SystemInputConfig::Paper(paper) => {
                if let wordtts_protocol::PaperEntryMode::BySection { templates, .. } =
                    &paper.entry_mode
                {
                    templates
                        .get(&unit.unit.id)
                        .map(|choice| choice.label.clone())
                } else {
                    None
                }
            }
            SystemInputConfig::Textbook(_) => textbook_record_summary(plan, unit),
        };
        div()
            .w_full()
            .min_w_0()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(5.))
            .py(px(11.))
            .border_t_1()
            .border_color(palette.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .flex_1()
                            .min_w_0()
                            .child(name),
                    )
                    .children(copy),
            )
            .children(detail.map(|detail| caption(detail, palette.muted)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(9.))
                            .child(status_pill(status, color))
                            .children(
                                platform_id
                                    .map(|id| caption(id, palette.muted).min_w_0().truncate()),
                            ),
                    )
                    .children(control),
            )
            .children(unit.error.clone().map(|error| caption(error, color)))
    }

    pub(in crate::view::overlay) fn input_reconciliation_panel(
        &mut self,
        index: usize,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some((name, known, kind, external_draft)) =
            self.system_input.state.as_ref().and_then(|state| {
                let unit = state.units.get(index)?;
                Some((
                    state
                        .plan
                        .searchable_name(&unit.unit)
                        .map_or_else(|| unit.unit.title.clone(), |name| name.into_owned()),
                    unit.observed_record_id.clone(),
                    state.plan.kind,
                    unit.external_draft,
                ))
            })
        else {
            return div().child(caption("录入记录已更新，请返回查看。", palette.muted));
        };
        let available = self.busy.is_none();
        let has_id = !self.system_input.field_text(cx).trim().is_empty();
        let (message, can_resume) = match &self.system_input.lookup {
            None => (
                "按名称查询乐学记录。核对内容和音频后再确认。".to_owned(),
                false,
            ),
            Some(EntryLookup::Found {
                record_id: Some(id),
            }) => (format!("查到平台编号 {id}"), known.as_ref() == Some(id)),
            Some(EntryLookup::Found { record_id: None }) => {
                ("查到一条同名记录，请核对平台编号。".into(), false)
            }
            Some(EntryLookup::NotFound) => ("平台没有返回同名记录。".into(), false),
            Some(EntryLookup::MultipleMatches) => {
                ("平台有多条同名记录，请按编号核对。".into(), false)
            }
            Some(EntryLookup::Incomplete) => ("平台只返回了部分记录，请在乐学核对。".into(), false),
        };
        let lookup = self.control(
            "system-input-record-lookup",
            if self.busy == Some("正在查询平台") {
                "查询中"
            } else {
                "查询平台"
            },
            Tone::Secondary,
            available,
            palette,
            cx,
            move |this, _, cx| this.lookup_input_record(index, cx),
        );
        let resume = (can_resume || (external_draft && has_id)).then(|| {
            self.control(
                "system-input-resume-draft",
                match kind {
                    EntryKind::Paper => "继续录入原试卷",
                    EntryKind::Textbook => "继续录入原课文",
                },
                Tone::Secondary,
                available && has_id,
                palette,
                cx,
                move |this, _, cx| this.resume_input_draft(index, cx),
            )
        });
        let retry = self.control(
            "system-input-record-absent",
            "确认没有记录",
            Tone::Secondary,
            available
                && !matches!(
                    self.system_input.lookup,
                    Some(EntryLookup::Found { .. } | EntryLookup::MultipleMatches)
                ),
            palette,
            cx,
            |this, _, cx| this.confirm_reconciliation(false, cx),
        );
        let saved = self.control(
            "system-input-record-present",
            "确认已录入",
            Tone::Primary,
            available && has_id,
            palette,
            cx,
            |this, _, cx| this.confirm_reconciliation(true, cx),
        );
        div()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(9.))
            .child(title(name, 15.).truncate())
            .child(caption(message, palette.muted))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        self.input_editor("平台编号", palette, cx)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(lookup.flex_none()),
            )
            .children(
                self.system_input
                    .error
                    .clone()
                    .map(|error| caption(error, palette.error)),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .children(resume)
                    .child(retry)
                    .child(saved),
            )
    }
}

fn status_pill(label: &'static str, color: Rgba) -> Div {
    div()
        .flex_none()
        .rounded_full()
        .bg(alpha(color, 0.10))
        .px(px(7.))
        .py(px(2.))
        .child(caption(label, color))
}

fn textbook_record_summary(plan: &SystemInputPlan, unit: &InputUnitState) -> Option<String> {
    let SystemInputConfig::Textbook(book) = &plan.config else {
        return None;
    };
    let record = book
        .units
        .iter()
        .find(|record| record.unit_id == unit.unit.id)?;
    let scope = record
        .classification
        .as_ref()
        .unwrap_or(&book.classification);
    let lesson = if record.lesson == record.name_en {
        ""
    } else {
        &record.lesson
    };
    Some(
        [
            record.name_en.as_str(),
            scope.unit.as_str(),
            lesson,
            record.form.label(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · "),
    )
}

fn receipt_config_fields(config: &SystemInputConfig, palette: Palette) -> Div {
    let fields = match config {
        SystemInputConfig::Paper(paper) => {
            let mut region = vec![paper.province_label.clone()];
            if paper.city_label != paper.province_label {
                region.push(paper.city_label.clone());
            }
            vec![
                (
                    "录入方式",
                    if paper.entry_mode.is_whole() {
                        String::new()
                    } else {
                        "分开录入".into()
                    },
                ),
                ("录入地区", region.join(" · ")),
                ("区县", paper.district_labels.join("、")),
                ("平台模板", paper.template_name.clone()),
                ("试卷分类", paper.category.label().to_owned()),
                (
                    "试卷类型",
                    paper.paper_type_label.clone().unwrap_or_default(),
                ),
                (
                    "学段与年级",
                    format!("{} · {}", paper.stage_label, paper.grade_label),
                ),
                (
                    "年份与答题时长",
                    format!("{} 年 · {} 分钟", paper.year, paper.answer_time_minutes),
                ),
            ]
        }
        SystemInputConfig::Textbook(book) => {
            let common = crate::system_input::textbook_summary_book(book);
            let customized = book
                .units
                .iter()
                .filter(|unit| unit.classification.is_some())
                .count();
            vec![
                ("教材版本", common.version.clone()),
                ("学段", common.stage.clone()),
                ("年级", common.grade.clone()),
                ("册别", common.volume.clone()),
                (
                    if book.units.len() == 1 {
                        "教材单元"
                    } else {
                        "共同单元"
                    },
                    common.unit.clone(),
                ),
                (
                    "独立教材位置",
                    if book.units.len() == 1 || customized == 0 {
                        String::new()
                    } else {
                        format!("{customized} 条记录")
                    },
                ),
            ]
        }
    };
    div().flex().flex_col().children(
        fields
            .into_iter()
            .filter(|(_, value)| !value.trim().is_empty())
            .map(|(label, value)| {
                div()
                    .flex()
                    .items_start()
                    .gap(px(12.))
                    .py(px(5.))
                    .child(caption(label, palette.muted).flex_none())
                    .child(
                        div()
                            .text_size(px(13.))
                            .flex_1()
                            .min_w_0()
                            .text_right()
                            .child(value),
                    )
            }),
    )
}
