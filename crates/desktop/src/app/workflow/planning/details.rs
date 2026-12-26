use super::*;
use std::collections::HashSet;
use wordtts_protocol::ClipOrigin;

// 仅在一次预检通过版本校验后汇总一次，滚动、切页和过渡帧复用结果。
#[derive(Default)]
pub(super) struct Readout {
    roles: Vec<(String, Option<String>)>,
    has_named_speakers: bool,
    fresh: usize,
    imported: usize,
    parameters: Vec<String>,
}

impl Readout {
    pub(super) fn new(plan: &WorkflowPlan, job: &wordtts_protocol::Job) -> Self {
        let scheduled: HashSet<_> = plan.scheduled.iter().copied().collect();
        let mut seen = HashSet::new();
        let mut out = Self::default();
        out.fresh = plan
            .new_batches
            .iter()
            .flatten()
            .collect::<HashSet<_>>()
            .len();
        let imported = job
            .audio
            .iter()
            .filter(|clip| clip.origin == ClipOrigin::Imported)
            .map(|clip| clip.segment_id)
            .collect::<HashSet<_>>();
        for s in job.manuscript.segments.iter().filter(|s| s.included) {
            out.imported += usize::from(imported.contains(&s.id));
            if !scheduled.contains(&s.id) {
                continue;
            }
            for line in s.utterances() {
                out.has_named_speakers |= line.speaker.is_some();
                let id = plan.settings.voice_for(line);
                // 与朗读设置使用同一音色槽位，未单设英语旁白时由默认女声控制。
                let slot = job.settings.fallback_slot(line.slot);
                let label = line.speaker.unwrap_or(slot.label());
                if seen.insert((label, id)) {
                    out.roles.push((label.to_owned(), id.map(str::to_owned)));
                    let params = plan.settings.params_for(line);
                    let base = if line.speaker.is_some() {
                        Default::default()
                    } else {
                        slot.defaults()
                    };
                    if params != base {
                        out.parameters.push(format!(
                            "{label} · 语速 {} · 语调 {} · 音量 {}",
                            params.rate, params.pitch, params.volume
                        ));
                    }
                }
            }
        }
        out
    }
}

fn section(symbol: Icon, label: &str, p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(7.))
        .h(px(30.))
        .flex_none()
        .child(icon(symbol, p.blue, 16.))
        .child(title(label.to_owned(), 15.).flex_1())
}

fn group(p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .pt(px(9.))
        .pb(px(10.))
        .border_t_1()
        .border_color(p.border)
}

fn pair(label: impl Into<String>, value: impl Into<String>, p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .text_size(px(13.))
        .line_height(px(21.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(p.muted)
                .child(label.into()),
        )
        .child(div().max_w(px(190.)).truncate().child(value.into()))
}

fn issues(plan: &WorkflowPlan, input: bool, p: Palette) -> Option<Div> {
    // 首个阻塞原因固定在操作按钮上方。这里只显示其余待办。
    let mut items = plan
        .issues
        .iter()
        .filter(|i| i.kind != IssueKind::Notice)
        .skip(1)
        .filter(|i| {
            let is_input = matches!(i.kind, IssueKind::Input | IssueKind::Catalog)
                || i.kind == IssueKind::Reconciliation
                    && plan.goal == AutomationGoal::Platform
                    && i.field != "batches"
                    && i.field != "audio";
            is_input == input
        })
        .peekable();
    items.peek()?;
    Some(
        div()
            .flex()
            .flex_col()
            .rounded(px(10.))
            .px(px(11.))
            .py(px(8.))
            .gap(px(4.))
            .bg(p.warning_fill)
            .children(items.map(|i| caption(i.message.clone(), p.warning))),
    )
}

fn intent_name(intent: GenerationIntent) -> &'static str {
    match intent {
        GenerationIntent::RefreshChanged => "按改动更新，保留录音",
        GenerationIntent::FillMissing => "只补缺失段落",
        GenerationIntent::ReplaceRecordings => "用合成音替换录音",
        GenerationIntent::RegenerateAll => "重新生成全部选段",
    }
}

impl Desktop {
    fn plan_link(
        &mut self,
        id: &'static str,
        label: impl Into<String>,
        p: Palette,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        self.control(id, label.into(), Tone::Quiet, true, p, cx, action)
            .text_color(p.selected_text)
            .px(px(5.))
            .h(px(26.))
            .rounded(px(7.))
            .text_size(px(12.5))
    }

    pub(super) fn plan_audio_details(
        &mut self,
        plan: &WorkflowPlan,
        stage: Stage,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let audio_only = plan.goal == AutomationGoal::Audio;
        let count = plan.scheduled.len() + plan.retained.len();
        let info = &self.workflow.plan.readout;
        let fresh = info.fresh;
        let recordings = plan.recordings.len();
        let reused = plan.retained.len().saturating_sub(recordings);
        let waiting = plan.scheduled.len().saturating_sub(fresh);
        let mut header = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(title(count.to_string(), 26.).line_height(px(32.)))
            .child(div().text_size(px(14.)).child("段音频"));
        header = header.child(div().flex_1()).when(count > 0, |row| {
            row.child(
                self.plan_link("plan-detail", "段落明细", p, cx, |this, _, _| {
                    this.workflow.plan.segment_page = Some(0);
                    this.focus_after_render = Some("automation-menu");
                }),
            )
        });
        let mut facts = vec![];
        if fresh > 0 {
            facts.push(format!("新合成 {fresh} 段"));
        }
        if waiting > 0 {
            facts.push(format!("待处理 {waiting} 段"));
        }
        if recordings > 0 {
            facts.push(format!("保留录音 {recordings} 段"));
        }
        if reused > 0 {
            facts.push(format!("复用 {reused} 段"));
        }
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pb(px(12.))
            .child(header)
            .when(!facts.is_empty(), |body| {
                body.child(caption(facts.join("  ·  "), p.muted).text_size(px(13.)))
            });
        if plan.blocked() && !plan.new_batches.is_empty() {
            body = body.child(caption(
                format!("预计提交讯飞 {} 份作品，可能计费。", plan.new_batches.len()),
                p.muted,
            ));
        }
        let pending = self.workflow.state.pending_speech.len();
        if pending > 0 {
            body = body.child(caption(
                format!("继续处理已取得编号的 {pending} 份作品"),
                p.muted,
            ));
        }
        let job = self.job.as_ref().unwrap();
        let can_change = !job.audio.is_empty() && stage != Stage::Generating && pending == 0;
        let imported = self.workflow.plan.readout.imported;
        if audio_only && !can_change {
            let preview = div().flex().flex_col().gap(px(6.)).mt(px(3.)).children(
                job.manuscript
                    .segments
                    .iter()
                    .filter(|s| s.included)
                    .take(3)
                    .map(|s| {
                        div()
                            .flex()
                            .items_center()
                            .h(px(22.))
                            .gap(px(9.))
                            .child(caption(format!("{:02}", s.id), p.muted).min_w(px(19.)))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .text_size(px(13.))
                                    .truncate()
                                    .child(
                                        s.text
                                            .chars()
                                            .take(96)
                                            .collect::<String>()
                                            .replace(['\r', '\n'], " "),
                                    ),
                            )
                    }),
            );
            body = body.child(preview);
        }
        if can_change {
            let open = self.workflow.plan.show_intents;
            let intent = self.workflow.plan.intent;
            let label = div()
                .w_full()
                .flex()
                .gap(px(6.))
                .items_center()
                .child(caption("生成方式", p.muted))
                .child(div().flex_1().text_right().child(intent_name(intent)))
                .child(icon(Icon::Chevron, p.muted, 13.));
            body = body.child(
                self.control(
                    "plan-intent",
                    label,
                    Tone::Secondary,
                    true,
                    p,
                    cx,
                    move |this, _, _| this.workflow.plan.show_intents = !open,
                )
                .px(px(9.)),
            );
            if open {
                for (id, option) in [
                    ("update", GenerationIntent::RefreshChanged),
                    ("fill", GenerationIntent::FillMissing),
                    ("replace", GenerationIntent::ReplaceRecordings),
                    ("all", GenerationIntent::RegenerateAll),
                ] {
                    if option == GenerationIntent::ReplaceRecordings && imported == 0 {
                        continue;
                    }
                    let goal = plan.goal;
                    let active = option == intent;
                    let label = div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(intent_name(option))
                        .when(active, |d| d.child(icon(Icon::Check, p.selected_text, 14.)));
                    body = body.child(
                        self.control(
                            &format!("plan-intent-{id}"),
                            label,
                            if active { Tone::Selected } else { Tone::Quiet },
                            true,
                            p,
                            cx,
                            move |this, _, cx| {
                                this.workflow.plan.intent = option;
                                this.load_plan(goal, cx);
                            },
                        )
                        .h(px(30.))
                        .justify_start(),
                    );
                }
            }
            if imported > 0
                && matches!(
                    intent,
                    GenerationIntent::RegenerateAll | GenerationIntent::ReplaceRecordings
                )
            {
                body = body.child(caption(
                    format!("将用合成音替换 {imported} 段导入录音。"),
                    p.warning,
                ));
            }
        }
        body.children(issues(plan, false, p))
    }

    pub(super) fn plan_voice_details(
        &mut self,
        stage: Stage,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut header = section(Icon::Microphone, "角色与音色", p);
        let suggest = matches!(stage, Stage::Draft | Stage::Failed)
            && !self.voice_ui.dirty
            && self.workflow.plan.readout.has_named_speakers;
        let suggestions = suggest.then(|| self.plan_suggestions(false, p, cx));
        if stage != Stage::Generating {
            header = header.child(self.plan_link("plan-voices", "调整", p, cx, Self::plan_voices));
        }
        let job = self.job.as_ref().unwrap();
        let info = &self.workflow.plan.readout;
        let n = info.roles.len();
        let open = self.workflow.plan.show_voices;
        let mut body = group(p).child(header).children(suggestions).children(
            info.roles
                .iter()
                .take(if open { n } else { 3 })
                .map(|(key, id)| {
                    let name = id
                        .as_deref()
                        .and_then(|id| {
                            self.catalog
                                .iter()
                                .chain(&job.voice_snapshot)
                                .find(|v| v.id == id)
                        })
                        .map(|v| v.name.clone());
                    let color = if name.is_some() { p.ink } else { p.warning };
                    pair(key, name.unwrap_or_else(|| "待确认".into()), p).text_color(color)
                }),
        );
        body = body.children(
            info.parameters
                .iter()
                .take(if open { n } else { 3 })
                .map(|line| caption(line.clone(), p.muted)),
        );
        if n > 3 {
            body = body.child(
                self.plan_link(
                    "plan-roles",
                    if open {
                        "收起角色".into()
                    } else {
                        format!("查看全部 {n} 个角色")
                    },
                    p,
                    cx,
                    move |this, _, _| this.workflow.plan.show_voices = !open,
                )
                .justify_start()
                .px_0(),
            );
        }
        body
    }

    pub(super) fn plan_input_details(
        &mut self,
        plan: &WorkflowPlan,
        summary: &PlanSummary,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut header = section(Icon::Paper, "乐学录入", p);
        if let Some(config) = &plan.config {
            let saved = self.workflow.state.draft.as_ref();
            let origin = if saved == Some(config) && self.workflow.state.input_reviewed {
                "已确认"
            } else if saved == Some(config) {
                "已保存"
            } else if saved.is_some() {
                "部分预填，请核对"
            } else {
                "文稿预填，请核对"
            };
            header = header.child(caption(origin, p.muted));
        }
        if !matches!(summary.next, Next::Configure | Next::Done) {
            header = header.child(self.plan_link("plan-config", "编辑", p, cx, |this, _, cx| {
                this.configure_plan(cx)
            }));
        }
        let mut body = group(p).child(header);
        if let Some(config) = &plan.config {
            match config {
                SystemInputConfig::Paper(c) => {
                    let mut values = vec![c.city_label.clone(), c.grade_label.clone()];
                    let default = |key: &str| {
                        if plan
                            .issues
                            .iter()
                            .any(|i| i.kind == IssueKind::Notice && i.field == key)
                        {
                            "（默认）"
                        } else {
                            ""
                        }
                    };
                    if c.year != 0 {
                        values.push(format!("{} 年{}", c.year, default("paper.year")));
                    }
                    if c.answer_time_minutes != 0 {
                        values.push(format!(
                            "{} 分钟{}",
                            c.answer_time_minutes,
                            default("paper.duration")
                        ));
                    }
                    values.retain(|v| !v.is_empty());
                    body = body
                        .child(div().text_size(px(14.)).child(c.name.clone()))
                        .child(caption(values.join(" · "), p.muted));
                    if !c.entry_mode.is_whole() {
                        body = body.child(pair("录入方式", "按大题分开", p));
                    } else if !c.template_name.is_empty() {
                        body = body.child(caption(format!("模板 · {}", c.template_name), p.ink));
                    }
                }
                SystemInputConfig::Textbook(c) => {
                    let class = crate::system_input::textbook_summary_book(c);
                    body = body.child(div().text_size(px(14.)).child(format!(
                        "{} {} {} {}",
                        class.version, class.grade, class.volume, class.unit
                    )));
                }
            }
        }
        body = body.children(issues(plan, true, p));
        let n = plan.units.len();
        if n > 0 {
            let open = self.workflow.plan.show_units;
            let status = if open {
                "收起录入明细".into()
            } else {
                format!(
                    "待提交 {} 份 · 已确认 {} 份",
                    summary.pending,
                    n - summary.pending
                )
            };
            body = body.child(
                self.plan_link("plan-units", status, p, cx, move |this, _, _| {
                    this.workflow.plan.show_units = !open
                })
                .justify_start()
                .px_0(),
            );
            if open {
                for (unit, receipt) in plan.units.iter().zip(&plan.receipts) {
                    body = body.child(caption(unit.clone(), p.ink));
                    if let Some(r) = receipt {
                        body = body.child(caption(
                            format!(
                                "{} · {}",
                                r.external_record_id,
                                if r.manual {
                                    "人工核对"
                                } else {
                                    "平台回读"
                                }
                            ),
                            p.success,
                        ));
                    }
                }
            }
        }
        if !matches!(stage_of(self), Stage::Generating)
            && self.adjustments.is_none()
            && !matches!(summary.next, Next::Done)
            && !plan.issues.iter().any(|i| i.kind == IssueKind::Catalog)
        {
            body = body.child(self.plan_suggestions(true, p, cx));
        }
        body
    }

    fn plan_suggestions(&mut self, input: bool, p: Palette, cx: &mut Context<Self>) -> Div {
        let active = self.workflow.plan.input_suggestions == input
            || matches!(stage_of(self), Stage::Ready | Stage::Accepted);
        let ready = active && self.workflow_review_available();
        let looking = active && self.workflow.review.loading;
        let label = match (input, ready) {
            (true, true) => "挑选录入建议",
            (true, false) => "获取录入建议",
            (false, true) => "挑选音色建议",
            (false, false) => "获取音色建议",
        };
        let mut row = div().flex().flex_col().gap(px(4.));
        if looking {
            return row.child(caption("正在读取本机建议…", p.muted));
        }
        if active && !ready && self.workflow.review.target.is_some() {
            if let Some(error) = self.workflow.review.error.clone() {
                row = row.child(caption(error, p.error));
            } else {
                row = row.child(caption("没有可选建议，可手动调整。", p.muted));
                if self.workflow_review_needs_model() {
                    row = row.child(
                        self.plan_link(
                            "plan-model",
                            "查看判定模型",
                            p,
                            cx,
                            |this, window, cx| this.open_extension_settings(window, cx),
                        )
                        .justify_start()
                        .px_0(),
                    );
                }
                return row;
            }
        }
        let id = if input {
            "plan-suggest-input"
        } else {
            "plan-suggest-voices"
        };
        row.child(
            self.plan_link(id, label, p, cx, move |this, window, cx| {
                if !ready {
                    this.workflow.plan.input_suggestions = input;
                    this.load_workflow_review(cx);
                }
                this.open_workflow_review(window, cx);
            })
            .justify_start()
            .px_0(),
        )
    }
}

fn stage_of(desktop: &Desktop) -> Stage {
    desktop.job.as_ref().unwrap().stage
}

pub(super) const PAGE_SIZE: usize = 8;

impl Desktop {
    pub(super) fn segment_details(
        &mut self,
        plan: &WorkflowPlan,
        page: usize,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = plan.scheduled.len() + plan.retained.len();
        let last = count.saturating_sub(1) / PAGE_SIZE;
        let page = page.min(last);
        let start = page * PAGE_SIZE;
        let title_row = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(title("段落明细", 15.).flex_1())
            .child(caption(
                format!(
                    "{}–{} / {count} 段",
                    start + 1,
                    (start + PAGE_SIZE).min(count)
                ),
                p.muted,
            ));
        let mut nav = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(7.))
            .pt(px(12.))
            .border_t_1()
            .border_color(p.border)
            .child(
                self.control(
                    "segments-back",
                    "返回计划",
                    Tone::Secondary,
                    true,
                    p,
                    cx,
                    |this, _, _| {
                        this.workflow.plan.segment_page = None;
                        this.focus_after_render = Some("plan-detail");
                    },
                )
                .rounded_full(),
            )
            .child(div().flex_1());
        if last > 0 {
            for (id, label, enabled, dest) in [
                ("segments-prev", "上一页", page > 0, page.saturating_sub(1)),
                ("segments-next", "下一页", page < last, page + 1),
            ] {
                nav = nav.child(
                    self.control(id, label, Tone::Quiet, enabled, p, cx, move |this, _, _| {
                        this.workflow.plan.segment_page = Some(dest);
                        this.focus_after_render = Some("automation-menu");
                    })
                    .px(px(6.))
                    .when(enabled, |b| b.text_color(p.selected_text)),
                );
            }
        }
        let job = self.job.as_ref().unwrap();
        let rows = job
            .manuscript
            .segments
            .iter()
            .filter(|s| s.included)
            .skip(start)
            .take(PAGE_SIZE)
            .map(|s| {
                let (badge, color) = if plan.recordings.contains(&s.id) {
                    ("保留录音", p.success)
                } else if plan.retained.contains(&s.id) {
                    ("复用", p.success)
                } else if plan.new_batches.iter().any(|b| b.contains(&s.id)) {
                    ("合成", p.selected_text)
                } else {
                    ("待处理", p.muted)
                };
                let line = div()
                    .id(("plan-line", s.id as usize))
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(39.))
                    .gap(px(9.))
                    .border_b_1()
                    .border_color(p.border)
                    .child(caption(format!("{:02}", s.id), p.muted).min_w(px(18.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .child(
                                s.text
                                    .chars()
                                    .take(128)
                                    .collect::<String>()
                                    .replace(['\r', '\n'], " "),
                            ),
                    )
                    .child(caption(badge, color));
                with_tip(
                    line,
                    format!(
                        "{} · {}",
                        s.location,
                        s.text.chars().take(240).collect::<String>()
                    ),
                    p,
                )
            });
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(title_row)
            .child(
                div()
                    .id(("plan-lines", page))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(nav)
    }
}
