//! 平台教材列表行整理为目录路径：读取与运行平台一致的字段别名，展开
//! 嵌套的单元/课时，并按（精确 ID + 归一化显示名）去重。

use std::collections::HashSet;

use anyhow::{Result, ensure};
use serde_json::{Map, Value, json};
use wordtts_protocol::{TextbookCatalogChoice, TextbookCatalogPath};

const MAX_PATHS: usize = 50_000;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Level {
    Version,
    Stage,
    Grade,
    Volume,
    Unit,
    Lesson,
}

const LEVELS: [Level; 6] = [
    Level::Version,
    Level::Stage,
    Level::Grade,
    Level::Volume,
    Level::Unit,
    Level::Lesson,
];

impl Level {
    const fn name_aliases(self) -> &'static [&'static str] {
        match self {
            Self::Version => &[
                "versionName",
                "version_name",
                "editionName",
                "edition_name",
                "bookVersion",
                "book_version",
                "version",
                "edition",
                "pressName",
                "press_name",
                // 教材管理列表把版本显示名放在 name、版本 ID 放在 textBookNameId。
                "textBookName",
                "textbookName",
                "textbook_name",
                "name",
            ],
            Self::Stage => &[
                "stageName",
                "stage_name",
                "schoolStage",
                "school_stage",
                "stage",
            ],
            Self::Grade => &[
                "gradeName",
                "grade_name",
                "schoolGrade",
                "school_grade",
                "grade",
            ],
            Self::Volume => &[
                "volumeName",
                "volume_name",
                "bookVolume",
                "book_volume",
                "volume",
                "bookName",
                "book_name",
            ],
            Self::Unit => &[
                "unitName",
                "unit_name",
                "unit",
                "chapterName",
                "chapter_name",
                "chapter",
            ],
            Self::Lesson => &[
                "lessonName",
                "lesson_name",
                "lesson",
                "classHourName",
                "class_hour_name",
                "classHour",
                "class_hour",
                "sectionName",
                "section_name",
                "section",
            ],
        }
    }

    const fn id_aliases(self) -> &'static [&'static str] {
        match self {
            Self::Version => &[
                "versionId",
                "version_id",
                "editionId",
                "edition_id",
                "pressId",
                "press_id",
                "textBookNameId",
                "textbookNameId",
                "textbook_name_id",
            ],
            Self::Stage => &["stageId", "stage_id", "schoolStageId", "school_stage_id"],
            Self::Grade => &["gradeId", "grade_id", "schoolGradeId", "school_grade_id"],
            Self::Volume => &[
                "volumeId",
                "volume_id",
                "bookVolumeId",
                "book_volume_id",
                "bookId",
                "book_id",
            ],
            Self::Unit => &["unitId", "unit_id", "chapterId", "chapter_id"],
            Self::Lesson => &[
                "lessonId",
                "lesson_id",
                "classHourId",
                "class_hour_id",
                "sectionId",
                "section_id",
            ],
        }
    }
}

pub(super) fn normalize(rows: &[Value]) -> Result<Vec<TextbookCatalogPath>> {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for row in rows
        .iter()
        .filter_map(Value::as_object)
        .filter(|row| !off_shelf(row))
    {
        for directory_row in expand_directory_row(row) {
            let path = path_from_row(&directory_row);
            let Some(fingerprint) = fingerprint(&path) else {
                continue;
            };
            if seen.insert(fingerprint) {
                ensure!(
                    paths.len() < MAX_PATHS,
                    "教材目录超过 {MAX_PATHS} 条完整路径"
                );
                paths.push(path);
            }
        }
    }
    Ok(paths)
}

pub(super) fn all_off_shelf(rows: &[Value]) -> bool {
    !rows.is_empty()
        && rows
            .iter()
            .all(|row| row.as_object().is_some_and(off_shelf))
}

fn off_shelf(row: &Map<String, Value>) -> bool {
    row.get("status").is_some_and(|status| {
        status.as_i64() == Some(0) || status.as_str().is_some_and(|value| value.trim() == "0")
    }) || row
        .get("statusName")
        .and_then(Value::as_str)
        .is_some_and(|value| value.trim() == "下架")
}

fn fingerprint(path: &TextbookCatalogPath) -> Option<Vec<(String, String)>> {
    let parts = LEVELS
        .iter()
        .map(|level| match choice(path, *level) {
            Some(choice) => (choice.id.clone(), normal_key(&choice.label)),
            None => (String::new(), String::new()),
        })
        .collect::<Vec<_>>();
    LEVELS
        .iter()
        .any(|level| choice(path, *level).is_some())
        .then_some(parts)
}

fn path_from_row(row: &Map<String, Value>) -> TextbookCatalogPath {
    TextbookCatalogPath {
        version: choice_from_row(row, Level::Version),
        stage: choice_from_row(row, Level::Stage),
        grade: choice_from_row(row, Level::Grade),
        volume: choice_from_row(row, Level::Volume),
        unit: choice_from_row(row, Level::Unit),
        lesson: choice_from_row(row, Level::Lesson),
    }
}

fn choice(path: &TextbookCatalogPath, level: Level) -> Option<&TextbookCatalogChoice> {
    match level {
        Level::Version => path.version.as_ref(),
        Level::Stage => path.stage.as_ref(),
        Level::Grade => path.grade.as_ref(),
        Level::Volume => path.volume.as_ref(),
        Level::Unit => path.unit.as_ref(),
        Level::Lesson => path.lesson.as_ref(),
    }
}

fn choice_from_row(row: &Map<String, Value>, level: Level) -> Option<TextbookCatalogChoice> {
    let nested = level
        .name_aliases()
        .iter()
        .find_map(|alias| row.get(*alias).filter(|value| !is_blank(value)));
    let mut id = String::new();
    for alias in level.id_aliases() {
        if let Some(value) = row.get(*alias) {
            id = text_limit(value, 128);
            if !id.is_empty() {
                break;
            }
        }
    }
    let mut label = match nested {
        Some(Value::Object(map)) => {
            if id.is_empty() {
                id = mapping_id(map);
            }
            mapping_name(map)
        }
        Some(value) => text_limit(value, 256),
        None => String::new(),
    };
    if label.is_empty() || is_numeric_label(&label) {
        // 有些部署把 id/name 换了大小写，或把数字 id 放在 version 这类
        // 同名字段旁、把显示名放在 name 里；按规范化键名再找一遍。
        let normalized = row
            .iter()
            .map(|(key, value)| (normal_key(key), value))
            .collect::<std::collections::HashMap<_, _>>();
        label.clear();
        for alias in level.name_aliases() {
            let Some(value) = normalized
                .get(&normal_key(alias))
                .filter(|value| !is_blank(value))
            else {
                continue;
            };
            let (candidate_label, candidate_id) = match value {
                Value::Object(map) => (mapping_name(map), mapping_id(map)),
                scalar => (text_limit(scalar, 256), String::new()),
            };
            if !candidate_label.is_empty() && !is_numeric_label(&candidate_label) {
                label = candidate_label;
                if id.is_empty() {
                    id = candidate_id;
                }
                break;
            }
        }
    }
    if label.is_empty() || is_numeric_label(&label) {
        return None;
    }
    Some(TextbookCatalogChoice {
        id: if id.is_empty() { label.clone() } else { id },
        label,
    })
}

fn expand_directory_row(row: &Map<String, Value>) -> Vec<Map<String, Value>> {
    let Some(units) = first_array(row, &["units", "unitList", "unit_list"]) else {
        return vec![row.clone()];
    };
    if units.is_empty() {
        return vec![row.clone()];
    }
    let mut expanded = Vec::new();
    for unit in units.iter().filter(|unit| unit.is_object()) {
        let Some(unit_row) = unit.as_object() else {
            continue;
        };
        if off_shelf(unit_row) {
            continue;
        }
        let unit_name = first_text(
            unit_row,
            &[
                "unit",
                "unitName",
                "unit_name",
                "chapter",
                "chapterName",
                "name",
                "title",
            ],
        );
        if unit_name.is_empty() {
            continue;
        }
        let unit_id = unit_row
            .get("id")
            .map(|value| text_limit(value, 128))
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| unit_name.clone());
        let mut inherited = row.clone();
        inherited.insert("unit".to_owned(), json!({"id": unit_id, "name": unit_name}));
        let Some(lessons) = first_array(
            unit_row,
            &[
                "classHours",
                "class_hours",
                "lessons",
                "lessonList",
                "lesson_list",
            ],
        ) else {
            expanded.push(inherited);
            continue;
        };
        if lessons.is_empty() {
            expanded.push(inherited);
            continue;
        }
        for lesson in lessons.iter().filter(|lesson| lesson.is_object()) {
            let Some(lesson_row) = lesson.as_object() else {
                continue;
            };
            if off_shelf(lesson_row) {
                continue;
            }
            let lesson_name = first_text(
                lesson_row,
                &[
                    "name",
                    "lesson",
                    "lessonName",
                    "lesson_name",
                    "classHour",
                    "classHourName",
                    "title",
                ],
            );
            if lesson_name.is_empty() {
                continue;
            }
            let lesson_id = lesson_row
                .get("id")
                .map(|value| text_limit(value, 128))
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| lesson_name.clone());
            let mut leaf = inherited.clone();
            leaf.insert(
                "lesson".to_owned(),
                json!({"id": lesson_id, "name": lesson_name}),
            );
            expanded.push(leaf);
        }
    }
    if expanded.is_empty() {
        vec![row.clone()]
    } else {
        expanded
    }
}

fn first_array<'a>(row: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Vec<Value>> {
    keys.iter()
        .find_map(|key| row.get(*key).and_then(Value::as_array))
}

fn first_text(row: &Map<String, Value>, keys: &[&str]) -> String {
    for key in keys {
        let Some(value) = row.get(*key) else {
            continue;
        };
        let text = text_limit(value, 256);
        if !text.is_empty() {
            return text;
        }
    }
    String::new()
}

fn mapping_name(map: &Map<String, Value>) -> String {
    for key in ["name", "label", "text", "title", "value", "dictName"] {
        let Some(value) = map.get(key) else {
            continue;
        };
        let name = text_limit(value, 256);
        if !name.is_empty() && !is_numeric_label(&name) {
            return name;
        }
    }
    String::new()
}

fn mapping_id(map: &Map<String, Value>) -> String {
    for key in ["id", "value", "key", "code"] {
        let Some(value) = map.get(key) else {
            continue;
        };
        let id = text_limit(value, 128);
        if !id.is_empty() {
            return id;
        }
    }
    String::new()
}

fn text_limit(value: &Value, limit: usize) -> String {
    let text = match value {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(number) if number.as_f64() != Some(0.0) => number.to_string(),
        _ => String::new(),
    };
    text.chars().take(limit).collect()
}

fn is_blank(value: &Value) -> bool {
    value.is_null() || value.as_str() == Some("")
}

fn is_numeric_label(text: &str) -> bool {
    !text.is_empty() && text.chars().all(char::is_numeric)
}

fn normal_key(text: &str) -> String {
    text.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
