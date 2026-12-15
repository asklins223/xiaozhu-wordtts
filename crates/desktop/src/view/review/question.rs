use std::collections::{HashMap, HashSet};

use gpui::{ColorExt, Context, Div, FontWeight, div, prelude::*, px};
use wordtts_protocol::{
    Manuscript, PaperSection, ReviewEntry, ReviewFigureContent, ReviewGroup, ReviewMaterial,
    ReviewScoringField, Segment,
};

use crate::Desktop;
use crate::components::motion::revealing;
use crate::components::{Icon, Palette, Tone, caption, icon, title};
use crate::review::ReviewModel;
use crate::view::review::FigureSize;

use super::reading::align_audio_parts;
use super::{audio_line, row_with_disclosure};

mod retelling;

impl Desktop {
    pub(super) fn entry_detail(
        &mut self,
        model: &ReviewModel,
        entry: &ReviewEntry,
        compact: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let group = model.group(&self.review.path);
        let section = group.map_or("文稿", |group| group.title.as_str());
        let heading = entry.number.map_or_else(
            || {
                if entry.prompt.starts_with("外网") || entry.prompt.starts_with("教材") {
                    entry.prompt.clone()
                } else {
                    section.to_owned()
                }
            },
            |number| format!("第 {number} 题"),
        );
        let retelling = group.is_some_and(ReviewGroup::is_information_retelling);
        let show_prompt =
            !entry.prompt.is_empty() && entry.prompt != heading && entry.prompt != section;
        let original = entry
            .source
            .map(|source| self.source_button(source, "题目原文", palette, cx));
        let heading = div()
            .flex()
            .items_center()
            .gap(px(7.))
            .when(compact, |row| row.flex_wrap())
            .child(title(heading, 22.).flex_1().min_w_0())
            .when(entry.inferred_number, |row| {
                row.child(caption("题号推断", palette.selected_text).flex_none())
            })
            .children(original);
        let metadata = [
            entry.score.map(|score| format!("{score} 分")),
            entry
                .preparation_seconds
                .map(|time| format!("准备 {time} 秒")),
            entry.answer_seconds.map(|time| format!("作答 {time} 秒")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        let mut body = div().flex().flex_col().gap(px(13.)).pb(px(10.)).child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(heading)
                .when(!metadata.is_empty(), |header| {
                    header.child(caption(metadata.join("  ·  "), palette.muted))
                }),
        );
        if retelling {
            return body.child(self.retelling_content(model, entry, palette, cx));
        }
        let manuscript = &self.job.as_ref().unwrap().manuscript;
        let mut audio = QuestionAudio::from_entry(entry, manuscript, &self.review.segment_slots);
        let reference_in_script = entry.answers.as_slice().first().is_some_and(|answer| {
            entry.answers.len() == 1
                && audio
                    .recordings
                    .iter()
                    .any(|line| entry.answer_source == line.material.source && *answer == line.text)
        });
        let response_stem = model.response_stem(entry);
        if show_prompt || !audio.stem.is_empty() {
            let prompt = if audio.stem.is_empty() {
                passage(entry.prompt.clone(), 18., 26.)
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .children(audio.stem.drain(..).map(|line| {
                        let tag = self.audio_tag(line.material.segment_id, "", palette, cx);
                        audio_line(passage(line.text, 18., 26.), tag)
                    }))
            };
            body = body.child(if response_stem.is_some() {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(caption("听力原文", palette.muted))
                    .child(prompt)
            } else {
                prompt
            });
        }
        let answer_in_choices = response_stem.is_none() && entry.answer_is_option();
        if let Some(stem) = response_stem {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(caption("题干", palette.muted))
                    .child(passage(stem, 16., 24.)),
            );
        } else if !entry.options.is_empty() {
            body = body.child(self.question_choices(entry, palette, cx));
        }
        if let Some(translation) = &entry.translation {
            body = body.child(passage(translation.clone(), 14., 22.).text_color(palette.muted));
        }
        if !entry.answers.is_empty() && !answer_in_choices && !reference_in_script {
            body = body.child(self.question_answers(entry, palette, cx));
        }
        body = body.children(self.question_scoring(entry, palette, cx));
        let retelling_map =
            group.and_then(|group| group.paper_section) == Some(PaperSection::Retelling);
        for id in &entry.figure_ids {
            if let Some(figure) = model
                .document
                .figures
                .iter()
                .find(|figure| figure.id == *id)
            {
                body = body.child(
                    if retelling_map && matches!(figure.content, ReviewFigureContent::Table { .. })
                    {
                        self.figure_preview(figure, FigureSize::Thumbnail, palette, cx)
                    } else {
                        self.figure(figure, palette, cx)
                    },
                );
            }
        }
        if !audio.guidance.is_empty() {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .child(caption("提示语", palette.muted))
                    .children(audio.guidance.into_iter().map(|line| {
                        let tag = self.audio_tag(line.material.segment_id, "", palette, cx);
                        audio_line(passage(line.text, 14., 22.), tag)
                    })),
            );
        }
        if !audio.recordings.is_empty() {
            body = body.child(self.question_recordings(
                model,
                audio.recordings,
                reference_in_script,
                palette,
                cx,
            ));
        }
        body
    }

    fn question_choices(
        &mut self,
        entry: &ReviewEntry,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let correct_link = entry
            .answer_is_option()
            .then_some(entry.answer_source)
            .flatten();
        div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .children(entry.options.iter().map(|option| {
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .px(px(9.))
                    .py(px(4.))
                    .rounded(px(7.))
                    .when(option.correct, |row| row.bg(palette.field))
                    .child(
                        caption(option.label.clone(), palette.muted)
                            .pt(px(2.))
                            .w(px(15.))
                            .flex_none(),
                    )
                    .child(passage(option.text.clone(), 15., 22.))
                    .when(option.correct, |row| {
                        let mut answer = div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(icon(Icon::Check, palette.success, 12.));
                        answer = if let Some(source) = correct_link {
                            answer.child(
                                self.source_button(source, "正确答案", palette, cx)
                                    .h(px(22.))
                                    .px_0(),
                            )
                        } else {
                            answer.child(caption("正确答案", palette.success))
                        };
                        row.child(answer)
                    })
            }))
    }

    fn question_answers(
        &mut self,
        entry: &ReviewEntry,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = entry.answers.len();
        let has_more = count > 3;
        let expanded = self.review.answers_open;
        let reveal = self.reveal("review-answers-list", expanded);
        let initial = if has_more { 1 } else { count };
        let title = if count > 1 {
            format!("参考答案 · {count} 条")
        } else {
            "参考答案".to_owned()
        };
        let original = entry
            .answer_source
            .map(|source| self.source_button(source, "答案原文", palette, cx));
        let rows = entry.answers.iter().enumerate().map(|(index, text)| {
            div()
                .flex()
                .gap(px(6.))
                .when(count > 1, |row| {
                    row.child(
                        caption((index + 1).to_string(), palette.muted)
                            .w(px(18.))
                            .flex_none()
                            .pt(px(2.)),
                    )
                })
                .child(passage(text.clone(), 15., 23.))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(10.))
            .bg(palette.field)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .child(caption(title, palette.muted).font_weight(FontWeight::SEMIBOLD))
                    .children(original),
            )
            .children(rows.clone().take(initial))
            .when(has_more, |section| {
                section.child(
                    div().flex().child(
                        self.control(
                            "review-answers",
                            row_with_disclosure(
                                if expanded {
                                    "收起其余答案".to_owned()
                                } else {
                                    format!("展开其余 {} 条", count - 1)
                                },
                                reveal.progress,
                                palette.muted,
                            ),
                            Tone::Quiet,
                            self.can_browse_paper(),
                            palette,
                            cx,
                            |this, _, _| this.review.answers_open = !this.review.answers_open,
                        )
                        .h(px(26.))
                        .px(px(2.))
                        .justify_start(),
                    ),
                )
            })
            .when(has_more && reveal.visible(), |section| {
                section.child(revealing(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .children(rows.skip(initial)),
                    reveal,
                    4.,
                ))
            })
    }

    pub(super) fn question_scoring(
        &mut self,
        entry: &ReviewEntry,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let scoring = &entry.scoring;
        (!scoring.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .px(px(8.))
                .pb(px(1.))
                .children(
                    [
                        ("关键词", "关键词原文", &scoring.keyword),
                        ("错误回答", "错误回答原文", &scoring.wrong_answer),
                    ]
                    .into_iter()
                    .filter_map(|(label, source_label, field)| {
                        Some(self.scoring_line(label, source_label, field.as_ref()?, palette, cx))
                    }),
                )
        })
    }

    fn scoring_line(
        &mut self,
        label: &'static str,
        source_label: &'static str,
        field: &ReviewScoringField,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(6.))
            .child(caption(label, palette.muted).flex_none().w(px(55.)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .rounded(px(5.))
                    .bg(palette.field)
                    .px(px(7.))
                    .py(px(3.))
                    .text_size(px(13.))
                    .child(field.text.clone()),
            )
            .child(self.source_button(field.source, source_label, palette, cx))
    }

    fn question_recordings(
        &mut self,
        model: &ReviewModel,
        recordings: Vec<AudioLine<'_>>,
        reference_in_script: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let first = recordings[0].material;
        let same_source = recordings
            .iter()
            .all(|recording| recording.material.source == first.source);
        let shared = model.material_questions.get(&first.segment_id);
        let mut details = Vec::new();
        if let Some(numbers) = shared.filter(|numbers| numbers.len() > 1)
            && recordings
                .iter()
                .all(|line| model.material_questions.get(&line.material.segment_id) == shared)
        {
            let numbers = numbers
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join("、");
            details.push(format!("第 {numbers} 题共用"));
        }
        if let Some(plays) = first.plays
            && recordings
                .iter()
                .all(|line| line.material.plays == first.plays)
        {
            details.push(format!("播 {plays} 遍"));
        }
        let label = if reference_in_script {
            "朗读原文 · 评分参考"
        } else {
            "录音稿"
        };
        let label = if details.is_empty() {
            label.to_owned()
        } else {
            format!("{label} · {}", details.join(" · "))
        };
        let open = self.review.materials_open;
        let reveal = self.reveal("review-materials-list", open);
        let section = self
            .control(
                "review-materials",
                row_with_disclosure(label, reveal.progress, palette.muted),
                Tone::Quiet,
                self.can_browse_paper(),
                palette,
                cx,
                |this, _, _| this.review.materials_open = !this.review.materials_open,
            )
            .h(px(29.))
            .px(px(2.))
            .justify_start();
        let original = first
            .source
            .filter(|_| same_source)
            .map(|source| self.source_button(source, "录音原文", palette, cx));
        div()
            .flex()
            .flex_col()
            .gap(px(7.))
            .border_t_1()
            .border_color(palette.border.opacity(0.58))
            .pt(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .justify_between()
                    .child(section)
                    .children(original),
            )
            .when(reveal.visible(), |section| {
                section.child(revealing(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(7.))
                        .children(recordings.into_iter().map(|line| {
                            let original =
                                line.material.source.filter(|_| !same_source).map(|source| {
                                    self.source_button(source, "录音原文", palette, cx)
                                });
                            let tag = self.audio_tag(line.material.segment_id, "", palette, cx);
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .child(audio_line(passage(line.text, 15., 23.), tag))
                                .children(
                                    original.map(|link| div().flex().justify_end().child(link)),
                                )
                        })),
                    reveal,
                    4.,
                ))
            })
    }
}

fn passage(text: String, size: f32, line_height: f32) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .text_size(px(size))
        .line_height(px(line_height))
        .child(text)
}

struct AudioLine<'a> {
    material: &'a ReviewMaterial,
    text: String,
}

#[derive(Default)]
struct QuestionAudio<'a> {
    stem: Vec<AudioLine<'a>>,
    guidance: Vec<AudioLine<'a>>,
    recordings: Vec<AudioLine<'a>>,
}

impl<'a> QuestionAudio<'a> {
    fn from_entry(
        entry: &'a ReviewEntry,
        manuscript: &Manuscript,
        slots: &HashMap<u32, usize>,
    ) -> Self {
        let mut audio = Self::default();
        let prompt = entry
            .prompt
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for (material, segment) in question_materials(entry, manuscript, slots) {
            let text = segment
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let line = AudioLine {
                material,
                text: segment.text.clone(),
            };
            if text == prompt || material.is_prompt_audio() && prompt.contains(&text) {
                audio.stem.push(line);
            } else if material.is_prompt_audio() {
                audio.guidance.push(line);
            } else {
                audio.recordings.push(line);
            }
        }
        if !audio.stem.is_empty() {
            if let Some(parts) = align_audio_parts(
                &entry.prompt,
                audio.stem.iter().map(|line| line.text.as_str()),
            ) {
                for (line, text) in audio.stem.iter_mut().zip(parts) {
                    line.text = text;
                }
            } else {
                audio.guidance.append(&mut audio.stem);
            }
        }
        audio
    }
}

fn question_materials<'entry, 'data>(
    entry: &'entry ReviewEntry,
    manuscript: &'data Manuscript,
    slots: &'data HashMap<u32, usize>,
) -> impl Iterator<Item = (&'entry ReviewMaterial, &'data Segment)> {
    let mut seen = HashSet::new();
    entry.materials.iter().filter_map(move |material| {
        let id = material.segment_id;
        if !seen.insert(id) {
            return None;
        }
        let segment = slots
            .get(&id)
            .and_then(|slot| manuscript.segments.get(*slot))?;
        Some((material, segment))
    })
}
