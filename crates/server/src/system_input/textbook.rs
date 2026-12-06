use super::pacing::{self, Beat};
use super::readback::TextbookDraftContent;
use super::textbook_catalog::browser::{NextControl, click_next_control, next_control_state};
use super::{hash_bytes, now};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use wordtts_protocol::{
    EntryReceipt, EntryUnit, Job, SystemInputConfig, TextbookClassification, TextbookForm,
    TextbookUnitConfig, speaker_key,
};

use crate::browser::{Browser, text_control};
use crate::store::Store;

pub(super) const TEXTBOOK_LIST: &str = "https://admin.lexuejun.cn/#/resource/text";
const TEXT_ROLE_LIST: &str = "https://admin.lexuejun.cn/#/text-role";
const PARAGRAPHS: &str = "Array.from(document.querySelectorAll('.paragraphContent')).filter(el => el.getBoundingClientRect().width > 0)";
const PARAGRAPH_TITLE: &str = "input[placeholder=\"请输入段落标题\"],textarea[placeholder=\"请输入段落标题\"],.paragraph-title input,.paragraph-title textarea";
const NEXT_TO_CONTENT: &str = "下一步：录入课文内容";
pub(super) const EDITOR_STEPS: &[&str] = &["第二步：录入课文句子内容", NEXT_TO_CONTENT];

mod draft;
pub(in crate::system_input) mod title_suggestion;

pub(super) fn run(store: &Store, job: &Job) -> Result<()> {
    run_at_with_roles(store, job, TEXTBOOK_LIST, TEXT_ROLE_LIST)
}

#[cfg(test)]
fn run_at(store: &Store, job: &Job, url: &str) -> Result<()> {
    run_at_with_roles(
        store,
        job,
        url,
        &format!("{}/text-role", url.trim_end_matches('/')),
    )
}

fn run_at_with_roles(store: &Store, job: &Job, url: &str, role_url: &str) -> Result<()> {
    let control = super::run_control(store, job.id)?;
    let check = || control.check();
    let mut state = super::load(store, job.id)?.context("系统录入任务不存在")?;
    let SystemInputConfig::Textbook(config) = state.plan.config.clone() else {
        anyhow::bail!("当前任务不是课文录入");
    };
    ensure!(
        state.plan.kind == wordtts_protocol::EntryKind::Textbook,
        "录入类型不一致"
    );
    ensure!(
        config.units.len() == state.units.len()
            && state
                .units
                .iter()
                .zip(&config.units)
                .all(|(state, target)| state.unit.id == target.unit_id),
        "录入任务缺少逐条配置，请从原文重新创建任务"
    );
    let mut browser = Browser::open(&store.root.join("browser-profile"), url)?;
    let mut verified_roles: HashMap<[String; 4], HashSet<String>> = HashMap::new();
    let result = (|| -> Result<()> {
        if control.automatic {
            let mut page = browser.page();
            page.set_control(Some(&check));
            if !super::preflight_batch(store, job, &mut page, url, &state)? {
                return Ok(());
            }
        }
        for (index, target) in config.units.iter().enumerate() {
            if check().is_err() {
                break;
            }
            let status = state.units[index].status;
            if !status.can_attempt() {
                continue;
            }
            let unit = state.units[index].unit.clone();
            let classification = target
                .classification
                .as_ref()
                .unwrap_or(&config.classification);
            let existing = state.units[index].observed_record_id.clone();
            let candidate = state.units[index].external_draft;
            if control.automatic && existing.is_none() {
                let mut page = browser.page();
                page.set_control(Some(&check));
                super::readback::navigate_list(&mut page, url, EDITOR_STEPS)?;
                if !super::preflight(store, job, &mut page, url, &state.plan, &unit)? {
                    break;
                }
            }
            super::mark_in_flight(store, job.id, &unit.id)?;
            let timeout = if cfg!(test) {
                Duration::from_secs(5)
            } else {
                Duration::from_secs(120)
            };
            let entered = (|| -> Result<String> {
                let paragraphs = unit_paragraphs(store, job, &unit)?;
                let mut page = browser.page();
                page.set_control(Some(&check));
                let (external_id, mode) = if let Some(existing) = existing {
                    super::mark_submitted(store, job.id, &unit.id)?;
                    let content =
                        super::readback::open_textbook(&mut page, url, target, &existing, timeout)?;
                    ensure!(
                        !candidate || content != TextbookDraftContent::Unverified,
                        "无法核对外部课文的内容状态，请在乐学核对"
                    );
                    let mode = if candidate {
                        ContentWrite::FillMissing(content)
                    } else {
                        ContentWrite::Replace
                    };
                    (existing, mode)
                } else {
                    super::readback::navigate_list(&mut page, url, EDITOR_STEPS)?;
                    super::auth::wait_for_page(
                        &mut page,
                        url,
                        "新增课文",
                        super::auth::ENTRY_TIMEOUT,
                    )?;
                    if target.form == TextbookForm::RolePlay {
                        let key = [
                            classification.version.clone(),
                            classification.stage.clone(),
                            classification.grade.clone(),
                            classification.volume.clone(),
                        ];
                        let verified = verified_roles.entry(key).or_default();
                        let roles: Vec<_> = collect_roles(&paragraphs)
                            .into_iter()
                            .filter(|role| !verified.contains(&speaker_key(role)))
                            .collect();
                        if !roles.is_empty() {
                            ensure_roles(&mut page, &roles, classification, role_url, url)?;
                            verified.extend(roles.iter().map(|role| speaker_key(role)));
                            super::auth::wait_for_page(
                                &mut page,
                                url,
                                "新增课文",
                                super::auth::ENTRY_TIMEOUT,
                            )?;
                        }
                    }
                    fill_base_form(&mut page, classification, target)?;
                    let next = text_control(NEXT_TO_CONTENT)?;
                    wait_for(&mut page, &next).context("课文基础信息尚未通过平台校验")?;
                    page.click_with_boundary(&next, |page| {
                        super::mark_submitted(store, job.id, &unit.id)?;
                        page.clear_events();
                        page.set_control(None);
                        Ok(())
                    })?;
                    let external_id = super::feedback::wait_for_response(
                        &mut page,
                        url,
                        &["POST", "PUT"],
                        |path| {
                            matches!(
                                path,
                                "/admin-api/system/text/create"
                                    | "/admin-api/system/textbook/create"
                            )
                        },
                        timeout,
                        |_, body| Ok(find_external_id(body)),
                    )
                    .context("无法确认新建课文的编号，请在平台核对草稿")?;
                    super::observe_record(store, job.id, &unit.id, &external_id)?;
                    (external_id, ContentWrite::Replace)
                };
                page.set_control(Some(&check));
                page.wait_for_text_timeout("第二步：录入课文句子内容", timeout)?;
                fill_unit_content(&mut page, target.form, &paragraphs, mode)?;
                page.clear_events();
                page.check_control()?;
                page.set_control(None);
                click_any_label(&mut page, &["保存课文句子", "保存课文"])?;
                super::feedback::wait_for_response(
                    &mut page,
                    url,
                    &["POST", "PUT"],
                    |path| {
                        matches!(
                            path,
                            "/admin-api/system/text/update"
                                | "/admin-api/system/textbook/content/update"
                        )
                    },
                    timeout,
                    |_, body| {
                        let Some(data) = super::feedback::successful_data(body) else {
                            return Ok(None);
                        };
                        ensure!(data.as_bool() != Some(false), "平台未保存课文内容");
                        let returned = data
                            .get("textbookId")
                            .or_else(|| data.get("textId"))
                            .and_then(super::feedback::record_id);
                        ensure!(
                            returned.as_ref().is_none_or(|id| id == &external_id),
                            "保存回执的课文编号不一致"
                        );
                        Ok(Some(()))
                    },
                )
                .context("平台未确认保存课文内容")?;
                super::readback::textbook(&mut page, url, target, &external_id, timeout)?;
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
                    eprintln!("课文录入条目 {} 失败：{error:#}", unit.id);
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

fn ensure_roles(
    page: &mut crate::browser::Page<'_>,
    roles: &[&str],
    classification: &TextbookClassification,
    role_url: &str,
    return_url: &str,
) -> Result<()> {
    const ROWS: &str = "Array.from(document.querySelectorAll('.el-table__row')).filter(el => el.getBoundingClientRect().height > 0 && getComputedStyle(el).visibility === 'visible')";
    let ready = format!(
        r#"(({ROWS}).length > 0 || Array.from(document.querySelectorAll('.el-table__empty-text,.el-table__empty-block')).some(el => el.getBoundingClientRect().height > 0))
        && !Array.from(document.querySelectorAll('.el-loading-mask')).some(el => el.getBoundingClientRect().height > 0 && getComputedStyle(el).visibility === 'visible')"#
    );
    page.navigate(role_url)?;
    super::auth::wait_for_page(page, role_url, "添加角色", super::auth::ENTRY_TIMEOUT)?;
    let save = text_control("保存角色")?;
    // 路由切换可保留上一次名称筛选后的第 0 页。角色册别匹配前恢复列表初始页。
    let broken_page = format!("!!({})", super::auth::PAGINATION_WARNING);
    let settled = format!("({ready}) || ({save}) || ({broken_page})");
    wait_for(page, &settled).context("等待角色列表加载")?;
    if page.eval(&broken_page)?.as_bool() == Some(true) {
        if page.eval(&format!("({ROWS}).length > 0"))?.as_bool() == Some(true) {
            super::auth::dismiss_pagination_warning(page)?;
        } else {
            page.set_control_feedback(false);
            page.call("Page.reload", serde_json::json!({}))?;
            super::auth::wait_for_page(page, role_url, "添加角色", super::auth::ENTRY_TIMEOUT)?;
            wait_for(page, &settled).context("重新打开角色列表后未能恢复初始页")?;
            ensure!(
                page.eval(&broken_page)?.as_bool() != Some(true),
                "重新打开后，乐学角色列表仍返回无效页码"
            );
        }
    }
    if page.eval(&format!("!!({save})"))?.as_bool() == Some(true) {
        // The role list and editor share a route. The platform keeps an
        // unfinished editor mounted when switching away and back to the list.
        close_role_editor(page, &save).context("关闭上一次未完成的角色编辑")?;
    }
    let ready = format!("({ready}) && !({save})");
    wait_for(page, &ready).context("等待角色列表加载")?;
    let values = [
        &classification.version,
        &classification.stage,
        &classification.grade,
        &classification.volume,
    ];
    let values = serde_json::to_string(&values)?;
    let row = format!(
        "(() => {{ const values = {values}; return ({ROWS}).find(row => {{ const text = row.innerText.replace(/\\s+/g, '').toLowerCase(); return values.every(value => !value || text.includes(value.replace(/\\s+/g, '').toLowerCase())); }}) || null; }})()"
    );
    // 旧版逐页翻找册别行（最多 100 页），避免重复新增同一册别。
    let mut visited = HashSet::new();
    let row_signature =
        format!("({ROWS}).map(r => r.innerText.replace(/\\s+/g, '')).join(String.fromCharCode(1))");
    let exists = loop {
        if page.eval(&format!("!!({row})"))?.as_bool() == Some(true) {
            break true;
        }
        let signature = page
            .eval(&row_signature)?
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if next_control_state(page)? != NextControl::Enabled {
            break false;
        }
        ensure!(
            visited.len() < 100 && visited.insert(signature.clone()),
            "课文角色列表分页重复，无法确认册别是否已存在"
        );
        click_next_control(page, "课文角色列表")?;
        let signature = serde_json::to_string(&signature)?;
        wait_for(page, &format!("({ready}) && (() => {{ const rows = {row_signature}; return !!rows && rows !== {signature}; }})()"))
            .context("等待课文角色列表翻页超时")?;
    };
    if exists {
        let edit = ["修改", "编辑"];
        if let Err(error) = click_text_in_scope(page, &row, &edit) {
            if page.eval(&broken_page)?.as_bool() != Some(true) {
                return Err(error).context("打开当前册别的角色编辑");
            }
            super::auth::dismiss_pagination_warning(page)?;
            click_text_in_scope(page, &row, &edit).context("打开当前册别的角色编辑")?;
        }
    } else {
        click_any_label(page, &["添加角色"])?;
        wait_for(
            page,
            "Array.from(document.querySelectorAll('.el-select__wrapper,.el-select')).filter(el => el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0).length >= 4",
        )?;
        for (index, value) in [
            &classification.version,
            &classification.stage,
            &classification.grade,
            &classification.volume,
        ]
        .into_iter()
        .enumerate()
        {
            select_classification(page, index, value)?;
        }
    }
    wait_for(page, &format!("!!({save})")).context("等待角色保存控件")?;
    let inputs = r#"Array.from(document.querySelectorAll('input[placeholder="如 Li Lei"]')).filter(input => input.getClientRects().length)"#;
    let empty = format!("({inputs}).findIndex(input => !input.value.trim())");
    let mut added = false;
    for role in roles {
        let selected = format!(
            "({inputs}).some(input => input.value.trim().toLocaleLowerCase() === {})",
            serde_json::to_string(&role.to_lowercase())?
        );
        if page.eval(&selected)?.as_bool() == Some(true) {
            continue;
        }
        if page.eval(&empty)?.as_i64() == Some(-1) {
            let button = text_control("添加新角色")?;
            let add = format!(
                "Array.from(document.querySelectorAll('.addNewCharacterBtn')).find(el => el.getClientRects().length && el.innerText.trim() === '添加新角色') || ({button})"
            );
            page.click_expression(&add).context("点击「添加新角色」")?;
            wait_for(page, &format!("({empty}) >= 0")).context("等待新增角色输入框")?;
        }
        let index = page
            .eval(&empty)?
            .as_u64()
            .context("缺少可填写的空白角色输入框")?;
        let input = format!("({inputs})[{index}]");
        page.fill_expression(&input, role)
            .with_context(|| format!("填写角色「{role}」"))?;
        added = true;
    }
    if added {
        page.click_expression(&save).context("点击「保存角色」")?;
        let rejected = "Array.from(document.querySelectorAll('.tipContent')).some(el => el.getClientRects().length && el.innerText.includes('请勿重复添加'))";
        // 旧版保存后要等编辑表单关闭、列表数据恢复（含缓存行）才返回。
        wait_for(page, &format!("({ready}) || ({rejected})")).context("保存后未返回角色列表")?;
        if page.eval(rejected)?.as_bool() == Some(true) {
            let same_volume = "Array.from(document.querySelectorAll('.tipContent')).find(el => el.getClientRects().length && el.innerText.includes('请勿重复添加'))";
            click_text_in_scope(page, same_volume, &["确定"]).context("关闭重复册别提示")?;
            close_role_editor(page, &save)?;
            anyhow::bail!("乐学已有相同教材册别的角色，需从现有角色列表续录");
        }
    } else {
        close_role_editor(page, &save)?;
    }
    page.navigate(return_url)?;
    Ok(())
}

fn close_role_editor(page: &mut crate::browser::Page<'_>, save: &str) -> Result<()> {
    let confirm = text_control("确认退出")?;
    if page.eval(&format!("!!({confirm})"))?.as_bool() != Some(true) {
        page.click_text("取消")?;
    }
    wait_for(page, &format!("!({save}) || ({confirm})"))?;
    if page.eval(&format!("!!({confirm})"))?.as_bool() == Some(true) {
        page.click_expression(&confirm)?;
    }
    wait_for(page, &format!("!({save})"))
}

fn collect_roles(paragraphs: &[Paragraph]) -> Vec<&str> {
    let mut seen = std::collections::HashSet::new();
    paragraphs
        .iter()
        .flat_map(|paragraph| &paragraph.items)
        .filter_map(|item| item.role.as_deref())
        .filter(|role| seen.insert(speaker_key(role)))
        .collect()
}

fn click_text_in_scope(
    page: &mut crate::browser::Page<'_>,
    scope: &str,
    text: &[&str],
) -> Result<()> {
    let text = serde_json::to_string(text)?;
    page.click_expression(&format!("(() => {{ const scope = ({scope}); const labels = {text}; const controls = 'button,a,[role=button],.modifyBtn,.baseBtn,.sureBtn'; return scope && Array.from(scope.querySelectorAll(controls + ',span,div')).find(el => (el.matches(controls) || !el.children.length) && labels.includes(el.innerText.trim()) && el.getBoundingClientRect().width > 0) || null; }})()"))
}

fn wait_for(page: &mut crate::browser::Page<'_>, condition: &str) -> Result<()> {
    let started = std::time::Instant::now();
    loop {
        if page.eval(&format!("!!({condition})"))?.as_bool() == Some(true) {
            return Ok(());
        }
        ensure!(
            started.elapsed() < Duration::from_secs(60),
            "等待课文页面控件超时"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

fn fill_base_form(
    page: &mut crate::browser::Page<'_>,
    classification: &TextbookClassification,
    target: &TextbookUnitConfig,
) -> Result<()> {
    page.click_text("新增课文")?;
    fill_textbook_titles(page, target)?;
    for (index, (label, value)) in [
        ("课文形式", target.form.label()),
        ("教材版本", classification.version.as_str()),
        ("学段", classification.stage.as_str()),
        ("年级", classification.grade.as_str()),
        ("册别", classification.volume.as_str()),
        ("教材单元", classification.unit.as_str()),
        ("课时", target.lesson.as_str()),
    ]
    .into_iter()
    .enumerate()
    {
        select_classification(page, index, value)
            .with_context(|| format!("选择{label}「{value}」"))?;
    }
    fill_textbook_titles(page, target)?;
    pacing::pace(Beat::Step);
    Ok(())
}

fn fill_textbook_titles(
    page: &mut crate::browser::Page<'_>,
    target: &TextbookUnitConfig,
) -> Result<()> {
    for (language, value) in [("中文", &target.name_zh), ("英文", &target.name_en)] {
        let selector = format!("input[placeholder='请输入课文名称（{language}）']");
        let input = format!(
            "document.querySelector({})",
            serde_json::to_string(&selector)?
        );
        if page.eval(&format!("({input})?.value"))?.as_str() != Some(value.as_str()) {
            page.fill(&selector, value)
                .with_context(|| format!("填写课文{language}名称失败"))?;
        }
    }
    Ok(())
}

fn select_classification(
    page: &mut crate::browser::Page<'_>,
    index: usize,
    value: &str,
) -> Result<()> {
    let field = format!(
        "Array.from(document.querySelectorAll('.el-select__wrapper,.el-select:not(:has(.el-select__wrapper))')).filter(el => el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0 && getComputedStyle(el).visibility === 'visible')[{index}]"
    );
    wait_for(page, &field)?;
    super::form::select_option(page, &field, value, "")?;
    pacing::pace(Beat::Field);
    Ok(())
}

#[derive(Clone, Copy)]
enum ContentWrite {
    Replace,
    FillMissing(TextbookDraftContent),
}

fn fill_unit_content(
    page: &mut crate::browser::Page<'_>,
    form: TextbookForm,
    paragraphs: &[Paragraph],
    mode: ContentWrite,
) -> Result<()> {
    if let ContentWrite::FillMissing(content) = mode {
        draft::verify_existing(page, form, paragraphs, content)?;
    }
    match form {
        TextbookForm::RolePlay | TextbookForm::Synchronized => {
            let items = paragraphs
                .iter()
                .flat_map(|paragraph| paragraph.items.iter())
                .collect::<Vec<_>>();
            fill_sentences(page, "document", &items, mode)?;
        }
        TextbookForm::Paragraph => {
            ensure_card_count(
                page,
                "document",
                PARAGRAPHS,
                paragraphs.len(),
                &["继续添加段落"],
            )?;
            for (paragraph_index, paragraph) in paragraphs.iter().enumerate() {
                let scope = format!("({PARAGRAPHS})[{paragraph_index}]");
                fill_paragraph_title(page, &scope, &paragraph.title, mode)?;
                fill_sentences(
                    page,
                    &scope,
                    &paragraph.items.iter().collect::<Vec<_>>(),
                    mode,
                )?;
            }
        }
    }
    Ok(())
}

fn fill_sentences(
    page: &mut crate::browser::Page<'_>,
    scope: &str,
    items: &[&TextbookItem],
    mode: ContentWrite,
) -> Result<()> {
    let cards = sentence_cards(scope);
    ensure_card_count(
        page,
        scope,
        &cards,
        items.len(),
        &["继续添加下一句", "继续添加句子"],
    )?;
    for (index, item) in items.iter().enumerate() {
        let card = format!("({cards})[{index}]");
        fill_sentence_card(page, &card, index, item, mode)?;
        pacing::pace(Beat::Item);
    }
    pacing::pace(Beat::Group);
    Ok(())
}

fn sentence_cards(scope: &str) -> String {
    format!(
        "Array.from(({scope})?.querySelectorAll('.expandContent') || []).filter(el => el.getBoundingClientRect().width > 0)"
    )
}

fn card_editors(card: &str) -> [String; 2] {
    [0, 1].map(|index| format!("({card})?.querySelectorAll('.editor-content[contenteditable=\"true\"]')[{index}] || null"))
}

fn paragraph_title(scope: &str) -> String {
    format!(
        "({scope})?.querySelector({}) || null",
        serde_json::to_string(PARAGRAPH_TITLE).unwrap()
    )
}

#[derive(Clone)]
struct TextbookItem {
    text: String,
    translation: String,
    audio: PathBuf,
    role: Option<String>,
}

#[derive(Clone)]
struct Paragraph {
    title: String,
    items: Vec<TextbookItem>,
}

fn unit_paragraphs(store: &Store, job: &Job, unit: &EntryUnit) -> Result<Vec<Paragraph>> {
    let review = job.manuscript.review.as_ref().context("文稿缺少核对结构")?;
    let group = super::plan::group_at_path(&review.groups, &unit.group_path)
        .context("找不到录入单元结构")?;
    let mut paragraphs = Vec::new();
    let mut paragraph_title = None;
    for (index, entry) in group.entries.iter().enumerate() {
        if entry.materials.is_empty()
            && let Some(reading) = &entry.reading
            && reading.standalone_heading
        {
            if index > 0 {
                paragraph_title = Some(reading.text.clone());
            }
            continue;
        }
        let paragraph_heading = paragraph_title.take();
        let translation = entry
            .translation
            .as_deref()
            .filter(|_| entry.materials.len() == 1)
            .unwrap_or_default();
        let mut items = Vec::new();
        for material in &entry.materials {
            if !unit.segment_ids.contains(&material.segment_id) {
                continue;
            }
            let segment = job
                .manuscript
                .segments
                .iter()
                .find(|segment| segment.id == material.segment_id)
                .context("录入条目缺少朗读正文")?;
            let text = if material.role.is_some() && !segment.script.is_empty() {
                segment
                    .utterances()
                    .map(|line| line.text)
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                segment.text.clone()
            };
            items.push(TextbookItem {
                text,
                translation: translation.to_owned(),
                audio: store.clip_path(job, segment.id),
                role: material.role.clone(),
            });
        }
        if !items.is_empty() {
            paragraphs.push(Paragraph {
                title: entry
                    .reading
                    .as_ref()
                    .and_then(|reading| reading.heading.clone())
                    .or(paragraph_heading)
                    .unwrap_or_default(),
                items,
            });
        }
    }
    ensure!(!paragraphs.is_empty(), "录入单元没有内容");
    Ok(paragraphs)
}

fn fill_sentence_card(
    page: &mut crate::browser::Page<'_>,
    card: &str,
    index: usize,
    item: &TextbookItem,
    mode: ContentWrite,
) -> Result<()> {
    if matches!(mode, ContentWrite::FillMissing(_)) {
        draft::verify_card(page, card, item)
            .with_context(|| format!("无法续填课文第 {} 条", index + 1))?;
    }
    if let Some(role) = &item.role {
        let key = serde_json::to_string(&speaker_key(role))?;
        let button = format!(
            r#"Array.from(({card})?.getElementsByClassName('characterItem') || []).find(el => el.textContent.trim().replace(/\s+/g, ' ').toLowerCase() === {key})"#
        );
        let selected = format!("({button})?.classList.contains('characterSelected') === true");
        if page.eval(&selected)?.as_bool() != Some(true) {
            page.click_expression(&button)?;
            let started = std::time::Instant::now();
            let mut dom_clicked = false;
            while page.eval(&selected)?.as_bool() != Some(true) {
                if !dom_clicked && started.elapsed() >= Duration::from_secs(2) {
                    page.eval(&format!("({button})?.click()"))?;
                    dom_clicked = true;
                }
                if started.elapsed() >= Duration::from_secs(15) {
                    anyhow::bail!("第 {} 条的角色「{role}」选择后没有生效", index + 1,);
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    let [original, translation] = card_editors(card);
    replace_card_editor(page, &original, &item.text, mode)
        .with_context(|| format!("第 {} 条原文填写失败", index + 1))?;
    replace_card_editor(page, &translation, &item.translation, mode)
        .with_context(|| format!("第 {} 条译文填写失败", index + 1))?;
    let audio = match mode {
        ContentWrite::FillMissing(_) => draft::empty_audio_input(page, card)?,
        ContentWrite::Replace => super::paper::ensure_audio_input(page, card, "课文原文音频")?,
    };
    page.set_files_expression(&audio, std::slice::from_ref(&item.audio))?;
    let stem = item.audio.file_stem().unwrap_or_default().to_string_lossy();
    let file = serde_json::to_string(stem.as_ref())?;
    // The platform can normalize uploaded filenames. Exclude both rich-text fields
    // so a date or number within the content cannot count as an upload receipt.
    let expression = format!(
        r#"(() => {{
        const root = ({card});
        if (!root) return false;
        const expected = {file};
        const normalized = expected.replace(/[^\p{{L}}\p{{N}}_]+/gu, '_');
        const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
        for (let node = walker.nextNode(); node; node = walker.nextNode()) {{
            const owner = node.parentElement;
            if (owner.closest('.editor-content,.characterItem') || !owner.getClientRects().length || getComputedStyle(owner).visibility === 'hidden') continue;
            const tokens = (node.textContent || '').split(/[^\p{{L}}\p{{N}}_-]+/u);
            if (tokens.includes(expected) || tokens.includes(normalized)) return true;
        }}
        return false;
    }})()"#
    );
    let started = std::time::Instant::now();
    loop {
        if page.eval(&expression)?.as_bool() == Some(true) {
            break;
        }
        ensure!(
            started.elapsed() < Duration::from_secs(20),
            "第 {} 条的音频上传后未回显文件名「{stem}」",
            index + 1,
        );
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn replace_card_editor(
    page: &mut crate::browser::Page<'_>,
    field: &str,
    value: &str,
    mode: ContentWrite,
) -> Result<()> {
    wait_for(page, &format!("!!({field})"))?;
    if matches!(mode, ContentWrite::FillMissing(_))
        && !draft::field_is_missing(page, field, "innerText", value)?
    {
        return Ok(());
    }
    page.click_expression(field)?;
    page.select_all_in(field)?;
    ensure!(
        page.eval(&format!("({field})?.contains(document.activeElement)"))?
            .as_bool()
            == Some(true),
        "录入编辑器未获得焦点"
    );
    page.press_backspace()?;
    if !value.is_empty() {
        page.insert_text(value)?;
    }
    page.press_tab()?;
    let expected = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let expression = format!(r#"({field})?.innerText.replace(/\s+/g, ' ').trim()"#);
    let started = std::time::Instant::now();
    loop {
        let actual = page.eval(&expression)?;
        if actual.as_str() == Some(expected.as_str()) {
            return Ok(());
        }
        ensure!(
            started.elapsed() < Duration::from_secs(4),
            "编辑器提交后的文字与源文档不一致"
        );
        thread::sleep(Duration::from_millis(80));
    }
}

fn fill_paragraph_title(
    page: &mut crate::browser::Page<'_>,
    scope: &str,
    title: &str,
    mode: ContentWrite,
) -> Result<()> {
    let expression = paragraph_title(scope);
    if title.trim().is_empty() {
        return Ok(());
    }
    if matches!(mode, ContentWrite::FillMissing(_))
        && !draft::field_is_missing(page, &expression, "value", title)?
    {
        return Ok(());
    }
    page.fill_expression(&expression, title)?;
    ensure!(
        page.eval(&format!("({expression})?.value"))?.as_str() == Some(title),
        "段落标题填写后读回不一致"
    );
    pacing::pace(Beat::Field);
    Ok(())
}

fn ensure_card_count(
    page: &mut crate::browser::Page<'_>,
    scope: &str,
    cards: &str,
    count: usize,
    add_labels: &[&str],
) -> Result<()> {
    let quantity = format!("({cards}).length");
    // The editor can mount before the initial outline arrives. Wait for its
    // default card before adding any so the two operations cannot race.
    let initial = std::time::Instant::now();
    while page.eval(&quantity)?.as_u64() == Some(0) && initial.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(100));
    }
    let mut current = page.eval(&quantity)?.as_u64().unwrap_or(0) as usize;
    while current < count {
        let labels = serde_json::to_string(add_labels)?;
        let add = format!(
            r#"(() => {{
            const root = ({scope});
            const labels = {labels};
            const controls = Array.from(root?.querySelectorAll('button,[role="button"],.el-button,.addNextBtn,.addBtn') || []);
            return labels.map(label => controls.find(el => !el.disabled && el.getAttribute('aria-disabled') !== 'true'
                && el.getClientRects().length && getComputedStyle(el).visibility === 'visible'
                && el.innerText.trim() === label)).find(Boolean) || null;
        }})()"#
        );
        wait_for(page, &format!("!!({add})"))
            .with_context(|| format!("未找到「{}」", add_labels[0]))?;
        page.click_expression(&add)?;
        wait_for(page, &format!("{quantity} > {current}"))?;
        current = page
            .eval(&quantity)?
            .as_u64()
            .context("无法读取课文卡片数量")? as usize;
    }
    ensure!(
        current == count,
        "「{}」所在区域有 {current} 张卡片，文稿需要 {count} 张",
        add_labels[0]
    );
    Ok(())
}

fn click_any_label(page: &mut crate::browser::Page<'_>, labels: &[&str]) -> Result<()> {
    let mut last = None;
    for label in labels {
        match page.click_text(label) {
            Ok(()) => return Ok(()),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("页面没有可用按钮")))
}

fn find_external_id(value: &Value) -> Option<String> {
    let data = super::feedback::successful_data(value)?;
    ["textbookId", "textId", "id"]
        .iter()
        .filter_map(|key| data.get(key))
        .chain(std::iter::once(data))
        .filter_map(super::feedback::record_id)
        .find(|id| (12..=32).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system_input::{begin_run, finish_run, load, start};
    use anyhow::anyhow;
    use std::fs;
    use std::io::{Read, Write};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use uuid::Uuid;
    use wordtts_protocol::InputUnitStatus;
    use wordtts_protocol::{
        AudioClip, AudioFormat, EntryKind, Language, Manuscript, ManuscriptReview, ReviewEntry,
        ReviewGroup, ReviewKind, ReviewMaterial, Segment, SourceFormat, SystemInputRequest,
        VoiceSettings,
    };

    #[test]
    #[ignore = "requires an installed Chromium browser"]
    fn waits_for_the_platform_outline_before_adding_a_paragraph() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let mut browser = Browser::open_headless(profile.path(), "about:blank")?;
        let mut page = browser.page();
        page.eval(
            r#"(() => {
                document.body.innerHTML = '<section id="outline"></section><button>继续添加段落</button>';
                const add = () => document.querySelector('#outline').insertAdjacentHTML('beforeend', '<div class="paragraphContent">新段落</div>');
                window.addedByClick = 0;
                document.querySelector('button').onclick = () => { window.addedByClick++; add(); };
                setTimeout(add, 450);
            })()"#,
        )?;
        ensure_card_count(&mut page, "document", PARAGRAPHS, 2, &["继续添加段落"])?;
        assert_eq!(page.eval("window.addedByClick")?, 1);
        assert_eq!(page.eval(&format!("({PARAGRAPHS}).length"))?, 2);
        browser.close()?;
        Ok(())
    }

    #[test]
    fn collects_unique_roles_from_the_selected_paragraphs() {
        let item = |role: &str| TextbookItem {
            text: String::new(),
            translation: String::new(),
            audio: PathBuf::new(),
            role: Some(role.into()),
        };
        let paragraphs = [
            Paragraph {
                title: String::new(),
                items: vec![item("Li Lei")],
            },
            Paragraph {
                title: String::new(),
                items: vec![item("li lei"), item("Han Meimei")],
            },
        ];
        assert_eq!(collect_roles(&paragraphs), ["Li Lei", "Han Meimei"]);
    }

    #[test]
    fn reported_reading_plus_stays_in_one_record_with_two_word_paragraphs() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().to_path_buf())?;
        let filename = "课文跟读-7上-Unit6 A Day in the Life.docx";
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/documents/reported")
            .join(filename);
        let parsed = crate::source::parse(&path, filename.to_owned(), SourceFormat::Docx)?;
        let job = Job {
            id: Uuid::new_v4(),
            created_at: 0,
            version: 1,
            stage: wordtts_protocol::Stage::Draft,
            archived: false,
            manuscript: parsed.manuscript,
            settings: VoiceSettings::default(),
            voice_snapshot: Vec::new(),
            generation: 0,
            generation_paused: false,
            generation_stopped: false,
            audio: Vec::new(),
            error: None,
        };
        let review = job.manuscript.review.as_ref().context("缺少文稿核对结构")?;
        let units = super::super::plan::units(review, false);
        let reading_plus = units
            .iter()
            .filter(|unit| unit.title.contains("Reading Plus"))
            .collect::<Vec<_>>();
        assert_eq!(reading_plus.len(), 1);
        let unit = reading_plus[0];
        assert_eq!(unit.segment_ids.len(), 18);
        let paragraphs = unit_paragraphs(&store, &job, unit)?;
        assert_eq!(paragraphs.len(), 2);
        assert!(paragraphs[0].items[0].text.starts_with("My mother is"));
        assert!(
            paragraphs[0]
                .items
                .iter()
                .any(|item| item.text.contains("6:30 pm"))
        );
        assert!(paragraphs[1].items[0].text.starts_with("My father is"));
        assert!(
            paragraphs[1]
                .items
                .iter()
                .any(|item| item.text.contains("4:00 am"))
        );
        assert_eq!(
            paragraphs
                .iter()
                .flat_map(|paragraph| &paragraph.items)
                .map(|item| &item.audio)
                .collect::<HashSet<_>>()
                .len(),
            18
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires an installed Chromium browser"]
    fn enters_textbook_through_mock_platform_and_captures_receipt() -> Result<()> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let saved = Arc::new(AtomicBool::new(false));
        let server_saved = saved.clone();
        let server = thread::spawn(move || -> Result<()> {
            for _ in 0..100 {
                let (mut stream, _) = listener.accept()?;
                let mut request = [0_u8; 4096];
                let read = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]);
                if request.starts_with("GET /admin-api/system/textbook/page") {
                    let body = r#"{"code":200,"data":{"records":[{"textbookId":"123456789012","name":"测试课文"}]}}"#;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    break;
                }
                if request.starts_with("GET /text-role") {
                    let body = r#"<!doctype html><html><head><meta charset="utf-8"><style>.el-select__wrapper{display:inline-block;width:140px;height:30px;border:1px solid #ddd}.el-table__row{padding:12px}</style></head><body>
<button id="add-volume">添加角色</button><button id="query">查询</button>
<div id="role-form" style="display:none">
<div class="el-select__wrapper" id="version"><span>版本</span></div>
<div class="el-select__wrapper" id="stage"><span>学段</span></div>
<div class="el-select__wrapper" id="grade"><span>年级</span></div>
<div class="el-select__wrapper" id="volume"><span>册别</span></div>
<button id="add-role">添加新角色</button>
<input placeholder="如 Li Lei" value="Han Meimei"><button id="cancel-role">取消</button>
<button id="save-role">保存角色</button>
</div>
<div id="role-table"><div class="el-table__row">其他教材 / 初中 / 七年级 / 上册</div></div>
<div><button id="next-page"><span class="arrow-right">下一页</span></button></div>
<script>
const values={version:'人教版',stage:'初中',grade:'七年级',volume:'上册'};
const next=document.querySelector('#next-page');
next.onclick=()=>setTimeout(()=>{
  document.querySelector('#role-table').innerHTML='<div class="el-table__row">人教版 / 初中 / 七年级 / 上册<button onclick="document.querySelector(\'#role-form\').style.display=\'block\'">编辑</button></div>';
  next.disabled=true;
},900);
document.querySelector('#cancel-role').onclick=()=>{document.querySelector('#role-form').style.display='none'};
document.querySelector('#add-role').onclick=()=>{document.querySelector('#cancel-role').insertAdjacentHTML('beforebegin','<input placeholder="如 Li Lei">')};
document.querySelector('#save-role').onclick=()=>{
  const names=Array.from(document.querySelectorAll('#role-form input')).map(input=>input.value);
  if (names.join('|')==='Han Meimei|Li Lei') document.querySelector('#role-form').style.display='none';
};
for(const id of Object.keys(values))document.getElementById(id).onclick=function(){this.querySelector('span').textContent=values[id]};
</script></body></html>"#;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    continue;
                }
                if request.starts_with("POST /admin-api/system/textbook/create")
                    || request.starts_with("POST /admin-api/system/textbook/content/update")
                {
                    let body = r#"{"code":200,"data":{"textbookId":"123456789012"}}"#;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    if request.starts_with("POST /admin-api/system/textbook/content/update") {
                        server_saved.store(true, Ordering::Relaxed);
                    }
                    continue;
                }
                if server_saved.load(Ordering::Relaxed) {
                    let body = r#"<!doctype html><html><head><meta charset="utf-8"></head><body>
<h1>课文管理</h1><div class="baseBtn"><svg width="12" height="12"></svg>新增课文</div>
<input placeholder="请输入课文名称">
<div id="rows"></div>
<script>
document.querySelector('input[placeholder="请输入课文名称"]').addEventListener('keydown', event => {
  if (event.key !== 'Enter') return;
  fetch('/admin-api/system/textbook/page?name=' + encodeURIComponent(event.target.value));
  document.getElementById('rows').innerHTML = '<div class="el-table__row">测试课文 / 人教版 / 123456789012</div>';
});
</script></body></html>"#;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    continue;
                }
                let body = r#"<!doctype html><html><head><meta charset="utf-8">
<style>.el-select__wrapper,.el-select-dropdown__item{width:140px;padding:6px;border:1px solid #ddd}</style></head><body>
<div class="baseBtn" id="new" onclick="document.getElementById('form').style.display='block'"><svg width="12" height="12"></svg>新增课文</div>
<div id="form" style="display:none">
<input placeholder="请输入课文名称（中文）"><input placeholder="请输入课文名称（英文）">
<div class="el-select__wrapper" data-option="角色扮演">课文形式</div>
<div class="el-select__wrapper" data-option="人教版">教材版本</div>
<div class="el-select__wrapper" data-option="初中">学段</div>
<div class="el-select__wrapper" data-option="七年级">年级</div>
<div class="el-select__wrapper" data-option="上册">册别</div>
<div class="el-select__wrapper" data-option="第三单元">教材单元</div>
<div class="el-select__wrapper" data-option="第一课时">课时</div>
<div id="next" class="sureBtn" onclick="if(![...document.querySelectorAll('.el-select__wrapper')].every(field=>field.innerText===field.dataset.option)||[...document.querySelectorAll('#form input')].some(field=>!field.value))return;fetch('/admin-api/system/textbook/create',{method:'POST'}).then(r=>r.json()).then(()=>document.getElementById('cards').style.display='block')"><svg width="12" height="12"></svg>下一步:录入课文内容</div>
</div>
<div id="cards" style="display:none"><h2>第二步：录入课文句子内容</h2><div class="expandContent">
<button class="characterItem" onclick="this.classList.add('characterSelected')">Li Lei</button>
<div class="editor-content" contenteditable="true"></div><div class="editor-content" contenteditable="true"></div>
<input type="file" onchange="this.closest('.expandContent').append(document.createTextNode(this.files[0].name))">
<button id="save" onclick="if(!document.querySelector('.characterSelected'))return;fetch('/admin-api/system/textbook/content/update',{method:'POST'}).then(r=>r.json()).then(()=>document.body.append(document.createTextNode('保存成功')))">保存课文句子</button>
</div></div>
<script>
document.querySelectorAll('.el-select__wrapper').forEach(field=>field.onclick=()=>{
  const item=document.createElement('button');
  item.className='el-select-dropdown__item';
  item.textContent=field.dataset.option;
  item.onclick=()=>{field.textContent=item.textContent;item.remove();if(field.dataset.option==='人教版') document.querySelectorAll('#form input').forEach(input=>{const replacement=input.cloneNode(false);replacement.value='';input.replaceWith(replacement)})};
  field.after(item);
});
</script></body></html>"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
            }
            Ok(())
        });
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().to_path_buf())?;
        let id = Uuid::new_v4();
        let job = Job {
            id,
            created_at: 0,
            version: 1,
            stage: wordtts_protocol::Stage::Accepted,
            archived: false,
            manuscript: Manuscript {
                filename: "text.docx".into(),
                title: "text".into(),
                format: SourceFormat::Docx,
                segments: vec![Segment {
                    id: 1,
                    location: "1".into(),
                    text: "Hello world.".into(),
                    language: Language::English,
                    kind: Default::default(),
                    included: true,
                    filename_stem: Some("0001".into()),
                    voice_role: None,
                    script: Vec::new(),
                }],
                review: Some(ManuscriptReview::new(
                    ReviewKind::Textbook,
                    vec![ReviewGroup {
                        title: "Unit".into(),
                        entries: vec![ReviewEntry {
                            id: 1,
                            prompt: "Sentence".into(),
                            translation: Some("你好。".into()),
                            materials: vec![ReviewMaterial {
                                segment_id: 1,
                                source: None,
                                plays: None,
                                part: None,
                                sheet_column: None,
                                role: Some("Li Lei".into()),
                                question_prompt: false,
                            }],
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                )),
            },
            settings: VoiceSettings::default(),
            voice_snapshot: Vec::new(),
            generation: 1,
            generation_paused: false,
            generation_stopped: false,
            audio: vec![AudioClip {
                segment_id: 1,
                duration_ms: 100,
                bytes: 3,
                peaks: vec![1],
                format: AudioFormat::Mp3,
                sha256: None,
                voices: Vec::new(),
            }],
            error: None,
        };
        store.create(&job, Vec::new(), None, None)?;
        fs::create_dir_all(store.generation_dir(&job))?;
        fs::write(store.clip_path(&job, 1), b"mp3")?;
        let mut draft = super::super::plan::textbook_draft(&job)?;
        draft.config.classification = TextbookClassification {
            version: "人教版".into(),
            stage: "初中".into(),
            grade: "七年级".into(),
            volume: "上册".into(),
            unit: "第三单元".into(),
        };
        draft.config.units[0].name_zh = "测试课文".into();
        draft.config.units[0].name_en = "Test text".into();
        draft.config.units[0].lesson = "第一课时".into();
        start(
            &store,
            &job,
            SystemInputRequest {
                expected_version: job.version,
                kind: EntryKind::Textbook,
                config: SystemInputConfig::Textbook(draft.config),
            },
        )?;
        let version = load(&store, id)?.context("缺少录入状态")?.version;
        begin_run(&store, &job, version)?;
        let state = finish_run(
            &store,
            id,
            run_at(&store, &job, &format!("http://{address}/")),
        )?;
        assert_eq!(
            state.status,
            wordtts_protocol::InputRunStatus::Succeeded,
            "{:?}",
            state.units[0].error
        );
        assert_eq!(
            state.units[0].status,
            InputUnitStatus::Confirmed,
            "{:?}",
            state.units[0].error
        );
        assert_eq!(
            state.units[0].receipt.as_ref().unwrap().external_record_id,
            "123456789012"
        );
        server.join().map_err(|_| anyhow!("模拟平台线程异常"))??;
        Ok(())
    }

    #[test]
    #[ignore = "requires an installed Chromium browser"]
    fn paragraph_sentences_and_titles_stay_in_their_own_cards() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let fixture = directory.path().join("paragraphs.html");
        fs::write(
            &fixture,
            r#"<!doctype html><html><head><meta charset="utf-8"></head><body>
<template id="sentence"><div class="expandContent">
<div class="editor-content" contenteditable="true">旧原文</div>
<div class="editor-content" contenteditable="true">旧译文</div>
<input type="file" onchange="this.closest('.expandContent').append(document.createTextNode(this.files[0].name))"></div></template>
<template id="paragraph"><section class="paragraphContent">
<input placeholder="请输入段落标题"><div class="sentences"></div>
<button onclick="addSentence(this.parentElement)">继续添加下一句</button></section></template>
<div id="paragraphs"></div><button onclick="addParagraph()">继续添加段落</button>
<script>
function addSentence(section){section.querySelector('.sentences').append(document.querySelector('#sentence').content.cloneNode(true))}
function addParagraph(){
  const section=document.querySelector('#paragraph').content.firstElementChild.cloneNode(true);
  document.querySelector('#paragraphs').append(section);
  addSentence(section);
}
addParagraph();
</script></body></html>"#,
        )?;
        let audio = directory.path().join("sentence.mp3");
        fs::write(&audio, b"mp3")?;
        let item = |text: &str| TextbookItem {
            text: text.into(),
            translation: format!("译文 {text}"),
            audio: audio.clone(),
            role: None,
        };
        let paragraphs = [
            Paragraph {
                title: "第一段".into(),
                items: vec![TextbookItem {
                    translation: String::new(),
                    ..item("At 6:30 pm — “go!”")
                }],
            },
            Paragraph {
                title: "第二段".into(),
                items: vec![item("Two."), item("Three.")],
            },
        ];
        let url = format!("file://{}", fixture.display());
        let mut browser = Browser::open_headless(&directory.path().join("browser"), &url)?;
        let mut page = browser.page();
        fill_unit_content(
            &mut page,
            TextbookForm::Paragraph,
            &paragraphs,
            ContentWrite::Replace,
        )?;
        assert_eq!(
            page.eval(&format!(r#"({PARAGRAPHS}).map(p => [
                p.querySelector('input').value,
                ...Array.from(p.querySelectorAll('.expandContent')).map(c => Array.from(c.querySelectorAll('.editor-content')).map(field => field.innerText.trim()))
            ])"#))?,
            serde_json::json!([["第一段", ["At 6:30 pm — “go!”", ""]], ["第二段", ["Two.", "译文 Two."], ["Three.", "译文 Three."]]])
        );
        browser.close()
    }
}
