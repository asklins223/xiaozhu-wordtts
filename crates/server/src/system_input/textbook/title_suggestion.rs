use std::collections::BTreeSet;
use std::sync::LazyLock;

use axum::extract::{Path, State};
use axum::routing::post;
use axum::{Json, Router};
use regex::Regex;
use uuid::Uuid;
use wordtts_protocol::{
    Language, TextbookCatalogPath, TextbookTitleOrigin, TextbookTitleRequest,
    TextbookTitleSuggestion, lexue_label_key, textbook_lesson_key, textbook_unit_key,
};

use super::super::textbook_catalog::{self, titles};
use crate::error::ServiceError;
use crate::store::Store;
use crate::{ApiResult, StateData, automation, blocking};

pub(in crate::system_input) fn routes() -> Router<StateData> {
    Router::new().route("/jobs/{id}/system-input/textbook-title", post(suggest))
}

async fn suggest(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<TextbookTitleRequest>,
) -> ApiResult<Json<TextbookTitleSuggestion>> {
    blocking(move || {
        let store = &state.store;
        drop(automation::workflow::manual(store, id)?);
        let job = store.read(id)?;
        if job.version != request.expected_version {
            return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
        }
        if !super::super::textbook_draft(&job)?
            .config
            .units
            .iter()
            .any(|unit| unit.unit_id == request.unit_id)
        {
            return Err(ServiceError::invalid("找不到这篇课文"));
        }
        let suggestion = resolve(store, &request)?;
        automation::workflow::record_title_suggestion(store, id, &request, &suggestion)?;
        Ok(Json(suggestion))
    })
    .await
}

fn resolve(
    store: &Store,
    request: &TextbookTitleRequest,
) -> Result<TextbookTitleSuggestion, ServiceError> {
    let (source, language) = match (request.name_zh.trim(), request.name_en.trim()) {
        ("", original) => (original, Language::Chinese),
        (original, "") => (original, Language::English),
        _ => return Err(ServiceError::invalid("已有双语课名")),
    };
    let (prefix, body) = title_parts(source);
    if !valid_text(source)
        || !valid_text(body)
        || generic_title(body)
        || (!request.lesson.is_empty()
            && textbook_lesson_key(body) == textbook_lesson_key(&request.lesson))
        || !has_language(
            body,
            if language == Language::Chinese {
                Language::English
            } else {
                Language::Chinese
            },
        )
    {
        return Err(ServiceError::invalid("请先填写一个明确的中文或英文课名"));
    }

    if let (Some(catalog), Some(titles)) = (
        textbook_catalog::load(store).map_err(ServiceError::internal)?,
        titles::load(&store.root).map_err(ServiceError::internal)?,
    ) {
        let scopes: BTreeSet<_> = catalog
            .paths
            .iter()
            .filter_map(|path| scoped_ids(path, request))
            .collect();
        let book_count = scopes
            .iter()
            .map(|path| &path[..5])
            .collect::<BTreeSet<_>>()
            .len();
        if book_count > 1 {
            return Err(ServiceError::conflict("请先确认教材和单元，再查找课名"));
        }
        match titles.counterpart(scopes.into_iter(), source, language) {
            titles::PublishedTitleMatch::Exact(title) => {
                return Ok(TextbookTitleSuggestion {
                    title: title.into(),
                    language,
                    origin: TextbookTitleOrigin::Published,
                });
            }
            titles::PublishedTitleMatch::Ambiguous => {
                return Err(ServiceError::conflict("乐学已有多个译名，请按原教材确认"));
            }
            titles::PublishedTitleMatch::Missing => {}
        }
    }

    let translation = automation::local_model::translate(&store.root, body, language)?;
    let translation = translation.trim();
    let title = format!("{prefix}{translation}");
    if !valid_text(translation)
        || !valid_text(&title)
        || !has_language(translation, language)
        || numbers(body) != numbers(translation)
        || degenerate(translation)
    {
        return Err(ServiceError::conflict(
            "无法保留课名中的文字或编号，请手动填写译名",
        ));
    }
    Ok(TextbookTitleSuggestion {
        title,
        language,
        origin: TextbookTitleOrigin::LocalTranslation,
    })
}

fn scoped_ids<'a>(
    path: &'a TextbookCatalogPath,
    request: &TextbookTitleRequest,
) -> Option<[Option<&'a str>; 6]> {
    let book = &request.classification;
    let choices = [
        &path.version,
        &path.stage,
        &path.grade,
        &path.volume,
        &path.unit,
        &path.lesson,
    ];
    for (index, (value, choice)) in [
        &book.version,
        &book.stage,
        &book.grade,
        &book.volume,
        &book.unit,
        &request.lesson,
    ]
    .into_iter()
    .zip(choices)
    .enumerate()
    {
        let choice = choice.as_ref()?;
        if index == 5 && value.trim().is_empty() {
            continue;
        }
        let key = match index {
            4 => textbook_unit_key,
            5 => textbook_lesson_key,
            _ => lexue_label_key,
        };
        if value.trim().is_empty() || key(&choice.label) != key(value) {
            return None;
        }
    }
    Some(choices.map(|choice| choice.as_ref().map(|item| item.id.as_str())))
}

fn title_parts(title: &str) -> (&str, &str) {
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A(?:(?:Unit\s+\d+|Section\s+[A-Z]|Part\s+[A-Z0-9]+|Reading\s+Plus)\s*[-·:：|–—]\s*)+").unwrap()
    });
    title.split_at(PREFIX.find(title).map_or(0, |prefix| prefix.end()))
}

fn generic_title(title: &str) -> bool {
    static GENERIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A(?:(?:Unit|Section|Part|Text|Passage|Reading)(?:\s+(?:[0-9]+|[A-Z]))?|Reading\s+Plus|(?:课文|语篇|文章|段落|对话)(?:跟读|[0-9０-９一二三四五]*)|句子跟读)\z").unwrap()
    });
    GENERIC.is_match(title)
}

fn has_language(title: &str, language: Language) -> bool {
    let chinese = title
        .chars()
        .any(|c| ('\u{3400}'..='\u{9fff}').contains(&c));
    match language {
        Language::Chinese => chinese,
        Language::English => !chinese && title.chars().any(|c| c.is_ascii_alphabetic()),
    }
}

fn valid_text(text: &str) -> bool {
    !text.is_empty() && text.chars().count() <= 256 && !text.chars().any(char::is_control)
}

/// 小模型偶尔会把同一个字或词连续重复到失控，这类译稿不能当作参考。
fn degenerate(text: &str) -> bool {
    let mut run = 1;
    for pair in text.chars().collect::<Vec<_>>().windows(2) {
        run = if pair[0] == pair[1] { run + 1 } else { 1 };
        if run > 8 {
            return true;
        }
    }
    let words: Vec<_> = text.split_whitespace().collect();
    let mut run = 1;
    for pair in words.windows(2) {
        run = if pair[0] == pair[1] { run + 1 } else { 1 };
        if run > 3 {
            return true;
        }
    }
    false
}

fn numbers(title: &str) -> Vec<String> {
    static NUMBER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[0-9]+(?:[:./-][0-9]+)*").unwrap());
    let text: String = title
        .chars()
        .map(|ch| match ch {
            '！'..='～' => char::from_u32(ch as u32 - 0xfee0).unwrap_or(ch),
            _ => ch,
        })
        .collect();
    NUMBER
        .find_iter(&text)
        .map(|part| part.as_str().to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_runaway_repetition_in_translations() {
        assert!(!degenerate("The second Sunday of the pig"));
        assert!(!degenerate("从“不可能”到“我能行”"));
        assert!(degenerate(
            "The brave returner (adapted from Ernest S. S. S. S. S.)"
        ));
        assert!(degenerate("啊啊啊啊啊啊啊啊啊啊"));
    }
}
