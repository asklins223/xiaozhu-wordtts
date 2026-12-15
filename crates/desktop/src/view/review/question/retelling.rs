use std::collections::HashMap;

use gpui::{ColorExt, Context, Div, Stateful, div, prelude::*, px};
use wordtts_protocol::{
    Manuscript, RetellingCue, ReviewEntry, ReviewFigure, ReviewFigureContent, SourceSpan,
};

use crate::Desktop;
use crate::components::{Palette, title};
use crate::review::ReviewModel;
use crate::view::review::FigureSize;

use super::{AudioLine, audio_line, passage, question_materials};

impl Desktop {
    pub(super) fn retelling_content(
        &mut self,
        model: &ReviewModel,
        entry: &ReviewEntry,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let audio = RetellingAudio::from_entry(
            entry,
            &self.job.as_ref().unwrap().manuscript,
            &self.review.segment_slots,
        );
        let reading_source = audio.reading.iter().find_map(|line| line.material.source);
        let figures = reading_figures(entry, &model.document.figures, reading_source);
        let mut body = div().flex().flex_col().gap(px(16.)).children(
            audio
                .directions
                .into_iter()
                .map(|line| self.retelling_audio_line(line, palette, cx)),
        );

        if !audio.reading.is_empty() || !figures.is_empty() {
            let heading = if figures.iter().any(|figure| {
                matches!(&figure.content, ReviewFigureContent::ParagraphRange { points } if !points.is_empty())
            }) || audio.reading.iter().any(|line| line.text.contains("要点"))
            {
                "阅读要点"
            } else if !figures.is_empty() {
                "思维导图"
            } else {
                "阅图"
            };
            let original = figures.first().map(|figure| {
                let figure_id = matches!(
                    figure.content,
                    ReviewFigureContent::Diagram { .. } | ReviewFigureContent::Image { .. }
                )
                .then_some(figure.id);
                self.word_source_button(figure.source, figure_id, "材料原文", palette, cx)
            });
            body = body.child(
                retelling_section(heading, original, palette)
                    .children(
                        audio
                            .reading
                            .into_iter()
                            .map(|line| self.retelling_audio_line(line, palette, cx)),
                    )
                    .children(figures.into_iter().map(|figure| {
                        if let ReviewFigureContent::ParagraphRange { points } = &figure.content
                            && !points.is_empty()
                        {
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .px(px(12.))
                                .py(px(9.))
                                .rounded(px(8.))
                                .bg(palette.field)
                                .children(
                                    points.iter().map(|point| passage(point.clone(), 15., 22.)),
                                )
                                .into_any_element()
                        } else if matches!(&figure.content, ReviewFigureContent::Table { .. }) {
                            self.figure_preview(figure, FigureSize::FullWidth, palette, cx)
                        } else {
                            self.figure_with_size(figure, FigureSize::FullWidth, palette, cx)
                        }
                    })),
            );
        }

        if !audio.playback.is_empty() || !audio.recordings.is_empty() {
            let mut listening = retelling_section("听录音", None, palette).children(
                audio
                    .playback
                    .into_iter()
                    .map(|line| self.retelling_audio_line(line, palette, cx)),
            );
            if !audio.recordings.is_empty() {
                listening = listening.child(
                    self.question_recordings(model, audio.recordings, false, palette, cx)
                        .border_t_0()
                        .pt_0(),
                );
            }
            body = body.child(listening);
        }

        let show_starter = !entry.prompt.is_empty() && entry.prompt != "信息转述";
        if !show_starter
            && audio.starter.is_empty()
            && audio.preparation.is_empty()
            && entry.translation.is_none()
            && entry.answers.is_empty()
            && entry.scoring.is_empty()
        {
            return body;
        }
        let mut response = retelling_section("转述作答", None, palette)
            .children(
                audio
                    .preparation
                    .into_iter()
                    .map(|line| self.retelling_audio_line(line, palette, cx)),
            )
            .when(show_starter && audio.starter.is_empty(), |section| {
                section.child(passage(entry.prompt.clone(), 15., 23.))
            })
            .children(
                audio
                    .starter
                    .into_iter()
                    .map(|line| self.retelling_audio_line(line, palette, cx)),
            );
        if let Some(translation) = &entry.translation {
            response =
                response.child(passage(translation.clone(), 14., 22.).text_color(palette.muted));
        }
        if !entry.answers.is_empty() {
            response = response.child(self.question_answers(entry, palette, cx));
        }
        body.child(response.children(self.question_scoring(entry, palette, cx)))
    }

    fn retelling_audio_line(
        &mut self,
        line: AudioLine<'_>,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let tag = self.audio_tag(line.material.segment_id, "", palette, cx);
        audio_line(passage(line.text, 15., 23.), tag)
    }
}

fn retelling_section(
    heading: &'static str,
    original: Option<Stateful<Div>>,
    palette: Palette,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .border_t_1()
        .border_color(palette.border.opacity(0.58))
        .pt(px(10.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(title(heading, 15.))
                .children(original),
        )
}

#[derive(Default)]
struct RetellingAudio<'a> {
    directions: Vec<AudioLine<'a>>,
    reading: Vec<AudioLine<'a>>,
    playback: Vec<AudioLine<'a>>,
    recordings: Vec<AudioLine<'a>>,
    preparation: Vec<AudioLine<'a>>,
    starter: Vec<AudioLine<'a>>,
}

impl<'a> RetellingAudio<'a> {
    fn from_entry(
        entry: &'a ReviewEntry,
        manuscript: &Manuscript,
        slots: &HashMap<u32, usize>,
    ) -> Self {
        let mut audio = Self::default();
        for (material, segment) in question_materials(entry, manuscript, slots) {
            let lines = if material.is_prompt_audio() {
                match RetellingCue::from_segment(segment) {
                    Some(RetellingCue::ReadPoints) => &mut audio.reading,
                    Some(RetellingCue::PlaybackDirections | RetellingCue::ReadingDirections) => {
                        &mut audio.playback
                    }
                    Some(RetellingCue::PrepareRetelling) => &mut audio.preparation,
                    Some(RetellingCue::Starter) => &mut audio.starter,
                    _ => &mut audio.directions,
                }
            } else {
                &mut audio.recordings
            };
            lines.push(AudioLine {
                material,
                text: segment.text.clone(),
            });
        }
        audio
    }
}

fn reading_figures<'a>(
    entry: &ReviewEntry,
    figures: &'a [ReviewFigure],
    reading_source: Option<SourceSpan>,
) -> Vec<&'a ReviewFigure> {
    let referenced: Vec<_> = entry
        .figure_ids
        .iter()
        .filter_map(|id| figures.iter().find(|figure| figure.id == *id))
        .collect();
    // 首张录入图把已经展示的阅图提示和同一份阅读材料合在一起。
    let combined = referenced.iter().find(|figure| {
        matches!(&figure.content, ReviewFigureContent::ParagraphRange { points } if points.is_empty())
            && reading_source.is_some_and(|cue| figure.source.contains(cue.first))
            && referenced.iter().any(|other| {
                figure.id != other.id
                    && figure.source != other.source
                    && figure.source.contains(other.source.first)
                    && figure.source.contains(other.source.last)
            })
    });
    let combined = combined.map(|figure| figure.id);
    referenced
        .into_iter()
        .filter(|figure| Some(figure.id) != combined)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_material_only_shows_the_points_once() {
        let points = ReviewFigure {
            id: 1,
            source: SourceSpan { first: 7, last: 12 },
            content: ReviewFigureContent::ParagraphRange {
                points: vec!["The story is about ...".into()],
            },
        };
        let combined = ReviewFigure {
            id: 2,
            source: SourceSpan { first: 6, last: 12 },
            content: ReviewFigureContent::ParagraphRange { points: Vec::new() },
        };
        let figures = [points, combined];
        let entry = ReviewEntry {
            figure_ids: vec![2, 1],
            ..Default::default()
        };

        let shown = reading_figures(&entry, &figures, Some(SourceSpan::paragraph(6)));
        assert_eq!(
            shown.iter().map(|figure| figure.id).collect::<Vec<_>>(),
            [1]
        );

        let only_combined = ReviewEntry {
            figure_ids: vec![2],
            ..Default::default()
        };
        let shown = reading_figures(&only_combined, &figures, Some(SourceSpan::paragraph(6)));
        assert_eq!(
            shown.iter().map(|figure| figure.id).collect::<Vec<_>>(),
            [2]
        );
    }
}
