use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use wordtts_protocol::{
    EntryKind, EntryUnit, Job, ManuscriptReview, PaperCategory, PaperConfig, PaperEntryMode,
    PaperPracticeSection, ReviewEntry, ReviewGroup, ReviewKind, SystemInputConfig, SystemInputPlan,
    SystemInputRequest, TextbookInputDraft,
};

use super::hash_bytes;

pub(super) mod replan;
mod textbook;

// 佛山「模仿朗读」专项模板固定为一张录音题卡。
const SINGLE_IMITATION_TEMPLATE: &str = "2084468679583596544";

pub(super) fn build(job: &Job, request: SystemInputRequest) -> Result<SystemInputPlan> {
    let plan = preview(job, request)?;
    let audio: HashSet<_> = job.audio.iter().map(|clip| clip.segment_id).collect();
    for unit in &plan.units {
        ensure!(
            unit.segment_ids.iter().all(|id| audio.contains(id)),
            "条目 {} 的音频尚未生成",
            unit.title
        );
    }
    Ok(plan)
}

pub(crate) fn preview(job: &Job, request: SystemInputRequest) -> Result<SystemInputPlan> {
    let review = job.manuscript.review.as_ref().context("此文稿只支持音频")?;
    ensure!(
        review.kind.entry_kind().as_ref() == Some(&request.kind),
        "文稿与录入类型不匹配"
    );
    let split_numbered_imitation = matches!(&request.config, SystemInputConfig::Paper(paper)
        if paper.category == PaperCategory::QuestionPractice && paper.template_id == SINGLE_IMITATION_TEMPLATE);
    let practices = match &request.config {
        SystemInputConfig::Paper(config) => practice_sections(job, config)?,
        SystemInputConfig::Textbook(_) => Vec::new(),
    };
    let units = if practices.is_empty() {
        included_units(job, units(review, split_numbered_imitation), false)?
    } else {
        let units = practices
            .into_iter()
            .map(|section| {
                let group = group_at_path(&review.groups, &section.group_path)
                    .context("找不到专项对应的原文大题")?;
                Ok(make_unit(
                    group,
                    section.group_path.into(),
                    section.title,
                    None,
                ))
            })
            .collect::<Result<_>>()?;
        included_units(job, units, true)?
    };
    let config = match (request.kind, request.config) {
        (EntryKind::Textbook, SystemInputConfig::Textbook(config)) => {
            SystemInputConfig::Textbook(textbook::resolve(&job.manuscript, review, &units, config)?)
        }
        (EntryKind::Paper, SystemInputConfig::Paper(config)) => {
            if config.entry_mode.is_whole() {
                validate_paper(&config)?;
            }
            SystemInputConfig::Paper(config)
        }
        _ => anyhow::bail!("录入类型与配置不一致"),
    };
    let audio_revision = job.generation;
    // The originating document of a job is immutable. A unit changes if its
    // target values, source segment selection, or accepted audio files change.
    let audio: HashMap<_, _> = job
        .audio
        .iter()
        .map(|clip| (clip.segment_id, (clip.sha256.as_deref(), clip.bytes)))
        .collect();
    let mut unit_payloads = BTreeMap::new();
    for unit in &units {
        let mut target = match &config {
            SystemInputConfig::Paper(paper) => {
                let target = paper
                    .unit_target(&unit.id, &unit.title, units.len() > 1)
                    .with_context(|| format!("请选择「{}」的专项模板", unit.title))?;
                if !paper.entry_mode.is_whole() {
                    validate_paper(&target)
                        .map_err(|error| anyhow::anyhow!("「{}」{error}", unit.title))?;
                }
                serde_json::to_value(target)?
            }
            SystemInputConfig::Textbook(textbook) => {
                let record = textbook
                    .units
                    .iter()
                    .find(|record| record.unit_id == unit.id)
                    .context("课文录入计划缺少单元")?;
                let mut record = record.clone();
                if record.classification.is_none() {
                    record.classification = Some(textbook.classification.clone());
                }
                serde_json::to_value(record)?
            }
        };
        // A desktop workspace build can enable serde_json's preserve_order feature.
        // Hash the same target identically in both that build and a standalone server.
        target.sort_all_objects();
        let clips: Vec<_> = unit.segment_ids.iter().map(|id| audio.get(id)).collect();
        let payload = serde_json::to_vec(&(request.kind, unit, target, clips))?;
        unit_payloads.insert(unit.id.clone(), hash_bytes(&payload));
    }
    let payload = serde_json::to_vec(&(request.kind, &unit_payloads, audio_revision))?;
    Ok(SystemInputPlan {
        kind: request.kind,
        config,
        units,
        audio_revision,
        payload_hash: hash_bytes(&payload),
        unit_payloads,
    })
}

pub(super) fn textbook_draft(job: &Job) -> Result<TextbookInputDraft> {
    let review = job.manuscript.review.as_ref().context("文稿缺少核对结构")?;
    ensure!(review.kind == ReviewKind::Textbook, "此文稿不支持课文录入");
    let units = included_units(job, units(review, false), false)?;
    textbook::draft(&job.manuscript, review, units)
}

pub(super) fn practice_sections(
    job: &Job,
    config: &PaperConfig,
) -> Result<Vec<PaperPracticeSection>> {
    if let Some(issue) = job
        .manuscript
        .review
        .as_ref()
        .and_then(|review| review.paper_input_issue())
    {
        anyhow::bail!("{}", issue.message);
    }
    config.validate_entry_mode().map_err(anyhow::Error::msg)?;
    let PaperEntryMode::BySection { templates, names } = &config.entry_mode else {
        return Ok(Vec::new());
    };
    let sections = job.manuscript.paper_practice_sections();
    ensure!(!sections.is_empty(), "此文稿没有可拆分的套卷大题");
    for section in &sections {
        ensure!(
            templates.contains_key(&section.id),
            "请选择「{}」的专项模板",
            section.title
        );
    }
    ensure!(
        templates.len() == sections.len(),
        "专项模板与文稿的大题不一致"
    );
    ensure!(
        names.keys().all(|id| templates.contains_key(id)),
        "专项名称与文稿的大题不一致"
    );
    config
        .validate_practice_names(&sections)
        .map_err(|(_, message)| anyhow::Error::msg(message))?;
    Ok(sections)
}

fn included_units(
    job: &Job,
    mut units: Vec<EntryUnit>,
    all_sections: bool,
) -> Result<Vec<EntryUnit>> {
    let included: HashSet<_> = job
        .manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
        .map(|segment| segment.id)
        .collect();

    for unit in &mut units {
        if all_sections {
            ensure!(
                !unit.segment_ids.is_empty()
                    && unit.segment_ids.iter().all(|id| included.contains(id)),
                "「{}」缺少要录入的音频，请补齐后再分开录入",
                unit.title
            );
        }
        unit.segment_ids.retain(|id| included.contains(id));
    }
    units.retain(|unit| !unit.segment_ids.is_empty());
    ensure!(!units.is_empty(), "文稿没有可录入的条目");
    Ok(units)
}

pub(super) fn units(review: &ManuscriptReview, split_numbered_imitation: bool) -> Vec<EntryUnit> {
    let mut units = Vec::new();
    match review.kind {
        ReviewKind::Vocabulary => {}
        ReviewKind::Textbook => collect_textbook_units(&review.groups, &[], "", &mut units),
        ReviewKind::Paper => {
            let single_numbered_suite = split_numbered_imitation && review.groups.len() == 1;
            for (suite_index, suite) in review.groups.iter().enumerate() {
                if let [major] = suite.groups.as_slice()
                    && major.is_imitation()
                    && !major.entries.is_empty()
                {
                    let drafts = major.entries.iter().all(|entry| {
                        entry.number.is_none()
                            && ["外网", "教材"]
                                .iter()
                                .any(|label| entry.prompt.starts_with(label))
                    });
                    let numbered = single_numbered_suite
                        && major.entries.len() > 1
                        && major
                            .entries
                            .iter()
                            .filter_map(|entry| entry.number)
                            .collect::<HashSet<_>>()
                            .len()
                            == major.entries.len();
                    if drafts || numbered {
                        for entry in &major.entries {
                            let title = entry.number.map_or_else(
                                || format!("{} · {}", suite.title, entry.prompt),
                                |number| format!("第{number}题"),
                            );
                            units.push(make_unit(major, vec![suite_index, 0], title, Some(entry)));
                        }
                        continue;
                    }
                }
                units.push(make_unit(
                    suite,
                    vec![suite_index],
                    suite.title.clone(),
                    None,
                ));
            }
        }
    }
    units
}

fn collect_textbook_units(
    groups: &[ReviewGroup],
    path: &[usize],
    prefix: &str,
    units: &mut Vec<EntryUnit>,
) {
    for (index, group) in groups.iter().enumerate() {
        let mut next = path.to_vec();
        next.push(index);
        let title = if prefix.is_empty() {
            group.title.clone()
        } else {
            format!("{prefix} / {}", group.title)
        };
        if group.entries.is_empty() {
            collect_textbook_units(&group.groups, &next, &title, units);
        } else {
            units.push(make_unit(group, next, title, None));
        }
    }
}

fn make_unit(
    group: &ReviewGroup,
    group_path: Vec<usize>,
    title: String,
    question: Option<&ReviewEntry>,
) -> EntryUnit {
    let question_id = question.map(|entry| entry.id);
    let mut id = group_path
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join("/");
    let mut segment_ids = Vec::new();
    if let Some(question) = question {
        id.push_str(&format!("#{}", question.id));
        segment_ids.extend(
            question
                .materials
                .iter()
                .map(|material| material.segment_id),
        );
    } else {
        collect_group_segments(group, &mut segment_ids);
    }
    let mut seen = HashSet::new();
    segment_ids.retain(|id| seen.insert(*id));
    EntryUnit {
        id,
        title,
        group_path,
        question_id,
        segment_ids,
    }
}

fn collect_group_segments(group: &ReviewGroup, ids: &mut Vec<u32>) {
    for entry in &group.entries {
        ids.extend(entry.materials.iter().map(|material| material.segment_id));
    }
    for child in &group.groups {
        collect_group_segments(child, ids);
    }
}

pub(super) fn group_at_path<'a>(
    groups: &'a [ReviewGroup],
    path: &[usize],
) -> Option<&'a ReviewGroup> {
    let (first, rest) = path.split_first()?;
    let group = groups.get(*first)?;
    if rest.is_empty() {
        Some(group)
    } else {
        group_at_path(&group.groups, rest)
    }
}

pub(super) fn group_for_unit<'a>(job: &'a Job, unit: &EntryUnit) -> Result<Cow<'a, ReviewGroup>> {
    let review = job.manuscript.review.as_ref().context("文稿缺少核对结构")?;
    let group = group_at_path(&review.groups, &unit.group_path).context("找不到录入条目")?;
    let Some(id) = unit.question_id else {
        return Ok(Cow::Borrowed(group));
    };
    let question = group
        .entries
        .iter()
        .find(|entry| entry.id == id)
        .context("找不到录入条目中的指定稿件")?;
    let mut selected = ReviewGroup::named(&group.title, question.source);
    selected.entries.push(question.clone());
    Ok(Cow::Owned(selected))
}

/// 按段集合从整份核对结构里裁剪出录入内容，保留原分组层级和标题。
pub(super) fn filtered_group(
    review: &ManuscriptReview,
    segment_ids: &[u32],
    title: &str,
) -> ReviewGroup {
    let selected: HashSet<u32> = segment_ids.iter().copied().collect();
    fn filter(groups: &[ReviewGroup], selected: &HashSet<u32>) -> Vec<ReviewGroup> {
        groups
            .iter()
            .filter_map(|group| {
                let entries = group
                    .entries
                    .iter()
                    .filter_map(|entry| {
                        let materials = entry
                            .materials
                            .iter()
                            .filter(|material| selected.contains(&material.segment_id))
                            .cloned()
                            .collect::<Vec<_>>();
                        (!materials.is_empty()).then(|| ReviewEntry {
                            materials,
                            ..entry.clone()
                        })
                    })
                    .collect::<Vec<_>>();
                let children = filter(&group.groups, selected);
                (!entries.is_empty() || !children.is_empty()).then(|| ReviewGroup {
                    entries,
                    groups: children,
                    ..group.clone()
                })
            })
            .collect()
    }
    ReviewGroup {
        title: title.to_owned(),
        groups: filter(&review.groups, &selected),
        ..Default::default()
    }
}

fn validate_paper(config: &wordtts_protocol::PaperConfig) -> Result<()> {
    config.validate_name().map_err(anyhow::Error::msg)?;
    config.validate_year().map_err(anyhow::Error::msg)?;
    config.validate_duration().map_err(anyhow::Error::msg)?;
    config.validate_template().map_err(anyhow::Error::msg)?;
    config.validate_region().map_err(anyhow::Error::msg)?;
    config.validate_stage_grade().map_err(anyhow::Error::msg)?;
    ensure!(
        config.district_ids.len() == config.district_labels.len(),
        "区/县编号与显示名称数量不一致"
    );
    ensure!(
        config.district_ids.iter().all(|id| !id.is_empty())
            && config
                .district_labels
                .iter()
                .all(|label| !label.trim().is_empty()),
        "区/县不能为空"
    );
    if config.category == wordtts_protocol::PaperCategory::ListeningExam {
        ensure!(
            config.paper_type_id.is_some() && config.paper_type_label.is_some(),
            "听说考试需要考试类型"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtered_group_keeps_only_selected_materials() {
        let material = |segment_id: u32| wordtts_protocol::ReviewMaterial {
            segment_id,
            source: None,
            plays: None,
            part: None,
            sheet_column: None,
            role: None,
            question_prompt: false,
        };
        let entry = |id: u32, segments: &[u32]| ReviewEntry {
            id,
            materials: segments.iter().copied().map(material).collect(),
            ..Default::default()
        };
        let review = ManuscriptReview::new(
            ReviewKind::Textbook,
            vec![ReviewGroup {
                title: "课文".into(),
                entries: vec![entry(1, &[1, 2]), entry(2, &[3])],
                ..Default::default()
            }],
        );
        let group = filtered_group(&review, &[2], "第二段");
        let entries = &group.groups[0].entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, 1);
        assert_eq!(entries[0].materials.len(), 1);
        assert_eq!(entries[0].materials[0].segment_id, 2);
    }
}
