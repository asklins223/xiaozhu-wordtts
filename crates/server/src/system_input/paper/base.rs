use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use wordtts_protocol::{PaperCategory, PaperConfig};

use crate::browser::Page;

use super::{field_component, fill_labeled_input, wait_for_expression};

pub(super) fn fill(page: &mut Page<'_>, config: &PaperConfig) -> Result<()> {
    select_one(page, "试卷分类", config.category.label())?;
    fill_labeled_input(page, "试卷名称", &config.name)?;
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
    const SEARCH: &str = r#"Array.from(document.querySelectorAll('input[placeholder="搜索题型模板..."],input[placeholder="搜索试卷模板..."]')).find(el => el.getBoundingClientRect().width > 0)"#;
    let name = &config.template_name;
    let name_json = serde_json::to_string(name)?;
    let id_json = serde_json::to_string(&config.template_id)?;
    let same_name = format!(
        "Array.from(document.querySelectorAll('.cardContent')).filter(card => card.getBoundingClientRect().width > 0 && card.getBoundingClientRect().height > 0 && card.querySelector('.nameFont')?.textContent.trim() === {name_json})"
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
    if page.eval(&format!("!!({SEARCH})"))?.as_bool() == Some(true) {
        page.fill_expression(SEARCH, name)?;
        let search_icon =
            format!("({SEARCH})?.closest('.inputBack')?.querySelector('img.cursor-pointer')");
        if page.eval(&format!("!!({search_icon})"))?.as_bool() == Some(true) {
            page.click_expression(&search_icon)?;
        } else {
            page.press_enter()?;
        }
    }
    wait_for_expression(
        page,
        &format!("({same_name}).length > 0"),
        Duration::from_secs(20),
    )
    .with_context(|| format!("未找到题型模板「{name}」"))?;
    ensure!(
        page.eval(&format!("!!({card})"))?.as_bool() == Some(true),
        "模板「{name}」在平台中重名或编号已变更，请重新同步模板"
    );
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
    page.click_expression(&control)?;
    wait_for_expression(
        page,
        &format!(
            r#"(() => {{
                const card = ({card});
                const selected = '.is-selected,.isSelected,.is-checked,.active,[aria-selected="true"],[aria-checked="true"],input:checked';
                return !!card && (card.matches(selected) || !!card.querySelector(selected));
            }})()"#
        ),
        Duration::from_secs(10),
    )
    .with_context(|| format!("题型模板「{name}」未选中"))
}

fn select_one(page: &mut Page<'_>, label: &str, value: &str) -> Result<()> {
    select_option(page, label, value, "")
}

fn select_option(page: &mut Page<'_>, label: &str, value: &str, id: &str) -> Result<()> {
    let component = field_component(label);
    page.click_expression(&component)?;
    // 旧版打开下拉失败会再开一次；菜单挂载慢时单击会漏掉。
    let option = match find_option(page, label, value, id) {
        Ok(option) => option,
        Err(first) => {
            thread::sleep(Duration::from_millis(400));
            page.click_expression(&component)?;
            find_option(page, label, value, id).map_err(|_| first)?
        }
    };
    page.click_expression(&option)?;
    let value = serde_json::to_string(value)?;
    let selected = format!("({component})?.innerText.includes({value}) || false");
    wait_for_expression(page, &selected, Duration::from_secs(10))
}

fn find_option(page: &mut Page<'_>, label: &str, value: &str, id: &str) -> Result<String> {
    let value_json = serde_json::to_string(value)?;
    let id_json = serde_json::to_string(id)?;
    // 旧版匹配是「去空白 + 大小写兜底的包含」，并带 data-value 编号优先；
    // 重名时直接失败而不是随便点第一个。
    let option = format!(
        r#"(() => {{
            const value = {value_json};
            const id = {id_json};
            const normalize = text => String(text || '').replace(/\s+/g, '').toLowerCase();
            const visible = el => {{
                const rect = el.getBoundingClientRect();
                return rect.width > 0 && rect.height > 0 && getComputedStyle(el).visibility !== 'hidden'
                    && !el.matches('[aria-disabled="true"],.is-disabled');
            }};
            const all = Array.from(document.querySelectorAll('.el-select-dropdown__item,[role="option"]')).filter(visible);
            if (!all.length) return null;
            const exact = all.filter(el => el.textContent.trim() === value);
            const identified = id ? exact.filter(el => el.getAttribute('data-value') === id) : [];
            if (identified.length === 1) return identified[0];
            if (exact.length === 1 && (!id || !exact[0].hasAttribute('data-value'))) return exact[0];
            const wanted = normalize(value);
            const fuzzy = all.filter(el => {{
                const text = normalize(el.textContent);
                return text === wanted || (wanted.length >= 2 && text.includes(wanted));
            }});
            if (fuzzy.length === 1) return fuzzy[0];
            return null;
        }})()"#
    );
    wait_for_expression(
        page,
        &format!(
            "!!(({option})) || Array.from(document.querySelectorAll('.el-select-dropdown__item,[role=\"option\"]')).some(el => {{ const rect = el.getBoundingClientRect(); return rect.width > 0 && rect.height > 0; }})"
        ),
        Duration::from_secs(15),
    )
    .with_context(|| format!("找不到{label}「{value}」的选项列表"))?;
    ensure!(
        page.eval(&format!("!!({option})"))?.as_bool() == Some(true),
        "{label}「{value}」在平台中重名或编号已变更"
    );
    Ok(option)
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
        page.click_expression(&component)?;
        let option = find_option(page, LABEL, district, id)?;
        page.click_expression(&option)?;
        wait_for_expression(
            page,
            &format!("({count}) === {}", index + 1),
            Duration::from_secs(10),
        )
        .with_context(|| format!("区县「{district}」未选中"))?;
        page.press_escape()?;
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
