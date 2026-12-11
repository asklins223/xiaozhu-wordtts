//! 听后应答复用录入：武汉新题型按第一、第二节，单独专项按单一面板。
//!
//! 页面把两节渲染为相邻的懒加载题目页：每节的首张题卡导航决定挂载范围，
//! 每题自己的“听力原文/原文音频/播放次数”位于该题卡片页内，第二节的屏幕
//! 问题写入“题目指导文字”而不是卡片题干。规则与旧版听后应答处理器一致。
//! 单独听后应答（无分节）由 `standalone` 子模块处理。

use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::Value;
use wordtts_protocol::{Job, ReviewEntry, ReviewGroup};

use super::super::pacing::{self, Beat};
use super::audio::{
    clear_existing as audio_clear_existing, ensure_input as audio_ensure_input,
    region as audio_region, rendered as audio_rendered,
};
use super::verify::{expect_number, expect_text, verify_card};
use super::{
    card_expression, fill_answer_fields, fill_editor_in_scope, fill_figure_fields,
    fill_score_fields, labeled_editor_in_scope, labeled_input_in_scope, platform_text, saved_image,
    wait_for_expression,
};
use crate::browser::Page;
use crate::store::Store;

const KIND: &str = "录音题";
const PANEL_TIMEOUT: Duration = Duration::from_secs(60);
const CARD_KINDS: [&str; 3] = ["选择题", "填空题", "录音题"];

fn audio_timeout() -> Duration {
    if cfg!(test) {
        Duration::from_secs(2)
    } else {
        Duration::from_secs(60)
    }
}

static PART_TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[一二三四五六七八九十]+\s*[、.．]\s*(.*)$").unwrap());
static CARD_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^第\s*(\d+)\s*题?\s*[（(]\s*(选择题|填空题|录音题)\s*[）)]$").unwrap()
});

// 大题标题可能是容纳所有题卡的列表的兄弟节点，读取时向上补齐该标题。
const OUTLINE_ROWS: &str = r#"() => {
    const CARD = /^第\s*(\d+)\s*题?\s*[（(]\s*(选择题|填空题|录音题)\s*[）)]$/;
    const visible = node => {
        const rect = node.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0
            && window.getComputedStyle(node).visibility !== 'hidden';
    };
    const cards = Array.from(document.querySelectorAll('.qBox')).filter(node => (
        visible(node) && CARD.test(String(node.innerText || '').trim())
    ));
    if (!cards.length) return [];
    let container = cards[0].parentElement;
    while (container && !cards.every(card => container.contains(card))) {
        container = container.parentElement;
    }
    if (!container) return [];
    for (let ancestor = container; ancestor && ancestor !== document.body; ancestor = ancestor.parentElement) {
        if (Array.from(ancestor.querySelectorAll('.partName')).some(visible)) {
            container = ancestor;
            break;
        }
    }
    const rows = [];
    for (const node of container.querySelectorAll('*')) {
        const text = String(node.innerText || '').trim();
        if (!text || !visible(node)) continue;
        const cls = String(node.className || '');
        if (cards.includes(node)) {
            const card = CARD.exec(text);
            rows.push({kind: 'card', number: Number(card[1]), card: card[2], text});
        } else if (/(^|\s)partName(\s|$)/.test(cls)) {
            rows.push({kind: 'part', text});
        } else if (/(^|\s)oneWord(\s|$)/.test(cls)) {
            rows.push({kind: 'subsection', text});
        }
    }
    return rows;
}"#;

mod standalone;

pub(super) fn applies(group: &ReviewGroup) -> bool {
    is_split(group)
        || (group.title == "听后应答" && !group.entries.is_empty() && group.groups.is_empty())
}

fn is_split(group: &ReviewGroup) -> bool {
    group.title == "听后应答"
        && group.entries.is_empty()
        && group
            .groups
            .iter()
            .any(|section| matches!(section.title.as_str(), "第一节" | "第二节"))
}

pub(super) fn fill(
    page: &mut Page<'_>,
    store: &Store,
    job: &Job,
    group: &ReviewGroup,
) -> Result<()> {
    if !is_split(group) {
        return standalone::fill(page, store, job, group);
    }
    let (first, second) = split_sections(group)?;
    let outline = read_outline(page)?;
    let panels = panels(&outline, first, second)?;
    preflight(page, &panels)?;
    for panel in &panels {
        open(page, panel)?;
        for (index, (entry, second)) in panel.entries.iter().enumerate() {
            fill_question(page, store, job, entry, index, *second)
                .with_context(|| format!("听后应答第{}题", number(entry, index)))?;
            pacing::pace(page, Beat::Item)?;
        }
    }
    Ok(())
}

pub(super) fn verify(page: &mut Page<'_>, job: &Job, group: &ReviewGroup) -> Result<()> {
    if !is_split(group) {
        return standalone::verify(page, job, group);
    }
    let (first, second) = split_sections(group)?;
    let outline = read_outline(page)?;
    let panels = panels(&outline, first, second)?;
    for panel in &panels {
        open(page, panel)?;
        for (index, (entry, second)) in panel.entries.iter().enumerate() {
            let number = number(entry, index);
            let card = card_expression(KIND, index);
            let scope = question_scope(&card);
            ensure!(
                page.eval(&format!("!!({scope})"))?.as_bool() == Some(true),
                "第{number}题无法定位题目页"
            );
            verify_card(
                page,
                entry,
                index,
                KIND,
                false,
                &number,
                &card_stem(entry, *second),
                None,
            )
            .with_context(|| format!("第 {number} 题"))?;
            if let Some((editor, _)) = listening_fields(page, entry, &scope, &number)?
                && let Some(material) = entry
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
                    &editor,
                    platform_text(&segment.text).as_ref(),
                    "听力原文",
                )
                .with_context(|| format!("第 {number} 题"))?;
                // 旧版保存后没有内容回读；重新打开时只核对文稿能指定的值。
                // 音频文件名/预览没有可靠的持久化证据，不做断言。
                if let Some(plays) = material.plays {
                    let input = labeled_input_in_scope(
                        &scope,
                        &["原文播放次数(次)", "音频播放次数", "播放次数"],
                    );
                    ensure!(
                        page.eval(&format!("!!({input})"))?.as_bool() == Some(true),
                        "第{number}题缺少播放次数输入框"
                    );
                    expect_number(page, &input, f32::from(plays), "播放次数")
                        .with_context(|| format!("第 {number} 题"))?;
                }
            }
            if !entry.figure_ids.is_empty() {
                let picture = saved_image(&scope);
                ensure!(
                    page.eval(&format!("!!({picture})?.getAttribute('src')"))?
                        .as_bool()
                        == Some(true),
                    "保存后的第{number}题缺少配图"
                );
            }
            if *second {
                let guidance = screen_question_scope(page, &scope)?
                    .with_context(|| format!("第{number}题无法唯一定位屏幕问题（Q:）指导文字"))?;
                expect_text(
                    page,
                    &labeled_editor_in_scope(&guidance, "题目指导文字"),
                    &screen_question(&entry.prompt),
                    "屏幕问题",
                )
                .with_context(|| format!("第 {number} 题"))?;
            }
        }
    }
    Ok(())
}

fn split_sections(group: &ReviewGroup) -> Result<(&ReviewGroup, &ReviewGroup)> {
    let [first, second] = group.groups.as_slice() else {
        bail!("听后应答新题型需要按顺序提供第一节和第二节各5题");
    };
    ensure!(
        first.title == "第一节"
            && second.title == "第二节"
            && first.entries.len() == 5
            && second.entries.len() == 5,
        "听后应答新题型需要按顺序提供第一节和第二节各5题"
    );
    Ok((first, second))
}

fn read_outline(page: &mut Page<'_>) -> Result<Outline> {
    outline(page)?.context("无法读取听后应答分节导航，拒绝猜测题目位置")
}

fn outline(page: &mut Page<'_>) -> Result<Option<Outline>> {
    let rows = page.eval(&format!("({OUTLINE_ROWS})()"))?;
    Ok(outline_from_rows(&rows))
}

fn outline_from_rows(rows: &Value) -> Option<Outline> {
    let rows = rows.as_array()?;
    let mut cards = Vec::new();
    let mut sections = Vec::new();
    let mut title: Option<String> = None;
    let mut current_cards = Vec::new();
    let mut subsections = Vec::new();
    let mut pending_subsection: Option<String> = None;
    for row in rows {
        let kind = row["kind"].as_str().unwrap_or_default();
        let text = row["text"].as_str().unwrap_or_default().trim();
        if text.is_empty() {
            continue;
        }
        match kind {
            "card" => {
                let Some((number, kind)) = card_row(row, text) else {
                    continue;
                };
                let card = OutlineCard { number, kind };
                cards.push(card.clone());
                current_cards.push(card);
                if let Some(subsection) = pending_subsection.take() {
                    subsections.push((subsection, current_cards.len() - 1));
                }
            }
            "part" => {
                flush_section(
                    &mut title,
                    &mut current_cards,
                    &mut subsections,
                    &mut pending_subsection,
                    &cards,
                    &mut sections,
                );
                title = Some(
                    PART_TITLE
                        .captures(text)
                        .map_or(text, |matched| matched.get(1).unwrap().as_str())
                        .trim_end_matches(['。', '．', '，', '：', ':', '.'])
                        .trim()
                        .to_owned(),
                );
            }
            "subsection" if title.is_some() => pending_subsection = Some(text.to_owned()),
            _ => {}
        }
    }
    flush_section(
        &mut title,
        &mut current_cards,
        &mut subsections,
        &mut pending_subsection,
        &cards,
        &mut sections,
    );
    (!cards.is_empty()).then_some(Outline { cards, sections })
}

fn card_row(row: &Value, text: &str) -> Option<(u16, String)> {
    let number = row["number"]
        .as_u64()
        .and_then(|number| u16::try_from(number).ok());
    let kind = row["card"].as_str().unwrap_or_default();
    if let (Some(number), true) = (number, CARD_KINDS.contains(&kind)) {
        return Some((number, kind.to_owned()));
    }
    let matched = CARD_TEXT.captures(text)?;
    Some((matched[1].parse().ok()?, matched[2].to_owned()))
}

fn flush_section(
    title: &mut Option<String>,
    cards: &mut Vec<OutlineCard>,
    subsections: &mut Vec<(String, usize)>,
    pending: &mut Option<String>,
    all_cards: &[OutlineCard],
    sections: &mut Vec<OutlineSection>,
) {
    if let Some(name) = title.take()
        && !cards.is_empty()
    {
        let card_offset = all_cards.len() - cards.len();
        sections.push(OutlineSection {
            title: name,
            cards: std::mem::take(cards),
            subsections: std::mem::take(subsections),
            card_offset,
        });
    } else {
        cards.clear();
        subsections.clear();
    }
    *pending = None;
}

fn outline_section(outline: &Outline) -> Result<&OutlineSection> {
    let sections: Vec<_> = outline
        .sections
        .iter()
        .filter(|section| section.title.contains("听后应答"))
        .collect();
    if sections.len() != 1 {
        bail!("无法确认“听后应答”分节导航");
    }
    Ok(sections[0])
}

fn subsection_offset(section: &OutlineSection, keyword: &str) -> Option<usize> {
    let offsets: Vec<_> = section
        .subsections
        .iter()
        .filter(|(title, _)| title.contains(keyword))
        .map(|(_, offset)| *offset)
        .collect();
    (offsets.len() == 1).then(|| offsets[0])
}

pub(super) fn open_outline_subsection(
    page: &mut Page<'_>,
    parts: &[&str],
    title: &str,
    kind: &str,
    expected: usize,
) -> Result<bool> {
    open_outline_panel(page, parts, Some(title), kind, expected)
}

pub(super) fn open_outline_part(
    page: &mut Page<'_>,
    part: &str,
    kind: &str,
    expected: usize,
) -> Result<bool> {
    open_outline_panel(page, &[part], None, kind, expected)
}

fn open_outline_panel(
    page: &mut Page<'_>,
    parts: &[&str],
    subsection: Option<&str>,
    kind: &str,
    expected: usize,
) -> Result<bool> {
    let Some(outline) = outline(page)? else {
        return Ok(false);
    };
    let mut sections = outline
        .sections
        .iter()
        .filter(|section| parts.contains(&section.title.as_str()));
    let Some(section) = sections.next() else {
        return Ok(false);
    };
    let title = subsection.unwrap_or(&section.title);
    ensure!(
        sections.next().is_none(),
        "试卷大纲有多处「{}」",
        section.title
    );
    let (start, end) = if let Some(subsection) = subsection {
        let Some(start) = subsection_offset(section, subsection) else {
            return Ok(false);
        };
        let end = section
            .subsections
            .iter()
            .map(|(_, offset)| *offset)
            .find(|offset| *offset > start)
            .unwrap_or(section.cards.len());
        (start, end)
    } else {
        (0, section.cards.len())
    };
    let cards = &section.cards[start..end];
    ensure!(
        cards.len() == expected && cards.iter().all(|card| card.kind == kind),
        "「{title}」大纲有 {} 张题卡，文稿需要 {expected} 张{kind}卡",
        cards.len()
    );
    let target = outline.card_target(section.card_offset + start)?;
    click_outline_card(page, &target).with_context(|| format!("无法打开「{title}」的题目导航"))?;
    Ok(true)
}

fn click_outline_card(page: &mut Page<'_>, target: &Target) -> Result<()> {
    let control = outline_click_expression(target);
    let has_selection = page
        .eval("!!document.querySelector('.qBox.isSelectBox')")?
        .as_bool()
        == Some(true);
    page.click_expression(&control)?;
    if !has_selection {
        return Ok(());
    }
    let selected = format!("({control})?.classList.contains('isSelectBox')");
    if wait_for_expression(page, &selected, Duration::from_millis(900)).is_err() {
        // Some platform builds leave the previous panel selected after the
        // first pointer click. The same confirmed outline item can be opened again.
        page.eval(&format!("({control})?.click()"))?;
        wait_for_expression(page, &selected, Duration::from_secs(5))?;
    }
    Ok(())
}

fn panels<'a>(
    outline: &Outline,
    first: &'a ReviewGroup,
    second: &'a ReviewGroup,
) -> Result<Vec<Panel<'a>>> {
    let section = outline_section(outline)?;
    match (
        subsection_offset(section, "第一节"),
        subsection_offset(section, "第二节"),
    ) {
        (Some(first_at), Some(second_at)) => {
            ensure!(second_at > first_at, "当前模板的听后应答分节导航不完整");
            ensure_section_cards(&section.cards[first_at..second_at], first.entries.len())?;
            ensure_section_cards(&section.cards[second_at..], second.entries.len())?;
            Ok(vec![
                Panel {
                    target: outline.card_target(section.card_offset + first_at)?,
                    entries: first.entries.iter().map(|entry| (entry, false)).collect(),
                },
                Panel {
                    target: outline.card_target(section.card_offset + second_at)?,
                    entries: second.entries.iter().map(|entry| (entry, true)).collect(),
                },
            ])
        }
        (None, None) => {
            // 有些模板把两节题卡放在同一面板，按文档顺序挂载十张录音题卡。
            let entries: Vec<_> = first
                .entries
                .iter()
                .map(|entry| (entry, false))
                .chain(second.entries.iter().map(|entry| (entry, true)))
                .collect();
            ensure!(
                section.cards.len() == entries.len()
                    && section.cards.iter().all(|card| card.kind == KIND)
                    && section
                        .cards
                        .windows(2)
                        .all(|pair| pair[1].number == pair[0].number + 1),
                "当前模板缺少可确认的听后应答题卡顺序"
            );
            Ok(vec![Panel {
                target: outline.card_target(section.card_offset)?,
                entries,
            }])
        }
        _ => bail!("当前模板的听后应答分节导航不完整"),
    }
}

fn ensure_section_cards(cards: &[OutlineCard], expected: usize) -> Result<()> {
    ensure!(
        !cards.is_empty() && cards.len() == expected && cards.iter().all(|card| card.kind == KIND),
        "“听后应答”在当前模板中的题卡类型或数量与文档不一致"
    );
    Ok(())
}

fn preflight(page: &mut Page<'_>, panels: &[Panel<'_>]) -> Result<()> {
    let mut problems = Vec::new();
    for panel in panels {
        open(page, panel)?;
        for (index, (entry, second)) in panel.entries.iter().enumerate() {
            let number = number(entry, index);
            let card = card_expression(KIND, index);
            if page.eval(&format!("!!({card})"))?.as_bool() != Some(true) {
                problems.push(format!("第{number}题缺少录音题卡片"));
                continue;
            }
            let scope = question_scope(&card);
            if page.eval(&format!("!!({scope})"))?.as_bool() != Some(true) {
                problems.push(format!("第{number}题无法定位题目页"));
                continue;
            }
            if let Err(error) = listening_fields(page, entry, &scope, &number) {
                problems.push(error.to_string());
            }
            if *second && screen_question_scope(page, &scope)?.is_none() {
                problems.push(format!("第{number}题无法唯一定位屏幕问题（Q:）指导文字"));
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

fn open(page: &mut Page<'_>, panel: &Panel<'_>) -> Result<()> {
    open_target(page, &panel.target, panel.entries.len())
}

fn open_target(page: &mut Page<'_>, target: &Target, expected: usize) -> Result<()> {
    click_outline_card(page, target)
        .with_context(|| format!("第二步没有找到“{}”题目导航入口", target.text))?;
    let exact = format!(
        "({}) && !({})",
        card_expression(KIND, expected.saturating_sub(1)),
        card_expression(KIND, expected)
    );
    wait_for_expression(page, &exact, PANEL_TIMEOUT)
        .with_context(|| format!("切换到“听后应答”后题卡没有完整挂载：期望 {expected} 个录音题"))
}

fn outline_click_expression(target: &Target) -> String {
    let wanted = serde_json::to_string(&target.text).unwrap();
    let occurrence = target.occurrence;
    format!(
        r#"(() => {{
            const wanted = {wanted};
            const occurrence = {occurrence};
            const norm = el => String(el.innerText || '').replace(/\s+/g, '').replace(/[（]/g, '(').replace(/[）]/g, ')');
            const visible = el => {{ const rect = el.getBoundingClientRect(); return rect.width > 0 && rect.height > 0 && getComputedStyle(el).visibility !== 'hidden'; }};
            const boxes = Array.from(document.querySelectorAll('.qBox')).filter(el => visible(el) && norm(el) === wanted);
            if (boxes.length) return boxes[occurrence] || null;
            return Array.from(document.querySelectorAll('*')).filter(el => el.children.length === 0 && visible(el) && norm(el) === wanted)[occurrence] || null;
        }})()"#
    )
}

fn fill_question(
    page: &mut Page<'_>,
    store: &Store,
    job: &Job,
    entry: &ReviewEntry,
    index: usize,
    second: bool,
) -> Result<()> {
    let number = number(entry, index);
    let card = card_expression(KIND, index);
    ensure!(
        page.eval(&format!("!!({card})"))?.as_bool() == Some(true),
        "第{number}题缺少录音题卡片"
    );
    let scope = question_scope(&card);
    ensure!(
        page.eval(&format!("!!({scope})"))?.as_bool() == Some(true),
        "第{number}题无法定位题目页"
    );
    fill_listening(page, store, job, entry, &scope, &number)?;
    for label in ["题干音频", "答案解析音频"] {
        let region = audio_region(&card, label);
        audio_clear_existing(page, &region, &format!("第{number}题“{label}”"))?;
    }
    if second {
        fill_screen_question(page, entry, &scope, &number)?;
    }
    fill_editor_in_scope(page, &card, "题干", &card_stem(entry, second))?;
    fill_answer_fields(page, entry, &card, &number)?;
    fill_figure_fields(page, store, job, &entry.figure_ids, &scope, &number)?;
    fill_score_fields(page, entry, &card, entry.answer_seconds)
}

fn fill_listening(
    page: &mut Page<'_>,
    store: &Store,
    job: &Job,
    entry: &ReviewEntry,
    scope: &str,
    number: &str,
) -> Result<()> {
    let Some((editor, region)) = listening_fields(page, entry, scope, number)? else {
        return Ok(());
    };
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
    page.fill_expression(&editor, platform_text(&segment.text).as_ref())?;
    let audio = store.clip_path(job, material.segment_id);
    // 旧版只承认本题“原文音频”字段自己的 .examAudioContent：上传后必须
    // 在该字段的 .showNameContent 看到本次文件名；没有文件名显示时才接受
    // 字段内可见的 audio[src]。整页同名文本不能证明本题字段已绑定音频。
    let input = audio_ensure_input(page, &region, &format!("第{number}题“原文音频”"))?;
    page.set_files_expression(&input, std::slice::from_ref(&audio))?;
    let stem = audio.file_stem().unwrap_or_default().to_string_lossy();
    wait_for_expression(page, &audio_rendered(&region, &stem), audio_timeout())
        .with_context(|| format!("第{number}题原文音频上传后页面没有显示文件"))?;
    if let Some(plays) = material.plays {
        let input =
            labeled_input_in_scope(scope, &["原文播放次数(次)", "音频播放次数", "播放次数"]);
        ensure!(
            page.eval(&format!("!!({input})"))?.as_bool() == Some(true),
            "第{number}题缺少播放次数输入框"
        );
        page.fill_expression(&input, &plays.to_string())?;
    }
    Ok(())
}

fn listening_fields(
    page: &mut Page<'_>,
    entry: &ReviewEntry,
    scope: &str,
    number: &str,
) -> Result<Option<(String, String)>> {
    let editor = labeled_editor_in_scope(scope, "听力原文");
    let region = audio_region(scope, "原文音频");
    let fields = page.eval(&format!("[!!({editor}), !!({region})]"))?;
    // 武汉新题型的看图应答没有听力控件，音频只随文稿导出。
    if !entry.figure_ids.is_empty()
        && fields[0].as_bool() == Some(false)
        && fields[1].as_bool() == Some(false)
    {
        return Ok(None);
    }
    ensure!(
        fields[0].as_bool() == Some(true),
        "第{number}题缺少“听力原文”编辑器"
    );
    ensure!(
        fields[1].as_bool() == Some(true),
        "第{number}题缺少“原文音频”上传控件"
    );
    Ok(Some((editor, region)))
}

fn fill_screen_question(
    page: &mut Page<'_>,
    entry: &ReviewEntry,
    scope: &str,
    number: &str,
) -> Result<()> {
    ensure!(!entry.prompt.trim().is_empty(), "第{number}题缺少屏幕问题");
    let guidance = screen_question_scope(page, scope)?
        .with_context(|| format!("第{number}题无法唯一定位屏幕问题（Q:）指导文字"))?;
    fill_editor_in_scope(
        page,
        &guidance,
        "题目指导文字",
        &screen_question(&entry.prompt),
    )?;
    let audio = audio_region(&guidance, "题目指导文字音频");
    audio_clear_existing(page, &audio, &format!("第{number}题“题目指导文字音频”"))
}

fn screen_question_scope(page: &mut Page<'_>, scope: &str) -> Result<Option<String>> {
    let expression = format!(
        r#"(() => {{
            const scope = ({scope});
            if (!scope) return null;
            const visible = el => {{ const rect = el.getBoundingClientRect(); return rect.width > 0 && rect.height > 0 && getComputedStyle(el).visibility !== 'hidden'; }};
            const editorFor = container => {{
                const labels = Array.from(container.querySelectorAll('*')).filter(el => el.children.length === 0 && el.textContent.trim() === '题目指导文字');
                for (const label of labels) {{
                    let node = label;
                    for (let i = 0; i < 7 && node; i++, node = node.parentElement) {{
                        const editor = node.querySelector?.('.editor-content[contenteditable="true"]');
                        if (editor && editor.getBoundingClientRect().width > 0) return editor;
                    }}
                }}
                return null;
            }};
            const matches = Array.from(scope.querySelectorAll('.textAudioContent')).filter(visible).filter(el => {{
                const editor = editorFor(el);
                return !!editor && /^\s*Q\s*[:：]/i.test(editor.innerText || '');
            }});
            return matches.length === 1 ? matches[0] : null;
        }})()"#
    );
    Ok((page.eval(&format!("!!({expression})"))?.as_bool() == Some(true)).then_some(expression))
}

fn question_scope(card: &str) -> String {
    format!(
        "(() => {{ const card = ({card}); return card?.closest('.rightMiddleContent') || null; }})()"
    )
}

fn number(entry: &ReviewEntry, index: usize) -> String {
    entry.number.unwrap_or(index as u16 + 1).to_string()
}

fn card_stem(entry: &ReviewEntry, second: bool) -> String {
    if second {
        return String::new();
    }
    if !entry.options.is_empty() {
        // 平台把听后应答的应答选项合并为卡片题干（单项空格分隔），
        // 正确选项另存参考答案；听力句子只进“听力原文”。
        let joined = entry
            .options
            .iter()
            // The legacy parser kept the ★ delimiter at the start of every
            // response choice when it joined the choices into the card stem.
            // The Rust source parser removes that delimiter while building
            // ReviewOption, so restore it here for the platform field only.
            .map(|option| format!("★ {}", option.text.trim()))
            .collect::<Vec<_>>()
            .join(" ");
        if !joined.is_empty() {
            return joined;
        }
    }
    platform_text(&entry.prompt).into_owned()
}

fn screen_question(prompt: &str) -> String {
    let cleaned = platform_text(prompt);
    let trimmed = cleaned.trim();
    let clean = ['：', ':']
        .iter()
        .filter_map(|colon| trimmed.split_once(*colon))
        .find(|(prefix, _)| prefix.trim().eq_ignore_ascii_case("q"))
        .map_or(trimmed, |(_, rest)| rest.trim());
    format!("Q: {clean}")
}

struct Outline {
    cards: Vec<OutlineCard>,
    sections: Vec<OutlineSection>,
}

impl Outline {
    fn card_target(&self, position: usize) -> Result<Target> {
        let card = self.cards.get(position).context("题卡导航不存在")?;
        let occurrence = self.cards[..position]
            .iter()
            .filter(|other| other.number == card.number && other.kind == card.kind)
            .count();
        Ok(Target {
            text: format!("第{}题({})", card.number, card.kind),
            occurrence,
        })
    }
}

#[derive(Clone)]
struct OutlineCard {
    number: u16,
    kind: String,
}

struct OutlineSection {
    title: String,
    cards: Vec<OutlineCard>,
    subsections: Vec<(String, usize)>,
    card_offset: usize,
}

struct Target {
    text: String,
    occurrence: usize,
}

struct Panel<'a> {
    target: Target,
    entries: Vec<(&'a ReviewEntry, bool)>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn group(first: usize, second: usize) -> ReviewGroup {
        let section = |title: &str, count: usize| ReviewGroup {
            title: title.into(),
            entries: (1..=count)
                .map(|number| ReviewEntry {
                    number: Some(number as u16),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        ReviewGroup {
            title: "听后应答".into(),
            groups: vec![section("第一节", first), section("第二节", second)],
            ..Default::default()
        }
    }

    fn rows(first: u16, second: u16) -> Value {
        let mut rows = vec![
            json!({"kind": "part", "text": "二、听后应答"}),
            json!({"kind": "subsection", "text": "第一节 听句子"}),
        ];
        for number in 1..=first {
            rows.push(json!({"kind": "card", "number": number, "card": "录音题", "text": format!("第{number}题(录音题)")}));
        }
        rows.push(json!({"kind": "subsection", "text": "第二节 听对话"}));
        for number in 1..=second {
            rows.push(json!({"kind": "card", "number": number, "card": "录音题", "text": format!("第{number}题(录音题)")}));
        }
        json!(rows)
    }

    #[test]
    fn screen_question_replaces_existing_prefix() {
        assert_eq!(screen_question("Q: Hello."), "Q: Hello.");
        assert_eq!(screen_question("Q：Hello."), "Q: Hello.");
        assert_eq!(screen_question("q :  Hello. "), "Q: Hello.");
        assert_eq!(screen_question("Hello."), "Q: Hello.");
    }

    #[test]
    fn split_panels_follow_subsections_and_local_numbering() {
        let outline = outline_from_rows(&rows(5, 5)).unwrap();
        let group = group(5, 5);
        let (first, second) = split_sections(&group).unwrap();
        let panels = panels(&outline, first, second).unwrap();
        assert_eq!(panels.len(), 2);
        assert_eq!(panels[0].target.text, "第1题(录音题)");
        assert_eq!(panels[0].target.occurrence, 0);
        assert_eq!(panels[0].entries.len(), 5);
        assert!(panels[0].entries.iter().all(|(_, second)| !second));
        assert_eq!(panels[1].target.text, "第1题(录音题)");
        assert_eq!(panels[1].target.occurrence, 1);
        assert_eq!(panels[1].entries.len(), 5);
        assert!(panels[1].entries.iter().all(|(_, second)| *second));
    }

    #[test]
    fn single_panel_requires_ten_consecutive_recording_cards() {
        let mut value = rows(5, 5);
        let list = value.as_array_mut().unwrap();
        list.retain(|row| row["kind"] != "subsection");
        let mut number = 0;
        for row in list.iter_mut().filter(|row| row["kind"] == "card") {
            number += 1;
            row["number"] = json!(number);
            row["text"] = json!(format!("第{number}题(录音题)"));
        }
        let outline = outline_from_rows(&json!(list)).unwrap();
        let group = group(5, 5);
        let (first, second) = split_sections(&group).unwrap();
        let panels = panels(&outline, first, second).unwrap();
        assert_eq!(panels.len(), 1);
        assert_eq!(panels[0].entries.len(), 10);
        assert_eq!(panels[0].target.text, "第1题(录音题)");
        assert_eq!(panels[0].target.occurrence, 0);
    }

    #[test]
    fn section_question_counts_must_match_the_document() {
        assert!(split_sections(&group(4, 6)).is_err());
        let group = group(5, 5);
        let (first, second) = split_sections(&group).unwrap();
        let short = outline_from_rows(&rows(4, 5)).unwrap();
        assert!(panels(&short, first, second).is_err());
    }

    #[test]
    fn response_stem_joins_options_except_in_the_second_section() {
        let entry = ReviewEntry {
            prompt: "Can you help me?".into(),
            options: ["Yes, I do.", "No problem.", "That's right."]
                .iter()
                .enumerate()
                .map(|(index, text)| wordtts_protocol::ReviewOption {
                    label: char::from(b'A' + index as u8).to_string(),
                    text: (*text).into(),
                    correct: index == 1,
                })
                .collect(),
            ..Default::default()
        };
        assert_eq!(
            card_stem(&entry, false),
            "★ Yes, I do. ★ No problem. ★ That's right."
        );
        assert_eq!(card_stem(&entry, true), "");
    }
}
