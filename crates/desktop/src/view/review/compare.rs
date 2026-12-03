use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Bounds, Context, Div, PathBuilder, Pixels, Point, Rgba, Window, canvas, div, point, prelude::*,
    px,
};
use wordtts_protocol::{
    PROMPT_IMITATION_READING, ReviewEntry, ReviewKind, SourceSpan, VocabularyPart,
};

use crate::Desktop;
use crate::components::motion::revealing;
use crate::components::{Icon, Palette, Tone, caption, icon, title, with_tip};
use crate::review::ReviewModel;

use super::source::{SourceTone, legend};

#[derive(Default)]
pub(super) struct CitationGeometry {
    pub source: Cell<Option<(Bounds<Pixels>, Rgba)>>,
    pub viewport: Cell<Option<Bounds<Pixels>>>,
    result_viewport: Cell<Option<Bounds<Pixels>>>,
    result: Cell<Option<Bounds<Pixels>>>,
    field: Cell<Option<Bounds<Pixels>>>,
}

pub(super) type Citation = Rc<CitationGeometry>;

impl Desktop {
    pub(super) fn comparison(
        &mut self,
        model: &ReviewModel,
        width: f32,
        compact: bool,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let inset = if compact { 12. } else { 17. };
        let result_width = (width * 0.31).clamp(272., 348.);
        let gap = if compact { 14. } else { 24. };
        let citation_rail = 10.;
        let reserved_width = if compact {
            citation_rail
        } else {
            result_width + gap
        };
        let source_width = width - 2. * inset - reserved_width;
        let citation = Rc::new(CitationGeometry::default());
        let source = if model.document.kind == ReviewKind::Vocabulary {
            self.workbook_comparison(model, source_width, citation.clone(), palette, cx)
        } else {
            self.word_comparison(model, source_width, citation.clone(), palette, window, cx)
        };
        let result = self.comparison_result(model, citation.clone(), palette, window, cx);
        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(7.))
            .p(px(inset))
            .rounded(px(20.))
            .bg(palette.material())
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .gap(px(gap))
                    .when(compact, |body| body.flex_col().pr(px(citation_rail)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_h_0()
                            .min_w_0()
                            .flex_1()
                            .when(compact, |mut pane| {
                                pane.style().flex_grow = Some(1.6);
                                pane
                            })
                            .w(px(source_width))
                            .child(source),
                    )
                    .child(
                        div()
                            .min_h_0()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .when(compact, |pane| pane.flex_1())
                            .when(!compact, |pane| pane.w(px(result_width)).flex_none())
                            .child(result),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .child(citation_line(citation, compact)),
                    ),
            )
    }

    fn comparison_result(
        &mut self,
        model: &ReviewModel,
        citation: Citation,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let entry = self.review.entry.and_then(|id| model.entry(id));
        let sheet = self
            .review
            .source_sheet
            .as_ref()
            .map(|(name, _)| name.as_str());
        let entries: Vec<_> = model
            .all_entries()
            .into_iter()
            .filter(|entry| {
                sheet.is_none_or(|sheet| {
                    model
                        .row_entries(sheet, entry.sheet_row.unwrap_or(0))
                        .contains(&entry.id)
                })
            })
            .collect();
        let empty_sheet = sheet.is_some() && entries.is_empty();
        let empty_page = sheet.is_none() && self.review.source.is_none();
        let position =
            entry.and_then(|entry| entries.iter().position(|other| other.id == entry.id));
        let prev = position
            .and_then(|pos| pos.checked_sub(1))
            .and_then(|pos| entries.get(pos))
            .map(|item| item.id);
        let next = entries
            .get(position.map_or(0, |pos| pos + 1))
            .map(|item| item.id);
        let label = position.map_or_else(String::new, |pos| {
            format!("{} / {}", pos + 1, entries.len())
        });
        let active = self.overlay.is_none() && self.busy.is_none();
        let mut heading = div()
            .flex_none()
            .h(px(35.))
            .flex()
            .items_center()
            .gap(px(3.))
            .child(title("解析结果", 14.).flex_1())
            .when(!label.is_empty(), |row| {
                row.child(caption(label, palette.muted).mr(px(3.)))
            });
        for (id, target, previous) in [
            ("review-result-previous", prev, true),
            ("review-result-next", next, false),
        ] {
            let label = if previous {
                "上一条结果"
            } else {
                "下一条结果"
            };
            heading = heading.child(with_tip(
                self.control(
                    id,
                    icon(
                        if previous {
                            Icon::ChevronLeft
                        } else {
                            Icon::ChevronRight
                        },
                        palette.muted,
                        13.,
                    ),
                    Tone::Quiet,
                    active && target.is_some(),
                    palette,
                    cx,
                    move |this, _, cx| {
                        if let Some(id) = target {
                            this.review_entry_from_source(id, cx);
                        }
                    },
                )
                .h(px(28.))
                .w(px(26.))
                .px_0(),
                label,
                palette,
            ));
        }
        let scroll = self.review.result_scroll.clone();
        let pane_bounds = citation.clone();
        if std::mem::take(&mut self.review.reveal_result) {
            let citation = citation.clone();
            let scroll = scroll.clone();
            window.on_next_frame(move |window, _| {
                let Some(field) = citation.field.get() else {
                    return;
                };
                let viewport = scroll.bounds();
                let margin = px(8.);
                let height = field
                    .size
                    .height
                    .min((viewport.size.height - margin * 2.).max(px(0.)));
                let top = field.top() - (viewport.top() + margin);
                let bottom = field.top() + height - (viewport.bottom() - margin);
                let adjust = if top < px(0.) {
                    top
                } else {
                    bottom.max(px(0.))
                };
                let offset = scroll.offset();
                let y = (offset.y - adjust).clamp(-scroll.max_offset().y, px(0.));
                if y != offset.y {
                    scroll.set_offset(point(offset.x, y));
                    window.refresh();
                }
            });
        }
        let body = if let Some(entry) = entry {
            self.parsed_evidence(model, entry, citation, palette, cx)
        } else {
            let heading = if empty_sheet {
                "这个工作表没有解析结果"
            } else if empty_page {
                "这一页没有解析结果"
            } else {
                "这处没有解析结果"
            };
            let cell = self
                .review
                .source_sheet
                .as_ref()
                .zip(self.review.sheet_column)
                .and_then(|((sheet, number), column)| {
                    let row = model
                        .document
                        .rows
                        .iter()
                        .find(|row| row.sheet == *sheet && row.number == *number)?;
                    let value = row.text_at(column)?;
                    (!value.is_empty()).then(|| {
                        (
                            format!("{}{}", super::sheet::column_label(column), number),
                            value,
                        )
                    })
                });
            div()
                .p(px(15.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(title(heading, 16.))
                .when(cell.is_none() && !empty_sheet && !empty_page, |inspector| {
                    inspector.child(caption(
                        "选择高亮的原文，查看对应题目或朗读材料。",
                        palette.muted,
                    ))
                })
                .children(cell.map(|(address, value)| {
                    div()
                        .p(px(9.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .rounded(px(8.))
                        .bg(palette.field)
                        .child(caption(address, palette.muted))
                        .child(text_block(value.to_owned(), palette.ink))
                }))
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(heading)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("review-citation-results")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .child(body),
                    )
                    .child(
                        div().absolute().inset_0().child(
                            canvas(
                                move |bounds, _, _| pane_bounds.result_viewport.set(Some(bounds)),
                                |_, _, _, _| {},
                            )
                            .size_full(),
                        ),
                    ),
            )
    }

    fn parsed_evidence(
        &mut self,
        model: &ReviewModel,
        entry: &ReviewEntry,
        citation: Citation,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        if model.document.kind == ReviewKind::Textbook {
            return self.textbook_evidence(model, entry, citation, palette, cx);
        }
        let id = entry.id;
        let active = self.overlay.is_none() && self.busy.is_none();
        let heading = match (model.document.kind, entry.number, entry.sheet_row) {
            (ReviewKind::Paper, Some(number), _) => format!("第 {number} 题"),
            (ReviewKind::Paper, None, _) if entry.prompt.is_empty() => "未编号".to_owned(),
            (ReviewKind::Vocabulary, _, Some(row)) => format!("第 {row} 行"),
            _ => entry.prompt.clone(),
        };
        let source = self.review.source;
        let source_figure = self.review.source_figure;
        let sheet = self.review.source_sheet.clone();
        let current_column = self.review.sheet_column.or_else(|| {
            entry
                .materials
                .iter()
                .find_map(|material| material.sheet_column)
        });
        let source_is_material = |span: SourceSpan| {
            source_figure.is_none()
                && entry.materials.iter().any(|item| {
                    item.source
                        .is_some_and(|origin| origin.contains(span.first))
                })
        };
        let mut chips = div().flex().flex_wrap().gap(px(4.));
        if let Some(span) = entry.source {
            chips = chips.child(
                self.control(
                    "review-cite-entry",
                    if model.document.kind == ReviewKind::Paper {
                        "题目原文"
                    } else {
                        "段落原文"
                    },
                    if source_figure.is_none() && source == Some(span) && !source_is_material(span)
                    {
                        Tone::Selected
                    } else {
                        Tone::Secondary
                    },
                    active,
                    palette,
                    cx,
                    move |this, _, cx| this.show_review_source(Some(span), cx),
                )
                .h(px(25.))
                .px(px(7.))
                .rounded_full(),
            );
        }
        let mut materials = Vec::new();
        let job = self.job.as_ref().unwrap();
        for material in &entry.materials {
            let Some(segment) = job
                .manuscript
                .segments
                .iter()
                .find(|segment| segment.id == material.segment_id)
            else {
                continue;
            };
            let label = match material.part {
                Some(VocabularyPart::Word) => "单词",
                Some(VocabularyPart::Example) => "例句",
                None if material.is_prompt_audio() => "题干音频",
                None => "录音稿",
            };
            materials.push((material, label, segment.text.clone()));
        }
        let mut body = div().flex().flex_col().min_w_0().p(px(14.)).gap(px(10.));
        let card_anchor = div()
            .relative()
            .flex()
            .items_start()
            .gap(px(7.))
            .child(
                div().absolute().inset_0().child(
                    canvas(
                        {
                            let citation = citation.clone();
                            move |bounds, _, _| citation.result.set(Some(bounds))
                        },
                        |_, _, _, _| {},
                    )
                    .size_full(),
                ),
            )
            .child(title(heading, 19.).min_w_0().flex_1())
            .child(
                self.control(
                    "review-cite-detail",
                    "去核对",
                    Tone::Quiet,
                    active,
                    palette,
                    cx,
                    move |this, _, cx| this.review_entry(id, cx),
                )
                .h(px(25.))
                .px(px(5.)),
            );
        body = body.child(card_anchor);
        if entry.source.is_some() {
            body = body.child(chips);
        }
        if entry.inferred_number {
            body = body.child(caption("题号由相邻编号推断", palette.warning));
        }
        if !entry.prompt.is_empty()
            && (model.document.kind != ReviewKind::Textbook || entry.materials.is_empty())
            && model.document.kind != ReviewKind::Vocabulary
            && entry.prompt != PROMPT_IMITATION_READING
        {
            body = body.child(text_block(entry.prompt.clone(), palette.ink));
        }
        let answer_current = source_figure.is_none()
            && source
                .zip(entry.answer_source)
                .is_some_and(|(source, answer)| answer.contains(source.first));
        let answer_is_option = entry.answer_is_option();
        if !entry.options.is_empty() {
            body = body.child(div().flex().flex_col().gap(px(2.)).children(
                entry.options.iter().map(|option| {
                    div()
                        .flex()
                        .gap(px(6.))
                        .py(px(3.))
                        .px(px(5.))
                        .rounded(px(5.))
                        .when(option.correct, |row| row.bg(palette.selected))
                        .child(
                            caption(option.label.clone(), palette.muted)
                                .w(px(14.))
                                .flex_none(),
                        )
                        .child(text_block(option.text.clone(), palette.ink).flex_1())
                        .when(option.correct, |row| {
                            row.child(icon(Icon::Check, palette.blue, 12.))
                        })
                        .when(
                            option.correct && answer_current && answer_is_option,
                            |row| {
                                let citation = citation.clone();
                                row.relative().child(
                                    div().absolute().inset_0().child(
                                        canvas(
                                            move |bounds, _, _| citation.field.set(Some(bounds)),
                                            |_, _, _, _| {},
                                        )
                                        .size_full(),
                                    ),
                                )
                            },
                        )
                }),
            ));
        }
        if !entry.answers.is_empty() && !answer_is_option {
            let count = entry.answers.len();
            let reveal = self.reveal("compare-answers-list", self.review.answers_open);
            let initial = if count <= 3 { count } else { 1 };
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .relative()
                    .rounded(px(7.))
                    .p(px(7.))
                    .when(answer_current, |answer| {
                        let citation = citation.clone();
                        answer.bg(palette.selected).child(
                            div().absolute().inset_0().child(
                                canvas(
                                    move |bounds, _, _| citation.field.set(Some(bounds)),
                                    |_, _, _, _| {},
                                )
                                .size_full(),
                            ),
                        )
                    })
                    .when(count <= 3, |answer| {
                        answer.child(caption("参考答案", palette.muted))
                    })
                    .when(count > 3, |answer| {
                        answer.child(
                            self.control(
                                "review-cite-answers",
                                format!("{count} 条参考答案"),
                                Tone::Quiet,
                                active,
                                palette,
                                cx,
                                |this, _, _| this.review.answers_open = !this.review.answers_open,
                            )
                            .h(px(27.))
                            .px(px(4.))
                            .justify_start(),
                        )
                    })
                    .children(
                        entry
                            .answers
                            .iter()
                            .take(initial)
                            .map(|answer| text_block(answer.clone(), palette.ink)),
                    )
                    .when(count > initial && reveal.visible(), |answer| {
                        answer.child(revealing(
                            div().flex().flex_col().gap(px(4.)).children(
                                entry
                                    .answers
                                    .iter()
                                    .skip(initial)
                                    .map(|answer| text_block(answer.clone(), palette.ink)),
                            ),
                            reveal,
                            4.,
                        ))
                    }),
            );
        }
        let scoring_current = source_figure.is_none()
            && source.is_some_and(|source| {
                [&entry.scoring.keyword, &entry.scoring.wrong_answer]
                    .into_iter()
                    .flatten()
                    .any(|field| field.source.contains(source.first))
            });
        if let Some(scoring) = self.question_scoring(entry, palette, cx) {
            body = body.child(scoring.when(scoring_current, |scoring| {
                let citation = citation.clone();
                scoring
                    .relative()
                    .rounded(px(7.))
                    .bg(palette.selected)
                    .child(
                        div().absolute().inset_0().child(
                            canvas(
                                move |bounds, _, _| citation.field.set(Some(bounds)),
                                |_, _, _, _| {},
                            )
                            .size_full(),
                        ),
                    )
            }));
        }
        let mut cited_spans = Vec::new();
        let mut field_anchor_set = answer_current || scoring_current;
        for (material, label, text) in materials {
            let title_text = material
                .sheet_column
                .zip(sheet.as_ref().map(|(_, row)| *row))
                .map_or_else(
                    || label.to_owned(),
                    |(column, row)| {
                        format!("{label} · {}{row}", super::sheet::column_label(column))
                    },
                );
            let linked_row = sheet
                .as_ref()
                .zip(material.sheet_column)
                .map(|((sheet, row), column)| (sheet.clone(), *row, column));
            let segment = material.segment_id;
            let span = material.source;
            let current = linked_row
                .as_ref()
                .is_some_and(|(_, _, column)| current_column == Some(*column))
                || source.is_some_and(|span| {
                    source_is_material(span)
                        && material
                            .source
                            .is_some_and(|origin| origin.contains(span.first))
                });
            let field_anchor = (current && !field_anchor_set).then(|| citation.clone());
            field_anchor_set |= field_anchor.is_some();
            let duplicate_source = span.is_some_and(|span| cited_spans.contains(&span));
            if let Some(span) = span {
                cited_spans.push(span);
            }
            let cite = (linked_row.is_some() || (span.is_some() && !duplicate_source)).then(|| {
                with_tip(
                    self.control(
                        &format!("review-cite-material-{segment}"),
                        icon(Icon::Paper, palette.blue, 12.),
                        Tone::Quiet,
                        active,
                        palette,
                        cx,
                        move |this, _, cx| {
                            if let Some((sheet, row, column)) = &linked_row {
                                this.reveal_sheet_cell(sheet.clone(), *row, *column, cx);
                            } else {
                                this.show_review_source(span, cx);
                            }
                        },
                    )
                    .w(px(26.))
                    .h(px(24.))
                    .px_0(),
                    "定位到原文",
                    palette,
                )
            });
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .relative()
                    .px(px(9.))
                    .py(px(7.))
                    .gap(px(3.))
                    .children(field_anchor.map(|citation| {
                        div().absolute().inset_0().child(
                            canvas(
                                move |bounds, _, _| citation.field.set(Some(bounds)),
                                |_, _, _, _| {},
                            )
                            .size_full(),
                        )
                    }))
                    .bg(if current {
                        palette.selected
                    } else {
                        palette.field
                    })
                    .rounded(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(caption(title_text, palette.selected_text).flex_1())
                            .children(self.audio_tag(segment, "", palette, cx))
                            .children(
                                material
                                    .plays
                                    .map(|plays| caption(format!("播 {plays} 遍"), palette.muted)),
                            )
                            .children(cite),
                    )
                    .when(
                        !material.is_prompt_audio() || text.trim() != entry.prompt.trim(),
                        |field| field.child(text_block(text, palette.ink)),
                    ),
            );
        }
        if let Some(translation) = &entry.translation {
            body = body.child(text_block(translation.clone(), palette.muted));
        }
        if let Some(span) = source {
            let related: Vec<_> = source_figure
                .map_or_else(
                    || model.related_entries(span.first),
                    |id| model.figure_entries(id).to_vec(),
                )
                .into_iter()
                .filter(|other| *other != id)
                .filter_map(|other| model.entry(other))
                .collect();
            if !related.is_empty() {
                body = body.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.))
                        .items_center()
                        .child(caption("同一原文", palette.muted))
                        .children(
                            related
                                .into_iter()
                                .map(|other| {
                                    let other_id = other.id;
                                    let label = other.number.map_or_else(
                                        || other.prompt.clone(),
                                        |number| format!("第 {number} 题"),
                                    );
                                    self.control(
                                        &format!("review-cite-related-{other_id}"),
                                        div().truncate().child(label),
                                        Tone::Secondary,
                                        active,
                                        palette,
                                        cx,
                                        move |this, _, cx| this.set_cited_entry(Some(other_id), cx),
                                    )
                                    .h(px(25.))
                                    .px(px(7.))
                                    .max_w_full()
                                    .rounded_full()
                                })
                                .collect::<Vec<_>>(),
                        ),
                );
            }
        }
        for figure in entry.figure_ids.iter().filter_map(|id| {
            model
                .document
                .figures
                .iter()
                .find(|figure| figure.id == *id)
        }) {
            let span = figure.source;
            let figure_id = figure.id;
            let can_cite = model.document.render.as_ref().is_some_and(|render| {
                render.pages.iter().any(|page| {
                    page.blocks
                        .iter()
                        .any(|block| block.figure_id == Some(figure_id))
                })
            });
            let selected = can_cite && source_figure == Some(figure_id);
            let anchor = selected.then(|| citation.clone());
            let control = can_cite.then(|| {
                div().flex().justify_end().child(with_tip(
                    self.control(
                        &format!("review-cite-figure-{figure_id}"),
                        icon(Icon::Paper, palette.blue, 12.),
                        Tone::Quiet,
                        active,
                        palette,
                        cx,
                        move |this, _, cx| this.show_review_figure(span, figure_id, cx),
                    )
                    .w(px(26.))
                    .h(px(24.))
                    .px_0(),
                    "定位到原文",
                    palette,
                ))
            });
            body = body.child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .children(anchor.map(|citation| {
                        div().absolute().inset_0().child(
                            canvas(
                                move |bounds, _, _| citation.field.set(Some(bounds)),
                                |_, _, _, _| {},
                            )
                            .size_full(),
                        )
                    }))
                    .children(control)
                    .child(self.figure(figure, palette)),
            );
        }
        body
    }

    fn textbook_evidence(
        &mut self,
        model: &ReviewModel,
        entry: &ReviewEntry,
        citation: Citation,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let reading = super::reading::textbook_paragraph(model, entry);
        let heading = reading
            .as_ref()
            .and_then(|reading| reading.heading.clone())
            .or_else(|| entry.number.map(|number| format!("第 {number} 句")))
            .or_else(|| {
                model
                    .group(&self.review.path)
                    .map(|group| group.title.clone())
            })
            .unwrap_or_else(|| "段落".into());
        let text = reading.map_or_else(|| entry.prompt.clone(), |reading| reading.text);
        let source = entry.source;
        let link = source.map(|span| {
            with_tip(
                self.control(
                    "review-cite-paragraph",
                    icon(Icon::Paper, palette.blue, 13.),
                    Tone::Quiet,
                    self.overlay.is_none(),
                    palette,
                    cx,
                    move |this, _, cx| this.show_review_source(Some(span), cx),
                )
                .h(px(26.))
                .w(px(26.))
                .px_0()
                .rounded_full(),
                "在原文中定位",
                palette,
            )
        });
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .p(px(14.))
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(title(heading, 16.).flex_1())
                    .children(link),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap(px(5.))
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(palette.selected)
                    .child(
                        div().absolute().inset_0().child(
                            canvas(
                                move |bounds, _, _| citation.field.set(Some(bounds)),
                                |_, _, _, _| {},
                            )
                            .size_full(),
                        ),
                    )
                    .child(text_block(text, palette.ink))
                    .children(
                        entry
                            .translation
                            .clone()
                            .map(|note| text_block(note, palette.muted)),
                    ),
            )
    }
}

pub(super) fn legend_row(palette: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .child(legend(SourceTone::Material, palette))
        .child(legend(SourceTone::Entry, palette))
        .child(legend(SourceTone::Inferred, palette))
        .child(legend(SourceTone::Unused, palette))
}

pub(super) fn panel_viewport(citation: Citation) -> impl IntoElement {
    div().absolute().inset_0().child(
        canvas(
            move |bounds, _, _| citation.viewport.set(Some(bounds)),
            |_, _, _, _| {},
        )
        .size_full(),
    )
}

fn citation_line(citation: Citation, compact: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let (Some((source, color)), Some(viewport), Some(result_viewport)) = (
                citation.source.get(),
                citation.viewport.get(),
                citation.result_viewport.get(),
            ) else {
                return;
            };
            let visible = |result: &Bounds<Pixels>| {
                result.top() + px(11.) >= result_viewport.top()
                    && result.top() + px(11.) < result_viewport.bottom()
            };
            let Some(result) = citation
                .field
                .get()
                .filter(visible)
                .or_else(|| citation.result.get().filter(visible))
            else {
                return;
            };
            let y = source.center().y;
            if y < viewport.top()
                || y > viewport.bottom()
                || result.top() < bounds.top()
                || result.top() > bounds.bottom()
            {
                return;
            }
            let start = point(source.right().min(viewport.right() - px(4.)), y);
            if start.x <= viewport.left() {
                return;
            }
            let end;
            let mut path = PathBuilder::stroke(px(1.15));
            path.move_to(start);
            if compact {
                let rail = bounds.right() - px(3.);
                let radius = px(4.);
                end = point(result_viewport.right() + px(1.), result.top() + px(11.));
                path.line_to(point(rail - radius, y));
                path.curve_to(point(rail, y + radius), point(rail, y));
                path.line_to(point(rail, end.y - radius));
                path.curve_to(end, point(rail, end.y));
            } else {
                end = point(result.left() - px(11.), result.top() + px(11.));
                let edge = viewport.right() + px(3.);
                path.line_to(point(edge, y));
                let mid = (edge + end.x) / 2.;
                path.cubic_bezier_to(end, point(mid, y), point(mid, end.y));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, opacity(color, 0.76));
            }
            for position in [start, end] {
                let mut point = PathBuilder::fill();
                let p = |x, y| Point {
                    x: position.x + px(x),
                    y: position.y + px(y),
                };
                point.move_to(p(-2.8, 0.));
                point.curve_to(p(0., -2.8), p(-2.8, -2.8));
                point.curve_to(p(2.8, 0.), p(2.8, -2.8));
                point.curve_to(p(0., 2.8), p(2.8, 2.8));
                point.curve_to(p(-2.8, 0.), p(-2.8, 2.8));
                point.close();
                if let Ok(dot) = point.build() {
                    window.paint_path(dot, color);
                }
            }
        },
    )
    .size_full()
}

pub(super) fn opacity(color: Rgba, a: f32) -> Rgba {
    crate::components::material::alpha(color, a)
}

fn text_block(value: String, color: Rgba) -> Div {
    div()
        .min_w_0()
        .text_size(px(13.))
        .line_height(px(19.))
        .text_color(color)
        .child(value)
}
