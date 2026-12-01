use super::pacing::{self, Beat};
use super::{hash_bytes, now};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use wordtts_protocol::{
    EntryReceipt, EntryUnit, Job, ReviewEntry, ReviewFigure, ReviewFigureContent, ReviewGroup,
    SystemInputConfig,
};

use crate::browser::Browser;
use crate::store::Store;

mod audio;
mod base;
mod response;
mod verify;
pub(super) use audio::ensure_input as ensure_audio_input;
pub(super) use verify::verify_saved_groups;

pub(super) const PAPER_LIST: &str = "https://admin.lexuejun.cn/#/resource/exam";
pub(super) const NEXT_TO_CONTENT: &str = "下一步：录入试题内容";
pub(super) const CONTENT_STEP: &str = "第二步：录入试卷内容";

pub(super) fn run(store: &Store, job: &Job) -> Result<()> {
    run_at(store, job, PAPER_LIST)
}

fn run_at(store: &Store, job: &Job, url: &str) -> Result<()> {
    let control = super::run_control(store, job.id)?;
    let check = || control.check();
    let mut state = super::load(store, job.id)?.context("系统录入任务不存在")?;
    let SystemInputConfig::Paper(config) = state.plan.config.clone() else {
        anyhow::bail!("当前任务不是试卷录入");
    };
    let mut browser = Browser::open(&store.root.join("browser-profile"), url)?;
    let result = (|| -> Result<()> {
        for index in 0..state.units.len() {
            if check().is_err() {
                break;
            }
            let status = state.units[index].status;
            if !status.can_attempt() {
                continue;
            }
            let unit = state.units[index].unit.clone();
            let mut unit_config = config.clone();
            unit_config.name = state
                .plan
                .searchable_name(&unit)
                .context("找不到录入试卷的名称")?
                .into_owned();
            super::mark_in_flight(store, job.id, &unit.id)?;
            let existing = state.units[index].observed_record_id.clone();
            let mut submitted = existing.is_some();
            let entered = (|| -> Result<String> {
                let mut page = browser.page();
                page.set_control(Some(&check));
                let timeout = if cfg!(test) {
                    Duration::from_secs(5)
                } else {
                    Duration::from_secs(120)
                };
                let external_id = if let Some(existing) = existing {
                    super::mark_submitted(store, job.id, &unit.id)?;
                    super::readback::open_paper(
                        &mut page,
                        url,
                        &unit_config.name,
                        &existing,
                        timeout,
                    )?;
                    // 旧版打开既有试卷先比对分类，不兼容直接失败。
                    let component = field_component("试卷分类");
                    let current = page
                        .eval(&format!("({component})?.innerText || ''"))?
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .filter(|character| !character.is_whitespace())
                        .collect::<String>();
                    let wanted = unit_config
                        .category
                        .label()
                        .chars()
                        .filter(|character| !character.is_whitespace())
                        .collect::<String>();
                    ensure!(
                        current.is_empty() || current.contains(&wanted),
                        "既有试卷的分类与本次录入目标不兼容：当前为“{current}”，目标为“{wanted}”；平台编辑页不能把题型专项试卷转换为听说考试试卷"
                    );
                    let group = super::plan::group_for_unit(job, &unit)?;
                    match verify_saved_groups(&mut page, job, &group) {
                        Ok(()) => return Ok(existing),
                        Err(error) => {
                            // 回读不一致时按续录继续填写，但要留痕便于排查。
                            eprintln!("既有试卷回读不一致，将重新填写并保存：{error:#}");
                        }
                    }
                    existing
                } else {
                    page.navigate(url)?;
                    super::auth::wait_for_page(
                        &mut page,
                        url,
                        "新增试卷",
                        super::auth::ENTRY_TIMEOUT,
                    )?;
                    page.click_text("新增试卷")?;
                    // 旧版等「第一步」标题；标题文案随模板变化，等分类控件出现更稳。
                    wait_for_expression(
                        &mut page,
                        &format!("!!({})", field_component("试卷分类")),
                        timeout,
                    )?;
                    base::fill(&mut page, &unit_config)?;
                    base::select_template(&mut page, &unit_config)?;
                    fill_labeled_input(&mut page, "试卷名称", &unit_config.name)?;
                    page.clear_events();
                    page.check_control()?;
                    super::mark_submitted(store, job.id, &unit.id)?;
                    submitted = true;
                    page.set_control(None);
                    page.click_text(NEXT_TO_CONTENT)?;
                    let external_id =
                        super::feedback::paper_content_id(&mut page, url, None, timeout)
                            .or_else(|error| {
                                // 旧版 observer 除了 content/get 还从列表行兜底取编号。
                                eprintln!("未捕获 content/get 的试卷编号，回退列表查询：{error:#}");
                                super::feedback::paper_id_from_list(
                                    &mut page,
                                    url,
                                    &unit_config.name,
                                    timeout,
                                )
                            })
                            .context("无法确认新建试卷的编号，请在平台核对草稿")?;
                    super::observe_record(store, job.id, &unit.id, &external_id)?;
                    page.set_control(Some(&check));
                    external_id
                };
                page.wait_for_text_timeout(CONTENT_STEP, timeout)?;
                page.wait_for_text_timeout("保存试卷", timeout)?;
                fill_groups(&mut page, store, job, &unit)?;
                page.clear_events();
                page.check_control()?;
                page.set_control(None);
                page.click_text("保存试卷")?;
                super::feedback::wait_saved(&mut page, url, timeout)
                    .context("平台未确认保存试题内容")?;
                super::readback::paper(
                    &mut page,
                    url,
                    job,
                    &unit,
                    &unit_config.name,
                    &external_id,
                    timeout,
                )?;
                pacing::pace(Beat::Step);
                Ok(external_id)
            })();
            match entered {
                Ok(external_id) => {
                    let evidence =
                        format!("{}|{}|{}", unit.id, external_id, state.plan.payload_hash);
                    let receipt = EntryReceipt {
                        external_record_id: external_id,
                        canonical_key: unit.id.clone(),
                        evidence_hash: hash_bytes(evidence.as_bytes()),
                        verified_at: now(),
                        manual: false,
                    };
                    super::mark_confirmed(store, job.id, &unit.id, receipt)?;
                }
                Err(error) => {
                    eprintln!("试卷录入条目 {} 失败：{error:#}", unit.id);
                    if submitted {
                        super::mark_needs_reconcile(store, job.id, &unit.id, error.to_string())?;
                    } else if check().is_err() {
                        super::mark_stopped(store, job.id, &unit.id)?;
                    } else {
                        super::mark_failed(store, job.id, &unit.id, error.to_string())?;
                    }
                    if super::browser_disconnected(&error) {
                        break;
                    }
                }
            }
            state = super::load(store, job.id)?.context("系统录入任务不存在")?;
        }
        Ok(())
    })();
    let _ = browser.close();
    result
}

fn fill_groups(
    page: &mut crate::browser::Page<'_>,
    store: &Store,
    job: &Job,
    unit: &EntryUnit,
) -> Result<()> {
    let group = super::plan::group_for_unit(job, unit)?;
    fill_group(page, store, job, &group)
}

fn fill_group(
    page: &mut crate::browser::Page<'_>,
    store: &Store,
    job: &Job,
    group: &ReviewGroup,
) -> Result<()> {
    visit_sections(
        page,
        group,
        &mut |page, entries, kind, info_acquisition| {
            fill_section(page, store, job, entries, kind, info_acquisition)
        },
        &mut |page, group| response::fill(page, store, job, group),
    )?;
    pacing::pace(Beat::Group);
    Ok(())
}

fn visit_sections(
    page: &mut crate::browser::Page<'_>,
    group: &ReviewGroup,
    visit: &mut impl FnMut(&mut crate::browser::Page<'_>, &[ReviewEntry], &str, bool) -> Result<()>,
    section: &mut impl FnMut(&mut crate::browser::Page<'_>, &ReviewGroup) -> Result<()>,
) -> Result<()> {
    if response::applies(group) {
        return section(page, group);
    }
    let title = group.title.as_str();
    if group.entries.is_empty() {
        if title == "信息获取" {
            let _ = click_any_text(page, &["信息获取"]);
        }
    } else {
        let (kind, info_acquisition) = open_section(page, title)?;
        wait_for_cards(page, kind, group.entries.len())?;
        visit(page, &group.entries, kind, info_acquisition)?;
    }
    for child in &group.groups {
        visit_sections(page, child, visit, section)?;
    }
    Ok(())
}

fn open_section(page: &mut crate::browser::Page<'_>, title: &str) -> Result<(&'static str, bool)> {
    let info_acquisition = matches!(title, "听选信息" | "回答问题");
    match title {
        "听选信息" => click_any_text(
            page,
            &[title, "第一节听选信息", "第一节 听选信息", "第1题(录音题)"],
        )?,
        "第一节 · 听后记录" => click_any_text(
            page,
            &["听后记录并转述信息", "第一节 听后记录", "第一节听后记录"],
        )?,
        "回答问题" => click_any_text(
            page,
            &[title, "第二节回答问题", "第二节 回答问题", "第7题(录音题)"],
        )?,
        "第二节 · 信息转述" => click_any_text(page, &["信息转述"])?,
        _ => click_any_text(page, &[title])?,
    }
    let kind = if title.contains("听后选择") {
        "选择题"
    } else if title.contains("听后记录") || title.contains("填空") {
        "填空题"
    } else {
        "录音题"
    };
    Ok((kind, info_acquisition))
}

fn fill_section(
    page: &mut crate::browser::Page<'_>,
    store: &Store,
    job: &Job,
    entries: &[ReviewEntry],
    kind: &str,
    info_acquisition: bool,
) -> Result<()> {
    let mut cursor = 0usize;
    let mut material_cursor = 0usize;
    let mut seen_materials = std::collections::HashSet::new();
    for entry in entries {
        for material in &entry.materials {
            if info_acquisition && material.is_prompt_audio() {
                continue;
            }
            if seen_materials.insert(material.segment_id) {
                fill_material(
                    page,
                    store,
                    job,
                    entry,
                    material.segment_id,
                    material_cursor,
                )?;
                material_cursor += 1;
            }
        }
        fill_card(page, store, job, entry, kind, &mut cursor, info_acquisition)?;
    }
    Ok(())
}

fn fill_material(
    page: &mut crate::browser::Page<'_>,
    store: &Store,
    job: &Job,
    entry: &ReviewEntry,
    segment_id: u32,
    occurrence: usize,
) -> Result<()> {
    let segment = job
        .manuscript
        .segments
        .iter()
        .find(|segment| segment.id == segment_id)
        .context("材料缺少正文")?;
    fill_labeled_editor_occurrence(page, "听力原文", occurrence, &segment.text)?;
    let audio = store.clip_path(job, segment_id);
    let description = material_audio_description(entry, occurrence);
    let region = audio::page_region(&["原文音频", "音频"], occurrence);
    ensure!(
        page.eval(&format!("!!({region})"))?.as_bool() == Some(true),
        "{description}没有找到音频字段"
    );
    let input = audio::ensure_input(page, &region, &description)?;
    page.set_files_expression(&input, std::slice::from_ref(&audio))?;
    let stem = audio.file_stem().unwrap_or_default().to_string_lossy();
    wait_for_expression(page, &audio::rendered(&region, &stem), audio::timeout())
        .with_context(|| format!("{description}上传后页面没有显示文件"))?;
    if let Some(plays) = entry
        .materials
        .iter()
        .find(|m| m.segment_id == segment_id)
        .and_then(|m| m.plays)
    {
        let filled = fill_labeled_input_occurrence(
            page,
            &["原文播放次数(次)", "音频播放次数", "播放次数"],
            occurrence,
            &plays.to_string(),
        )?;
        ensure!(filled, "{description}缺少播放次数输入框");
    }
    Ok(())
}

fn rendered_figure(store: &Store, job: &Job, figure: &ReviewFigure) -> Result<std::path::PathBuf> {
    let review = job.manuscript.review.as_ref().context("文稿缺少页面布局")?;
    let render = review.render.as_ref().context("文稿缺少真实页面渲染")?;
    let (page_index, page) = render
        .pages
        .iter()
        .enumerate()
        .find(|(_, page)| {
            page.blocks
                .iter()
                .any(|block| figure.source.contains(block.paragraph))
        })
        .context("无法定位配图所在原文页")?;
    let blocks = page
        .blocks
        .iter()
        .filter(|block| figure.source.contains(block.paragraph))
        .collect::<Vec<_>>();
    ensure!(!blocks.is_empty(), "原文配图块不存在");
    let left = blocks
        .iter()
        .map(|block| block.x)
        .fold(f32::INFINITY, f32::min);
    let top = blocks
        .iter()
        .map(|block| block.y)
        .fold(f32::INFINITY, f32::min);
    let right = blocks
        .iter()
        .map(|block| block.x + block.width)
        .fold(f32::NEG_INFINITY, f32::max);
    let bottom = blocks
        .iter()
        .map(|block| block.y + block.height)
        .fold(f32::NEG_INFINITY, f32::max);
    let source = store.review_page_path(job.id, page_index as u32 + 1);
    let image = image::open(&source).context("无法读取原文页面图片")?;
    let scale_x = image.width() as f32 / page.width;
    let scale_y = image.height() as f32 / page.height;
    let x = ((left - 4.).max(0.) * scale_x).floor() as u32;
    let y = ((top - 4.).max(0.) * scale_y).floor() as u32;
    let right = (((right + 4.).min(page.width)) * scale_x).ceil() as u32;
    let bottom = (((bottom + 4.).min(page.height)) * scale_y).ceil() as u32;
    ensure!(right > x && bottom > y, "原文配图块尺寸无效");
    let cropped = image.crop_imm(x, y, right - x, bottom - y);
    let directory = store.job_dir(job.id).join("review/generated");
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(format!("{}.png", figure.id));
    cropped.save(&path).context("无法生成原文配图")?;
    Ok(path)
}

fn material_audio_description(entry: &ReviewEntry, occurrence: usize) -> String {
    match entry.number {
        Some(number) => format!("第{number}题材料“原文音频”"),
        None => format!("第{}个材料“原文音频”", occurrence + 1),
    }
}

fn fill_card(
    page: &mut crate::browser::Page<'_>,
    store: &Store,
    job: &Job,
    entry: &ReviewEntry,
    kind: &str,
    cursor: &mut usize,
    info_acquisition: bool,
) -> Result<()> {
    let card = card_expression(kind, *cursor);
    let number = entry.number.unwrap_or(*cursor as u16 + 1).to_string();
    let prompt = card_prompt(entry, info_acquisition);
    fill_editor_in_scope(page, &card, "题干", &prompt)?;
    if info_acquisition
        && let Some(stem) = entry
            .materials
            .iter()
            .find(|material| material.is_prompt_audio())
    {
        let path = store.clip_path(job, stem.segment_id);
        let region = audio::region_at(&card, "题干音频", 0);
        ensure!(
            page.eval(&format!("!!({region})"))?.as_bool() == Some(true),
            "第{number}题没有找到“题干音频”音频字段"
        );
        let input = audio::ensure_input(page, &region, &format!("第{number}题“题干音频”"))?;
        page.set_files_expression(&input, std::slice::from_ref(&path))?;
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        wait_for_expression(page, &audio::rendered(&region, &name), audio::timeout())
            .with_context(|| format!("第{number}题“题干音频”上传后页面没有显示文件"))?;
    }
    if kind == "选择题" {
        ensure!(!entry.options.is_empty(), "第{number}题缺少选项");
        // 旧版 _ensure_option_count：多的删、少的加，把选项行整理成精确条数。
        ensure_option_editors(page, &card, entry.options.len())
            .with_context(|| format!("第{number}题选项行整理失败"))?;
        for (index, option) in entry.options.iter().enumerate() {
            let editor = option_editor_expression(&card, index, entry.options.len());
            page.fill_expression(&editor, &option.text)?;
        }
        select_answer(page, &card, choice_answer(entry, &number)?)?;
    } else {
        fill_answer_fields(page, entry, &card, &number)?;
    }
    fill_figure_fields(page, store, job, entry, &card, &number)?;
    fill_score_fields(page, entry, &card, info_acquisition)?;
    *cursor += 1;
    pacing::pace(Beat::Item);
    Ok(())
}

fn fill_answer_fields(
    page: &mut crate::browser::Page<'_>,
    entry: &ReviewEntry,
    card: &str,
    number: &str,
) -> Result<()> {
    if let Some(weight) = entry.keyword_weight {
        let expression = keyword_weight_input(card);
        let value = weight.to_string();
        page.fill_expression(&expression, &value)?;
        let actual = page.eval(&format!("({expression})?.value || ''"))?;
        ensure!(
            actual.as_str() == Some(value.as_str()),
            "第{number}题关键词得分权重回读不一致：期望 {value}，实际 {actual}"
        );
    }
    fill_rows(page, card, "答案", "添加答案", &entry.answers)?;
    fill_rows(page, card, "关键词", "添加关键词", &entry.keywords)?;
    fill_rows(page, card, "错误回答", "添加错误回答", &entry.wrong_answers)
}

fn fill_figure_fields(
    page: &mut crate::browser::Page<'_>,
    store: &Store,
    job: &Job,
    entry: &ReviewEntry,
    scope: &str,
    number: &str,
) -> Result<()> {
    for figure_id in &entry.figure_ids {
        let figure = job
            .manuscript
            .review
            .as_ref()
            .and_then(|review| review.figures.iter().find(|figure| figure.id == *figure_id))
            .context("题目引用的图片不存在")?;
        let path = match &figure.content {
            ReviewFigureContent::Image { format } => {
                store.review_image_path(job.id, figure.id, *format)
            }
            ReviewFigureContent::Table { .. }
            | ReviewFigureContent::Diagram { .. }
            | ReviewFigureContent::ParagraphRange => rendered_figure(store, job, figure)?,
            ReviewFigureContent::Unavailable => {
                anyhow::bail!("第{number}题的配图无法读取，请先修复原文核对")
            }
        };
        let image = saved_image(scope);
        let previous = page.eval(&format!("({image})?.getAttribute('src') || null"))?;
        let previous = serde_json::to_string(&previous)?;
        let input = figure_file_input(page, scope)?;
        page.set_files_expression(&input, std::slice::from_ref(&path))?;
        let rendered = format!(
            "(() => {{ const image = ({image}); const src = image?.getAttribute('src'); return !!src && ({previous} === null || src !== {previous}); }})()"
        );
        wait_for_expression(
            page,
            &rendered,
            Duration::from_secs(if cfg!(test) { 5 } else { 60 }),
        )
        .with_context(|| format!("第{number}题配图上传后没有回显新图片"))?;
    }
    Ok(())
}

fn fill_score_fields(
    page: &mut crate::browser::Page<'_>,
    entry: &ReviewEntry,
    card: &str,
    info_acquisition: bool,
) -> Result<()> {
    // 旧版 page_cards 对「分数」是 required=True：缺分值直接报错，不静默留空。
    let score = entry.score.context("题目缺少分数，无法录入")?;
    fill_input_in_scope(page, card, &["分数"], &score.to_string())?;
    if !info_acquisition && let Some(seconds) = entry.answer_seconds {
        fill_input_in_scope(
            page,
            card,
            &["答题时长(秒)", "答题时长（秒）", "回答时间(秒)"],
            &seconds.to_string(),
        )?;
    }
    Ok(())
}

fn card_prompt(entry: &ReviewEntry, info_acquisition: bool) -> String {
    let mut prompt = entry.prompt.clone();
    if info_acquisition {
        for option in &entry.options {
            prompt.push_str(&format!("\n{}. {}", option.label, option.text));
        }
    }
    prompt
}

fn choice_answer<'a>(entry: &'a ReviewEntry, number: &str) -> Result<&'a str> {
    entry
        .options
        .iter()
        .find(|option| option.correct)
        .map(|option| option.label.as_str())
        .with_context(|| format!("第{number}题没有正确答案，请先核对"))
}

fn keyword_weight_input(card: &str) -> String {
    format!(
        "(({card})?.querySelector('.weightInputContent input') || ({}))",
        labeled_input_in_scope(card, &["关键词得分权重(0-1对应0-100分)", "关键词得分权重"])
    )
}

fn fill_labeled_input(page: &mut crate::browser::Page<'_>, label: &str, value: &str) -> Result<()> {
    page.fill_expression(&labeled_input(&[label], 0), value)?;
    let actual = page.eval(&format!("({})?.value || ''", labeled_input(&[label], 0)))?;
    ensure!(actual.as_str() == Some(value), "填写{label}后回读不一致");
    pacing::pace(Beat::Field);
    Ok(())
}

/// 返回是否真的填到了输入框；字段缺失时返回 `false`，由调用方决定是否报错。
fn fill_labeled_input_occurrence(
    page: &mut crate::browser::Page<'_>,
    labels: &[&str],
    occurrence: usize,
    value: &str,
) -> Result<bool> {
    let expression = labeled_input(labels, occurrence);
    let found = page.eval(&format!("!!({expression})"))?.as_bool() == Some(true);
    if found {
        page.fill_expression(&expression, value)?;
    }
    pacing::pace(Beat::Field);
    Ok(found)
}

fn fill_input_in_scope(
    page: &mut crate::browser::Page<'_>,
    scope: &str,
    labels: &[&str],
    value: &str,
) -> Result<()> {
    let expression = labeled_input_in_scope(scope, labels);
    page.fill_expression(&expression, value)?;
    pacing::pace(Beat::Field);
    Ok(())
}

fn fill_editor_in_scope(
    page: &mut crate::browser::Page<'_>,
    scope: &str,
    label: &str,
    value: &str,
) -> Result<()> {
    let expression = labeled_editor_in_scope(scope, label);
    page.fill_expression(&expression, value)?;
    let actual = page.eval(&format!("({expression})?.innerText || ''"))?;
    ensure!(actual.as_str() == Some(value), "填写{label}后回读不一致");
    pacing::pace(Beat::Field);
    Ok(())
}

fn fill_labeled_editor_occurrence(
    page: &mut crate::browser::Page<'_>,
    label: &str,
    occurrence: usize,
    value: &str,
) -> Result<()> {
    let expression = labeled_editor(label, occurrence);
    page.fill_expression(&expression, value)?;
    let actual = page.eval(&format!("({expression})?.innerText || ''"))?;
    ensure!(actual.as_str() == Some(value), "填写{label}后回读不一致");
    pacing::pace(Beat::Field);
    Ok(())
}

fn fill_rows(
    page: &mut crate::browser::Page<'_>,
    scope: &str,
    label: &str,
    add: &str,
    values: &[String],
) -> Result<()> {
    let expected = values.len();
    let mut current = labeled_row_count(page, scope, label)?;
    if expected == 0 {
        for index in 0..current {
            let expression = row_input_expression(scope, label, index);
            let value = page.eval(&format!("({expression})?.value || ''"))?;
            if value.as_str().is_some_and(|value| !value.is_empty()) {
                page.fill_expression(&expression, "")?;
            }
        }
        return Ok(());
    }
    while current > expected {
        page.click_expression(&row_delete_expression(scope, label, current - 1))?;
        current = labeled_row_count(page, scope, label)?;
    }
    while current < expected {
        page.click_expression(&button_in_scope(scope, add))?;
        let next = labeled_row_count(page, scope, label)?;
        ensure!(next > current, "点击{add}后没有新增输入行");
        current = next;
    }
    for (index, value) in values.iter().enumerate() {
        page.fill_expression(&row_input_expression(scope, label, index), value)?;
    }
    Ok(())
}

fn labeled_row_count(
    page: &mut crate::browser::Page<'_>,
    scope: &str,
    label: &str,
) -> Result<usize> {
    page.eval(&format!(
        "({})?.length || 0",
        row_inputs_expression(scope, label)
    ))?
    .as_u64()
    .map(|value| value as usize)
    .context("无法读取答案行")
}

fn row_inputs_expression(scope: &str, label: &str) -> String {
    format!(
        "(() => {{ const scope = ({scope}); if (!scope) return []; const result = []; for (const el of scope.querySelectorAll('*')) {{ if (el.children.length || !new RegExp('^{label}\\\\s*[0-9０-９]*$').test(el.textContent.trim())) continue; let row = el; for (let i = 0; i < 5 && row; i++, row = row.parentElement) {{ const input = Array.from(row.querySelectorAll('input:not([type=\"file\"])')).filter(n => n.getBoundingClientRect().width > 0); if (input.length === 1) {{ result.push(input[0]); break; }} }} }} return result; }})()"
    )
}

fn row_input_expression(scope: &str, label: &str, index: usize) -> String {
    format!("({})[{index}] || null", row_inputs_expression(scope, label))
}

fn row_delete_expression(scope: &str, label: &str, index: usize) -> String {
    format!(
        "(() => {{ const scope = ({scope}); const labels = Array.from(scope.querySelectorAll('*')).filter(el => el.children.length === 0 && new RegExp('^{label}\\\\s*[0-9０-９]*$').test(el.textContent.trim())); let row = labels[{index}]; for (let i = 0; i < 5 && row; i++, row = row.parentElement) {{ const del = Array.from(row.querySelectorAll('*')).find(el => el.children.length === 0 && el.textContent.trim() === '删除'); if (del) return del; }} return null; }})()"
    )
}

fn labeled_editor(label: &str, occurrence: usize) -> String {
    format!(
        "(() => {{ const labels = Array.from(document.querySelectorAll('*')).filter(el => el.children.length === 0 && el.getBoundingClientRect().width > 0 && el.textContent.trim() === {label:?}); const editors = labels.map(labelEl => {{ let node = labelEl; for (let i = 0; i < 7 && node; i++, node = node.parentElement) {{ const editor = node.querySelector?.('.editor-content[contenteditable=\"true\"]'); if (editor && editor.getBoundingClientRect().width > 0) return editor; }} return null; }}).filter(Boolean); return editors[{occurrence}] || null; }})()"
    )
}

fn labeled_editor_in_scope(scope: &str, label: &str) -> String {
    format!(
        "(() => {{ const scope = ({scope}); if (!scope) return null; const labels = Array.from(scope.querySelectorAll('*')).filter(el => el.children.length === 0 && el.textContent.trim() === {label:?}); for (const labelEl of labels) {{ let node = labelEl; for (let i = 0; i < 7 && node; i++, node = node.parentElement) {{ const editor = node.querySelector?.('.editor-content[contenteditable=\"true\"]'); if (editor && editor.getBoundingClientRect().width > 0) return editor; }} }} return null; }})()"
    )
}

fn labeled_input(labels: &[&str], occurrence: usize) -> String {
    let labels = serde_json::to_string(labels).unwrap();
    format!(
        "(() => {{ const labels = {labels}; const inputs = labels.flatMap(label => Array.from(document.querySelectorAll('*')).filter(el => el.children.length === 0 && el.textContent.trim() === label).map(labelEl => {{ let node = labelEl; for (let i = 0; i < 7 && node; i++, node = node.parentElement) {{ const input = Array.from(node.querySelectorAll('input:not([type=\"file\"])')).find(n => n.getBoundingClientRect().width > 0); if (input) return input; }} return null; }})).filter(Boolean); return inputs[{occurrence}] || null; }})()"
    )
}

fn labeled_input_in_scope(scope: &str, labels: &[&str]) -> String {
    let labels = serde_json::to_string(labels).unwrap();
    format!(
        "(() => {{ const scope = ({scope}); const labels = {labels}; if (!scope) return null; for (const label of labels) {{ const nodes = Array.from(scope.querySelectorAll('*')).filter(el => el.children.length === 0 && el.textContent.trim() === label); for (const labelEl of nodes) {{ let node = labelEl; for (let i = 0; i < 7 && node; i++, node = node.parentElement) {{ const input = Array.from(node.querySelectorAll('input:not([type=\"file\"])')).find(n => n.getBoundingClientRect().width > 0); if (input) return input; }} }} }} return null; }})()"
    )
}

fn field_component(label: &str) -> String {
    format!(
        "(() => {{ const label = {label:?}; return Array.from(document.querySelectorAll('.selectContent,.inputContent,.scoreInputContent,.resolveInputContent')).find(el => el.getBoundingClientRect().width > 0 && el.innerText.includes(label)) || null; }})()"
    )
}

fn labeled_file_in_scope(scope: &str, labels: &[&str]) -> String {
    let labels = serde_json::to_string(labels).unwrap();
    format!(
        "(() => {{ const scope = ({scope}); if (!scope) return null; for (const label of {labels}) {{ const nodes = Array.from(scope.querySelectorAll('*')).filter(el => el.children.length === 0 && el.textContent.trim() === label); for (const labelEl of nodes) {{ let node = labelEl; for (let i = 0; i < 7 && node && node !== scope; i++, node = node.parentElement) {{ const input = node.querySelector?.('input[type=\"file\"]'); if (input) return input; }} }} }} return null; }})()"
    )
}

fn card_expression(kind: &str, index: usize) -> String {
    format!(
        "(() => {{ const headings = Array.from(document.querySelectorAll('*')).filter(el => el.children.length === 0 && el.getBoundingClientRect().width > 0 && new RegExp('^(?:小题|第)\\\\s*\\\\d+\\\\s*(?:题\\\\s*)?[（(]\\\\s*{kind}\\\\s*[）)]$').test(el.textContent.trim())); const cards = headings.map(heading => {{ let node = heading; while (node && node !== document.body) {{ if (node.querySelector('.editor-content[contenteditable=\"true\"]') && (node.querySelector('.answerNormal,.answerSelected') || node.textContent.includes('添加答案')) && node.querySelectorAll('input:not([type=\"file\"])').length <= 24) return node; node = node.parentElement; }} return null; }}).filter(Boolean); return cards[{index}] || null; }})()"
    )
}

fn option_editor_expression(scope: &str, index: usize, count: usize) -> String {
    let editors = option_editors_expression(scope);
    format!(
        "(() => {{ const editors = ({editors}); const options = editors.length >= {count} ? editors.slice(0, {count}) : editors; return options[{index}] || null; }})()"
    )
}

/// 配图字段：优先空上传控件；已有图片时按旧版走「悬浮 → 重新上传」替换。
fn figure_file_input(page: &mut crate::browser::Page<'_>, scope: &str) -> Result<String> {
    let labels = [
        "题目图片",
        "配图",
        "图片",
        "点击上传 支持 JPG/PNG",
        "支持 JPG/PNG",
        "重新上传",
    ];
    let input = figure_upload_input(scope, &labels);
    if page.eval(&format!("!!({input})"))?.as_bool() == Some(true) {
        return Ok(input);
    }
    let image = saved_image(scope);
    if page.eval(&format!("!!({image})"))?.as_bool() == Some(true) {
        page.hover_expression(&image)?;
        let started = Instant::now();
        let mut deleted = false;
        loop {
            if page.eval(&format!("!!({input})"))?.as_bool() == Some(true) {
                return Ok(input);
            }
            let delete = format!(
                r#"(() => {{ const scope = ({scope}); const image = ({image}); let row = image?.closest('.contentImgBorder'); const visible = el => {{ const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; }}; while (row && row !== scope) {{ if (row.querySelectorAll('.contentImgBorder').length > 1 || row.querySelector('.examAudioContent')) return null; const buttons = Array.from(row.querySelectorAll('button,[role="button"],span,div')).filter(el => el.children.length === 0 && visible(el) && el.textContent.trim() === '删除'); if (buttons.length === 1) return buttons[0]; if (buttons.length > 1) return null; row = row.parentElement; }} return null; }})()"#
            );
            if !deleted && page.eval(&format!("!!({delete})"))?.as_bool() == Some(true) {
                page.click_expression(&delete)?;
                deleted = true;
            }
            ensure!(
                started.elapsed() < Duration::from_secs(8),
                "配图字段没有找到上传控件"
            );
            std::thread::sleep(Duration::from_millis(150));
        }
    }
    anyhow::bail!("配图字段没有找到上传控件")
}

fn figure_upload_input(scope: &str, labels: &[&str]) -> String {
    let labels = serde_json::to_string(labels).unwrap();
    format!(
        r#"(() => {{ const scope = ({scope}); if (!scope) return null; for (const label of {labels}) {{ const nodes = Array.from(scope.querySelectorAll('*')).filter(el => el.children.length === 0 && el.textContent.trim() === label); for (const labelEl of nodes) {{ let node = labelEl; for (let i = 0; i < 7 && node && node !== scope; i++, node = node.parentElement) {{ const inputs = Array.from(node.querySelectorAll('input[type="file"]')).filter(input => !input.closest('.examAudioContent')); if (inputs.length === 1) return inputs[0]; if (inputs.length > 1) break; }} }} }} return null; }})()"#
    )
}

fn saved_image(scope: &str) -> String {
    format!(
        r#"(() => {{ const scope = ({scope}); if (!scope) return null; const visible = el => {{ const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; }}; return Array.from(scope.querySelectorAll('.contentImgBorder img')).find(visible) || null; }})()"#
    )
}

fn option_editors_expression(card: &str) -> String {
    format!(
        r#"(() => {{ const scope = ({card}); if (!scope) return []; return Array.from(scope.querySelectorAll('.rich-text-editor .editor-content[contenteditable="true"]')).filter(el => {{ const p = el.getAttribute('data-placeholder') || ''; const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && (p === '请输入' || p.includes('选项')); }}); }})()"#
    )
}

/// 按页面实际选项行数增删，保证填入的每个选项都有自己的编辑器。
fn ensure_option_editors(
    page: &mut crate::browser::Page<'_>,
    card: &str,
    expected: usize,
) -> Result<()> {
    let editors = option_editors_expression(card);
    let count = |page: &mut crate::browser::Page<'_>| -> Result<usize> {
        Ok(page
            .eval(&format!("({editors}).length"))?
            .as_u64()
            .unwrap_or(0) as usize)
    };
    let last_delete = format!(
        r#"(() => {{ const scope = ({card}); const editors = ({editors}); if (!scope || !editors.length) return null; const visible = el => {{ const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; }}; let row = editors[editors.length - 1].parentElement; while (row && row !== scope) {{ if (editors.filter(editor => row.contains(editor)).length > 1) return null; const buttons = Array.from(row.querySelectorAll('button,[role="button"],span,div')).filter(el => el.children.length === 0 && visible(el) && el.textContent.trim() === '删除'); if (buttons.length === 1) return buttons[0]; if (buttons.length > 1) return null; row = row.parentElement; }} return null; }})()"#
    );
    let mut guard = 0;
    while count(page)? > expected {
        ensure!(
            page.eval(&format!("!!({last_delete})"))?.as_bool() == Some(true),
            "题目卡片有 {} 个选项但没有可用的“删除”控件，无法整理为 {expected} 个",
            count(page)?
        );
        let before = count(page)?;
        page.click_expression(&last_delete)?;
        let started = Instant::now();
        while count(page)? >= before {
            ensure!(
                started.elapsed() < Duration::from_secs(10),
                "删除多余选项后页面没有更新"
            );
            thread::sleep(Duration::from_millis(100));
        }
        pacing::pace(Beat::Field);
        guard += 1;
        ensure!(guard < 30, "选项行删除未收敛");
    }
    guard = 0;
    while count(page)? < expected {
        let add = button_in_scope(card, "添加选项");
        ensure!(
            page.eval(&format!("!!({add})"))?.as_bool() == Some(true),
            "题目卡片没有“添加选项”按钮，无法补齐 {expected} 个选项"
        );
        let before = count(page)?;
        page.click_expression(&add)?;
        let started = Instant::now();
        while count(page)? <= before {
            ensure!(
                started.elapsed() < Duration::from_secs(10),
                "点击“添加选项”后页面没有出现新的选项编辑器"
            );
            thread::sleep(Duration::from_millis(100));
        }
        pacing::pace(Beat::Field);
        guard += 1;
        ensure!(guard < expected + 4, "选项行添加未收敛");
    }
    let actual = count(page)?;
    ensure!(
        actual == expected,
        "题目卡片有 {actual} 个选项，输入提供 {expected} 个"
    );
    Ok(())
}

fn button_in_scope(scope: &str, text: &str) -> String {
    format!(
        "(() => {{ const scope = ({scope}); return scope && Array.from(scope.querySelectorAll('*')).find(el => el.children.length === 0 && el.textContent.trim() === {text:?} && el.getBoundingClientRect().width > 0) || null; }})()"
    )
}

fn select_answer(page: &mut crate::browser::Page<'_>, scope: &str, answer: &str) -> Result<()> {
    let selected = answer_selected_expression(scope, answer);
    if page.eval(&selected)?.as_bool() == Some(true) {
        return Ok(());
    }
    let answer = serde_json::to_string(answer)?;
    page.click_expression(&format!("(() => {{ const scope = ({scope}); return scope && Array.from(scope.querySelectorAll('.answerNormal,.answerSelected')).find(el => el.textContent.trim() === {answer}) || null; }})()"))?;
    wait_for_expression(page, &selected, Duration::from_secs(10))
}

fn answer_selected_expression(scope: &str, answer: &str) -> String {
    let answer = serde_json::to_string(answer).unwrap();
    format!(
        "(() => {{ const scope = ({scope}); return !!scope && Array.from(scope.querySelectorAll('.answerSelected')).some(el => el.textContent.trim() === {answer}); }})()"
    )
}

fn click_any_text(page: &mut crate::browser::Page<'_>, labels: &[&str]) -> Result<()> {
    let labels = serde_json::to_string(labels).unwrap();
    let expression = format!(
        "(() => {{ const labels = {labels}; return Array.from(document.querySelectorAll('*')).find(el => el.children.length === 0 && el.getBoundingClientRect().width > 0 && labels.includes(el.textContent.trim())) || null; }})()"
    );
    // 旧版对导航项最多等 30 秒；懒加载页直接点会误报失败。
    let started = Instant::now();
    loop {
        if page.eval(&format!("!!({expression})"))?.as_bool() == Some(true) {
            break;
        }
        ensure!(
            started.elapsed() < Duration::from_secs(15),
            "页面上找不到 {} 中的任何控件",
            labels
        );
        thread::sleep(Duration::from_millis(120));
    }
    page.click_expression(&expression)
}

fn wait_for_expression(
    page: &mut crate::browser::Page<'_>,
    expression: &str,
    timeout: Duration,
) -> Result<()> {
    let started = Instant::now();
    loop {
        if page.eval(&format!("!!({expression})"))?.as_bool() == Some(true) {
            return Ok(());
        }
        ensure!(started.elapsed() < timeout, "页面没有完成预期操作");
        thread::sleep(Duration::from_millis(100));
    }
}

fn wait_for_cards(page: &mut crate::browser::Page<'_>, kind: &str, count: usize) -> Result<()> {
    let expression = card_expression(kind, count.saturating_sub(1));
    wait_for_expression(page, &expression, Duration::from_secs(60))?;
    // 旧版填写前拒绝页面题卡数与输入不一致（懒加载单节，可见卡即本节）。
    // 转义与 card_expression 保持一致：JS 字符串里的 \\s 才会变成正则 \s。
    let counted = format!(
        r#"(() => {{ const re = new RegExp('^(?:小题|第)\\s*\\d+\\s*(?:题\\s*)?[（(]\\s*{kind}\\s*[）)]$'); const visible = el => {{ const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; }}; return Array.from(document.querySelectorAll('*')).filter(el => el.children.length === 0 && visible(el) && re.test(el.textContent.trim())).length; }})()"#
    );
    let actual = page.eval(&format!("({counted})"))?.as_u64().unwrap_or(0);
    ensure!(
        actual == count as u64,
        "当前页面有 {actual} 个{kind}，输入提供 {count} 个；请按页面实际题卡补齐后再执行"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
