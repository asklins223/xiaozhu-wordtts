//! 单独听后应答专项（非分节）的录入与回读。
//!
//! 旧版把单独听后应答当作一个录音题面板处理：按大纲定位“听后应答”首张
//! 题卡（大纲不可读时退回默认“第1题(录音题)”），听力原文、原文音频与
//! 播放次数按题序取页面 occurrence；卡片题干由应答选项合成，参考答案取
//! 正确选项。音频等待仍限定在本题自己的“原文音频”字段。

use anyhow::{Context, Result, bail, ensure};
use wordtts_protocol::{Job, ReviewEntry, ReviewGroup};

use super::super::super::pacing::{self, Beat};
use super::super::audio::{
    clear_existing as audio_clear_existing, ensure_input as audio_ensure_input,
    region as audio_region, region_at as audio_region_at, rendered as audio_rendered,
};
use super::super::{
    card_expression, fill_answer_fields, fill_editor_in_scope, fill_labeled_editor_occurrence,
    fill_score_fields, labeled_editor, labeled_input, platform_text, wait_for_expression,
};
use super::{
    KIND, Target, audio_timeout, card_stem, ensure_section_cards, expect_number, expect_text,
    number, open_target, outline, verify_card,
};
use crate::browser::Page;
use crate::store::Store;

const PLAYS: [&str; 3] = ["原文播放次数(次)", "音频播放次数", "播放次数"];

pub(super) fn fill(
    page: &mut Page<'_>,
    store: &Store,
    job: &Job,
    group: &ReviewGroup,
) -> Result<()> {
    let plan = plan(page, group)?;
    open_target(page, &plan.target, plan.count)?;
    preflight(page, &group.entries)?;
    for (index, entry) in group.entries.iter().enumerate() {
        fill_question(page, store, job, entry, index)
            .with_context(|| format!("听后应答第{}题", number(entry, index)))?;
        pacing::pace(page, Beat::Item)?;
    }
    Ok(())
}

pub(super) fn verify(page: &mut Page<'_>, job: &Job, group: &ReviewGroup) -> Result<()> {
    let plan = plan(page, group)?;
    open_target(page, &plan.target, plan.count)?;
    for (index, entry) in group.entries.iter().enumerate() {
        verify_question(page, job, entry, index)
            .with_context(|| format!("第 {} 题", number(entry, index)))?;
    }
    Ok(())
}

struct Plan {
    target: Target,
    count: usize,
}

fn plan(page: &mut Page<'_>, group: &ReviewGroup) -> Result<Plan> {
    let count = group.entries.len();
    ensure!(count > 0, "听后应答没有可录入的小题");
    // 旧版在没有可读大纲时使用注册的默认导航“第1题(录音题)”。
    let fallback = || Plan {
        target: Target {
            text: String::from("第1题(录音题)"),
            occurrence: 0,
        },
        count,
    };
    let Some(outline) = outline(page)? else {
        return Ok(fallback());
    };
    let sections: Vec<_> = outline
        .sections
        .iter()
        .filter(|section| section.title.contains("听后应答"))
        .collect();
    match sections.as_slice() {
        [] => Ok(fallback()),
        [section] => {
            ensure_section_cards(&section.cards, count)?;
            Ok(Plan {
                target: outline.card_target(section.card_offset)?,
                count,
            })
        }
        _ => bail!("当前模板有多处“听后应答”导航，无法唯一匹配材料"),
    }
}

fn preflight(page: &mut Page<'_>, entries: &[ReviewEntry]) -> Result<()> {
    let mut problems = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let number = number(entry, index);
        let card = card_expression(KIND, index);
        if page.eval(&format!("!!({card})"))?.as_bool() != Some(true) {
            problems.push(format!("第{number}题缺少录音题卡片"));
            continue;
        }
        let Some(material) = entry
            .materials
            .iter()
            .find(|material| !material.is_prompt_audio())
        else {
            if entry.figure_ids.is_empty() {
                problems.push(format!("第{number}题缺少听力原文"));
            }
            continue;
        };
        let editor = labeled_editor("听力原文", index);
        if page.eval(&format!("!!({editor})"))?.as_bool() != Some(true) {
            problems.push(format!("第{number}题缺少“听力原文”编辑器"));
        }
        let region = audio_region_at("document", "原文音频", index);
        if page.eval(&format!("!!({region})"))?.as_bool() != Some(true) {
            problems.push(format!("第{number}题缺少“原文音频”上传控件"));
        }
        if material.plays.is_some() {
            let input = labeled_input(&PLAYS, index);
            if page.eval(&format!("!!({input})"))?.as_bool() != Some(true) {
                problems.push(format!("第{number}题缺少播放次数输入框"));
            }
        }
    }
    ensure!(
        problems.is_empty(),
        "{}；请先核对并补齐模板",
        problems.join("；")
    );
    Ok(())
}

fn fill_question(
    page: &mut Page<'_>,
    store: &Store,
    job: &Job,
    entry: &ReviewEntry,
    index: usize,
) -> Result<()> {
    let number = number(entry, index);
    let card = card_expression(KIND, index);
    ensure!(
        page.eval(&format!("!!({card})"))?.as_bool() == Some(true),
        "第{number}题缺少录音题卡片"
    );
    fill_listening(page, store, job, entry, index, &number)?;
    for label in ["题干音频", "答案解析音频"] {
        let region = audio_region(&card, label);
        audio_clear_existing(page, &region, &format!("第{number}题“{label}”"))?;
    }
    fill_editor_in_scope(page, &card, "题干", &card_stem(entry, false))?;
    fill_answer_fields(page, entry, &card, &number)?;
    fill_score_fields(page, entry, &card, entry.answer_seconds)
}

fn fill_listening(
    page: &mut Page<'_>,
    store: &Store,
    job: &Job,
    entry: &ReviewEntry,
    index: usize,
    number: &str,
) -> Result<()> {
    let Some(material) = entry
        .materials
        .iter()
        .find(|material| !material.is_prompt_audio())
    else {
        ensure!(!entry.figure_ids.is_empty(), "第{number}题缺少听力原文");
        return Ok(());
    };
    let segment = job
        .manuscript
        .segments
        .iter()
        .find(|segment| segment.id == material.segment_id)
        .context("听力材料缺少正文")?;
    fill_labeled_editor_occurrence(
        page,
        "听力原文",
        index,
        platform_text(&segment.text).as_ref(),
    )?;
    let audio = store.clip_path(job, material.segment_id);
    let region = audio_region_at("document", "原文音频", index);
    ensure!(
        page.eval(&format!("!!({region})"))?.as_bool() == Some(true),
        "第{number}题没有找到题卡内的“原文音频”音频字段"
    );
    let input = audio_ensure_input(page, &region, &format!("第{number}题“原文音频”"))?;
    page.set_files_expression(&input, std::slice::from_ref(&audio))?;
    let stem = audio.file_stem().unwrap_or_default().to_string_lossy();
    wait_for_expression(page, &audio_rendered(&region, &stem), audio_timeout())
        .with_context(|| format!("第{number}题原文音频上传后页面没有显示文件"))?;
    if let Some(plays) = material.plays {
        let input = labeled_input(&PLAYS, index);
        ensure!(
            page.eval(&format!("!!({input})"))?.as_bool() == Some(true),
            "第{number}题缺少播放次数输入框"
        );
        page.fill_expression(&input, &plays.to_string())?;
    }
    Ok(())
}

fn verify_question(
    page: &mut Page<'_>,
    job: &Job,
    entry: &ReviewEntry,
    index: usize,
) -> Result<()> {
    let number = number(entry, index);
    verify_card(
        page,
        entry,
        index,
        KIND,
        false,
        &number,
        &card_stem(entry, false),
        None,
    )?;
    if let Some(material) = entry
        .materials
        .iter()
        .find(|material| !material.is_prompt_audio())
    {
        let segment = job
            .manuscript
            .segments
            .iter()
            .find(|segment| segment.id == material.segment_id)
            .context("听力材料缺少正文")?;
        expect_text(
            page,
            &labeled_editor("听力原文", index),
            platform_text(&segment.text).as_ref(),
            "听力原文",
        )?;
        // 与武汉分节一致：保存后只核对文稿能指定的值，音频文件名不做断言。
        if let Some(plays) = material.plays {
            let input = labeled_input(&PLAYS, index);
            ensure!(
                page.eval(&format!("!!({input})"))?.as_bool() == Some(true),
                "第{number}题缺少播放次数输入框"
            );
            expect_number(page, &input, f32::from(plays), "播放次数")?;
        }
    }
    Ok(())
}
