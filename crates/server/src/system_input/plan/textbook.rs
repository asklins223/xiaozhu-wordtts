use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use regex::Regex;
use wordtts_protocol::{
    EntryUnit, Manuscript, ManuscriptReview, TextbookClassification, TextbookConfig, TextbookForm,
    TextbookInputDraft, TextbookUnitConfig, TextbookUnitScope,
};

use super::group_at_path;
use crate::source::mentions_unit_range;

static GRADE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:^|[^0-9A-Za-z])[Gg]?(?P<grade>[789七八九])(?:\s*年级)?(?:\s*(?P<volume>[上下])册?)?",
    )
    .unwrap()
});
static UNIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^0-9A-Za-z])(?P<starter>starter\s*)?(?P<marker>unit|u)\s*(?P<number>[0-9]{1,2})")
        .unwrap()
});
static LEGACY_UNIT_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:starter\s*)?unit\s*0?[0-9]{1,2}").unwrap());
static CHINESE_UNIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^第\s*([0-9]{1,2})\s*单元").unwrap());

fn source_placements<'a>(
    review: &'a ManuscriptReview,
    units: &[EntryUnit],
) -> Result<Vec<(Option<String>, &'a str)>> {
    units
        .iter()
        .map(|unit| {
            let top = unit
                .group_path
                .first()
                .and_then(|&index| review.groups.get(index))
                .context("找不到课文单元")?;
            let (unit_title, chapter) = top
                .title
                .split_once(" / ")
                .map_or((None, top.title.as_str()), |(unit, chapter)| {
                    (Some(unit), chapter)
                });
            Ok((unit_title.and_then(unit_name_from_heading), chapter))
        })
        .collect()
}

fn uses_record_units(manuscript: &Manuscript, placements: &[(Option<String>, &str)]) -> bool {
    let mut recognized = placements.iter().filter_map(|(unit, _)| unit.as_deref());
    let first = recognized.next();
    recognized.any(|unit| Some(unit) != first)
        || (first.is_some() && placements.iter().any(|(unit, _)| unit.is_none()))
        || mentions_unit_range(&manuscript.title)
        || mentions_unit_range(&manuscript.filename)
}

pub(super) fn draft(
    manuscript: &Manuscript,
    review: &ManuscriptReview,
    units: Vec<EntryUnit>,
) -> Result<TextbookInputDraft> {
    let mut classification = book_suggestions(manuscript);
    let specs = source_placements(review, &units)?;
    let per_record = uses_record_units(manuscript, &specs);
    let unit_scope = if per_record {
        classification.unit.clear();
        TextbookUnitScope::PerRecord {
            source_units: units
                .iter()
                .zip(&specs)
                .filter_map(|(entry, (unit, _))| Some((entry.id.clone(), unit.clone()?)))
                .collect(),
        }
    } else {
        if let Some(unit) = specs.iter().find_map(|(unit, _)| unit.as_deref()) {
            classification.unit = unit.to_owned();
        }
        TextbookUnitScope::Shared
    };
    let name_en_base = legacy_book_name_en(manuscript).unwrap_or_default();
    let records = units
        .iter()
        .zip(specs)
        .map(|(unit, (unit_name, chapter))| {
            let lesson = if chapter == "课文" { "" } else { chapter };
            let anchor =
                group_at_path(&review.groups, &unit.group_path).context("找不到课文单元")?;
            let article = unit_article_title(review, unit);
            let category = unit
                .group_path
                .get(..2)
                .and_then(|path| group_at_path(&review.groups, path))
                .map_or(anchor.title.as_str(), |group| group.title.as_str());
            let (paragraph_title, first_paragraph_title) = paragraph_title_values(review, unit)?;
            let subgroup = article
                .map(str::to_owned)
                .or(first_paragraph_title)
                .or_else(|| {
                    matches!(category, "段落跟读" | "语篇跟读" | "对话跟读")
                        .then(|| "段落".to_owned())
                });
            // The previous entry flow used article title, then the first
            // paragraph title, then the lesson as the Chinese name. Its
            // English name was the filename title plus the legacy subgroup.
            let name_zh = article
                .map(str::to_owned)
                .or(paragraph_title)
                .or_else(|| (!chapter.is_empty()).then(|| chapter.to_owned()))
                .or_else(|| subgroup.clone())
                .unwrap_or_default();
            let name_en = if matches!(category, "段落跟读" | "语篇跟读")
                && let Some(article) = article
            {
                article.to_owned()
            } else if let Some(subgroup) = subgroup {
                join_name(&name_en_base, &subgroup)
            } else if !name_en_base.is_empty() && !chapter.is_empty() {
                format!("{} · {}", name_en_base, chapter)
            } else {
                name_en_base.clone()
            };
            let own_classification = per_record.then(|| TextbookClassification {
                version: classification.version.clone(),
                stage: classification.stage.clone(),
                grade: classification.grade.clone(),
                volume: classification.volume.clone(),
                unit: unit_name.unwrap_or_default(),
            });
            Ok(TextbookUnitConfig {
                unit_id: unit.id.clone(),
                name_zh: name_zh.to_owned(),
                name_en: name_en.to_owned(),
                lesson: lesson.to_owned(),
                form: form(review, unit)?,
                classification: own_classification,
            })
        })
        .collect::<Result<_>>()?;
    Ok(TextbookInputDraft {
        units,
        config: TextbookConfig {
            classification,
            units: records,
        },
        unit_scope,
    })
}

pub(super) fn resolve(
    manuscript: &Manuscript,
    review: &ManuscriptReview,
    units: &[EntryUnit],
    mut config: TextbookConfig,
) -> Result<TextbookConfig> {
    let per_record = uses_record_units(manuscript, &source_placements(review, units)?);
    if per_record {
        ensure!(
            config.classification.unit.trim().is_empty(),
            "文稿包含多个单元，请按记录设置教材单元"
        );
    }
    let mut requested = HashMap::new();
    for unit in std::mem::take(&mut config.units) {
        ensure!(
            requested.insert(unit.unit_id.clone(), unit).is_none(),
            "课文录入单元配置重复"
        );
    }
    for unit in units {
        let mut target = requested
            .remove(&unit.id)
            .with_context(|| format!("请配置「{}」", unit.title))?;
        ensure!(
            !per_record || target.classification.is_some(),
            "请为「{}」选择教材单元",
            unit.title,
        );
        target.form = form(review, unit)?;
        let book = target
            .classification
            .as_mut()
            .unwrap_or(&mut config.classification);
        for (label, value) in [
            ("中文名称", &mut target.name_zh),
            ("英文名称", &mut target.name_en),
            ("课时", &mut target.lesson),
            ("教材版本", &mut book.version),
            ("学段", &mut book.stage),
            ("年级", &mut book.grade),
            ("册别", &mut book.volume),
            ("教材单元", &mut book.unit),
        ] {
            *value = value.trim().to_owned();
            ensure!(!value.is_empty(), "「{}」的{label}尚未填写", unit.title);
            ensure!(
                !value.chars().any(char::is_control) && value.chars().count() <= 256,
                "「{}」的{label}需要填写不超过 256 字的单行文字",
                unit.title
            );
        }
        config.units.push(target);
    }
    ensure!(requested.is_empty(), "课文录入单元与当前文稿不一致");
    Ok(config)
}

fn form(review: &ManuscriptReview, unit: &EntryUnit) -> Result<TextbookForm> {
    let anchor = group_at_path(&review.groups, &unit.group_path).context("找不到课文单元")?;
    let category = unit
        .group_path
        .get(..2)
        .and_then(|path| group_at_path(&review.groups, path))
        .map_or(anchor.title.as_str(), |group| group.title.as_str());
    let selected: HashSet<_> = unit.segment_ids.iter().copied().collect();
    let filtered = super::filtered_group(review, &unit.segment_ids, &unit.title);
    let mut paragraphs = 0;
    let mut has_roles = false;
    fn visit(
        groups: &[wordtts_protocol::ReviewGroup],
        selected: &HashSet<u32>,
        paragraphs: &mut usize,
        has_roles: &mut bool,
    ) {
        for group in groups {
            for entry in &group.entries {
                if entry
                    .materials
                    .iter()
                    .any(|material| selected.contains(&material.segment_id))
                {
                    *paragraphs += 1;
                    *has_roles |= entry
                        .materials
                        .iter()
                        .any(|material| material.role.is_some());
                }
            }
            visit(&group.groups, selected, paragraphs, has_roles);
        }
    }
    visit(&filtered.groups, &selected, &mut paragraphs, &mut has_roles);
    Ok(
        if matches!(category, "句子跟读" | "对话跟读")
            || anchor
                .title
                .to_ascii_lowercase()
                .starts_with("conversation ")
            || has_roles
        {
            TextbookForm::RolePlay
        } else if matches!(category, "段落跟读" | "语篇跟读") && paragraphs > 1 {
            TextbookForm::Paragraph
        } else {
            TextbookForm::Synchronized
        },
    )
}

fn unit_article_title<'a>(review: &'a ManuscriptReview, unit: &EntryUnit) -> Option<&'a str> {
    let group = group_at_path(&review.groups, &unit.group_path)?;
    if group.title == "句子跟读" {
        return None;
    }
    let headings = group.entries.iter().filter_map(|entry| {
        let reading = entry.reading.as_ref()?;
        if reading.standalone_heading {
            Some(reading.text.as_str())
        } else {
            reading.heading.as_deref()
        }
    });
    let mut bilingual = headings.filter_map(|heading| Some((heading, bilingual_title(heading)?)));
    if let Some((heading, names)) = bilingual.next() {
        return bilingual
            .all(|(_, other)| names == other)
            .then_some(heading);
    }
    if group
        .title
        .to_ascii_lowercase()
        .starts_with("conversation ")
    {
        return None;
    }
    let reading = group.entries.first()?.reading.as_ref()?;
    if reading.standalone_heading {
        Some(&reading.text)
    } else {
        reading
            .heading
            .as_deref()
            .filter(|_| unit.group_path.len() > 2)
    }
}

fn paragraph_title_values(
    review: &ManuscriptReview,
    unit: &EntryUnit,
) -> Result<(Option<String>, Option<String>)> {
    let group = group_at_path(&review.groups, &unit.group_path).context("找不到课文段落结构")?;
    let selected: HashSet<_> = unit.segment_ids.iter().copied().collect();
    let mut pending = None;
    let mut first_item_title = None;
    let mut saw_first_item = false;
    let mut first_title = None;
    for (index, entry) in group.entries.iter().enumerate() {
        if entry.materials.is_empty()
            && let Some(reading) = &entry.reading
            && reading.standalone_heading
        {
            if index > 0 {
                pending = Some(reading.text.clone());
            }
            continue;
        }
        let pending_title = pending.take();
        let heading = entry
            .reading
            .as_ref()
            .and_then(|reading| reading.heading.as_deref())
            .filter(|heading| !heading.trim().eq_ignore_ascii_case(group.title.trim()))
            .map(str::to_owned);
        let title = heading
            .or(pending_title)
            .filter(|title| !title.trim().is_empty());
        let included = entry
            .materials
            .iter()
            .any(|material| selected.contains(&material.segment_id));
        if !included {
            continue;
        }
        if !saw_first_item {
            first_item_title = title.clone();
            saw_first_item = true;
        }
        if first_title.is_none() {
            first_title = title;
        }
    }
    Ok((first_title, first_item_title))
}

fn legacy_book_name_en(manuscript: &Manuscript) -> Option<String> {
    let filename = Path::new(&manuscript.filename)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(&manuscript.filename);
    let unit = LEGACY_UNIT_NAME.find(filename)?;
    let name = filename[unit.end()..]
        .trim_matches([' ', '-', '_', '—', '·'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!name.is_empty()).then_some(name)
}

fn join_name(base: &str, subgroup: &str) -> String {
    if base.is_empty() {
        subgroup.to_owned()
    } else {
        format!("{base} · {subgroup}")
    }
}

fn book_suggestions(manuscript: &Manuscript) -> TextbookClassification {
    let filename = Path::new(&manuscript.filename)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(&manuscript.filename);
    let sources = [filename, manuscript.title.as_str()];
    let version = [
        ("人教", "人教版"),
        ("外研", "外研版"),
        ("仁爱", "仁爱版"),
        ("译林", "译林版"),
        ("冀教", "冀教版"),
        ("北师大", "北师大版"),
        ("牛津", "牛津版"),
    ]
    .into_iter()
    .find_map(|(marker, label)| {
        sources
            .iter()
            .any(|source| source.contains(marker))
            .then_some(label)
    })
    .unwrap_or("");
    let placements: Vec<_> = sources
        .iter()
        .filter_map(|source| {
            GRADE.captures_iter(source).find(|capture| {
                source[capture.get(0).unwrap().end()..]
                    .chars()
                    .next()
                    .is_none_or(|next| !next.is_ascii_digit())
            })
        })
        .collect();
    let grade = placements.first().map_or("", |choice| grade_label(choice));
    let volume = placements
        .iter()
        .filter(|choice| grade_label(choice) == grade)
        .find_map(|choice| choice.name("volume"))
        .map_or("", |volume| {
            if volume.as_str() == "上" {
                "上册"
            } else {
                "下册"
            }
        });
    let unit = sources
        .into_iter()
        .find_map(unit_suggestion)
        .map_or_else(String::new, |(name, _)| name);
    TextbookClassification {
        version: version.to_owned(),
        stage: if grade.is_empty() {
            String::new()
        } else {
            "初中".into()
        },
        grade: grade.to_owned(),
        volume: volume.to_owned(),
        unit,
    }
}

fn grade_label(capture: &regex::Captures<'_>) -> &'static str {
    match &capture["grade"] {
        "7" | "七" => "七年级",
        "8" | "八" => "八年级",
        "9" | "九" => "九年级",
        _ => "",
    }
}

fn unit_suggestion(source: &str) -> Option<(String, Option<String>)> {
    for capture in UNIT.captures_iter(source) {
        let remainder = &source[capture.get(0)?.end()..];
        let full = capture["marker"].eq_ignore_ascii_case("unit");
        if remainder
            .chars()
            .next()
            .is_some_and(|next| next.is_ascii_digit() || (!full && next.is_ascii_alphanumeric()))
        {
            continue;
        }
        let number: u8 = capture["number"].parse().ok()?;
        let name = if capture.name("starter").is_some() {
            format!("Starter Unit {number}")
        } else {
            format!("Unit {number}")
        };
        let title = remainder
            .trim_matches([' ', '-', '_', '—', '·'])
            .trim_end_matches("课文跟读")
            .trim();
        return Some((name, has_english(title).then(|| title.to_owned())));
    }
    None
}

fn unit_name_from_heading(text: &str) -> Option<String> {
    if let Some(capture) = CHINESE_UNIT.captures(text) {
        let number = capture[1].parse::<u32>().ok()?;
        return Some(format!("Unit {number}"));
    }
    unit_suggestion(text).map(|(name, _)| name)
}

fn has_english(text: &str) -> bool {
    text.chars().any(|ch| ch.is_ascii_alphabetic())
}

fn has_chinese(text: &str) -> bool {
    text.chars()
        .any(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch))
}

#[cfg(test)]
fn chinese_title(title: &str) -> Option<&str> {
    let title = title.trim();
    bilingual_title(title)
        .map(|(chinese, _)| chinese)
        .or_else(|| (has_chinese(title) && !has_english(title)).then_some(title))
}

#[cfg(test)]
fn english_title(title: &str) -> Option<&str> {
    let title = title.trim();
    bilingual_title(title)
        .map(|(_, english)| english)
        .or_else(|| (has_english(title) && !has_chinese(title)).then_some(title))
}

fn bilingual_title(title: &str) -> Option<(&str, &str)> {
    let (left, right) = ["｜", " | ", " / "]
        .into_iter()
        .find_map(|separator| title.split_once(separator))?;
    let (left, right) = (left.trim(), right.trim());
    match (
        (has_chinese(left), has_english(left)),
        (has_chinese(right), has_english(right)),
    ) {
        ((true, false), (false, true)) => Some((left, right)),
        ((false, true), (true, false)) => Some((right, left)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::{ReviewEntry, ReviewGroup, ReviewKind, ReviewMaterial, SourceFormat};

    fn entry(id: u32, segment_id: u32) -> ReviewEntry {
        ReviewEntry {
            id,
            materials: vec![ReviewMaterial {
                segment_id,
                source: None,
                plays: None,
                part: None,
                sheet_column: None,
                role: None,
                question_prompt: false,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn preserves_intentionally_bilingual_titles_in_either_order() {
        for source in [
            "A Library at Sea｜海上的图书馆",
            "海上的图书馆 / A Library at Sea",
        ] {
            assert_eq!(chinese_title(source), Some("海上的图书馆"));
            assert_eq!(english_title(source), Some("A Library at Sea"));
        }
        assert_eq!(chinese_title("A Library at Sea（改编自航海故事）"), None);
        assert_eq!(
            english_title("Reading / Writing"),
            Some("Reading / Writing")
        );
    }

    #[test]
    fn uses_a_bilingual_heading_when_the_record_has_one_title() {
        let entry = |heading: &str| ReviewEntry {
            reading: Some(wordtts_protocol::ReviewReading {
                text: String::new(),
                heading: Some(heading.into()),
                standalone_heading: false,
            }),
            ..Default::default()
        };
        let mut review = ManuscriptReview::new(
            ReviewKind::Textbook,
            vec![ReviewGroup {
                groups: vec![ReviewGroup {
                    title: "段落跟读".into(),
                    entries: vec![entry("入冬前 / Before Winter")],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        );
        let unit = EntryUnit {
            id: "0/0".into(),
            title: "段落跟读".into(),
            group_path: vec![0, 0],
            question_id: None,
            segment_ids: Vec::new(),
        };
        assert_eq!(
            unit_article_title(&review, &unit),
            Some("入冬前 / Before Winter")
        );
        review.groups[0].groups[0]
            .entries
            .push(entry("春天的第一封信 / A Letter in Spring"));
        assert_eq!(unit_article_title(&review, &unit), None);
    }

    #[test]
    fn multi_unit_documents_keep_each_units_textbook_and_lesson() -> Result<()> {
        let review = ManuscriptReview::new(
            ReviewKind::Textbook,
            vec![
                ReviewGroup {
                    title: "Unit 5 / Understanding Idea".into(),
                    groups: vec![ReviewGroup {
                        title: "句子跟读".into(),
                        entries: vec![entry(1, 1)],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                ReviewGroup {
                    title: "Unit 6 / Understanding Idea".into(),
                    groups: vec![ReviewGroup {
                        title: "句子跟读".into(),
                        entries: vec![entry(2, 2)],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
        );
        let units = vec![
            EntryUnit {
                id: "0/0".into(),
                title: "Unit 5 / Understanding Idea / 句子跟读".into(),
                group_path: vec![0, 0],
                question_id: None,
                segment_ids: vec![1],
            },
            EntryUnit {
                id: "1/0".into(),
                title: "Unit 6 / Understanding Idea / 句子跟读".into(),
                group_path: vec![1, 0],
                question_id: None,
                segment_ids: vec![2],
            },
        ];
        let manuscript = Manuscript {
            filename: "课文跟读-人教版七上U5-U6.docx".into(),
            title: "课文跟读-人教版七上U5-U6".into(),
            format: SourceFormat::Docx,
            segments: Vec::new(),
            review: Some(review.clone()),
        };
        let draft = draft(&manuscript, &review, units.clone())?;
        let TextbookUnitScope::PerRecord { source_units } = &draft.unit_scope else {
            panic!("两个单元应分别配置");
        };
        assert_eq!(source_units["0/0"], "Unit 5");
        assert_eq!(source_units["1/0"], "Unit 6");
        let mut config = draft.config;
        assert!(config.classification.unit.is_empty());
        assert_eq!(config.classification.grade, "七年级");
        assert_eq!(config.classification.volume, "上册");
        assert_eq!(
            config.units[0].classification.as_ref().unwrap().unit,
            "Unit 5"
        );
        assert_eq!(
            config.units[1].classification.as_ref().unwrap().unit,
            "Unit 6"
        );
        assert_eq!(config.units[0].lesson, "Understanding Idea");
        // 旧版规则：没有文章标题时中文名取课时；英文名是「文件名书名 · 子组」，
        // 这份文件名没有英文书名，句子跟读也没有子组，英文名留空由用户补全。
        assert_eq!(config.units[0].name_zh, "Understanding Idea");
        assert_eq!(config.units[0].name_en, "");
        for unit in &mut config.units {
            unit.name_en = unit.lesson.clone();
        }
        assert_eq!(
            resolve(&manuscript, &review, &units, config.clone())?,
            config
        );

        let mut shared_unit = config.clone();
        shared_unit.classification.unit = "Unit 5".into();
        assert!(resolve(&manuscript, &review, &units, shared_unit).is_err());

        let mut incomplete = review;
        incomplete.groups[1].title = "Reading for writing".into();
        let draft = super::draft(&manuscript, &incomplete, units)?;
        let TextbookUnitScope::PerRecord { source_units } = &draft.unit_scope else {
            panic!("待识别的记录仍要保留独立单元");
        };
        assert_eq!(source_units.len(), 1);
        assert_eq!(
            draft.config.units[0].classification.as_ref().unwrap().unit,
            "Unit 5"
        );
        assert!(
            draft.config.units[1]
                .classification
                .as_ref()
                .unwrap()
                .unit
                .is_empty()
        );
        assert_eq!(draft.config.units[1].lesson, "Reading for writing");
        Ok(())
    }
}
