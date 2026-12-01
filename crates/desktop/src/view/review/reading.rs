use gpui::{AnyElement, ColorExt, Context, Div, FontWeight, Pixels, div, list, prelude::*, px};
use wordtts_protocol::{
    ReviewEntry, ReviewGroup, ReviewKind, ReviewReading, Stage, VocabularyPart,
};

use crate::Desktop;
use crate::components::material::{Surface, surface};
use crate::components::{Icon, Palette, Tone, caption, icon, title, with_tip};
use crate::review::ReviewModel;

use super::super::time;

impl Desktop {
    pub(super) fn reading_section(
        &mut self,
        model: &ReviewModel,
        group: &ReviewGroup,
        compact: bool,
        scroll_inset: Pixels,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let path = self.review.path.clone();
        let kind = model.document.kind;
        let first_heading = (kind == ReviewKind::Textbook && path.len() > 2)
            .then(|| {
                group
                    .entries
                    .first()
                    .and_then(|entry| textbook_paragraph(model, entry))
            })
            .flatten()
            .filter(|reading| reading.standalone_heading)
            .map(|reading| reading.text);
        let section_name = first_heading.clone().unwrap_or_else(|| group.title.clone());
        let first_entry_is_heading = first_heading.is_some();
        let heading_audio = first_entry_is_heading
            .then(|| group.entries[0].materials.first())
            .flatten()
            .and_then(|material| self.audio_tag(material.segment_id, "", palette, cx));
        let first_index = usize::from(first_entry_is_heading);
        let entries = group.entries.len().saturating_sub(first_index);
        if self.review.reading_list_path.as_ref() != Some(&path)
            || self.review.reading_list.item_count() != entries
        {
            self.review.reading_list.reset(entries);
            self.review.reading_list_path = Some(path.clone());
        }

        let parent: Vec<_> = (1..path.len())
            .filter_map(|depth| model.group(&path[..depth]))
            .map(|group| group.title.as_str())
            .collect();
        let overline = (!parent.is_empty()).then(|| parent.join(" / "));
        let entity = cx.entity();
        let model = self.review.model.clone().unwrap();
        let reader = list(self.review.reading_list.clone(), move |row, _, app| {
            let Some(entry) = model
                .group(&path)
                .and_then(|group| group.entries.get(row + first_index))
            else {
                return div().into_any_element();
            };
            entity.update(app, |this, cx| {
                this.reading_row(&model, entry, kind, compact, palette, cx)
                    .into_any_element()
            })
        })
        .size_full()
        .pb(scroll_inset);

        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(9.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .px(px(9.))
                    .pb(px(8.))
                    .children(overline.map(|name| caption(name, palette.muted).text_size(px(11.5))))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(8.))
                            .child(
                                title(section_name, if compact { 18. } else { 21. })
                                    .line_height(px(27.)),
                            )
                            .children(heading_audio),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .max_w(px(675.))
                    .child(reader),
            )
    }

    fn reading_row(
        &mut self,
        model: &ReviewModel,
        entry: &ReviewEntry,
        kind: ReviewKind,
        compact: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let (body, heading, standalone) = if kind == ReviewKind::Textbook {
            textbook_paragraph(model, entry).map_or_else(
                || (entry.prompt.clone(), None, false),
                |reading| (reading.text, reading.heading, reading.standalone_heading),
            )
        } else {
            (entry.prompt.clone(), None, true)
        };
        let parts = entry
            .materials
            .iter()
            .filter_map(|material| {
                let segment = self
                    .job
                    .as_ref()?
                    .manuscript
                    .segments
                    .iter()
                    .find(|segment| segment.id == material.segment_id && segment.included)?;
                Some((segment.id, material.part, segment.text.clone()))
            })
            .collect::<Vec<_>>();
        let show_rule = !standalone || kind == ReviewKind::Vocabulary;
        let mut paragraph = div().flex_1().min_w_0().flex().flex_col().gap(px(5.));
        if let Some(heading) = heading.filter(|heading| heading != &body) {
            paragraph = paragraph.child(title(heading, 16.).line_height(px(23.)));
        }
        let lines = match parts.as_slice() {
            [] => vec![(body, None)],
            [(id, part, _)] => vec![(body, Some((*id, *part)))],
            parts if kind == ReviewKind::Vocabulary => parts
                .iter()
                .map(|(id, part, text)| (text.clone(), Some((*id, *part))))
                .collect(),
            parts => {
                let mut lines = Vec::new();
                let matched =
                    align_audio_parts(&body, parts.iter().map(|(_, _, text)| text.as_str()));
                if matched.is_none() {
                    lines.push((body, None));
                }
                for ((id, part, text), aligned) in parts.iter().zip(
                    matched
                        .unwrap_or_default()
                        .into_iter()
                        .map(Some)
                        .chain(std::iter::repeat(None)),
                ) {
                    lines.push((aligned.unwrap_or_else(|| text.clone()), Some((*id, *part))));
                }
                lines
            }
        };
        for (text, part) in lines {
            let tag = part.and_then(|(id, part)| {
                self.audio_tag(
                    id,
                    match part {
                        Some(VocabularyPart::Word) => "单词",
                        Some(VocabularyPart::Example) => "例句",
                        None => "",
                    },
                    palette,
                    cx,
                )
            });
            paragraph = paragraph.child(super::audio_line(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(
                        if matches!(part, Some((_, Some(VocabularyPart::Example)))) {
                            14.
                        } else if compact {
                            15.
                        } else {
                            17.
                        },
                    ))
                    .line_height(px(if compact { 23. } else { 25. }))
                    .when(
                        standalone && !matches!(part, Some((_, Some(VocabularyPart::Example)))),
                        |text| text.font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(text),
                tag,
            ));
        }
        paragraph = paragraph.children(
            entry
                .translation
                .clone()
                .filter(|text| !text.is_empty())
                .map(|note| {
                    div()
                        .text_color(palette.muted)
                        .text_size(px(13.))
                        .line_height(px(21.))
                        .child(note)
                }),
        );
        let row = entry.sheet_row;
        let sheet = model.source_sheet(&self.review.path).map(str::to_owned);
        let source = entry.source;
        let id = entry.id;
        let original = (source.is_some() || sheet.is_some() && row.is_some()).then(|| {
            with_tip(
                self.control(
                    &format!("review-source-row-{id}"),
                    icon(Icon::Paper, palette.muted, 13.),
                    Tone::Quiet,
                    self.overlay.is_none(),
                    palette,
                    cx,
                    move |this, _, cx| {
                        this.review_entry(id, cx);
                        if let Some((sheet, row)) = sheet.clone().zip(row) {
                            this.show_review_rows(sheet, row, cx);
                        } else {
                            this.show_review_source(source, cx);
                        }
                    },
                )
                .size(px(27.))
                .px_0()
                .rounded_full(),
                "在原文中定位",
                palette,
            )
        });

        div()
            .w_full()
            .flex()
            .items_start()
            .gap(px(8.))
            .px(px(9.))
            .py(px(if standalone { 11. } else { 13. }))
            .when(show_rule, |row| {
                row.border_b_1().border_color(palette.border.opacity(0.48))
            })
            .children(entry.number.map(|number| {
                caption(number.to_string(), palette.muted)
                    .flex_none()
                    .w(px(23.))
                    .pt(px(4.))
            }))
            .child(paragraph)
            .children(original)
    }

    pub(super) fn audio_review(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let Some(job) = &self.job else {
            return div();
        };
        let mut tracks: Vec<_> = job
            .audio
            .iter()
            .map(|clip| (clip.segment_id, clip.duration_ms))
            .collect();
        tracks.sort_unstable();
        let count = tracks.len();
        if self.review.audio_list.item_count() != count {
            self.review.audio_list.reset(count);
        }
        let selected = self.selected;
        let text = selected
            .and_then(|id| {
                job.manuscript
                    .segments
                    .iter()
                    .find(|segment| segment.id == id)
            })
            .map(|segment| segment.text.clone());
        let player = self.scrubber(palette, cx);
        let scroll_inset = player.as_ref().map_or(px(0.), |dock| dock.scroll_inset);
        let entity = cx.entity();
        let tracks = list(self.review.audio_list.clone(), move |row, _, app| {
            let &(segment_id, duration) = &tracks[row];
            entity.update(app, |this, cx| {
                this.audio_track(segment_id, duration, palette, cx)
            })
        })
        .size_full()
        .pb(scroll_inset);
        let subtitle = if matches!(self.visible_stage(), Stage::Ready | Stage::Accepted) {
            format!("{count} 段 MP3")
        } else {
            count.to_string()
        };
        surface(Surface::Paper, palette)
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(23.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(title("试听音频", 22.))
                    .child(caption(subtitle, palette.muted)),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap(px(18.))
                    .child(div().flex_1().min_w_0().child(tracks))
                    .children(text.map(|text| {
                        div()
                            .id("audio-track-text")
                            .flex_1()
                            .min_w_0()
                            .overflow_y_scroll()
                            .p(px(12.))
                            .text_size(px(15.))
                            .line_height(px(24.))
                            .child(div().pb(scroll_inset).child(text))
                    })),
            )
            .children(player.map(|dock| dock.element))
    }

    fn audio_track(
        &mut self,
        id: u32,
        duration: u64,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(job) = &self.job else {
            return div().into_any_element();
        };
        let Some(segment) = job
            .manuscript
            .segments
            .iter()
            .find(|segment| segment.id == id)
            .cloned()
        else {
            return div().into_any_element();
        };
        let name = segment
            .filename_stem
            .clone()
            .unwrap_or_else(|| segment.location.clone());
        let selected = self.selected == Some(id);
        let playing = selected && self.player.as_ref().is_some_and(|player| player.playing());
        let clip = job.audio.iter().find(|clip| clip.segment_id == id).cloned();
        let voices = clip
            .map(|clip| self.clip_voice_tags(&clip, palette, cx))
            .unwrap_or_default();
        let has_voices = !voices.is_empty();
        let play = div()
            .size(px(30.))
            .flex_none()
            .rounded_full()
            .bg(if selected {
                palette.action
            } else {
                palette.selected
            })
            .flex()
            .items_center()
            .justify_center()
            .child(icon(
                if playing { Icon::Pause } else { Icon::Play },
                if selected {
                    palette.on_action
                } else {
                    palette.selected_text
                },
                12.,
            ));
        let label = div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(play)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(div().truncate().text_color(palette.ink).child(name))
                    .children(has_voices.then(|| {
                        div()
                            .flex()
                            .overflow_hidden()
                            .items_center()
                            .gap(px(5.))
                            .children(voices)
                    })),
            )
            .child(caption(time(duration as f64 / 1000.), palette.muted).flex_none());
        self.selectable_control(
            &format!("audio-track-{id}"),
            label,
            selected,
            self.overlay.is_none(),
            palette,
            cx,
            move |this, _, cx| {
                this.select_segment(id, cx);
                this.play(cx);
            },
        )
        .h(px(if has_voices { 56. } else { 42. }))
        .into_any_element()
    }
}

pub(super) fn align_audio_parts<'a>(
    body: &str,
    parts: impl Iterator<Item = &'a str>,
) -> Option<Vec<String>> {
    let normalize = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let body = normalize(body);
    let mut cursor = 0;
    let mut aligned = Vec::new();
    for text in parts {
        let text = normalize(text);
        let end = cursor + body[cursor..].find(&text)? + text.len();
        aligned.push(body[cursor..end].trim().to_owned());
        cursor = end;
    }
    aligned.last_mut()?.push_str(&body[cursor..]);
    Some(aligned)
}

#[cfg(test)]
mod tests {
    use super::align_audio_parts;

    #[test]
    fn audio_parts_keep_the_source_paragraph_and_role_prefixes() {
        let source = "Reporter: First   sentence. Second sentence.\nJill: Final one.";
        let parts = ["First sentence.", "Second sentence.", "Final one."];
        assert_eq!(
            align_audio_parts(source, parts.into_iter()).unwrap(),
            [
                "Reporter: First sentence.",
                "Second sentence.",
                "Jill: Final one."
            ]
        );
        assert!(align_audio_parts(source, ["A different line."].into_iter()).is_none());
    }
}

pub(super) fn textbook_paragraph(
    model: &ReviewModel,
    entry: &ReviewEntry,
) -> Option<ReviewReading> {
    if let Some(reading) = &entry.reading {
        return Some(reading.clone());
    }
    let source = entry
        .materials
        .first()
        .and_then(|material| material.source)
        .or(entry.source)?;
    let paragraph = model
        .document
        .paragraphs
        .iter()
        .find(|paragraph| paragraph.number == source.first)?;
    let mut text = paragraph.text.trim();
    if entry.number.is_some()
        && let Some((prefix, body)) = text.split_once(['.', '．', '、', ')', '）'])
        && prefix.trim().bytes().all(|byte| byte.is_ascii_digit())
    {
        text = body.trim_start();
    }
    let text = text
        .lines()
        .take_while(|line| {
            !["中文", "译文", "翻译"]
                .iter()
                .any(|tag| line.trim_start().starts_with(tag))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let heading =
        (entry.number.is_none() && !entry.prompt.starts_with("第 ") && entry.prompt != text)
            .then(|| entry.prompt.clone());
    let standalone_heading = entry.number.is_none()
        && (paragraph.heading
            || paragraph.centered
            || text.chars().count() <= 95
                && !text.contains(['.', '?', '!', ':', '。', '？', '！', '：']));
    Some(ReviewReading {
        text,
        heading,
        standalone_heading,
    })
}
