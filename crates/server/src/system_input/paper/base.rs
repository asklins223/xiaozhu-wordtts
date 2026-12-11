use std::time::Duration;

use anyhow::{Context, Result, ensure};
use wordtts_protocol::{PaperCategory, PaperConfig};

use crate::browser::{Page, text_control};
use crate::system_input::form;

use super::{
    NEXT_TO_CONTENT, field_component, fill_labeled_input, labeled_input, wait_for_expression,
};

pub(super) fn fill(page: &mut Page<'_>, config: &PaperConfig) -> Result<()> {
    select_one(page, "试卷分类", config.category.label())?;
    ensure_title(page, &config.name)?;
    select_option(page, "省份", &config.province_label, &config.province_id)?;
    select_option(page, "城市", &config.city_label, &config.city_id)?;
    select_districts(page, config)?;
    select_option(page, "学段", &config.stage_label, &config.stage_id)?;
    select_option(page, "年级", &config.grade_label, &config.grade_id)?;
    if config.category == PaperCategory::ListeningExam
        && let Some((id, label)) = config
            .paper_type_id
            .as_ref()
            .zip(config.paper_type_label.as_ref())
    {
        select_option(page, "试卷类型", label, id)?;
    }
    fill_labeled_input(page, "年份", &config.year.to_string())?;
    fill_labeled_input(
        page,
        "大约答题时长（分钟）",
        &config.answer_time_minutes.to_string(),
    )
}

pub(super) fn select_template(page: &mut Page<'_>, config: &PaperConfig) -> Result<()> {
    const SEARCH: &str = r#"Array.from(document.querySelectorAll('input[placeholder^="搜索题型模板"],input[placeholder^="搜索试卷模板"]')).find(el => el.getBoundingClientRect().width > 0 && getComputedStyle(el).visibility === 'visible')"#;
    let name = &config.template_name;
    let name_json = serde_json::to_string(name)?;
    let id_json = serde_json::to_string(&config.template_id)?;
    let same_name = format!(
        r#"(() => {{
            const normalize = value => String(value ?? '').replace(/\s+/g, '').toLowerCase();
            return Array.from(document.querySelectorAll('.cardContent')).filter(card => card.getBoundingClientRect().width > 0
                && card.getBoundingClientRect().height > 0 && getComputedStyle(card).visibility === 'visible'
                && normalize(card.querySelector('.nameFont')?.textContent) === normalize({name_json}));
        }})()"#
    );
    let card = format!(
        r#"(() => {{
            const cards = {same_name};
            const matching = cards.filter(card => card.getAttribute('data-template-id') === {id_json});
            if (matching.length === 1) return matching[0];
            if (cards.length === 1 && !cards[0].hasAttribute('data-template-id')) return cards[0];
            return null;
        }})()"#
    );
    wait_for_expression(
        page,
        &format!("({SEARCH}) || ({same_name}).length > 0"),
        Duration::from_secs(20),
    )
    .with_context(|| format!("页面未加载题型模板「{name}」"))?;
    if page.eval(&format!("!({card}) && !!({SEARCH})"))?.as_bool() == Some(true) {
        page.fill_expression(SEARCH, name)?;
        let search_icon =
            format!("({SEARCH})?.closest('.inputBack')?.querySelector('img.cursor-pointer')");
        if page.eval(&format!("!!({search_icon})"))?.as_bool() == Some(true) {
            page.click_expression(&search_icon)?;
        } else {
            page.press_enter()?;
        }
    }
    wait_for_expression(page, &card, Duration::from_secs(20))
        .with_context(|| format!("未找到唯一匹配的模板「{name}」，请核对平台模板"))?;
    let control = format!(
        r#"(() => {{
            const card = ({card});
            if (!card) return null;
            for (const selector of ['.el-radio__inner', '.el-radio__input', '[role="radio"]', 'input[type="radio"]', 'label']) {{
                const control = Array.from(card.querySelectorAll(selector)).find(el => {{
                    const rect = el.getBoundingClientRect();
                    return rect.width > 0 && rect.height > 0 && getComputedStyle(el).visibility !== 'hidden';
                }});
                if (control) return control;
            }}
            return card;
        }})()"#
    );
    let next = text_control(NEXT_TO_CONTENT)?;
    let next_was_enabled = page.eval(&format!("!!({next})"))?.as_bool() == Some(true);
    let selected = format!(
        r#"(() => {{
            const card = ({card});
            const selected = '.cardSelected,.is-selected,.isSelected,.is-checked,.active,.selected,[aria-selected="true"],[aria-checked="true"],[data-selected="true"],input:checked';
            return !!card && (card.matches(selected) || !!card.querySelector(selected));
        }})()"#
    );
    if page.eval(&selected)?.as_bool() != Some(true) {
        page.click_expression(&control)
            .with_context(|| format!("无法选择题型模板「{name}」"))?;
    }
    wait_for_expression(
        page,
        &format!("({selected}) || (!{next_was_enabled} && !!({card}) && !!({next}))"),
        Duration::from_secs(10),
    )
    .with_context(|| format!("题型模板「{name}」未选中"))
}

pub(super) fn ensure_title(page: &mut Page<'_>, name: &str) -> Result<()> {
    let labeled = labeled_input(&["试卷名称"], 0);
    let input = format!(
        r#"Array.from(document.querySelectorAll('input[placeholder^="请输入完整试卷名称"]'))
        .find(input => input.getClientRects().length && getComputedStyle(input).visibility === 'visible') || ({labeled})"#
    );
    wait_for_expression(page, &input, Duration::from_secs(10))?;
    let value = format!("({input})?.value");
    if page.eval(&value)?.as_str() != Some(name) {
        page.fill_expression(&input, name)?;
        page.press_tab()?;
        ensure!(
            page.eval(&value)?.as_str() == Some(name),
            "填写试卷名称后回读不一致"
        );
    }
    Ok(())
}

fn select_one(page: &mut Page<'_>, label: &str, value: &str) -> Result<()> {
    select_option(page, label, value, "")
}

fn select_option(page: &mut Page<'_>, label: &str, value: &str, id: &str) -> Result<()> {
    let component = field_component(label);
    wait_for_expression(page, &component, Duration::from_secs(10))
        .with_context(|| format!("{label}下拉框未加载"))?;
    form::select_option(page, &component, value, id)
        .with_context(|| format!("选择{label}「{value}」失败"))?;
    super::pacing::pace(page, super::Beat::Field)
}

fn select_districts(page: &mut Page<'_>, config: &PaperConfig) -> Result<()> {
    const LABEL: &str = "区/县";
    if config.district_ids.is_empty() {
        return Ok(());
    }
    let component = field_component(LABEL);
    let tags = format!(
        r#"Array.from(({component})?.querySelectorAll('.el-select__tags-text,.el-tag__content') || [])
            .filter(el => el.getBoundingClientRect().width > 0 && !el.querySelector('.el-select__tags-text,.el-tag__content'))
            .map(el => el.textContent.trim()).filter(Boolean)"#
    );
    let count = format!(
        r#"({tags}).reduce((count, tag) => {{
            const collapsed = /^\+\s*(\d+)$/.exec(tag);
            return count + (collapsed ? Number(collapsed[1]) : 1);
        }}, 0)"#
    );
    ensure!(
        page.eval(&count)?.as_u64() == Some(0),
        "新建试卷已有区县，请在平台核对默认选项"
    );
    for (index, (id, district)) in config
        .district_ids
        .iter()
        .zip(&config.district_labels)
        .enumerate()
    {
        form::open_dropdown(page, &component)?;
        let option = form::dropdown_option(&component, district, id)?;
        form::wait_for_option(page, &option)
            .with_context(|| format!("找不到区县「{district}」"))?;
        page.click_expression(&option)?;
        wait_for_expression(
            page,
            &format!("({count}) === {}", index + 1),
            Duration::from_secs(10),
        )
        .with_context(|| format!("区县「{district}」未选中"))?;
        page.press_escape()?;
        super::pacing::pace(page, super::Beat::Field)?;
    }
    let wanted = serde_json::to_string(&config.district_labels)?;
    let labels_match =
        format!(r#"({tags}).every(tag => /^\+\s*\d+$/.test(tag) || {wanted}.includes(tag))"#);
    ensure!(
        page.eval(&labels_match)?.as_bool() == Some(true),
        "页面已选区县与录入目标不一致"
    );
    Ok(())
}
