use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use wordtts_protocol::{MAX_JSON_RESPONSE_BYTES, TextbookForm};

use crate::store::{read_json, write_json};

const CACHE_FILE: &str = "lexue-title-cache.json";

#[derive(Deserialize)]
struct Snapshot {
    source: String,
    method: String,
    endpoints: Endpoints,
}

#[derive(Deserialize)]
struct Endpoints {
    #[serde(rename = "text/page")]
    texts: TextList,
}

#[derive(Deserialize)]
struct TextList {
    reported_total: usize,
    complete: bool,
    records: Vec<TextRow>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TextRow {
    id: Id,
    text_book_name_id: Option<Id>,
    stage_id: Option<Id>,
    grade_id: Option<Id>,
    volume_id: Option<Id>,
    unit_id: Option<Id>,
    class_hour_id: Option<Id>,
    name: Option<String>,
    english_name: Option<String>,
    text_type_name: Option<String>,
    status: Option<u8>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Id {
    Integer(u64),
    Text(String),
}

impl Id {
    fn as_string(&self) -> String {
        match self {
            Self::Integer(id) => id.to_string(),
            Self::Text(id) => id.clone(),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct BilingualTitles {
    pairs: Vec<TitlePair>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    other_published_titles: Vec<TitlePair>,
    #[serde(default)]
    synced_at: u64,
}

pub(in crate::system_input) enum PublishedTitleMatch<'a> {
    Missing,
    Exact(&'a str),
    Ambiguous,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct TitlePair {
    scope: [String; 6],
    pub(crate) chinese: String,
    pub(crate) english: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) form: Option<TextbookForm>,
}

impl BilingualTitles {
    pub(crate) fn in_scope(&self, scope: [Option<&str>; 6]) -> impl Iterator<Item = &TitlePair> {
        self.pairs
            .iter()
            .chain(&self.other_published_titles)
            .filter(move |pair| {
                pair.scope
                    .iter()
                    .zip(scope)
                    .all(|(saved, active)| Some(saved.as_str()) == active)
            })
    }

    pub(crate) fn documents_heading(&self, scope: [Option<&str>; 6], heading: &str) -> bool {
        let heading = title_key(heading);
        heading.chars().any(char::is_alphabetic)
            && self.in_scope(scope).any(|entry| {
                title_key(&entry.chinese) == heading || title_key(&entry.english) == heading
            })
    }

    pub(crate) fn documents_title(
        &self,
        scope: [Option<&str>; 6],
        chinese: &str,
        english: &str,
    ) -> bool {
        let chinese = title_key(chinese);
        let english = title_key(english);
        (!chinese.is_empty() || !english.is_empty())
            && self.in_scope(scope).any(|entry| {
                (chinese.is_empty() || title_key(&entry.chinese) == chinese)
                    && (english.is_empty() || title_key(&entry.english) == english)
            })
    }

    pub(crate) fn complete_title<'a>(
        &'a self,
        scope: [Option<&str>; 6],
        chinese: &str,
        english: &str,
    ) -> Option<&'a str> {
        let (source, language) = match (chinese.trim().is_empty(), english.trim().is_empty()) {
            (true, false) => (english, wordtts_protocol::Language::Chinese),
            (false, true) => (chinese, wordtts_protocol::Language::English),
            _ => return None,
        };
        match self.counterpart(std::iter::once(scope), source, language) {
            PublishedTitleMatch::Exact(title) => Some(title),
            PublishedTitleMatch::Missing | PublishedTitleMatch::Ambiguous => None,
        }
    }

    pub(in crate::system_input) fn counterpart<'a, 'scope>(
        &'a self,
        scopes: impl Iterator<Item = [Option<&'scope str>; 6]>,
        source: &str,
        target: wordtts_protocol::Language,
    ) -> PublishedTitleMatch<'a> {
        let known = title_key(source);
        let mut candidates = BTreeMap::new();
        for pair in scopes
            .flat_map(|scope| self.in_scope(scope))
            .filter(|pair| pair.is_bilingual())
        {
            let (source, title) = if target == wordtts_protocol::Language::Chinese {
                (pair.english.as_str(), pair.chinese.as_str())
            } else {
                (pair.chinese.as_str(), pair.english.as_str())
            };
            if title_key(source) == known {
                candidates.entry(title_key(title)).or_insert(title);
            }
        }
        let mut candidates = candidates.into_values();
        match (candidates.next(), candidates.next()) {
            (None, _) => PublishedTitleMatch::Missing,
            (Some(title), None) => PublishedTitleMatch::Exact(title),
            (Some(_), Some(_)) => PublishedTitleMatch::Ambiguous,
        }
    }
}

impl TitlePair {
    pub(crate) fn is_bilingual(&self) -> bool {
        self.chinese.chars().any(chinese_char)
            && !self.english.chars().any(chinese_char)
            && self
                .english
                .chars()
                .any(|character| character.is_ascii_alphabetic())
    }
}

pub(crate) fn title_key(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .map(|character| match character {
            '‘' | '’' => '\'',
            '“' | '”' => '"',
            '‐' | '‑' => '-',
            '！'..='～' => char::from_u32(character as u32 - 0xfee0).unwrap_or(character),
            _ => character,
        })
        .flat_map(char::to_lowercase)
        .collect()
}

pub(crate) fn generic_title(title: &str) -> bool {
    static GENERIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A(?:(?:Unit|Section|Part|Text|Passage|Reading)(?:\s+(?:[0-9]+|[A-Z]))?|Reading\s+Plus|(?:课文|语篇|文章|段落|对话)(?:跟读|[0-9０-９一二三四五]*)|句子跟读)\z").unwrap()
    });
    GENERIC.is_match(title.trim())
}

fn clean_name(name: &str) -> bool {
    !name.trim().is_empty() && name.chars().count() <= 256 && !name.chars().any(char::is_control)
}

fn chinese_char(character: char) -> bool {
    ('\u{3400}'..='\u{9fff}').contains(&character)
}

fn title_pair(row: TextRow) -> Option<TitlePair> {
    if row.status != Some(1) {
        return None;
    }
    let chinese = row.name.filter(|name| clean_name(name)).unwrap_or_default();
    let english = row
        .english_name
        .filter(|name| clean_name(name))
        .unwrap_or_default();
    if chinese.is_empty() && english.is_empty() {
        return None;
    }
    let scope = [
        row.text_book_name_id?,
        row.stage_id?,
        row.grade_id?,
        row.volume_id?,
        row.unit_id?,
        row.class_hour_id?,
    ]
    .map(|id| id.as_string());
    if scope
        .iter()
        .any(|id| id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    Some(TitlePair {
        scope,
        chinese: chinese.trim().to_owned(),
        english: english.trim().to_owned(),
        form: [
            TextbookForm::Synchronized,
            TextbookForm::RolePlay,
            TextbookForm::Paragraph,
        ]
        .into_iter()
        .find(|form| row.text_type_name.as_deref() == Some(form.label())),
    })
}

pub(crate) fn import_snapshot(root: &Path, snapshot: &Path) -> Result<usize> {
    let mut bytes = Vec::new();
    File::open(snapshot)?
        .take(MAX_JSON_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_JSON_RESPONSE_BYTES,
        "乐学课文配置快照过大"
    );
    let snapshot: Snapshot = serde_json::from_slice(&bytes).context("无法读取乐学课文配置快照")?;
    let texts = snapshot.endpoints.texts;
    ensure!(
        snapshot.source == "https://api.lexuejun.cn/admin-api"
            && snapshot.method == "GET"
            && texts.complete
            && texts.reported_total == texts.records.len(),
        "乐学课文列表未读完，保留上次的课名缓存"
    );
    publish(root, texts.records)
}

pub(super) fn publish_rows(root: &Path, rows: Vec<serde_json::Value>) -> Result<usize> {
    let rows = rows
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<Vec<TextRow>, _>>()
        .context("乐学课名列表包含无法识别的记录")?;
    publish(root, rows)
}

fn publish(root: &Path, rows: Vec<TextRow>) -> Result<usize> {
    let unique = rows
        .iter()
        .map(|row| row.id.as_string())
        .collect::<HashSet<_>>();
    ensure!(unique.len() == rows.len(), "乐学课文列表包含重复记录");
    let (pairs, other_published_titles): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .filter_map(title_pair)
        .partition(TitlePair::is_bilingual);
    let count = pairs.len();
    ensure!(count > 0, "乐学课文列表没有可用的中英文课名");
    let catalog = BilingualTitles {
        pairs,
        other_published_titles,
        synced_at: crate::store::now(),
    };
    ensure!(
        serde_json::to_vec(&catalog)?.len() as u64 <= MAX_JSON_RESPONSE_BYTES,
        "乐学课名缓存超过本机可读取大小"
    );
    fs::create_dir_all(root)?;
    write_json(&root.join(CACHE_FILE), &catalog)?;
    Ok(count)
}

pub(super) fn is_recent(root: &Path) -> bool {
    const DAY: u64 = 24 * 60 * 60;
    let now = crate::store::now();
    load(root).ok().flatten().is_some_and(|catalog| {
        catalog.synced_at != 0
            && now
                .checked_sub(catalog.synced_at)
                .is_some_and(|age| age < DAY)
    })
}

pub(crate) fn load(root: &Path) -> Result<Option<BilingualTitles>> {
    let path = root.join(CACHE_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    read_json(&path).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn incomplete_download_preserves_cache_and_conflicting_titles_wait() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let file = root.join("snapshot.json");
        let row = |id, name, status| {
            json!({
                "id": id, "name": name, "englishName": "A Song for the Harbour", "status": status,
                "textBookNameId": "10", "stageId": 2, "gradeId": 8, "volumeId": 1,
                "unitId": "20", "classHourId": "30"
            })
        };
        let save = |complete, records: Vec<serde_json::Value>| -> Result<()> {
            write_json(
                &file,
                &json!({
                    "source":"https://api.lexuejun.cn/admin-api", "method":"GET",
                    "endpoints":{"text/page": {"complete":complete,"reported_total":records.len(),"records":records}}
                }),
            )
        };
        let scope = ["10", "2", "8", "1", "20", "30"].map(Some);
        let source_title = "A Song for the Harbour";
        save(
            true,
            vec![row("1", "港湾的一首歌", 1), row("2", "给港湾的歌", 0)],
        )?;
        assert_eq!(import_snapshot(root, &file)?, 1);
        save(false, vec![row("2", "另一首歌", 1)])?;
        assert!(import_snapshot(root, &file).is_err());
        assert_eq!(
            load(root)?.unwrap().complete_title(scope, "", source_title),
            Some("港湾的一首歌")
        );

        save(
            true,
            vec![row("1", "港湾的一首歌", 1), row("3", "献给港湾的歌", 1)],
        )?;
        assert_eq!(import_snapshot(root, &file)?, 2);
        assert_eq!(
            load(root)?.unwrap().complete_title(scope, "", source_title),
            None
        );
        Ok(())
    }
}
