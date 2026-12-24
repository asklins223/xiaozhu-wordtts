use std::collections::HashSet;

use anyhow::{Context, Result, ensure};

use super::{
    ChoiceLayout, Job, ReviewEntry, ReviewGroup, answer_rows_expression,
    answer_selected_expression, audio, card_expression, choice_answer, labeled_editor,
    labeled_editor_in_scope, labeled_input_in_scope, option_editor_expression, platform_text,
    response, retelling, saved_image, scoring, section_card_prompt, visit_sections,
};
use crate::browser::Page;

pub(super) fn verify_saved_groups(
    page: &mut Page<'_>,
    job: &Job,
    group: &ReviewGroup,
    layout: ChoiceLayout,
) -> Result<()> {
    visit_sections(
        page,
        group,
        None,
        &mut |page, section, kind, info_acquisition| {
            if retelling::applies(section) {
                return retelling::verify(page, job, group, section);
            }
            let mut materials = HashSet::new();
            let shared_record_table = section.title == "第一节 · 听后记录";
            let repeat_source = (section.title == "第二节 · 信息转述")
                .then_some(section.source)
                .flatten();
            let figures = job
                .manuscript
                .review
                .as_ref()
                .map_or(&[][..], |review| review.figures.as_slice());
            let mut seen_figures = HashSet::new();
            for (index, entry) in section.entries.iter().enumerate() {
                let number = entry.number.unwrap_or(index as u16 + 1).to_string();
                let card = card_expression(kind, index);
                let answers =
                    super::answers::card_answers(&section.title, entry, &job.manuscript.segments);
                let prompt = section_card_prompt(&section.title, entry, layout);
                let separate = layout.separate_options(&section.title, entry);
                if separate {
                    let editor = labeled_editor_in_scope(&card, "题干");
                    let actual = page.eval(&format!("({editor})?.innerText ?? null"))?;
                    ensure!(
                        actual
                            .as_str()
                            .is_some_and(|text| same_lines(text, &prompt)),
                        "第 {number} 题保存后的题干或选项与文稿不一致，请核对题干和选项是否分行"
                    );
                }
                verify_card_in_scope(
                    page,
                    entry,
                    &card,
                    kind,
                    info_acquisition,
                    &number,
                    (!separate).then_some(prompt.as_str()),
                    Some(&answers),
                )
                .with_context(|| format!("第 {number} 题"))?;
                if section.title == "回答问题" && scoring::has_keyword(&entry.scoring) {
                    scoring::verify_keyword_weight(
                        page,
                        &card,
                        scoring::RESPONSE_QUESTION_KEYWORD_WEIGHT,
                    )?;
                }
                let mut figure_ids = entry.figure_ids.clone();
                if let Some(source) = repeat_source {
                    figure_ids.retain(|id| {
                        figures
                            .iter()
                            .any(|figure| figure.id == *id && source.contains(figure.source.first))
                    });
                }
                if shared_record_table {
                    figure_ids.retain(|id| seen_figures.insert(*id));
                }
                if !figure_ids.is_empty() {
                    let scope = if shared_record_table
                        || matches!(section.title.as_str(), "听后转述" | "信息转述")
                    {
                        format!("({card})?.closest('.rightMiddleContent') || ({card})")
                    } else {
                        card.clone()
                    };
                    let image = saved_image(&scope);
                    ensure!(
                        page.eval(&format!("!!({image})?.getAttribute('src')"))?
                            .as_bool()
                            == Some(true),
                        "第 {number} 题保存后缺少配图"
                    );
                }
                for material in &entry.materials {
                    if info_acquisition && material.is_prompt_audio() {
                        continue;
                    }
                    let occurrence = materials.len();
                    if materials.insert(material.segment_id) {
                        let segment = job
                            .manuscript
                            .segments
                            .iter()
                            .find(|segment| segment.id == material.segment_id)
                            .context("录音材料缺少正文")?;
                        expect_text(
                            page,
                            &labeled_editor("听力原文", occurrence),
                            platform_text(&segment.text).as_ref(),
                            "听力原文",
                        )
                        .with_context(|| format!("第 {number} 题"))?;
                        // 保存后的录音材料必须仍带有本段音频；只有文件名回显
                        // 或音频预览都能证明平台保留了上传。
                        let region = audio::page_region(&["原文音频", "音频"], occurrence);
                        ensure!(
                            page.eval(&audio::rendered(
                                &region,
                                &format!("{:04}", material.segment_id)
                            ))?
                            .as_bool()
                                == Some(true),
                            "第 {number} 题的听力材料缺少已保存的音频"
                        );
                    }
                }
            }
            Ok(())
        },
        &mut |page, group| response::verify(page, job, group),
    )
}

pub(super) fn verify_card(
    page: &mut Page<'_>,
    entry: &ReviewEntry,
    index: usize,
    kind: &str,
    info_acquisition: bool,
    number: &str,
    prompt: &str,
    answers: Option<&[String]>,
) -> Result<()> {
    let card = card_expression(kind, index);
    verify_card_in_scope(
        page,
        entry,
        &card,
        kind,
        info_acquisition,
        number,
        Some(prompt),
        answers,
    )
}

pub(super) fn verify_card_in_scope(
    page: &mut Page<'_>,
    entry: &ReviewEntry,
    card: &str,
    kind: &str,
    info_acquisition: bool,
    number: &str,
    prompt: Option<&str>,
    answers: Option<&[String]>,
) -> Result<()> {
    if let Some(prompt) = prompt {
        expect_text(
            page,
            &labeled_editor_in_scope(card, "题干"),
            platform_text(prompt).as_ref(),
            "题干",
        )?;
    }
    if kind == "选择题" {
        for (index, option) in entry.options.iter().enumerate() {
            expect_text(
                page,
                &option_editor_expression(card, index, entry.options.len()),
                &option.text,
                "选项",
            )?;
        }
        let answer = choice_answer(entry, number)?;
        ensure!(
            page.eval(&answer_selected_expression(card, answer))?
                .as_bool()
                == Some(true),
            "保存后的正确选项应为 {answer}"
        );
    } else {
        let expression = answer_rows_expression(card);
        let actual: Vec<String> = serde_json::from_value(
            page.eval(&format!("({expression}).map(row => row.input.value)"))?,
        )?;
        let expected = match answers {
            Some(values) => values.to_vec(),
            None => entry
                .answers
                .iter()
                .map(|answer| platform_text(answer).into_owned())
                .collect(),
        };
        ensure!(
            same_rows(&actual, &expected),
            "保存后的「答案」与文稿不一致"
        );
        scoring::verify(page, card, &entry.scoring)?;
    }
    if let Some(score) = entry.score {
        expect_number(
            page,
            &labeled_input_in_scope(card, &["分数"]),
            score,
            "分数",
        )?;
    }
    if let Some(seconds) = super::card_answer_seconds(entry, kind, info_acquisition) {
        let input =
            labeled_input_in_scope(card, &["答题时长(秒)", "答题时长（秒）", "回答时间(秒)"]);
        expect_number(page, &input, f32::from(seconds), "答题时长")?;
    }
    Ok(())
}

pub(super) fn expect_text(
    page: &mut Page<'_>,
    element: &str,
    expected: &str,
    label: &str,
) -> Result<()> {
    let actual = page.eval(&format!("({element})?.innerText ?? null"))?;
    ensure!(
        actual
            .as_str()
            .is_some_and(|text| text.split_whitespace().eq(expected.split_whitespace())),
        "保存后的「{label}」与文稿不一致"
    );
    Ok(())
}

pub(super) fn expect_number(
    page: &mut Page<'_>,
    input: &str,
    expected: f32,
    label: &str,
) -> Result<()> {
    let actual = page.eval(&format!("({input})?.value ?? null"))?;
    ensure!(
        actual
            .as_str()
            .and_then(|text| text.trim().parse::<f32>().ok())
            == Some(expected),
        "保存后的「{label}」应为 {expected}"
    );
    Ok(())
}

fn same_lines(actual: &str, expected: &str) -> bool {
    let mut lines = actual.trim().lines();
    expected.trim().lines().all(|line| {
        lines
            .next()
            .is_some_and(|saved| saved.split_whitespace().eq(line.split_whitespace()))
    }) && lines.next().is_none()
}

fn same_rows(actual: &[String], expected: &[String]) -> bool {
    actual
        .iter()
        .map(|text| text.trim())
        .filter(|text| !text.is_empty())
        .eq(expected.iter().map(|text| text.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_readback_requires_the_break_before_options() {
        let expected = "Which one?\n(A / B)";
        assert!(same_lines("Which  one?\r\n (A / B) ", expected));
        assert!(!same_lines("Which one? (A / B)", expected));
        assert!(!same_lines("Which one?\n\n(A / B)", expected));
        assert!(!same_lines("Which one?\n(B / A)", expected));
    }

    #[test]
    fn readback_checks_each_saved_row_in_order() {
        let expected = ["water".into(), "farm".into()];
        assert!(same_rows(
            &["water ".into(), "farm".into(), "".into()],
            &expected
        ));
        assert!(!same_rows(&["farm".into(), "water".into()], &expected));
        assert!(!same_rows(&["water".into()], &expected));
        assert!(!same_rows(
            &["water".into(), "farm".into(), "park".into()],
            &expected
        ));
    }
}
