use std::collections::HashSet;

use gpui::{
    AnyElement, Context, Div, FontWeight, HighlightStyle, Rgba, Stateful, StyledText, TextAlign,
    div, list, prelude::*, px,
};
use wordtts_protocol::{
    ReviewEntry, ReviewFigureContent, ReviewKind, ReviewParagraph, ReviewTableRow, VocabularyPart,
};

use crate::Desktop;
use crate::components::segmented::Segmented;
use crate::components::{Palette, Tone, caption, title};
use crate::review::{ReviewModel, SourceBlock};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum SourceTone {
    Material,
    Inferred,
    Entry,
    Group,
    Unused,
}

impl SourceTone {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Material => "已截取",
            Self::Inferred => "题号推断",
            Self::Entry => "已识别",
            Self::Group => "结构",
            Self::Unused => "未截取",
        }
    }

    pub(super) fn fill(self, palette: Palette) -> Rgba {
        match self {
            Self::Material => palette.selected,
            Self::Inferred => palette.warning_fill,
            Self::Entry | Self::Group => palette.field,
            Self::Unused => palette.paper,
        }
    }

    pub(super) fn accent(self, palette: Palette) -> Rgba {
        match self {
            Self::Material => palette.blue,
            Self::Inferred => palette.warning,
            Self::Entry => palette.selected_text,
            Self::Group => palette.muted,
            Self::Unused => palette.border,
        }
    }
}

pub(super) struct SourceLinks {
    pub entries: Vec<u32>,
    pub materials: Vec<u32>,
    pub groups: Vec<Vec<usize>>,
}

impl Desktop {
    pub(super) fn review_mode_bar(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let comparing = self.review.source_open;
        let audio = self.review.audio_open;
        let entry = self.review.entry_open;
        let has_entry = self.system_input.state.is_some();
        let show_audio = matches!(
            self.visible_stage(),
            wordtts_protocol::Stage::Ready | wordtts_protocol::Stage::Accepted
        );
        let active = self.can_browse_paper();
        let preview = if self.document_entry_kind().is_some() {
            "录入内容预览"
        } else {
            "音频预览"
        };
        let selected = if entry && has_entry {
            "review-mode-entry"
        } else if audio && show_audio {
            "review-mode-audio"
        } else if comparing {
            "review-mode-source"
        } else {
            "review-mode-result"
        };
        let rail = Segmented::new(
            selected,
            self.view_motion.review.clone(),
            palette,
            !self.appearance.reduced_motion && !self.keyboard_focus,
        );
        rail.track()
            .child(rail.item(
                "review-mode-result",
                self.control(
                    "review-mode-result",
                    preview,
                    rail.tone("review-mode-result"),
                    active,
                    palette,
                    cx,
                    |this, _, cx| {
                        this.stop_audio();
                        this.review.audio_open = false;
                        this.review.entry_open = false;
                        this.review.reset_detail();
                        cx.notify();
                    },
                ),
            ))
            .child(rail.item(
                "review-mode-source",
                self.control(
                    "review-mode-source",
                    "原文对照",
                    rail.tone("review-mode-source"),
                    active,
                    palette,
                    cx,
                    |this, _, cx| {
                        this.review.entry_open = false;
                        if !this.review.source_open {
                            this.stop_audio();
                            this.open_review_source(cx);
                        }
                        cx.notify();
                    },
                ),
            ))
            .when(show_audio, |bar| {
                bar.child(rail.item(
                    "review-mode-audio",
                    self.control(
                        "review-mode-audio",
                        "试听列表",
                        rail.tone("review-mode-audio"),
                        self.overlay.is_none(),
                        palette,
                        cx,
                        |this, _, cx| this.open_audio_review(cx),
                    ),
                ))
            })
            .when(has_entry, |bar| {
                bar.child(rail.item(
                    "review-mode-entry",
                    self.control(
                        "review-mode-entry",
                        "录入",
                        rail.tone("review-mode-entry"),
                        self.overlay.is_none(),
                        palette,
                        cx,
                        |this, _, cx| this.show_system_input(cx),
                    ),
                ))
            })
    }

    pub(super) fn source_comparison(
        &mut self,
        model: &ReviewModel,
        compact: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if let Some(status) = self.review.layout_status() {
            return div()
                .id("review-layout-status")
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .child(caption(status, palette.muted))
                .when(self.review.layout_failed(), |panel| {
                    panel.child(self.control(
                        "retry-review-layout",
                        "重试",
                        Tone::Quiet,
                        self.can_browse_paper(),
                        palette,
                        cx,
                        |this, _, cx| this.ensure_review_layout(cx),
                    ))
                });
        }
        let path = self.review.path.clone();
        let blocks = self.review.source_blocks(model, &path);
        let kind = model.document.kind;
        let document_title = self
            .job
            .as_ref()
            .map(|job| job.manuscript.title.clone())
            .unwrap_or_default();
        let first_number = model.document.paragraphs.first().map(|p| p.number);
        let cache_key = (path, blocks.len());
        let (extracted, inferred, unused) = match &self.review.source_summary {
            Some((path, count, totals)) if *path == cache_key.0 && *count == cache_key.1 => *totals,
            _ => {
                let mut totals = (0, 0, 0);
                for id in blocks.iter() {
                    if let Some(block) = model.source_block(*id) {
                        match source_tone(model, block, &source_links(model, block)) {
                            SourceTone::Material => totals.0 += 1,
                            SourceTone::Inferred => totals.1 += 1,
                            SourceTone::Unused => totals.2 += 1,
                            _ => {}
                        }
                    }
                }
                self.review.source_summary = Some((cache_key.0.clone(), cache_key.1, totals));
                totals
            }
        };
        if blocks.is_empty() {
            return div()
                .id("review-source-excerpts")
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(10.))
                .pr(px(4.))
                .pb(px(16.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .p(px(16.))
                        .rounded(px(10.))
                        .bg(palette.field)
                        .child(title("这份任务没有保存原文块", 16.))
                        .child(caption("请重新导入原文件后再核对。", palette.muted)),
                );
        }
        let unit = if kind == ReviewKind::Vocabulary {
            "行"
        } else {
            "块"
        };
        let format_name = match kind {
            ReviewKind::Vocabulary => "Excel 行摘录",
            _ => "Word 原文摘录",
        };
        let summary = format!(
            "{format_name} · {} {unit}原文 · {extracted} {unit}已截取 · {unused} {unit}未截取",
            blocks.len()
        );
        if self.review.source_list_key.as_ref() != Some(&cache_key) {
            self.review.source_list.reset(blocks.len() + 1);
            self.review.source_list_key = Some(cache_key);
        }
        if let Some(index) = self.review.pending_source_reveal.take() {
            // 摘录列表的第 0 项是说明栏，定位按块序号偏移。
            self.review.source_list.scroll_to(gpui::ListOffset {
                item_ix: index + 1,
                offset_in_item: px(0.),
            });
        }
        let entity = cx.entity();
        let list_model = self.review.model.clone().unwrap();
        // 大文档的原文块数以千计，只构建可见行；第 0 行是说明栏。
        let rows = list(self.review.source_list.clone(), move |row, _, app| {
            if row == 0 {
                return source_intro(kind, summary.clone(), inferred, palette).into_any_element();
            }
            let index = row - 1;
            let Some(id) = blocks.get(index).copied() else {
                return div().into_any_element();
            };
            let model = list_model.clone();
            entity.update(app, |this, cx| {
                model.source_block(id).map_or_else(
                    || div().into_any_element(),
                    |block| {
                        this.source_block_row(
                            &model,
                            block,
                            index,
                            &document_title,
                            first_number,
                            compact,
                            palette,
                            cx,
                        )
                        .pb(px(10.))
                        .into_any_element()
                    },
                )
            })
        })
        .size_full()
        .pb(px(6.));
        div()
            .id("review-source-excerpts")
            .flex_1()
            .min_h_0()
            .w_full()
            .pr(px(4.))
            .child(rows)
    }

    fn source_block_row(
        &mut self,
        model: &ReviewModel,
        block: SourceBlock<'_>,
        index: usize,
        document_title: &str,
        first_number: Option<u32>,
        compact: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let links = source_links(model, block);
        let tone = source_tone(model, block, &links);
        let targeted = match block {
            SourceBlock::Row(row) => self
                .review
                .source_sheet
                .as_ref()
                .is_some_and(|(sheet, number)| sheet == &row.sheet && *number == row.number),
            _ => self.review.source.is_some_and(|span| block.overlaps(span)),
        };
        let selected_entry = links
            .entries
            .contains(&self.review.entry.unwrap_or_default());
        let active = targeted || selected_entry;
        let key = source_block_key(block);
        let mut original = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(5.))
            .min_w_0()
            .p(px(if compact { 9. } else { 10. }))
            .rounded(px(8.))
            .bg(tone.fill(palette))
            .when(active && tone != SourceTone::Unused, |block| {
                block.border_1().border_color(tone.accent(palette))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(caption(source_block_label(block), palette.muted))
                    .child(caption(tone.label(), tone.accent(palette))),
            );
        original = match block {
            SourceBlock::Paragraph(paragraph) => original.child(source_paragraph(
                paragraph,
                document_title,
                first_number,
                palette,
            )),
            SourceBlock::Figure(figure) => original.child(self.figure(figure, palette, cx)),
            SourceBlock::Row(row) => original.child(source_sheet_row(row, palette)),
        };
        let click_entry = links
            .materials
            .first()
            .and_then(|material| model.material_entries(*material).first().copied())
            .or_else(|| links.entries.first().copied());
        let original: AnyElement = if let Some(entry) = click_entry {
            self.control(
                &format!("source-block-{key}"),
                original,
                Tone::Quiet,
                self.can_browse_paper(),
                palette,
                cx,
                move |this, _, cx| this.review_entry_from_source(entry, cx),
            )
            .w_full()
            .h_auto()
            .px_0()
            .justify_start()
            .into_any_element()
        } else {
            original.into_any_element()
        };
        let results = self.source_results(model, block, &links, key, palette, cx);
        let linked = !links.entries.is_empty() || !links.groups.is_empty();
        let mut row = div()
            .id(("review-source-row", index))
            .w_full()
            .min_w_0()
            .flex_none()
            .flex()
            .when(compact, |row| row.flex_col())
            .when(!compact, |row| row.items_start())
            .child(
                div()
                    .min_w_0()
                    .when(!compact, |pane| pane.flex_1())
                    .child(original),
            )
            .child(citation_rail(tone, linked, compact, palette));
        row = if compact {
            row.child(results.pl(px(16.)))
        } else {
            row.child(results)
        };
        row
    }

    fn source_results(
        &mut self,
        model: &ReviewModel,
        block: SourceBlock<'_>,
        links: &SourceLinks,
        key: String,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut results = div().flex_1().min_w_0().flex().flex_col().gap(px(6.));
        let mut covered = HashSet::new();
        for material in &links.materials {
            let entries = model.material_entries(*material);
            covered.extend(entries.iter().copied());
            results = results.child(
                self.source_material_card(model, block, *material, entries, &key, palette, cx),
            );
        }
        for entry in &links.entries {
            if covered.contains(entry) {
                continue;
            }
            if let Some(entry) = model.entry(*entry) {
                results =
                    results.child(self.source_entry_card(model, block, entry, &key, palette, cx));
            }
        }
        if links.entries.is_empty()
            && let Some(path) = links.groups.last()
            && let Some(group) = model.group(path)
        {
            results = results.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .p(px(9.))
                    .rounded(px(8.))
                    .bg(palette.field)
                    .child(caption(group.title.clone(), palette.selected_text))
                    .child(caption("已识别结构 · 不生成录音", palette.muted)),
            );
        }
        if links.entries.is_empty() && links.groups.is_empty() {
            results = results.child(
                div()
                    .flex()
                    .items_center()
                    .min_h(px(34.))
                    .child(caption("未进入解析结果 · 不参与生成", palette.muted)),
            );
        }
        results
    }

    fn source_material_card(
        &mut self,
        model: &ReviewModel,
        block: SourceBlock<'_>,
        material_id: u32,
        entry_ids: &[u32],
        key: &str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(material) = model.material(material_id) else {
            return div().into_any_element();
        };
        let numbers = entry_ids
            .iter()
            .filter_map(|id| model.entry(*id).and_then(|entry| entry.number))
            .map(|number| number.to_string())
            .collect::<Vec<_>>();
        let label = match material.part {
            Some(VocabularyPart::Word) => "单词".to_owned(),
            Some(VocabularyPart::Example) => "例句".to_owned(),
            None if numbers.len() > 1 => format!("第 {} 题共用", numbers.join("、")),
            None if let Some(number) = numbers.first() => format!("第 {number} 题录音稿"),
            None => "录音稿".to_owned(),
        };
        let mut details = Vec::new();
        if let Some(plays) = material.plays {
            details.push(format!("播 {plays} 遍"));
        }
        if numbers.len() > 1 {
            details.push(format!("{} 道题", numbers.len()));
        }
        let continued = material
            .source
            .is_some_and(|span| block.number().is_some_and(|number| number > span.first));
        let text = self
            .job
            .as_ref()
            .and_then(|job| crate::review::segment_at(job, &self.review.segment_slots, material_id))
            .map(|segment| segment.text.clone())
            .unwrap_or_else(|| "录音材料不可用".to_owned());
        let mut content = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(caption(label, palette.selected_text).flex_1())
                    .children(
                        (!details.is_empty()).then(|| caption(details.join(" · "), palette.muted)),
                    ),
            );
        if continued {
            content = content.child(caption(
                format!(
                    "承接第 {} 段录音稿",
                    material.source.map(|span| span.first).unwrap_or_default()
                ),
                palette.muted,
            ));
        } else {
            content = content.child(
                div()
                    .text_size(px(14.))
                    .line_height(px(21.))
                    .text_color(palette.ink)
                    .child(text),
            );
        }
        if let [entry] = entry_ids {
            let entry_id = *entry;
            let selected = self.review.entry == Some(entry_id);
            return self
                .control(
                    &format!("source-material-{material_id}-{key}"),
                    content,
                    if selected {
                        Tone::Selected
                    } else {
                        Tone::Quiet
                    },
                    self.can_browse_paper(),
                    palette,
                    cx,
                    move |this, _, cx| this.review_entry_from_source(entry_id, cx),
                )
                .w_full()
                .h_auto()
                .px(px(9.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(if selected {
                    palette.selected
                } else {
                    palette.field
                })
                .justify_start()
                .into_any_element();
        }
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(9.))
            .rounded(px(8.))
            .bg(palette.field)
            .child(content);
        if !entry_ids.is_empty() {
            let mut questions = div().flex().flex_wrap().gap(px(4.));
            for entry in entry_ids {
                let entry_id = *entry;
                let selected = self.review.entry == Some(entry_id);
                let label = model
                    .entry(entry_id)
                    .and_then(|entry| entry.number)
                    .map(|number| number.to_string())
                    .unwrap_or_else(|| "题目".to_owned());
                questions = questions.child(
                    self.control(
                        &format!("source-question-{material_id}-{entry_id}-{key}"),
                        label,
                        if selected {
                            Tone::Selected
                        } else {
                            Tone::Secondary
                        },
                        self.can_browse_paper(),
                        palette,
                        cx,
                        move |this, _, cx| this.review_entry_from_source(entry_id, cx),
                    )
                    .h(px(24.))
                    .min_w(px(27.))
                    .px(px(6.))
                    .rounded(px(6.)),
                );
            }
            card = card.child(questions);
        }
        card.into_any_element()
    }

    fn source_entry_card(
        &mut self,
        model: &ReviewModel,
        block: SourceBlock<'_>,
        entry: &ReviewEntry,
        key: &str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let heading = entry_heading(model.document.kind, entry);
        let continued = entry
            .source
            .is_some_and(|span| block.number().is_some_and(|number| number > span.first));
        let summary = if continued {
            format!("承接第 {} 段题目内容", entry.source.unwrap().first)
        } else {
            entry_summary(entry)
        };
        let content = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(caption(heading, palette.selected_text).flex_1())
                    .when(entry.inferred_number, |row| {
                        row.child(caption("题号推断", palette.warning))
                    }),
            )
            .child(
                div()
                    .text_size(px(14.))
                    .line_height(px(21.))
                    .text_color(palette.ink)
                    .child(summary),
            );
        let entry_id = entry.id;
        let selected = self.review.entry == Some(entry_id);
        self.control(
            &format!("source-entry-{entry_id}-{key}"),
            content,
            if selected {
                Tone::Selected
            } else {
                Tone::Quiet
            },
            self.can_browse_paper(),
            palette,
            cx,
            move |this, _, cx| this.review_entry_from_source(entry_id, cx),
        )
        .w_full()
        .h_auto()
        .px(px(9.))
        .py(px(8.))
        .rounded(px(8.))
        .bg(if selected {
            palette.selected
        } else {
            palette.field
        })
        .justify_start()
        .into_any_element()
    }
}

pub(super) fn source_links(model: &ReviewModel, block: SourceBlock<'_>) -> SourceLinks {
    let mut links = SourceLinks {
        entries: Vec::new(),
        materials: Vec::new(),
        groups: Vec::new(),
    };
    match block {
        SourceBlock::Paragraph(paragraph) => {
            extend_unique(
                &mut links.entries,
                model.paragraph_entries(paragraph.number),
            );
            extend_unique(
                &mut links.materials,
                model.paragraph_materials(paragraph.number),
            );
            extend_unique(&mut links.groups, model.paragraph_groups(paragraph.number));
        }
        SourceBlock::Figure(figure) => {
            extend_unique(&mut links.entries, model.figure_entries(figure.id));
            for number in figure.source.first..=figure.source.last {
                extend_unique(&mut links.entries, model.paragraph_entries(number));
                extend_unique(&mut links.materials, model.paragraph_materials(number));
                extend_unique(&mut links.groups, model.paragraph_groups(number));
            }
        }
        SourceBlock::Row(row) => {
            extend_unique(
                &mut links.entries,
                model.row_entries(&row.sheet, row.number),
            );
            for entry in &links.entries {
                if let Some(entry) = model.entry(*entry) {
                    for material in &entry.materials {
                        push_unique(&mut links.materials, material.segment_id);
                    }
                }
            }
        }
    }
    links
}

fn extend_unique<T: Clone + PartialEq>(target: &mut Vec<T>, values: &[T]) {
    for value in values {
        if !target.contains(value) {
            target.push(value.clone());
        }
    }
}

fn push_unique<T: PartialEq>(values: &mut Vec<T>, value: T) {
    if !values.contains(&value) {
        values.push(value);
    }
}

pub(super) fn source_tone(
    model: &ReviewModel,
    block: SourceBlock<'_>,
    links: &SourceLinks,
) -> SourceTone {
    if block.number().is_some_and(|number| {
        links.entries.iter().any(|id| {
            model.entry(*id).is_some_and(|entry| {
                entry.inferred_number && entry.source.is_some_and(|span| span.first == number)
            })
        })
    }) {
        SourceTone::Inferred
    } else if !links.materials.is_empty() {
        SourceTone::Material
    } else if !links.entries.is_empty() {
        SourceTone::Entry
    } else if !links.groups.is_empty() {
        SourceTone::Group
    } else {
        SourceTone::Unused
    }
}

fn source_block_key(block: SourceBlock<'_>) -> String {
    match block {
        SourceBlock::Paragraph(paragraph) => format!("paragraph-{}", paragraph.number),
        SourceBlock::Figure(figure) => format!("figure-{}", figure.id),
        SourceBlock::Row(row) => format!("row-{}-{}", row.sheet, row.number),
    }
}

fn source_block_label(block: SourceBlock<'_>) -> String {
    match block {
        SourceBlock::Paragraph(paragraph) => format!("第 {} 段", paragraph.number),
        SourceBlock::Figure(figure) => match figure.content {
            ReviewFigureContent::Image { .. } | ReviewFigureContent::Unavailable => "配图".into(),
            ReviewFigureContent::Table { .. } => "表格".into(),
            ReviewFigureContent::Diagram { .. } => "图示".into(),
            ReviewFigureContent::ParagraphRange { .. } => "转述提示图".into(),
        },
        SourceBlock::Row(row) => format!("{} · 第 {} 行", row.sheet, row.number),
    }
}

fn source_paragraph(
    paragraph: &ReviewParagraph,
    document_title: &str,
    first_number: Option<u32>,
    palette: Palette,
) -> Div {
    let document_title = first_number == Some(paragraph.number) && paragraph.text == document_title;
    let text_size = if document_title {
        22.
    } else if paragraph.heading {
        17.
    } else {
        15.
    };
    let leading = if document_title {
        30.
    } else if paragraph.heading {
        25.
    } else {
        23.
    };
    let text = div()
        .min_w_0()
        .w_full()
        .text_size(px(text_size))
        .line_height(px(leading))
        .text_color(palette.ink)
        .when(
            paragraph.centered || document_title || paragraph.heading,
            |text| text.text_align(TextAlign::Center),
        )
        .when(paragraph.heading || document_title, |text| {
            text.font_weight(FontWeight::SEMIBOLD)
        })
        .child(if paragraph.marked_red.is_empty() {
            paragraph.text.clone().into_any_element()
        } else {
            StyledText::new(paragraph.text.clone())
                .with_highlights(paragraph.marked_red.iter().map(|range| {
                    (
                        range.start..range.end,
                        HighlightStyle {
                            color: Some(gpui::rgb_to_hsla(palette.error)),
                            ..Default::default()
                        },
                    )
                }))
                .into_any_element()
        });
    div()
        .flex()
        .flex_col()
        .child(text)
        .when(paragraph.automatic_number, |block| {
            block.child(caption("原文使用自动编号", palette.muted).mt(px(4.)))
        })
}

fn source_sheet_row(row: &ReviewTableRow, palette: Palette) -> Stateful<Div> {
    div()
        .id(gpui::SharedString::from(format!(
            "source-sheet-row-{}-{}",
            row.sheet, row.number
        )))
        .w_full()
        .min_w_0()
        .flex()
        .overflow_x_scroll()
        .rounded(px(6.))
        .children(row.cells.iter().enumerate().map(|(index, cell)| {
            div()
                .min_w(px(112.))
                .flex_1()
                .p(px(7.))
                .text_size(px(13.))
                .line_height(px(20.))
                .text_color(palette.ink)
                .when(index > 0, |cell| {
                    cell.border_l_1().border_color(palette.border)
                })
                .child(if cell.is_empty() {
                    "—".to_owned()
                } else {
                    cell.clone()
                })
        }))
}

fn citation_rail(tone: SourceTone, linked: bool, compact: bool, palette: Palette) -> AnyElement {
    if !linked {
        return div()
            .when(compact, |rail| rail.h(px(10.)).w(px(18.)))
            .when(!compact, |rail| rail.w(px(30.)).flex_none())
            .into_any_element();
    }
    let color = tone.accent(palette);
    if compact {
        return div()
            .relative()
            .h(px(18.))
            .w(px(18.))
            .flex_none()
            .child(
                div()
                    .absolute()
                    .left(px(8.))
                    .top_0()
                    .bottom_0()
                    .w(px(1.))
                    .bg(color),
            )
            .child(
                div()
                    .absolute()
                    .left(px(5.))
                    .top(px(6.))
                    .size(px(7.))
                    .rounded_full()
                    .bg(color),
            )
            .into_any_element();
    }
    div()
        .relative()
        .w(px(30.))
        .h(px(32.))
        .flex_none()
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(15.))
                .h(px(1.))
                .bg(color),
        )
        .child(
            div()
                .absolute()
                .left(px(11.))
                .top(px(12.))
                .size(px(7.))
                .rounded_full()
                .bg(color),
        )
        .into_any_element()
}

fn source_intro(kind: ReviewKind, summary: String, inferred: usize, palette: Palette) -> Div {
    let mut intro = div().flex_none().flex().flex_col().gap(px(5.)).child(
        div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(title("原文对照", 19.))
            .child(caption(summary, palette.muted))
            .child(caption(
                if kind == ReviewKind::Vocabulary {
                    "此任务保存了行文本。重新导入可查看列坐标。"
                } else {
                    "此任务没有可用的分页版式。"
                },
                palette.muted,
            )),
    );
    intro = intro.child(
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(14.))
            .gap_y(px(4.))
            .child(legend(SourceTone::Material, palette))
            .child(legend(SourceTone::Entry, palette))
            .child(legend(SourceTone::Inferred, palette))
            .child(legend(SourceTone::Unused, palette)),
    );
    if inferred > 0 {
        intro = intro.child(caption(
            format!("{inferred} 个原文块的题号由相邻题目推断，已用琥珀色标出"),
            palette.warning,
        ));
    }
    intro.pb(px(10.))
}

pub(super) fn legend(tone: SourceTone, palette: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(5.))
        .child(div().size(px(7.)).rounded(px(2.)).bg(tone.accent(palette)))
        .child(caption(tone.label(), palette.muted))
}

fn entry_heading(kind: ReviewKind, entry: &ReviewEntry) -> String {
    match (kind, entry.number, entry.sheet_row) {
        (ReviewKind::Paper, Some(number), _) => format!("第 {number} 题"),
        (ReviewKind::Paper, None, _) if entry.prompt.is_empty() => "题号待核对".into(),
        (_, _, Some(row)) if entry.prompt.is_empty() => format!("第 {row} 行"),
        _ => entry.prompt.clone(),
    }
}

fn entry_summary(entry: &ReviewEntry) -> String {
    if !entry.prompt.is_empty() {
        return entry.prompt.clone();
    }
    let correct = entry
        .options
        .iter()
        .filter(|option| option.correct)
        .map(|option| option.label.as_str())
        .collect::<Vec<_>>()
        .join("、");
    if !entry.options.is_empty() {
        return if correct.is_empty() {
            format!("{} 个选项 · 正确答案待核对", entry.options.len())
        } else {
            format!("{} 个选项 · 正确答案 {correct}", entry.options.len())
        };
    }
    if !entry.answers.is_empty() {
        format!("{} 条参考答案", entry.answers.len())
    } else {
        "已识别题目内容".into()
    }
}
