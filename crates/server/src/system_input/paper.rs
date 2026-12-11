use std::borrow::Cow;
use std::sync::LazyLock;

use super::pacing::{self, Beat};
use super::{hash_bytes, now};
use regex::Regex;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use uuid::Uuid;
use wordtts_protocol::{
    EntryReceipt, EntryUnit, Job, ReviewEntry, ReviewFigure, ReviewFigureContent, ReviewGroup,
    ReviewImageFormat, SystemInputConfig,
};

use crate::browser::{Browser, text_control};
use crate::store::Store;

mod answers;
mod audio;
mod base;
mod response;
mod retelling;
mod scoring;
mod trace;
mod verify;
pub(super) use audio::ensure_input as ensure_audio_input;
pub(super) use retelling::preview_figure_path;
use trace::run as trace_step;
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
    ensure!(
        matches!(state.plan.config, SystemInputConfig::Paper(_)),
        "当前任务不是试卷录入"
    );
    let trace = Some((store, job.id));
    let mut browser = trace_step(trace, "启动平台浏览器", || {
        Browser::open(&store.root.join("browser-profile"), url)
    })?;
    let result = (|| -> Result<()> {
        if control.automatic && super::has_preflight_candidates(&state) {
            let mut page = browser.page();
            page.set_control(Some(&check));
            if !super::preflight_batch(store, job, &mut page, url, &state)? {
                return Ok(());
            }
        }
        for index in 0..state.units.len() {
            if check().is_err() {
                break;
            }
            let status = state.units[index].status;
            if !status.can_attempt() {
                continue;
            }
            let unit = state.units[index].unit.clone();
            let unit_config = state
                .plan
                .paper_target(&unit)
                .context("找不到录入试卷的配置")?;
            let existing = state.units[index].observed_record_id.clone();
            let candidate = state.units[index].external_draft;
            super::mark_in_flight(store, job.id, &unit.id)?;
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
                    let empty = trace_step(trace, "打开原平台试卷记录", || {
                        super::readback::open_paper(
                            &mut page,
                            url,
                            &unit_config.name,
                            &existing,
                            Some(unit_config.category),
                            timeout,
                        )
                    })?;
                    if candidate {
                        ensure!(empty, "平台试卷已有内容，请核对现有题目和音频后确认");
                    } else {
                        let group = super::plan::group_for_unit(job, &unit)?;
                        match trace_step(trace, "检查原平台试卷内容", || {
                            verify_saved_groups(&mut page, job, &group)
                        }) {
                            Ok(()) => return Ok(existing),
                            Err(error) => {
                                eprintln!("既有试卷回读不一致，将重新填写并保存：{error:#}")
                            }
                        }
                    }
                    existing
                } else {
                    trace_step(trace, "打开试卷列表", || {
                        super::readback::navigate_list(
                            &mut page,
                            url,
                            &[CONTENT_STEP, NEXT_TO_CONTENT],
                        )
                    })?;
                    trace_step(trace, "等待新增试卷页面", || {
                        super::auth::wait_for_page(
                            &mut page,
                            url,
                            "新增试卷",
                            super::auth::ENTRY_TIMEOUT,
                        )
                    })?;
                    trace_step(trace, "打开新增试卷表单", || {
                        pacing::pace(&page, Beat::Step)?;
                        page.click_text("新增试卷")
                    })?;
                    // 旧版等「第一步」标题；标题文案随模板变化，等分类控件出现更稳。
                    trace_step(trace, "等待试卷分类控件", || {
                        wait_for_expression(
                            &mut page,
                            &format!("!!({})", field_component("试卷分类")),
                            timeout,
                        )
                    })?;
                    trace_step(trace, "填写试卷基础信息", || {
                        base::fill(&mut page, &unit_config)?;
                        base::select_template(&mut page, &unit_config)?;
                        base::ensure_title(&mut page, &unit_config.name)
                    })?;
                    let next = text_control(NEXT_TO_CONTENT)?;
                    let external_id =
                        trace_step(trace, "创建平台试卷并进入内容页", || {
                            wait_for_expression(&mut page, &next, timeout)
                                .context("试卷基础信息或模板尚未通过平台校验")?;
                            pacing::pace(&page, Beat::Step)?;
                            page.click_with_boundary(&next, |page| {
                                super::mark_submitted(store, job.id, &unit.id)?;
                                page.clear_events();
                                page.set_control(None);
                                Ok(())
                            })?;
                            super::feedback::paper_content_id(&mut page, url, None, timeout)
                                .context("无法确认新建试卷的编号，请在平台核对草稿")
                        })?;
                    super::observe_record(store, job.id, &unit.id, &external_id)?;
                    page.set_control(Some(&check));
                    external_id
                };
                trace_step(trace, "等待试卷题目内容页面", || {
                    page.wait_for_text_timeout(CONTENT_STEP, timeout)?;
                    page.wait_for_text_timeout("保存试卷", timeout)
                })?;
                trace_step(trace, "填写试卷各题型内容", || {
                    fill_groups(&mut page, store, job, &unit)
                })?;
                pacing::pace(&page, Beat::Step)?;
                page.clear_events();
                page.check_control()?;
                page.set_control(None);
                trace_step(trace, "保存试卷内容", || {
                    page.click_text("保存试卷")?;
                    super::feedback::wait_saved(&mut page, url, timeout)
                        .context("平台未确认保存试题内容")
                })?;
                trace_step(trace, "回读已保存的试卷内容", || {
                    super::readback::paper(
                        &mut page,
                        url,
                        job,
                        &unit,
                        &unit_config.name,
                        &external_id,
                        timeout,
                    )
                })?;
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
                    super::record_unit_error(store, job.id, &unit.id, &error)?;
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
        Some((store, job.id)),
        &mut |page, section, kind, info_acquisition| {
            if retelling::applies(section) {
                retelling::fill(page, store, job, group, section)?;
            } else {
                fill_section(page, store, job, section, kind, info_acquisition)?;
            }
            pacing::pace(page, Beat::Group)
        },
        &mut |page, group| {
            response::fill(page, store, job, group)?;
            pacing::pace(page, Beat::Group)
        },
    )
}

fn visit_sections(
    page: &mut crate::browser::Page<'_>,
    group: &ReviewGroup,
    trace: Option<(&Store, Uuid)>,
    visit: &mut impl FnMut(&mut crate::browser::Page<'_>, &ReviewGroup, &str, bool) -> Result<()>,
    section: &mut impl FnMut(&mut crate::browser::Page<'_>, &ReviewGroup) -> Result<()>,
) -> Result<()> {
    if response::applies(group) {
        return trace_step(trace, &format!("录入「{}」题型", group.title), || {
            section(page, group)
        });
    }
    let title = group.title.as_str();
    if !group.entries.is_empty() {
        let (kind, info_acquisition) =
            trace_step(trace, &format!("打开「{title}」题型导航"), || {
                open_section(page, title, group.entries.len())
            })
            .with_context(|| format!("打开「{title}」题型导航"))?;
        trace_step(trace, &format!("载入「{title}」模板题卡"), || {
            wait_for_cards(page, kind, group.entries.len())
        })
        .with_context(|| format!("核对「{title}」的模板题卡"))?;
        trace_step(trace, &format!("录入「{title}」题型内容"), || {
            visit(page, group, kind, info_acquisition)
        })
        .with_context(|| format!("录入「{title}」题型"))?;
    }
    for child in &group.groups {
        visit_sections(page, child, trace, visit, section)?;
    }
    Ok(())
}

fn open_section(
    page: &mut crate::browser::Page<'_>,
    title: &str,
    count: usize,
) -> Result<(&'static str, bool)> {
    let info_acquisition = matches!(title, "听选信息" | "回答问题");
    let kind = if title.contains("听后选择") {
        "选择题"
    } else if title.contains("听后记录") || title.contains("填空") {
        "填空题"
    } else {
        "录音题"
    };
    let opened = match title {
        "听选信息" | "回答问题" => {
            response::open_outline_subsection(page, &["信息获取"], title, kind, count)?
        }
        "信息转述" | "询问信息" => response::open_outline_subsection(
            page,
            &["信息转述及询问", "短文复述及提问"],
            title,
            kind,
            count,
        )?,
        "第一节 · 听后记录" | "第二节 · 信息转述" => {
            response::open_outline_subsection(
                page,
                &["听后记录并转述信息"],
                if title.starts_with("第一节") {
                    "第一节"
                } else {
                    "第二节"
                },
                kind,
                count,
            )?
        }
        _ => response::open_outline_part(page, title, kind, count)?,
    };
    if opened {
        return Ok((kind, info_acquisition));
    }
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
    Ok((kind, info_acquisition))
}

fn fill_section(
    page: &mut crate::browser::Page<'_>,
    store: &Store,
    job: &Job,
    section: &ReviewGroup,
    kind: &str,
    info_acquisition: bool,
) -> Result<()> {
    let mut material_cursor = 0usize;
    let mut seen_materials = std::collections::HashSet::new();
    let mut seen_figures = std::collections::HashSet::new();
    let shared_record_table = section.title == "第一节 · 听后记录";
    let repeat_source = (section.title == "第二节 · 信息转述")
        .then_some(section.source)
        .flatten();
    let figures = job
        .manuscript
        .review
        .as_ref()
        .map_or(&[][..], |review| review.figures.as_slice());
    for (index, entry) in section.entries.iter().enumerate() {
        let keyword_weight =
            (section.title == "回答问题").then_some(scoring::RESPONSE_QUESTION_KEYWORD_WEIGHT);
        for material in &entry.materials {
            if info_acquisition && material.is_prompt_audio() {
                continue;
            }
            if seen_materials.insert(material.segment_id) {
                let plays = material_plays(entry, material.segment_id, info_acquisition);
                let number = entry.number.unwrap_or(index as u16 + 1);
                trace_step(
                    Some((store, job.id)),
                    &format!(
                        "上传「{}」第{number}题的听力原文和音频（文稿段落 {}）",
                        section.title, material.segment_id
                    ),
                    || {
                        fill_material(
                            page,
                            store,
                            job,
                            entry,
                            material.segment_id,
                            material_cursor,
                            plays,
                        )
                    },
                )
                .with_context(|| format!("录入「{}」第{number}题听力原文和音频", section.title))?;
                material_cursor += 1;
            }
        }
        let card = card_expression(kind, index);
        let number = entry.number.unwrap_or(index as u16 + 1).to_string();
        let prompt = section_card_prompt(&section.title, entry, info_acquisition);
        let answers = answers::card_answers(&section.title, entry, &job.manuscript.segments);
        let upload_question_audio =
            upload_question_audio_for_section(&section.title, info_acquisition);
        trace_step(
            Some((store, job.id)),
            &format!("填写「{}」第{number}题题卡", section.title),
            || {
                fill_card(
                    page,
                    store,
                    job,
                    entry,
                    &answers,
                    kind,
                    index,
                    info_acquisition,
                    keyword_weight,
                    &prompt,
                    upload_question_audio,
                )
            },
        )
        .with_context(|| format!("录入「{}」第{number}题", section.title))?;
        let mut figure_ids = entry.figure_ids.clone();
        if let Some(source) = repeat_source {
            // 第二节复用第一节听力原文，记录表只保存在第一节。
            figure_ids.retain(|id| {
                figures
                    .iter()
                    .any(|figure| figure.id == *id && source.contains(figure.source.first))
            });
        }
        if shared_record_table {
            figure_ids.retain(|id| seen_figures.insert(*id));
        }
        let scope = if shared_record_table
            || matches!(section.title.as_str(), "听后转述" | "信息转述")
        {
            format!("({card})?.closest('.rightMiddleContent') || ({card})")
        } else {
            card
        };
        fill_figure_fields(page, store, job, &figure_ids, &scope, &number)
            .with_context(|| format!("录入「{}」第{number}题配图", section.title))?;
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
    plays: Option<u16>,
) -> Result<()> {
    let segment = job
        .manuscript
        .segments
        .iter()
        .find(|segment| segment.id == segment_id)
        .context("材料缺少正文")?;
    fill_labeled_editor_occurrence(
        page,
        "听力原文",
        occurrence,
        platform_text(&segment.text).as_ref(),
    )?;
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
    if let Some(plays) = plays {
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

fn material_plays(entry: &ReviewEntry, segment_id: u32, info_acquisition: bool) -> Option<u16> {
    if info_acquisition {
        // The legacy info-acquisition adapter leaves all material-number
        // inputs at the platform template defaults.
        None
    } else {
        entry
            .materials
            .iter()
            .find(|material| material.segment_id == segment_id)
            .and_then(|material| material.plays)
    }
}

fn rendered_figure(store: &Store, job: &Job, figure: &ReviewFigure) -> Result<std::path::PathBuf> {
    let render = store
        .review_layout(job.id)?
        .render
        .context("文稿缺少真实页面渲染")?;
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
    answers: &[String],
    kind: &str,
    index: usize,
    info_acquisition: bool,
    keyword_weight: Option<f32>,
    prompt: &str,
    upload_question_audio: bool,
) -> Result<()> {
    let card = &card_expression(kind, index);
    let number = &entry.number.unwrap_or(index as u16 + 1).to_string();
    fill_editor_in_scope(page, card, "题干", prompt).context("填写题干")?;
    let stem = entry
        .materials
        .iter()
        .find(|material| material.is_prompt_audio());
    // 旧版录音题卡先清掉题干音频，再按需上传本题提示音频。即使上传控件
    // 仍在 DOM 中，也不能跳过删除步骤而把模板中的旧文件一起保存。
    let prompt_audio_region = audio::region(card, "题干音频");
    audio::clear_existing(
        page,
        &prompt_audio_region,
        &format!("第{number}题“题干音频”"),
    )?;
    let analysis_audio = audio::region(card, "答案解析音频");
    audio::clear_existing(
        page,
        &analysis_audio,
        &format!("第{number}题“答案解析音频”"),
    )?;
    if upload_question_audio && let Some(stem) = stem {
        let path = store.clip_path(job, stem.segment_id);
        let region = audio::region_at(card, "题干音频", 0);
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
        ensure_option_editors(page, card, entry.options.len())
            .with_context(|| format!("第{number}题选项行整理失败"))?;
        for (index, option) in entry.options.iter().enumerate() {
            let editor = option_editor_expression(card, index, entry.options.len());
            page.fill_expression(&editor, &option.text)
                .with_context(|| format!("填写第{}个选项", index + 1))?;
            pacing::pace(page, Beat::Field)?;
        }
        select_answer(page, card, choice_answer(entry, number)?).context("选择正确答案")?;
    } else {
        fill_answer_rows(page, card, answers).with_context(|| format!("第{number}题参考答案"))?;
        scoring::fill(page, card, &entry.scoring).with_context(|| format!("第{number}题"))?;
    }
    fill_score_fields(
        page,
        entry,
        card,
        card_answer_seconds(entry, kind, info_acquisition),
    )?;
    if let Some(weight) = keyword_weight {
        scoring::fill_keyword_weight(page, card, weight)?;
    }
    pacing::pace(page, Beat::Item)
}

fn fill_answer_fields(
    page: &mut crate::browser::Page<'_>,
    entry: &ReviewEntry,
    card: &str,
    number: &str,
) -> Result<()> {
    let answers = entry
        .answers
        .iter()
        .map(|answer| platform_text(answer).into_owned())
        .collect::<Vec<_>>();
    fill_answer_rows(page, card, &answers).with_context(|| format!("第{number}题参考答案"))?;
    scoring::fill(page, card, &entry.scoring).with_context(|| format!("第{number}题"))
}

fn fill_figure_fields(
    page: &mut crate::browser::Page<'_>,
    store: &Store,
    job: &Job,
    figure_ids: &[u32],
    scope: &str,
    number: &str,
) -> Result<()> {
    for figure_id in figure_ids {
        fill_figure_field(page, store, job, *figure_id, scope, number, false)?;
    }
    Ok(())
}

pub(super) fn fill_retelling_figure_field(
    page: &mut crate::browser::Page<'_>,
    store: &Store,
    job: &Job,
    figure_id: u32,
    prompt_map_id: Option<u32>,
    cue_text: Option<&str>,
    scope: &str,
    number: &str,
) -> Result<()> {
    let path = figure_path(store, job, figure_id, true, prompt_map_id, cue_text)?;
    upload_figure(page, &path, scope, number)
}

pub(super) fn prepare_retelling_figure(
    store: &Store,
    job: &Job,
    figure_id: u32,
    prompt_map_id: Option<u32>,
    cue_text: Option<&str>,
) -> Result<std::path::PathBuf> {
    figure_path(store, job, figure_id, true, prompt_map_id, cue_text)
}

fn fill_figure_field(
    page: &mut crate::browser::Page<'_>,
    store: &Store,
    job: &Job,
    figure_id: u32,
    scope: &str,
    number: &str,
    retelling_format: bool,
) -> Result<()> {
    let path = figure_path(store, job, figure_id, retelling_format, None, None)?;
    upload_figure(page, &path, scope, number)
}

fn upload_figure(
    page: &mut crate::browser::Page<'_>,
    path: &std::path::Path,
    scope: &str,
    number: &str,
) -> Result<()> {
    let image = saved_image(scope);
    let previous = page.eval(&format!("({image})?.getAttribute('src') || null"))?;
    let previous = serde_json::to_string(&previous)?;
    let input = figure_file_input(page, scope)?;
    page.set_files_expression(&input, &[path.to_path_buf()])?;
    let rendered = format!(
        "(() => {{ const image = ({image}); const src = image?.getAttribute('src'); return !!src && ({previous} === null || src !== {previous}); }})()"
    );
    wait_for_expression(
        page,
        &rendered,
        Duration::from_secs(if cfg!(test) { 5 } else { 60 }),
    )
    .with_context(|| format!("第{number}题配图上传后没有回显新图片"))?;
    Ok(())
}

fn figure_path(
    store: &Store,
    job: &Job,
    figure_id: u32,
    retelling_format: bool,
    prompt_map_id: Option<u32>,
    cue_text: Option<&str>,
) -> Result<std::path::PathBuf> {
    let figure = job
        .manuscript
        .review
        .as_ref()
        .and_then(|review| review.figures.iter().find(|figure| figure.id == figure_id))
        .context("题目引用的图片不存在")?;
    let path = match &figure.content {
        ReviewFigureContent::Image { format } => {
            store.review_image_path(job.id, figure.id, *format)
        }
        ReviewFigureContent::Diagram { .. } if retelling_format => {
            let path = store.review_image_path(job.id, figure.id, ReviewImageFormat::Png);
            ensure!(path.is_file(), "思维导图没有完整的矢量截图；已停止截图上传");
            path
        }
        ReviewFigureContent::Table { .. }
        | ReviewFigureContent::Diagram { .. }
        | ReviewFigureContent::ParagraphRange { .. } => rendered_figure(store, job, figure)?,
        ReviewFigureContent::Unavailable => {
            anyhow::bail!("题目引用的配图无法读取，请先修复原文核对")
        }
    };
    let path = if retelling_format && let Some(map_id) = prompt_map_id {
        ensure!(
            matches!(figure.content, ReviewFigureContent::ParagraphRange { .. }),
            "首张阅图图片缺少独立的提示语区域"
        );
        let map = store.review_image_path(job.id, map_id, ReviewImageFormat::Png);
        ensure!(map.is_file(), "首张阅图图片引用的思维导图不存在");
        retelling_prompt_screenshot(
            store,
            job,
            figure.id,
            cue_text.context("信息转述首图缺少录音提示文字")?,
            &map,
        )?
    } else if retelling_format {
        retelling_screenshot(store, job, figure.id, &path)?
    } else {
        path
    };
    Ok(path)
}

fn retelling_prompt_screenshot(
    store: &Store,
    job: &Job,
    figure_id: u32,
    cue_text: &str,
    map_source: &std::path::Path,
) -> Result<std::path::PathBuf> {
    let cue = image::load_from_memory(&crate::source::render_cue_image(cue_text)?)?.into_rgba8();
    let map = image::open(map_source)
        .with_context(|| format!("无法读取思维导图 {}", map_source.display()))?
        .into_rgba8();
    let canvas = retelling_prompt_image(&cue, &map)?;

    let directory = store.job_dir(job.id).join("review/generated");
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(format!("retelling-{figure_id}.png"));
    canvas
        .save(&path)
        .context("无法生成带阅图提示的 1800×800 信息转述首图")?;
    Ok(path)
}

fn retelling_prompt_image(
    cue: &image::RgbaImage,
    map: &image::RgbaImage,
) -> Result<image::RgbaImage> {
    const WIDTH: u32 = 1800;
    const HEIGHT: u32 = 800;
    const CUE_MAX_WIDTH: u32 = 1100;
    const CUE_MAX_HEIGHT: u32 = 76;
    const MAP_TOP: u32 = 96;
    const MAP_BOTTOM: u32 = 18;
    const MAP_SIDE: u32 = 38;

    ensure!(
        cue.width() > 0 && cue.height() > 0 && map.width() > 0 && map.height() > 0,
        "阅图提示或思维导图尺寸无效"
    );
    let cue_scale = (CUE_MAX_WIDTH as f32 / cue.width() as f32)
        .min(CUE_MAX_HEIGHT as f32 / cue.height() as f32);
    let cue_width = (cue.width() as f32 * cue_scale).round().max(1.0) as u32;
    let cue_height = (cue.height() as f32 * cue_scale).round().max(1.0) as u32;
    let cue = image::imageops::resize(
        cue,
        cue_width,
        cue_height,
        image::imageops::FilterType::Lanczos3,
    );
    let map_width = WIDTH - MAP_SIDE * 2;
    let map_height = HEIGHT - MAP_TOP - MAP_BOTTOM;
    let map_scale =
        (map_width as f32 / map.width() as f32).min(map_height as f32 / map.height() as f32);
    let map_width = (map.width() as f32 * map_scale).round().max(1.0) as u32;
    let map_height = (map.height() as f32 * map_scale).round().max(1.0) as u32;
    let map = image::imageops::resize(
        map,
        map_width,
        map_height,
        image::imageops::FilterType::Lanczos3,
    );
    let mut canvas = image::RgbaImage::from_pixel(WIDTH, HEIGHT, image::Rgba([255; 4]));
    image::imageops::overlay(&mut canvas, &cue, 40, 10);
    image::imageops::overlay(
        &mut canvas,
        &map,
        i64::from((WIDTH - map_width) / 2),
        i64::from(MAP_TOP + (HEIGHT - MAP_TOP - MAP_BOTTOM - map_height) / 2),
    );

    Ok(canvas)
}

fn retelling_screenshot(
    store: &Store,
    job: &Job,
    figure_id: u32,
    source: &std::path::Path,
) -> Result<std::path::PathBuf> {
    const WIDTH: u32 = 1800;
    const HEIGHT: u32 = 800;

    let image = image::open(source)
        .with_context(|| format!("无法读取信息转述配图 {}", source.display()))?
        .into_rgba8();
    ensure!(
        image.width() > 0 && image.height() > 0,
        "信息转述配图尺寸无效"
    );
    let scale = (WIDTH as f32 / image.width() as f32).min(HEIGHT as f32 / image.height() as f32);
    let width = (image.width() as f32 * scale).round().max(1.0) as u32;
    let height = (image.height() as f32 * scale).round().max(1.0) as u32;
    let resized =
        image::imageops::resize(&image, width, height, image::imageops::FilterType::Lanczos3);
    let mut canvas = image::RgbaImage::from_pixel(WIDTH, HEIGHT, image::Rgba([255; 4]));
    image::imageops::overlay(
        &mut canvas,
        &resized,
        i64::from((WIDTH - width) / 2),
        i64::from((HEIGHT - height) / 2),
    );

    let directory = store.job_dir(job.id).join("review/generated");
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(format!("retelling-{figure_id}.png"));
    canvas
        .save(&path)
        .context("无法生成 1800×800 信息转述配图")?;
    Ok(path)
}

fn fill_score_fields(
    page: &mut crate::browser::Page<'_>,
    entry: &ReviewEntry,
    card: &str,
    answer_seconds: Option<u16>,
) -> Result<()> {
    // 旧版 page_cards 对「分数」是 required=True：缺分值直接报错，不静默留空。
    let score = entry.score.context("题目缺少分数，无法录入")?;
    fill_input_in_scope(page, card, &["分数"], &score.to_string())?;
    if let Some(seconds) = answer_seconds {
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
    let mut prompt = platform_text(&entry.prompt).into_owned();
    if info_acquisition && !entry.options.is_empty() {
        let options = entry
            .options
            .iter()
            .map(|option| option.text.trim())
            .collect::<Vec<_>>()
            .join(" / ");
        let suffix = format!("({options})");
        if !prompt.ends_with(&suffix) {
            if !prompt.is_empty() {
                prompt.push(' ');
            }
            prompt.push_str(&suffix);
        }
    }
    prompt
}

pub(super) fn section_card_prompt(
    section_title: &str,
    entry: &ReviewEntry,
    info_acquisition: bool,
) -> String {
    // 旧版模仿朗读与听后记录填空卡都把提示保留在题型导航或材料区，
    // 录音题卡上的题干留空。
    if matches!(section_title, "模仿朗读" | "第一节 · 听后记录") {
        String::new()
    } else {
        card_prompt(entry, info_acquisition)
    }
}

fn card_answer_seconds(entry: &ReviewEntry, kind: &str, info_acquisition: bool) -> Option<u16> {
    if info_acquisition || kind == "填空题" {
        None
    } else if kind == "选择题" {
        // The legacy page adapter maps the reading countdown to its
        // “答题时长(秒)” field for listening-selection cards.
        entry.preparation_seconds
    } else {
        entry.answer_seconds
    }
}

fn upload_question_audio_for_section(section_title: &str, info_acquisition: bool) -> bool {
    // 模仿朗读材料仍在上方原文区处理，题卡自己的题干音频不上传。
    info_acquisition && section_title != "模仿朗读"
}

/// Removes speaker tags from text fields while leaving the source segment used
/// for voice assignment and audio generation unchanged.
pub(super) fn platform_text(text: &str) -> Cow<'_, str> {
    static SPEAKER_MARKER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?im)^[\t ]*(?:\([\t ]*[WwMmＷｗＭｍ][\t ]*\)|（[\t ]*[WwMmＷｗＭｍ][\t ]*）)(?:[\t ]*[:：])?[\t ]*",
        )
        .unwrap()
    });
    SPEAKER_MARKER.replace_all(text, "")
}

fn choice_answer<'a>(entry: &'a ReviewEntry, number: &str) -> Result<&'a str> {
    entry
        .options
        .iter()
        .find(|option| option.correct)
        .map(|option| option.label.as_str())
        .with_context(|| format!("第{number}题没有正确答案，请先核对"))
}

fn fill_labeled_input(page: &mut crate::browser::Page<'_>, label: &str, value: &str) -> Result<()> {
    page.fill_expression(&labeled_input(&[label], 0), value)?;
    let actual = page.eval(&format!("({})?.value || ''", labeled_input(&[label], 0)))?;
    ensure!(actual.as_str() == Some(value), "填写{label}后回读不一致");
    pacing::pace(page, Beat::Field)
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
    pacing::pace(page, Beat::Field)?;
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
    let actual = page.eval(&format!("({expression})?.value ?? null"))?;
    ensure!(
        actual.as_str() == Some(value),
        "填写{}后回读不一致",
        labels[0]
    );
    pacing::pace(page, Beat::Field)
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
    pacing::pace(page, Beat::Field)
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
    pacing::pace(page, Beat::Field)
}

fn fill_answer_rows(
    page: &mut crate::browser::Page<'_>,
    scope: &str,
    values: &[String],
) -> Result<()> {
    let rows = answer_rows_expression(scope);
    let expected = values.len();
    let count = |page: &mut crate::browser::Page<'_>| {
        page.eval(&format!("({rows}).length"))?
            .as_u64()
            .map(|count| count as usize)
            .context("无法读取答案行")
    };
    let input_at = |index| format!("({rows})[{index}]?.input || null");
    let mut current = count(page)?;
    while current > expected {
        let index = current - 1;
        let delete = format!(
            r#"(() => {{
                const row = ({rows})[{index}]?.row;
                const visible = el => el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0;
                if (!row) return null;
                return Array.from(row.querySelectorAll('.deleteBtn, button, [role="button"], span, div')).find(el =>
                    visible(el) && (el.matches('.deleteBtn') || (!el.children.length && el.textContent.trim() === '删除'))
                ) || null;
            }})()"#
        );
        page.click_expression(&delete)
            .context("无法删除多余的答案行")?;
        let started = Instant::now();
        let next = loop {
            let next = count(page)?;
            if next < current {
                break next;
            }
            ensure!(
                started.elapsed() < Duration::from_secs(10),
                "删除多余答案行后页面没有更新"
            );
            thread::sleep(Duration::from_millis(100));
        };
        ensure!(next == index, "删除后答案行数未按预期减少");
        current = next;
        pacing::pace(page, Beat::Field)?;
    }
    while current < expected {
        page.click_expression(&button_in_scope(scope, "添加答案"))
            .with_context(|| format!("添加第{}条参考答案", current + 1))?;
        let started = Instant::now();
        let next = loop {
            let next = count(page)?;
            if next > current {
                break next;
            }
            ensure!(
                started.elapsed() < Duration::from_secs(10),
                "点击添加答案后输入行数未按预期增加"
            );
            thread::sleep(Duration::from_millis(100));
        };
        ensure!(next == current + 1, "点击添加答案后输入行数未按预期增加");
        current = next;
        pacing::pace(page, Beat::Field)?;
    }
    for (index, value) in values.iter().enumerate() {
        page.fill_expression(&input_at(index), value)?;
        pacing::pace(page, Beat::Field)?;
    }
    let actual: Vec<String> =
        serde_json::from_value(page.eval(&format!("({rows}).map(row => row.input.value)"))?)?;
    ensure!(
        actual
            .iter()
            .map(|text| text.trim())
            .eq(values.iter().map(|text| text.trim())),
        "参考答案填写后回读不一致"
    );
    Ok(())
}

fn answer_rows_expression(scope: &str) -> String {
    format!(
        r#"(() => {{
            const scope = ({scope});
            if (!scope) return [];
            const visible = el => el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0
                && getComputedStyle(el).visibility !== 'hidden';
            const result = [];
            for (const label of scope.querySelectorAll('*')) {{
                if (label.children.length || !visible(label) || !/^答案\s*\p{{Decimal_Number}}+$/u.test(label.textContent.trim())) continue;
                for (let row = label.parentElement; row && row !== scope; row = row.parentElement) {{
                    const inputs = Array.from(row.querySelectorAll('input:not([type="file"])')).filter(visible);
                    if (inputs.length === 1 && !result.some(answer => answer.input === inputs[0])) {{
                        result.push({{ row, input: inputs[0] }});
                    }}
                    if (inputs.length) break;
                }}
            }}
            return result;
        }})()"#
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

pub(super) fn field_component(label: &str) -> String {
    format!(
        "(() => {{ const label = {label:?}; return Array.from(document.querySelectorAll('.selectContent,.inputContent,.scoreInputContent,.resolveInputContent')).find(el => el.getBoundingClientRect().width > 0 && el.innerText.includes(label)) || null; }})()"
    )
}

fn card_expression(kind: &str, index: usize) -> String {
    format!("({})[{index}] || null", cards_expression(kind))
}

pub(super) fn card_number_expression(kind: &str, number: u16) -> String {
    let title = format!(r"^(?:小题|第)\s*{number}\s*(?:题\s*)?[（(]\s*{kind}\s*[）)]$");
    format!(
        r#"(() => {{
            const title = new RegExp({title:?});
            const headings = Array.from(document.querySelectorAll('*')).filter(el =>
                !el.children.length && !el.closest('.qBox') && title.test(el.textContent.trim())
                && el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0
                && getComputedStyle(el).visibility !== 'hidden');
            const cards = headings.map(heading => {{
                const question = heading.closest('.optionBack');
                if (question) return question;
                for (let node = heading.parentElement; node && node !== document.body; node = node.parentElement) {{
                    if (node.querySelector('.editor-content[contenteditable="true"]')
                        && (node.querySelector('.answerNormal,.answerSelected') || node.textContent.includes('添加答案'))
                        && node.querySelectorAll('input:not([type="file"])').length <= 24) return node;
                }}
                return null;
            }});
            const uniqueCards = [...new Set(cards.filter(Boolean))];
            return uniqueCards.length === 1 ? uniqueCards[0] : null;
        }})()"#
    )
}

fn cards_expression(kind: &str) -> String {
    let title = format!(r"^(?:小题|第)\s*\d+\s*(?:题\s*)?[（(]\s*{kind}\s*[）)]$");
    format!(
        r#"(() => {{
            const title = new RegExp({title:?});
            const headings = Array.from(document.querySelectorAll('*')).filter(el =>
                !el.children.length && !el.closest('.qBox') && title.test(el.textContent.trim())
                && el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0
                && getComputedStyle(el).visibility !== 'hidden');
            const cards = headings.map(heading => {{
                const question = heading.closest('.optionBack');
                if (question) return question;
                for (let node = heading.parentElement; node && node !== document.body; node = node.parentElement) {{
                    if (node.querySelector('.editor-content[contenteditable="true"]')
                        && (node.querySelector('.answerNormal,.answerSelected') || node.textContent.includes('添加答案'))
                        && node.querySelectorAll('input:not([type="file"])').length <= 24) return node;
                }}
                return null;
            }});
            return [...new Set(cards.filter(Boolean))];
        }})()"#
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
        r#"(() => {{
            const scope = ({scope});
            if (!scope) return null;
            const inputs = node => Array.from(node.querySelectorAll('input[type="file"]'))
                .filter(input => !input.closest('.examAudioContent'));
            const pictures = inputs(scope).filter(input => /(?:image\/|\.(?:jpe?g|png)\b)/i.test(input.accept));
            if (pictures.length === 1) return pictures[0];
            const normalize = text => text.replace(/\s+/g, '');
            for (const label of {labels}) {{
                const nodes = Array.from(scope.querySelectorAll('*')).filter(el => !el.children.length
                    && normalize(el.textContent) === normalize(label));
                for (const labelEl of nodes) {{
                    let node = labelEl;
                    for (let i = 0; i < 7 && node && node !== scope; i++, node = node.parentElement) {{
                        const files = inputs(node);
                        if (files.length === 1) return files[0];
                        if (files.length > 1) break;
                    }}
                }}
            }}
            return null;
        }})()"#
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
        pacing::pace(page, Beat::Field)?;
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
        pacing::pace(page, Beat::Field)?;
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
    let quantity = format!("({}).length", cards_expression(kind));
    let started = Instant::now();
    loop {
        let actual = page.eval(&quantity)?.as_u64().unwrap_or(0);
        if actual == count as u64 {
            return Ok(());
        }
        ensure!(
            started.elapsed() < Duration::from_secs(60),
            "当前模板显示 {actual} 个{kind}，文稿需要 {count} 个"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests;
