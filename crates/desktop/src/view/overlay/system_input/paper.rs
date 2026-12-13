use gpui::{
    Anchor, Context, Div, FontWeight, Stateful, anchored, deferred, div, point, prelude::*, px,
    uniform_list,
};
use wordtts_protocol::{PaperCategory, PaperChoice, PaperEntryMode};

use super::{field_frame, form_row, input_value_control_left};
use crate::Desktop;
use crate::components::material::{Surface, surface};
use crate::components::motion::revealing;
use crate::components::segmented::Segmented;
use crate::components::{Icon, Palette, Tone, caption, icon, title};
use crate::system_input::{PaperPicker, RegionStep, SystemInputField};

impl Desktop {
    pub(super) fn paper_setup_panel(
        &mut self,
        roomy: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        use SystemInputField::*;
        let paper = self.system_input.paper.clone();
        let practice_count = self.system_input.paper_setup.practice_sections.len();
        if self.system_input.paper_revision_scope_locked() {
            let scope = self.system_input.region_summary();
            return div()
                .flex()
                .flex_col()
                .gap(px(9.))
                .child(caption("可修改尚未提交的专项", palette.ink))
                .child(caption(
                    format!(
                        "{scope} · {}{} · {} 年 · 每份 {} 分钟",
                        paper.stage_label, paper.grade_label, paper.year, paper.answer_time_minutes
                    ),
                    palette.muted,
                ))
                .child(self.paper_practice_list(practice_count, roomy, palette, cx));
        }
        let whole = paper.entry_mode.is_whole();
        let options_error = self
            .system_input
            .paper_setup
            .options_error
            .clone()
            .map(|error| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(caption(error, palette.error).flex_1().min_w_0())
                    .child(self.control(
                        "paper-options-retry",
                        "重试",
                        Tone::Secondary,
                        self.busy.is_none(),
                        palette,
                        cx,
                        |this, _, cx| this.load_paper_options(cx),
                    ))
            });
        let loading = self.system_input.paper_setup.loading_options;
        let has_options = self.system_input.paper_setup.options.is_some();
        let province_hint = if loading {
            "正在读取…"
        } else {
            "请选择省份"
        };
        let city_hint = if paper.province_id.is_empty() {
            "先选省份"
        } else {
            "请选择城市"
        };
        let district_hint = if paper.city_id.is_empty() {
            "先选城市"
        } else {
            "可选"
        };
        let known_grade = self.system_input.paper_setup.grade_from_document
            && !paper.stage_id.is_empty()
            && !paper.grade_id.is_empty();
        let known_year = self.system_input.paper_setup.year_from_document;
        let mut identity = Vec::new();
        let paper_name = whole.then(|| {
            field_frame(
                "试卷名称",
                self.paper_value_field(PaperName, "", palette, cx),
                palette,
            )
        });
        if practice_count > 0 {
            identity.push(self.paper_entry_mode_field(palette, cx));
        } else if !self.system_input.paper_setup.category_from_document {
            identity.push(self.paper_category_field(palette, cx));
        }
        let year = (!known_year).then(|| {
            field_frame(
                "年份",
                self.paper_value_field(PaperYear, " 年", palette, cx),
                palette,
            )
        });
        if whole && paper.category == PaperCategory::ListeningExam {
            let paper_type = paper.paper_type_label.unwrap_or_default();
            identity.push(field_frame(
                "试卷类型",
                self.paper_choice_control(PaperType, paper_type, palette, cx),
                palette,
            ));
        }
        identity.push(field_frame(
            if whole {
                "答题时长"
            } else {
                "每份专项答题时长"
            },
            self.paper_value_field(PaperDuration, " 分钟", palette, cx),
            palette,
        ));
        let school = (!known_grade).then(|| self.paper_school_fields(palette, cx));
        let details = self.paper_recognized_details(known_grade, known_year, palette, cx);
        let district = field_frame(
            "区 / 县（可选）",
            self.paper_region_field(
                RegionStep::District,
                paper.district_labels.join("、"),
                district_hint,
                !paper.city_id.is_empty() && has_options,
                palette,
                cx,
            ),
            palette,
        );
        let regions = vec![
            field_frame(
                "省份",
                self.paper_region_field(
                    RegionStep::Province,
                    paper.province_label,
                    province_hint,
                    has_options,
                    palette,
                    cx,
                ),
                palette,
            ),
            field_frame(
                "城市",
                self.paper_region_field(
                    RegionStep::City,
                    paper.city_label,
                    city_hint,
                    !paper.province_id.is_empty() && has_options,
                    palette,
                    cx,
                ),
                palette,
            ),
            district,
        ];
        let school_year: Vec<_> = school.unwrap_or_default().into_iter().chain(year).collect();
        let form = div()
            .flex()
            .flex_col()
            .gap(px(9.))
            .pb(px(3.))
            .children(options_error)
            .child(form_row(identity))
            .children(paper_name)
            .child(form_row(regions))
            .children((!school_year.is_empty()).then(|| form_row(school_year)));
        if whole {
            return form
                .child(self.paper_template_control(PaperTemplate, palette, cx))
                .children(details);
        }
        form.child(self.paper_practice_list(practice_count, roomy, palette, cx))
            .children(details)
    }

    fn paper_practice_list(
        &mut self,
        count: usize,
        roomy: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let heading = |label| caption(label, palette.muted);
        div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .border_t_1()
            .border_color(palette.border)
            .pt(px(7.))
            .child(paper_practice_row(
                roomy.then(|| heading("大题")),
                heading("专项名称").pl(px(10.)),
                heading("专项模板").pl(px(14.)),
                roomy,
            ))
            .children((0..count).map(|index| self.paper_practice_fields(index, roomy, palette, cx)))
    }

    fn paper_practice_fields(
        &mut self,
        index: usize,
        roomy: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let section = self.system_input.paper_setup.practice_sections[index]
            .title
            .clone();
        let field = SystemInputField::PaperSectionName(index);
        let value = self.system_input.paper_field_value(field);
        let template = SystemInputField::PaperSectionTemplate(index);
        let heading = caption(section, palette.ink).font_weight(FontWeight::MEDIUM);
        if self.system_input.paper_revision_locks_section(index) {
            return paper_practice_row(
                Some(heading.child(caption("已提交", palette.muted))),
                caption(value, palette.muted).px(px(10.)),
                caption(self.system_input.paper_field_value(template), palette.muted).px(px(14.)),
                roomy,
            );
        }
        let name = self.inline_value_field(
            &format!("paper-section-name-{index}"),
            field,
            value,
            "",
            palette,
            cx,
        );
        paper_practice_row(
            Some(heading),
            self.anchor_paper_issue(field, name),
            self.paper_template_control(template, palette, cx),
            roomy,
        )
    }

    fn paper_entry_mode_field(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let rail = Segmented::new(
            if self.system_input.paper.entry_mode.is_whole() {
                "paper-entry-whole"
            } else {
                "paper-entry-by-section"
            },
            self.view_motion.paper_category.clone(),
            palette,
            !self.appearance.reduced_motion && !self.keyboard_focus,
        );
        let control = rail.track().w_full().children(
            [
                ("paper-entry-whole", "整套录入", PaperEntryMode::Whole),
                (
                    "paper-entry-by-section",
                    "分开录入",
                    PaperEntryMode::BySection {
                        templates: Default::default(),
                        names: Default::default(),
                    },
                ),
            ]
            .map(|(id, label, mode)| {
                self.sheet_tab(&rail, id, label, palette, cx, move |this, _, cx| {
                    this.set_paper_entry_mode(mode.clone(), cx);
                })
                .flex_1()
            }),
        );
        field_frame("录入方式", control, palette)
    }

    fn paper_category_field(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let category_rail = Segmented::new(
            match self.system_input.paper.category {
                PaperCategory::ListeningExam => "paper-category-exam",
                PaperCategory::QuestionPractice => "paper-category-practice",
            },
            self.view_motion.paper_category.clone(),
            palette,
            !self.appearance.reduced_motion && !self.keyboard_focus,
        );
        let options = [
            ("paper-category-practice", PaperCategory::QuestionPractice),
            ("paper-category-exam", PaperCategory::ListeningExam),
        ];
        let control = category_rail
            .track()
            .w_full()
            .children(options.map(|(id, category)| {
                self.sheet_tab(
                    &category_rail,
                    id,
                    category.label(),
                    palette,
                    cx,
                    move |this, _, cx| this.set_paper_category(category, cx),
                )
                .flex_1()
            }));
        field_frame("试卷分类", control, palette)
    }

    fn paper_school_fields(&mut self, palette: Palette, cx: &mut Context<Self>) -> Vec<Div> {
        let stage = self.system_input.paper.stage_label.clone();
        let grade = self.system_input.paper.grade_label.clone();
        vec![
            field_frame(
                "学段",
                self.paper_choice_control(SystemInputField::PaperStage, stage, palette, cx),
                palette,
            ),
            field_frame(
                "年级",
                self.paper_choice_control(SystemInputField::PaperGrade, grade, palette, cx),
                palette,
            ),
        ]
    }

    fn paper_recognized_details(
        &mut self,
        known_grade: bool,
        known_year: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let known_category = self.system_input.paper_setup.category_from_document
            && self.system_input.paper_setup.practice_sections.is_empty();
        if !known_grade && !known_year && !known_category {
            return None;
        }
        let mut facts = Vec::new();
        let paper = &self.system_input.paper;
        if known_category {
            facts.push(paper.category.label().into());
        }
        if known_grade {
            facts.push(paper.stage_label.clone());
            facts.push(paper.grade_label.clone());
        }
        if known_year {
            facts.push(format!("{} 年", paper.year));
        }
        let open = self.system_input.paper_setup.details_open;
        let reveal = self.reveal("paper-document-details", open);
        let disclosure = self.setup_disclosure(
            "paper-document-details",
            "识别信息",
            facts.join(" · "),
            reveal.progress,
            palette,
            cx,
            |this, _, cx| {
                if this.finish_active_field(cx) {
                    this.system_input.paper_setup.details_open =
                        !this.system_input.paper_setup.details_open;
                    if this.system_input.paper_setup.details_open {
                        this.system_input.setup_scroll.scroll_to_bottom();
                    }
                    this.system_input.expanded_catalog = None;
                    cx.notify();
                }
            },
        );
        let mut section = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .border_t_1()
            .border_color(palette.border)
            .pt(px(3.))
            .child(disclosure);
        if open || reveal.visible() {
            let mut fields = div().flex().flex_col().gap(px(8.));
            if known_grade {
                fields = fields.child(form_row(self.paper_school_fields(palette, cx)));
            }
            if known_year || known_category {
                let mut row = Vec::new();
                if known_category {
                    row.push(self.paper_category_field(palette, cx));
                }
                if known_year {
                    row.push(field_frame(
                        "年份",
                        self.paper_value_field(SystemInputField::PaperYear, " 年", palette, cx),
                        palette,
                    ));
                }
                fields = fields.child(form_row(row));
            }
            section = section.child(revealing(fields, reveal, 4.));
        }
        Some(section)
    }

    fn anchor_paper_issue(&self, field: SystemInputField, body: Div) -> Div {
        let Some(anchor) = self.system_input.paper_anchor(field) else {
            return body;
        };
        div().w_full().child(
            body.id("paper-next-field")
                .w_full()
                .anchor_scroll(Some(anchor)),
        )
    }

    fn paper_value_field(
        &mut self,
        field: SystemInputField,
        suffix: &'static str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let field_view = self.inline_value_field(
            field.paper_focus_id().expect("paper text field"),
            field,
            self.system_input.paper_field_value(field),
            suffix,
            palette,
            cx,
        );
        self.anchor_paper_issue(field, field_view)
    }

    fn paper_region_field(
        &mut self,
        step: RegionStep,
        value: String,
        placeholder: &str,
        enabled: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let field = match step {
            RegionStep::Province => SystemInputField::Province,
            RegionStep::City => SystemInputField::City,
            RegionStep::District => SystemInputField::Region,
        };
        let active = self.system_input.expanded_catalog == Some(field);
        let reveal = self.menu_reveal(format!("paper-menu-{field:?}"), active);
        let empty = value.trim().is_empty();
        let button = self
            .selectable_control(
                step.focus_id(),
                input_value_control_left(
                    if empty { placeholder.into() } else { value },
                    empty,
                    reveal.progress,
                    palette,
                ),
                active,
                enabled && self.busy.is_none(),
                palette,
                cx,
                move |this, window, cx| {
                    if active {
                        this.close_paper_search(cx);
                    } else {
                        this.open_paper_search(field, window, cx);
                    }
                },
            )
            .h(px(36.))
            .px_0();
        let popover = (active || reveal.visible()).then(|| {
            let menu = self.paper_search_menu(field, palette, cx);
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
            .child(self.anchor_paper_issue(field, button))
            .children(popover)
    }

    fn paper_choice_control(
        &mut self,
        field: SystemInputField,
        value: String,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let active = self.system_input.expanded_catalog == Some(field);
        let reveal = self.menu_reveal(format!("paper-menu-{field:?}"), active);
        let empty = value.trim().is_empty();
        let placeholder = self
            .system_input
            .paper_choice_hint(field)
            .unwrap_or("请选择");
        let enabled = self.busy.is_none() && !self.system_input.paper_choices(field).is_empty();
        let button = self
            .selectable_control(
                field.paper_focus_id().unwrap_or("paper-choice"),
                input_value_control_left(
                    if empty { placeholder.into() } else { value },
                    empty,
                    reveal.progress,
                    palette,
                ),
                active,
                enabled,
                palette,
                cx,
                move |this, _, cx| {
                    if !this.finish_active_field(cx) {
                        return;
                    }
                    this.system_input.close_editor();
                    this.system_input.expanded_catalog = (!active).then_some(field);
                    cx.notify();
                },
            )
            .h(px(36.))
            .px_0();
        let popover = (active || reveal.visible()).then(|| {
            let menu = self.paper_choice_menu(field, palette, cx);
            div().absolute().right_0().top_full().child(
                deferred(
                    anchored()
                        .anchor(Anchor::TopRight)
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
            .child(self.anchor_paper_issue(field, button))
            .children(popover)
    }

    fn paper_choice_menu(
        &mut self,
        field: SystemInputField,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let choices = self.system_input.paper_choices(field);
        let mut list = div()
            .id("inline-paper-choice-list")
            .flex()
            .flex_col()
            .gap(px(2.))
            .max_h(px(220.))
            .overflow_y_scroll()
            .pr(px(4.));
        for choice in choices {
            let selected = self.system_input.paper_choice_selected(field, &choice);
            let id = choice.id.clone();
            list = list.child(
                self.selectable_control(
                    &format!("inline-paper-choice-{}-{id}", field.title()),
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().flex_1().truncate().child(choice.label.clone()))
                        .children(selected.then(|| icon(Icon::Check, palette.selected_text, 14.))),
                    selected,
                    true,
                    palette,
                    cx,
                    move |this, _, cx| this.select_inline_paper_choice(field, &id, cx),
                )
                .justify_start(),
            );
        }
        surface(Surface::Popover, palette)
            .id("inline-paper-choice-menu")
            .occlude()
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .flex()
            .flex_col()
            .gap(px(3.))
            .w(px(220.))
            .p(px(5.))
            .child(caption(field.title(), palette.muted).px(px(6.)).py(px(3.)))
            .child(list)
    }

    fn paper_template_control(
        &mut self,
        field: SystemInputField,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let (id, label) = match field {
            SystemInputField::PaperSectionTemplate(index) => (
                if index == 0 {
                    "paper-template".into()
                } else {
                    format!("paper-template-{index}")
                },
                None,
            ),
            _ => ("paper-template".into(), Some("平台模板")),
        };
        let active = self.system_input.expanded_catalog == Some(field);
        let reveal = self.menu_reveal(format!("paper-menu-{id}"), active);
        let template = self.system_input.paper_field_value(field);
        let blocker = self.system_input.paper_choice_hint(field);
        let empty = template.is_empty();
        let busy = self.system_input.paper_setup.templates.busy();
        let value = if !empty {
            template
        } else if let Some(reason) = blocker {
            reason.into()
        } else if busy {
            "正在同步模板…".into()
        } else if self.system_input.checking_paper_templates() {
            "正在核对题型…".into()
        } else {
            "请选择模板".into()
        };
        let button = self
            .selectable_control(
                &id,
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .children(label.map(|label| {
                        caption(label, palette.ink)
                            .max_w(px(210.))
                            .truncate()
                            .flex_none()
                    }))
                    .child(input_value_control_left(
                        value,
                        empty,
                        reveal.progress,
                        palette,
                    )),
                active,
                blocker.is_none() && self.busy.is_none(),
                palette,
                cx,
                move |this, window, cx| {
                    if active {
                        this.close_paper_search(cx);
                    } else {
                        this.open_paper_search(field, window, cx);
                    }
                },
            )
            .h(px(36.))
            .px_0();
        let popover = (active || reveal.visible()).then(|| {
            let menu = self.paper_search_menu(field, palette, cx);
            let right_aligned = label.is_none();
            div()
                .absolute()
                .top_full()
                .when(right_aligned, |position| position.right_0())
                .when(!right_aligned, |position| position.left_0())
                .child(
                    deferred(
                        anchored()
                            .anchor(if right_aligned {
                                Anchor::TopRight
                            } else {
                                Anchor::TopLeft
                            })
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
            .child(self.anchor_paper_issue(field, button))
            .children(popover)
    }

    fn paper_search_menu(
        &mut self,
        field: SystemInputField,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let region = matches!(
            field,
            SystemInputField::Province | SystemInputField::City | SystemInputField::Region
        );
        let (heading, placeholder) = match field {
            SystemInputField::Province => ("选择省份", "搜索省份"),
            SystemInputField::City => ("选择城市", "搜索城市"),
            SystemInputField::Region => ("选择区县", "搜索区县"),
            SystemInputField::PaperSectionTemplate(_) => ("选择专项模板", "搜索模板"),
            _ => ("选择平台模板", "搜索模板"),
        };
        let query = self.system_input.field_text(cx).to_owned();
        let choices = if region {
            self.system_input.filtered_region_choices(&query)
        } else {
            self.system_input.filtered_paper_choices(field, &query)
        };
        let count = choices.len();
        let empty_hint = if count > 0 {
            None
        } else if !query.trim().is_empty() {
            Some("没有匹配项".to_owned())
        } else if field.is_paper_template() && self.system_input.checking_paper_templates() {
            Some("正在核对模板题型…".to_owned())
        } else if region {
            Some(
                match field {
                    SystemInputField::Province => "地区数据暂不可用",
                    SystemInputField::City => "这个省份没有城市选项",
                    _ => "这个城市没有区县选项",
                }
                .to_owned(),
            )
        } else {
            Some("当前录入条件没有匹配的模板".to_owned())
        };
        let search = self.input_editor(placeholder, palette, cx).flex_none();
        let entity = cx.entity();
        let rows: Vec<PaperChoice> = choices;
        let list = uniform_list("paper-search-list", count, move |range, _, cx| {
            entity.update(cx, |this, cx| {
                range
                    .map(|index| this.paper_choice_row(field, &rows[index], palette, cx))
                    .collect::<Vec<_>>()
            })
        })
        .track_scroll(&self.system_input.field_scroll)
        .w_full()
        .h(px((count as f32 * 38.).clamp(38., 228.)));
        let footer = (field == SystemInputField::Region).then(|| {
            let selected = self.system_input.pending_district_count();
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .child(
                    caption(
                        if selected == 0 {
                            "未选择区县".to_owned()
                        } else {
                            format!("已选 {selected} 个区县")
                        },
                        palette.muted,
                    )
                    .flex_1(),
                )
                .child(
                    self.control(
                        "paper-districts-done",
                        "完成",
                        Tone::Primary,
                        true,
                        palette,
                        cx,
                        |this, _, cx| this.finish_inline_districts(cx),
                    )
                    .h(px(28.)),
                )
        });
        let context = field
            .is_paper_template()
            .then(|| self.system_input.region_summary())
            .filter(|summary| !summary.trim().is_empty())
            .map(|summary| caption(summary, palette.muted).truncate().px(px(6.)));
        surface(Surface::Popover, palette)
            .id("paper-search-menu")
            .occlude()
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .flex()
            .flex_col()
            .gap(px(4.))
            .w(px(if region { 260. } else { 320. }))
            .p(px(6.))
            .child(caption(heading, palette.muted).px(px(6.)).py(px(3.)))
            .children(context)
            .child(search)
            .children(empty_hint.map(|hint| caption(hint, palette.muted).px(px(6.)).py(px(8.))))
            .children((count > 0).then_some(list))
            .children(footer)
    }

    pub(super) fn paper_sync_button(
        &mut self,
        id: &'static str,
        tone: Tone,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let busy = self.system_input.paper_setup.templates.busy();
        let label = if busy {
            "正在同步…"
        } else {
            "同步模板"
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
            |this, _, cx| this.sync_paper_templates(cx),
        )
        .h(px(30.))
    }

    pub(super) fn paper_picker_panel(
        &mut self,
        picker: PaperPicker,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let label = match picker {
            PaperPicker::Region(_) => match self.system_input.region_step {
                RegionStep::Province => "选择省份",
                RegionStep::City => "选择城市",
                RegionStep::District => "选择区县",
            },
            PaperPicker::Template => "选择平台模板",
        };
        let back = self
            .control(
                "paper-picker-back",
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(icon(Icon::ChevronLeft, palette.muted, 13.))
                    .child("返回配置"),
                Tone::Quiet,
                true,
                palette,
                cx,
                |this, _, cx| this.close_paper_picker(cx),
            )
            .h(px(30.))
            .px(px(7.));
        let view = match picker {
            PaperPicker::Template => self.paper_template_panel(palette, cx),
            PaperPicker::Region(_) => self.region_choice_panel(palette, cx),
        };
        div()
            .h_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && !event.is_held {
                    if this.system_input.expanded_catalog.take().is_some() {
                        cx.notify();
                    } else {
                        this.close_paper_picker(cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(back)
                    .child(title(label, 15.)),
            )
            .child(view)
    }

    fn paper_template_panel(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let query = self.system_input.field_text(cx);
        let choices = self
            .system_input
            .filtered_paper_choices(SystemInputField::PaperTemplate, query);
        let syncing = self.system_input.paper_setup.templates.busy();
        let empty_hint = if !choices.is_empty() {
            None
        } else if !query.trim().is_empty() {
            Some("没有匹配的模板")
        } else if !self.system_input.paper_setup.templates.has_data() {
            Some("同步目录后会列出当前地区可用的模板")
        } else {
            Some("当前录入条件没有匹配的模板")
        };
        let context = self.system_input.region_summary();
        let search = self.input_editor("搜索模板", palette, cx).flex_none();
        let entity = cx.entity();
        let list = uniform_list("paper-template-list", choices.len(), move |range, _, cx| {
            entity.update(cx, |this, cx| {
                range
                    .map(|index| {
                        this.paper_choice_row(
                            SystemInputField::PaperTemplate,
                            &choices[index],
                            palette,
                            cx,
                        )
                    })
                    .collect::<Vec<_>>()
            })
        })
        .track_scroll(&self.system_input.field_scroll)
        .w_full()
        .flex_1()
        .min_h_0();
        let sync = self
            .control(
                "paper-template-sync-field",
                if syncing {
                    "正在同步…"
                } else if self.system_input.paper_setup.templates.has_data() {
                    "重新同步模板"
                } else {
                    "同步模板目录"
                },
                Tone::Secondary,
                !syncing && self.busy.is_none(),
                palette,
                cx,
                |this, _, cx| this.sync_paper_templates(cx),
            )
            .flex_none()
            .h(px(32.));
        let failure =
            self.system_input
                .paper_setup
                .templates
                .detail()
                .and_then(|(message, failed)| {
                    failed.then(|| caption(message.to_owned(), palette.error))
                });
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(caption(context, palette.muted).truncate())
            .child(search)
            .children(empty_hint.map(|hint| caption(hint, palette.muted).flex_1().p(px(12.))))
            .children(empty_hint.is_none().then_some(list))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().min_w_0().flex_1().children(failure).children(
                        syncing.then(|| caption("需要登录时，请在浏览器中完成", palette.muted)),
                    ))
                    .child(sync),
            )
    }

    fn region_choice_panel(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let step = self.system_input.region_step;
        let caption_row = match step {
            RegionStep::Province => div(),
            RegionStep::City => {
                let province = self
                    .system_input
                    .pending_province()
                    .unwrap_or_default()
                    .to_owned();
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(
                        self.control(
                            "region-province",
                            province,
                            Tone::Secondary,
                            true,
                            palette,
                            cx,
                            |this, _, cx| this.set_region_step(RegionStep::Province, cx),
                        )
                        .h(px(25.))
                        .px(px(7.)),
                    )
                    .child(icon(Icon::ChevronRight, palette.muted, 11.))
            }
            RegionStep::District => {
                div().child(caption(self.system_input.region_summary(), palette.muted))
            }
        };
        let query = self.system_input.field_text(cx).to_owned();
        let choices = self.system_input.filtered_region_choices(&query);
        let placeholder = match step {
            RegionStep::Province => "搜索省份",
            RegionStep::City => "搜索城市",
            RegionStep::District => "搜索区县",
        };
        let search = self.input_editor(placeholder, palette, cx).flex_none();
        let empty_hint = choices.is_empty().then(|| {
            if !query.trim().is_empty() {
                "没有匹配的选项".to_owned()
            } else {
                match step {
                    RegionStep::Province => "地区数据暂不可用".to_owned(),
                    RegionStep::City => "这个省份没有城市选项".to_owned(),
                    RegionStep::District => "这个城市没有区县选项".to_owned(),
                }
            }
        });
        let entity = cx.entity();
        let list = uniform_list("region-choice-list", choices.len(), move |range, _, cx| {
            entity.update(cx, |this, cx| {
                range
                    .map(|index| {
                        this.paper_choice_row(
                            SystemInputField::Region,
                            &choices[index],
                            palette,
                            cx,
                        )
                    })
                    .collect::<Vec<_>>()
            })
        })
        .track_scroll(&self.system_input.field_scroll)
        .w_full()
        .flex_1()
        .min_h_0();
        let has_choices = empty_hint.is_none();
        let selected = self.system_input.pending_district_count();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(
                (step != RegionStep::Province)
                    .then(|| caption_row.h(px(25.)).flex_none().flex().items_center()),
            )
            .child(search)
            .children(empty_hint.map(|hint| caption(hint, palette.muted).flex_1().p(px(12.))))
            .children(has_choices.then_some(list))
            .children((step == RegionStep::District).then(|| {
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        caption(
                            if selected == 0 {
                                "未选择区县".to_owned()
                            } else {
                                format!("已选 {selected} 个区县")
                            },
                            palette.muted,
                        )
                        .flex_1(),
                    )
                    .child(self.control(
                        "region-done",
                        "完成",
                        Tone::Primary,
                        true,
                        palette,
                        cx,
                        |this, _, cx| this.finish_region_picker(cx),
                    ))
            }))
    }

    fn paper_choice_row(
        &mut self,
        field: SystemInputField,
        choice: &PaperChoice,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = choice.id.clone();
        let selected = if field == SystemInputField::Region {
            self.system_input.region_choice_selected(choice)
        } else {
            self.system_input.paper_choice_selected(field, choice)
        };
        let fit = field
            .is_paper_template()
            .then(|| self.system_input.paper_template_fit(field, choice))
            .flatten();
        let row = div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(choice.label.clone()),
            )
            .children(fit.map(|label| caption(label, palette.muted).flex_none()))
            .children(selected.then(|| icon(Icon::Check, palette.selected_text, 15.)));
        div().w_full().h(px(38.)).child(
            self.selectable_control(
                &format!("paper-choice-{id}"),
                row,
                selected,
                true,
                palette,
                cx,
                move |this, _, cx| {
                    if matches!(
                        field,
                        SystemInputField::Province
                            | SystemInputField::City
                            | SystemInputField::Region
                    ) {
                        this.select_inline_region(field, &id, cx);
                    } else if this.system_input.expanded_catalog == Some(field) {
                        this.select_inline_paper_choice(field, &id, cx);
                    }
                },
            )
            .w_full(),
        )
    }
}

fn paper_practice_row(section: Option<Div>, name: Div, template: Div, roomy: bool) -> Div {
    let cells = div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(10.))
        .child(name.flex_1().w_0().min_w_0())
        .child(template.w(px(176.)).flex_none());
    if roomy {
        div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(10.))
            .children(section.map(|section| section.w(px(116.)).flex_none()))
            .child(cells.flex_1().w_0().min_w_0())
    } else {
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(section)
            .child(cells)
    }
}
