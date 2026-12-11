use std::collections::BTreeSet;

use wordtts_protocol::{
    EntryUnit, Job, ReviewGroup, TextbookForm, TextbookInputDraft, TextbookUnitConfig,
    textbook_lesson_key,
};

use crate::system_input::textbook_catalog::titles::{
    BilingualTitles, TitlePair, generic_title, title_key,
};

#[derive(Default)]
pub(super) struct Names<'a> {
    pub(super) chinese: Option<&'a str>,
    pub(super) english: Option<&'a str>,
}

pub(super) fn suggest<'a>(
    titles: &'a BilingualTitles,
    scope: [Option<&str>; 6],
    job: &Job,
    source: &TextbookInputDraft,
    index: usize,
    current: &TextbookUnitConfig,
    placement_from_source: bool,
) -> Names<'a> {
    let chinese_empty = current.name_zh.trim().is_empty();
    let english_empty = current.name_en.trim().is_empty();
    if !chinese_empty && !english_empty {
        return Names::default();
    }
    let linked = placement_from_source
        .then(|| published_record(titles, scope, job, source, index, current.form))
        .flatten()
        .unwrap_or_default();
    if chinese_empty && english_empty {
        return linked;
    }
    if english_empty
        && let Some(title) = linked.english
        && ["-段落", "-语篇"]
            .iter()
            .any(|suffix| title.ends_with(suffix))
    {
        // A reviewed Chinese variant name can equal the base article name.
        // Keep its form-specific English title when only that field is blank.
        return Names {
            chinese: None,
            english: linked
                .chinese
                .is_some_and(|name| title_key(name) == title_key(&current.name_zh))
                .then_some(title),
        };
    }
    if let Some(title) = titles
        .complete_title(scope, &current.name_zh, &current.name_en)
        .filter(|title| !generic_title(title))
    {
        return if chinese_empty {
            Names {
                chinese: Some(title),
                english: None,
            }
        } else {
            Names {
                chinese: None,
                english: Some(title),
            }
        };
    }
    if chinese_empty
        && linked
            .english
            .is_some_and(|title| title_key(title) == title_key(&current.name_en))
    {
        return Names {
            chinese: linked.chinese,
            english: None,
        };
    }
    Names::default()
}

fn published_record<'a>(
    titles: &'a BilingualTitles,
    scope: [Option<&str>; 6],
    job: &Job,
    source: &TextbookInputDraft,
    index: usize,
    form: TextbookForm,
) -> Option<Names<'a>> {
    use TextbookForm::{Paragraph, RolePlay, Synchronized};
    let review = job.manuscript.review.as_ref()?;
    let unit = source.units.get(index)?;
    let [chapter_index, reading_index, ..] = unit.group_path.as_slice() else {
        return None;
    };
    let chapter = review.groups.get(*chapter_index)?;
    let reading = chapter.groups.get(*reading_index)?.title.as_str();
    let original = source.config.units.get(index)?;
    let original_lesson = textbook_lesson_key(&original.lesson);
    if original_lesson.is_empty() {
        return None;
    }
    let book = original
        .classification
        .as_ref()
        .unwrap_or(&source.config.classification);
    let related: Vec<_> = source
        .units
        .iter()
        .zip(&source.config.units)
        .filter(|(_, record)| {
            record
                .classification
                .as_ref()
                .unwrap_or(&source.config.classification)
                == book
                && textbook_lesson_key(&record.lesson) == original_lesson
        })
        .filter_map(|(unit, record)| {
            let [chapter, group, ..] = unit.group_path.as_slice() else {
                return None;
            };
            let group = review.groups.get(*chapter)?.groups.get(*group)?;
            Some((unit, record, group.title.as_str()))
        })
        .collect();
    let count = |kind| {
        related
            .iter()
            .filter(|(_, _, label)| *label == kind)
            .count()
    };
    let published: Vec<_> = titles.in_scope(scope).collect();
    if reading == "句子跟读"
        && count(reading) == 1
        && *reading_index == 0
        && let Some(heading) = chapter_heading(chapter, &review.paragraphs, &original_lesson)
        && let Some(row) = unique_name(published.iter().copied().filter(|row| {
            row.form.is_none_or(|published| published == form)
                && (title_key(&row.english) == heading || title_key(&row.chinese) == heading)
        }))
    {
        return Some(record_names(row));
    }

    // For a sole numbered section, the published chapter label and form must
    // agree with the source. The title must also be evidenced in its material.
    if form == Paragraph
        && related.len() == 1
        && original_lesson
            .strip_prefix("section")
            .is_some_and(|number| number.parse::<u16>().is_ok())
        && let Some(row) = unique_name(published.iter().copied().filter(|row| {
            row.form == Some(form) && textbook_lesson_key(&row.chinese) == original_lesson
        }))
        && non_generic_english(&row.english)
        && names_the_material(job, unit, &row.english)
    {
        return Some(record_names(row));
    }

    // Published variants retain the author's chapter heading as their name
    // field and identify the reading kind in the English title. Use both links
    // and the actual platform form.
    let variants = |form, suffix: &'static str| {
        let lesson = &original_lesson;
        published.iter().copied().filter(move |row| {
            row.form == Some(form)
                && &textbook_lesson_key(&row.chinese) == lesson
                && variant_stem(row, suffix).is_some()
        })
    };
    match (reading, form) {
        ("段落跟读", Synchronized) if count(reading) == 1 => {
            let row = unique_name(variants(Synchronized, "-段落"))?;
            return Some(variant_names(&published, row, "-段落", &original_lesson));
        }
        ("语篇跟读", Paragraph) => {
            if let Some(row) = unique_name(variants(Paragraph, "-语篇")) {
                let stem = variant_stem(row, "-语篇")?;
                let same_article = || -> Option<()> {
                    let paragraph = unique_name(variants(Synchronized, "-段落"))?;
                    if title_key(variant_stem(paragraph, "-段落")?) != title_key(stem) {
                        return None;
                    }
                    let mut references = related.iter().filter(|(_, record, label)| {
                        *label == "段落跟读" && record.form == Synchronized
                    });
                    let (reference, _, _) = references.next()?;
                    let mut named = related
                        .iter()
                        .filter(|(_, _, label)| *label == reading)
                        .filter(|(peer, _, _)| contains_title(job, peer, stem));
                    // A passing mention of the title is insufficient. The
                    // selected passage also shares text with its short version.
                    (references.next().is_none()
                        && named.next().is_some_and(|(peer, _, _)| peer.id == unit.id)
                        && named.next().is_none()
                        && shares_passage(job, reference, unit))
                    .then_some(())
                };
                if count(reading) == 1 || same_article().is_some() {
                    return Some(variant_names(&published, row, "-语篇", &original_lesson));
                }
            }
        }
        ("句子跟读", RolePlay)
            if count(reading) == 1 && count("段落跟读") > 0 && count("语篇跟读") > 0 =>
        {
            // A unique bilingual title is tied to this chapter only when both
            // named variants point to that same article.
            let paragraph = unique_name(variants(Synchronized, "-段落"))?;
            let discourse = unique_name(variants(Paragraph, "-语篇"))?;
            let title = title_key(variant_stem(paragraph, "-段落")?);
            if variant_stem(discourse, "-语篇").map(title_key).as_ref() != Some(&title) {
                return None;
            }
            return unique_name(published.iter().copied().filter(|row| {
                row.form == Some(RolePlay) && row.is_bilingual() && title_key(&row.english) == title
            }))
            .map(record_names);
        }
        _ => {}
    }

    // Numbered lessons can label the same passage as 段落跟读 or 语篇跟读.
    // Check the source sentences also occur verbatim in the passage, and
    // require the two published titles to name that same passage.
    if original_lesson
        .strip_prefix("section")?
        .parse::<u16>()
        .is_err()
    {
        return None;
    }
    let [sentences, passage] = related.as_slice() else {
        return None;
    };
    if sentences.2 != "句子跟读"
        || sentences.1.form != RolePlay
        || !matches!(passage.2, "段落跟读" | "语篇跟读")
        || passage.1.form != Paragraph
        || sentences.0.group_path.first() != passage.0.group_path.first()
        || !passage.1.name_en.is_empty()
        || !passage.1.name_zh.is_empty()
    {
        return None;
    }
    let article = unique_name(published.iter().copied().filter(|row| {
        row.form == Some(RolePlay) && row.is_bilingual() && non_generic_english(&row.english)
    }))?;
    let formatted = unique_name(published.iter().copied().filter(|row| {
        row.form == Some(Paragraph)
            && variant_stem(row, "-语篇")
                .is_some_and(|stem| title_key(stem) == title_key(&article.english))
    }))?;
    if !contains_title(job, passage.0, &article.english)
        || !overlapping_sentences(job, sentences.0, passage.0)
    {
        return None;
    }
    Some(if unit.id == sentences.0.id {
        record_names(article)
    } else {
        variant_names(&published, formatted, "-语篇", &original_lesson)
    })
}

fn english_words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

fn material_words(job: &Job, unit: &EntryUnit) -> Vec<Vec<String>> {
    job.manuscript
        .segments
        .iter()
        .filter(|segment| unit.segment_ids.contains(&segment.id))
        .map(|segment| english_words(&segment.text))
        .collect()
}

fn occurs_in(contents: &[Vec<String>], phrase: &[String]) -> bool {
    phrase.len() >= 2
        && contents
            .iter()
            .any(|text| text.windows(phrase.len()).any(|words| words == phrase))
}

fn contains_title(job: &Job, unit: &EntryUnit, title: &str) -> bool {
    let contents = material_words(job, unit);
    let full = english_words(title);
    if occurs_in(&contents, &full)
        || (full.first().is_some_and(|word| word == "the") && occurs_in(&contents, &full[1..]))
    {
        return true;
    }
    title.split_once(':').is_some_and(|(subject, subtitle)| {
        let mut phrase = english_words(subject);
        phrase.push("is".into());
        phrase.extend(english_words(subtitle));
        occurs_in(&contents, &phrase)
    })
}

fn overlapping_sentences(job: &Job, sentences: &EntryUnit, passage: &EntryUnit) -> bool {
    let passage = material_words(job, passage);
    material_words(job, sentences)
        .into_iter()
        .filter(|sentence| sentence.len() >= 5 && occurs_in(&passage, sentence))
        .collect::<BTreeSet<_>>()
        .len()
        >= 3
}

fn shares_passage(job: &Job, short: &EntryUnit, long: &EntryUnit) -> bool {
    let long = material_words(job, long);
    material_words(job, short)
        .iter()
        .flat_map(|sentence| sentence.windows(8))
        .any(|phrase| occurs_in(&long, phrase))
}

fn names_the_material(job: &Job, unit: &EntryUnit, title: &str) -> bool {
    let contents = material_words(job, unit);
    if occurs_in(&contents, &english_words(title)) {
        return true;
    }
    let Some((subject, subtitle)) = title.split_once(':') else {
        return false;
    };
    let subject = english_words(subject);
    let mut anchors = english_words(subtitle);
    anchors.sort_unstable();
    anchors.dedup();
    !subject.is_empty()
        && contents
            .first()
            .is_some_and(|text| text.starts_with(&subject))
        && anchors
            .iter()
            .filter(|word| word.len() >= 5 && contents.iter().any(|text| text.contains(word)))
            .take(2)
            .count()
            == 2
}

fn chapter_heading(
    chapter: &ReviewGroup,
    paragraphs: &[wordtts_protocol::ReviewParagraph],
    lesson: &str,
) -> Option<String> {
    let first = chapter.source?.first;
    let last = chapter.groups.first()?.source?.first;
    let mut names = paragraphs
        .iter()
        .filter(|p| first <= p.number && p.number < last && !p.table)
        .map(|p| p.text.trim().trim_end_matches([':', '：']).trim())
        .filter(|value| {
            !value.is_empty()
                && !generic_title(value)
                && textbook_lesson_key(value) != lesson
                && *value == value.lines().next().unwrap_or_default()
                && value.chars().count() <= 256
        });
    let name = names.next()?;
    names.next().is_none().then(|| title_key(name))
}

fn unique_name<'a>(mut matches: impl Iterator<Item = &'a TitlePair>) -> Option<&'a TitlePair> {
    let first = matches.next()?;
    matches
        .all(|other| {
            title_key(&first.chinese) == title_key(&other.chinese)
                && title_key(&first.english) == title_key(&other.english)
        })
        .then_some(first)
}

fn variant_stem<'a>(row: &'a TitlePair, suffix: &str) -> Option<&'a str> {
    let stem = row.english.strip_suffix(suffix)?.trim();
    non_generic_english(stem).then_some(stem)
}

fn variant_names<'a>(
    published: &[&'a TitlePair],
    variant: &'a TitlePair,
    suffix: &str,
    lesson: &str,
) -> Names<'a> {
    let english = title_key(&variant.english);
    let chinese_names = |english| {
        published
            .iter()
            .copied()
            .filter(move |row| {
                title_key(&row.english) == english
                    && row.chinese.chars().any(chinese_char)
                    && !generic_title(&row.chinese)
                    && textbook_lesson_key(&row.chinese) != lesson
            })
            .map(|row| row.chinese.as_str())
    };
    let mut names = chinese_names(english);
    // Prefer an explicit translation for this form. If it is absent, keep
    // the published English variant and use the unique base article title.
    let chinese = match names.next() {
        Some(first) => names
            .all(|other| title_key(first) == title_key(other))
            .then_some(first),
        None => variant_stem(variant, suffix).and_then(|stem| {
            let mut names = chinese_names(title_key(stem));
            let first = names.next()?;
            names
                .all(|other| title_key(first) == title_key(other))
                .then_some(first)
        }),
    };
    Names {
        chinese,
        english: Some(&variant.english),
    }
}

fn record_names(row: &TitlePair) -> Names<'_> {
    Names {
        chinese: (row.chinese.chars().any(chinese_char) && !generic_title(&row.chinese))
            .then_some(row.chinese.as_str()),
        english: non_generic_english(&row.english).then_some(row.english.as_str()),
    }
}

fn non_generic_english(title: &str) -> bool {
    title.chars().any(|c| c.is_ascii_alphabetic())
        && !title.chars().any(chinese_char)
        && !generic_title(title)
}

fn chinese_char(c: char) -> bool {
    ('\u{3400}'..='\u{9fff}').contains(&c)
}
