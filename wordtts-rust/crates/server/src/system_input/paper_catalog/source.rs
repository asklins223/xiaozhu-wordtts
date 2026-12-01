//! 平台模板列表行整理为目录项：读取与运行平台一致的字段别名，保留真实
//! 模板 ID、适用范围、启用状态和试卷可用题型，并按模板标识去重。

use std::collections::{HashMap, HashSet};

use anyhow::{Result, ensure};
use serde_json::{Map, Value};
use wordtts_protocol::{PaperCategory, PaperChoice, PaperTemplate};

const MAX_TEMPLATES: usize = 20_000;
const DISABLED_VALUES: [&str; 9] = [
    "0",
    "false",
    "disabled",
    "disable",
    "inactive",
    "off",
    "停用",
    "禁用",
    "已停用",
];

const TEMPLATE_NAME_ALIASES: &[&str] = &[
    "templateName",
    "template_name",
    "paperTemplateName",
    "paper_template_name",
    "questionTypeTemplateName",
    "question_type_template_name",
    "name",
    "title",
];
const TEMPLATE_ID_ALIASES: &[&str] = &[
    "platform_template_id",
    "platformTemplateId",
    "templateId",
    "template_id",
    "paperTemplateId",
    "paper_template_id",
    "questionTypeTemplateId",
    "question_type_template_id",
    "id",
];
const ENABLED_ALIASES: &[&str] = &[
    "enabled",
    "isEnabled",
    "is_enabled",
    "status",
    "state",
    "enableStatus",
];
const QUESTION_TYPE_ALIASES: &[&str] = &[
    "questionTypes",
    "question_types",
    "questionTypeList",
    "question_type_list",
    "questionTypeVoList",
    "question_type_vo_list",
    "questionTypeNameList",
    "includeQuestionTypes",
    "include_question_types",
    "containedQuestionTypes",
    "questionTypeNames",
    "question_type_names",
];

pub(super) fn normalize(
    question_rows: &[Value],
    paper_rows: &[Value],
) -> Result<Vec<PaperTemplate>> {
    let mut templates = Vec::new();
    for (category, rows) in [
        (PaperCategory::QuestionPractice, question_rows),
        (PaperCategory::ListeningExam, paper_rows),
    ] {
        let mut seen = HashSet::new();
        for row in rows.iter().filter_map(Value::as_object) {
            let Some((key, template)) = template_from_row(row, category) else {
                continue;
            };
            if !seen.insert(key) {
                continue;
            }
            ensure!(
                templates.len() < MAX_TEMPLATES,
                "平台模板目录超过 {MAX_TEMPLATES} 个模板"
            );
            templates.push(template);
        }
    }
    Ok(templates)
}

fn template_from_row(
    row: &Map<String, Value>,
    category: PaperCategory,
) -> Option<(String, PaperTemplate)> {
    let row = Row::new(row);
    let label = {
        let value = row.first(TEMPLATE_NAME_ALIASES)?;
        match value {
            Value::Object(map) => mapping_name(map),
            value => text(value, 256),
        }
    };
    if label.is_empty() {
        return None;
    }
    let id = row
        .first(TEMPLATE_ID_ALIASES)
        .map(|value| text(value, 128))
        .unwrap_or_default();
    let key = if id.is_empty() {
        normal_key(&label)
    } else {
        id.clone()
    };
    let mut template = PaperTemplate {
        choice: PaperChoice {
            id: if id.is_empty() { label.clone() } else { id },
            label,
        },
        category,
        enabled: enabled(&row),
        province: scope(&row, Scope::Province),
        city: scope(&row, Scope::City),
        stage: scope(&row, Scope::Stage),
        grade: scope(&row, Scope::Grade),
        question_types: Vec::new(),
    };
    if category == PaperCategory::ListeningExam {
        template.question_types = question_types(&row);
    }
    Some((key, template))
}

/// 行字段读取：先按原始键名，再按忽略大小写与分隔符的键名兜底。
struct Row<'a> {
    raw: &'a Map<String, Value>,
    normalized: HashMap<String, &'a Value>,
}

impl<'a> Row<'a> {
    fn new(raw: &'a Map<String, Value>) -> Self {
        let normalized = raw
            .iter()
            .map(|(key, value)| (normal_key(key), value))
            .collect();
        Self { raw, normalized }
    }

    fn first(&self, aliases: &[&str]) -> Option<&'a Value> {
        for alias in aliases {
            if let Some(value) = self.raw.get(*alias).filter(|value| !is_blank(value)) {
                return Some(value);
            }
        }
        aliases.iter().find_map(|alias| {
            self.normalized
                .get(&normal_key(alias))
                .filter(|value| !is_blank(value))
                .copied()
        })
    }
}

#[derive(Clone, Copy)]
enum Scope {
    Province,
    City,
    Stage,
    Grade,
}

impl Scope {
    const fn name_aliases(self) -> &'static [&'static str] {
        match self {
            Self::Province => &[
                "provinceName",
                "province_name",
                "province",
                "provinceInfo",
                "province_info",
            ],
            Self::City => &["cityName", "city_name", "city", "cityInfo", "city_info"],
            Self::Stage => &[
                "stageName",
                "stage_name",
                "stage",
                "schoolStage",
                "school_stage",
                "periodName",
            ],
            Self::Grade => &[
                "gradeName",
                "grade_name",
                "grade",
                "schoolGrade",
                "school_grade",
            ],
        }
    }

    const fn id_aliases(self) -> &'static [&'static str] {
        match self {
            Self::Province => &["provinceId", "province_id", "provinceCode", "province_code"],
            Self::City => &["cityId", "city_id", "cityCode", "city_code"],
            Self::Stage => &[
                "stageId",
                "stage_id",
                "schoolStageId",
                "school_stage_id",
                "periodId",
            ],
            Self::Grade => &["gradeId", "grade_id", "schoolGradeId", "school_grade_id"],
        }
    }
}

/// 读取一级范围。真实列表可能只给 `provinceId`/`cityId`/`stageId`/`gradeId`
/// 而没有名称，或名称只是数字：此时保留稳定 ID、标签留空，范围绝不能因此
/// 变成 `None`——`None` 表示平台确实没有给出这一级范围，桌面会按全局处理，
/// 把模板推荐到别的省市。只有名称、没有 ID 时用名称作 ID。
fn scope(row: &Row<'_>, scope: Scope) -> Option<PaperChoice> {
    let mut id = match row.first(scope.id_aliases()) {
        Some(Value::Object(map)) => mapping_id(map),
        Some(value) => text(value, 128),
        None => String::new(),
    };
    let mut label = String::new();
    match row.first(scope.name_aliases()) {
        Some(Value::Object(map)) => {
            if id.is_empty() {
                id = mapping_id(map);
            }
            label = mapping_name(map);
        }
        Some(value) => {
            let name = text(value, 256);
            if is_numeric_label(&name) {
                // 纯数字名称不可靠，更像放错字段的 ID；有正式 ID 时忽略它。
                if id.is_empty() {
                    id = name;
                }
            } else {
                label = name;
            }
        }
        None => {}
    }
    if is_numeric_label(&label) {
        if id.is_empty() {
            id = std::mem::take(&mut label);
        } else {
            label.clear();
        }
    }
    if id.is_empty() && label.is_empty() {
        return None;
    }
    if id.is_empty() {
        id = label.clone();
    }
    Some(PaperChoice { id, label })
}

fn enabled(row: &Row<'_>) -> bool {
    let Some(value) = row.first(ENABLED_ALIASES) else {
        return true;
    };
    match value {
        Value::Bool(flag) => *flag,
        // 当前平台列表用 1=启用、0=停用。
        Value::Number(number) => number.as_f64() != Some(0.0),
        value => !DISABLED_VALUES.contains(&normal_key(&text(value, 64)).as_str()),
    }
}

fn question_types(row: &Row<'_>) -> Vec<PaperChoice> {
    let Some(raw) = row.first(QUESTION_TYPE_ALIASES) else {
        return Vec::new();
    };
    let values = match raw {
        Value::String(text) => text
            .replace('，', ",")
            .split(',')
            .map(|part| Value::String(part.trim().to_owned()))
            .collect::<Vec<_>>(),
        Value::Array(values) => values.clone(),
        _ => return Vec::new(),
    };
    let mut choices = Vec::new();
    let mut seen = HashSet::new();
    for value in &values {
        let (label, id) = match value {
            Value::Object(map) => {
                let mut label = mapping_name(map);
                if label.is_empty() {
                    label = mapping_text(map, &["questionTypeName", "typeName"]);
                }
                let mut id = mapping_id(map);
                if id.is_empty() {
                    id = mapping_text(map, &["questionTypeId", "typeId"])
                        .chars()
                        .take(128)
                        .collect();
                }
                (label, id)
            }
            value => (text(value, 256), String::new()),
        };
        let key = normal_key(&label);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        choices.push(PaperChoice {
            id: if id.is_empty() { label.clone() } else { id },
            label,
        });
    }
    choices
}

fn mapping_name(map: &Map<String, Value>) -> String {
    mapping_text(
        map,
        &["name", "label", "text", "title", "dictLabel", "value"],
    )
}

fn mapping_id(map: &Map<String, Value>) -> String {
    mapping_text(map, &["id", "value", "key", "code"])
        .chars()
        .take(128)
        .collect()
}

fn mapping_text(map: &Map<String, Value>, aliases: &[&str]) -> String {
    for alias in aliases {
        let Some(value) = map.get(*alias) else {
            continue;
        };
        let text = text(value, 256);
        if !text.is_empty() {
            return text;
        }
    }
    String::new()
}

fn text(value: &Value, limit: usize) -> String {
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
