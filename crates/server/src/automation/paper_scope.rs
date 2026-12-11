//! Read the intended entry scope from the cover and explicit preamble declarations.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use wordtts_protocol::{Job, PaperOptions};

use super::{grade_mentions, grade_pattern, normalize_metadata, paper_field_value, paper_preamble};

const GRADE_FIELDS: &[&str] = &["年级", "适用年级", "录入年级", "考试年级"];
const REGION_FIELDS: &[&str] = &["考区", "适用考区", "录入地区", "考试地区", "来源地区"];

pub(super) enum Grade {
    Unspecified,
    Confirmed(&'static str),
    NeedsReview,
}

pub(super) enum Region<'a> {
    Unspecified,
    Declared(Vec<&'a str>),
    NeedsReview,
}

pub(super) fn grade(job: &Job) -> Grade {
    let metadata = [
        job.manuscript.filename.as_str(),
        job.manuscript.title.as_str(),
    ];
    if metadata.iter().any(|value| grade_range(value)) {
        return Grade::NeedsReview;
    }
    let mut grades: BTreeSet<_> = metadata.into_iter().flat_map(grade_mentions).collect();
    for line in paper_preamble(job) {
        if let Some(value) = paper_field_value(line, GRADE_FIELDS) {
            if uncertain(value) || grade_range(value) {
                return Grade::NeedsReview;
            }
            let value = normalize_metadata(value);
            if value.trim().parse::<u8>().is_ok() {
                grades.extend(grade_mentions(&format!("{value}年级")));
            } else {
                grades.extend(grade_mentions(&value));
            }
            continue;
        }
        let declared: BTreeSet<_> = clauses(line)
            .filter_map(prose_grade)
            .flat_map(grade_mentions)
            .collect();
        if (uncertain(line) || grade_range(line))
            && (!declared.is_empty()
                || (["年级", "适用通知", "考试安排", "录入单"]
                    .iter()
                    .any(|label| line.contains(label))
                    && !grade_mentions(line).is_empty()))
        {
            return Grade::NeedsReview;
        }
        grades.extend(declared);
    }
    match grades.len() {
        0 => Grade::Unspecified,
        1 => Grade::Confirmed(*grades.first().expect("one grade")),
        _ => Grade::NeedsReview,
    }
}

fn prose_grade(clause: &str) -> Option<&str> {
    static FORMAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:(?:(?:文稿|记录|试卷)?(?:外?封面|题头|卷头|抬头|页眉|页脚|考试安排(?:表)?|考试通知))",
            r"\s*(?:写(?:着|明)?|标(?:注|明)?(?:为|的是)?|注明|指向|是|为|[:：])?\s*",
            r"|(?:(?:本|该)(?:稿|卷|套|试卷))?\s*(?:供|面向|针对|适用(?:于)?)\s*)(?P<value>.+)$",
        )).unwrap()
    });
    static USE_DATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:本|该)(?:稿|卷|套|试卷)\s*(?P<value>.+?)(?:上|下)?学期(?:起|开始)(?:使用|用)$",
        )
        .unwrap()
    });
    let captures = FORMAL
        .captures(clause)
        .or_else(|| USE_DATE.captures(clause))?;
    let value = captures.name("value")?.as_str();
    let normalized = normalize_metadata(value);
    let start = normalized.trim_start().trim_start_matches(['第', '“', '"']);
    grade_pattern()
        .find(start)
        .is_some_and(|grade| grade.start() == 0)
        .then_some(value)
}

fn grade_range(value: &str) -> bool {
    static RANGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)(?:[一二三四五六七八九]|(?-u:\b)[0-9]{1,2})\s*[-–—~、/至到或和]\s*",
            r"(?:[一二三四五六七八九]|[0-9]{1,2})\s*(?:年级|[上下])",
            r"|\bg(?:rade\s+)?[0-9]{1,2}\s*[-–—~、/至到或和]\s*[0-9]{1,2}\b",
        ))
        .unwrap()
    });
    RANGE.is_match(&normalize_metadata(value))
}

pub(super) fn region<'a>(job: &'a Job, options: &PaperOptions) -> Region<'a> {
    let mut values = Vec::new();
    for line in paper_preamble(job) {
        if let Some(value) = paper_field_value(line, REGION_FIELDS) {
            if uncertain(value) {
                return Region::NeedsReview;
            }
            values.push(value);
            continue;
        }
        let mut previous_record = None;
        let stated = clauses(line)
            .filter_map(|clause| {
                let region =
                    prose_region(clause).or_else(|| recorded_region(previous_record?, clause));
                previous_record = authoritative_record(clause);
                region
            })
            .filter(|region| exact_city(region, options))
            .collect::<Vec<_>>();
        if !stated.is_empty() && uncertain(line) {
            return Region::NeedsReview;
        }
        values.extend(stated);
    }
    if values.is_empty() {
        Region::Unspecified
    } else {
        Region::Declared(values)
    }
}

fn prose_region(clause: &str) -> Option<&str> {
    static SCOPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)^(?:(?:本|该)(?:卷|份|套|稿|试卷)\s*(?:适用于|用于|投用(?:于)?)\s*",
            r"|(?:(?:本次|此次)\s*(?:发来|收到)?的?\s*)?(?:考区|录入地区|适用地区|适用城市|适用市|实际考试市)",
            r"(?:标示|注明)?\s*(?:是|为|[:：])\s*",
            r"|(?:(?:must|should)\s+be\s+)?filed\s+for\s+(?:the\s+)?schools\s+sitting\s+(?:it|the\s+(?:exam|assessment))\s+in\s+)",
            r"(?P<value>[\p{Han}\s]+)$",
        )).unwrap()
    });
    static REGISTERED_SCOPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:收卷|录入|考试)(?:登记(?:表|单)?|安排(?:表)?|通知(?:单)?)",
            r"\s*(?:已)?(?:写明|注明|标明|确认|登记)\s*(?P<value>[\p{Han}\s]+?)\s*",
            r"(?:作为|为|是)\s*(?:实际)?(?:考试城市|考试市|考区|考试地区|录入地区|适用城市)$",
        ))
        .unwrap()
    });
    let clause = clause
        .split_once([':', '：'])
        .filter(|(source, _)| {
            let source = source.trim();
            ["阅卷方案", "录入说明", "考试安排"]
                .iter()
                .any(|label| source.starts_with(label))
        })
        .map_or(clause, |(_, value)| value.trim());
    let captures = SCOPE
        .captures(clause)
        .or_else(|| REGISTERED_SCOPE.captures(clause))?;
    Some(captures.name("value")?.as_str().trim())
}

fn authoritative_record(clause: &str) -> Option<&str> {
    static AUTHORITY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:本|该)(?:卷|套|稿|试卷)(?:的)?\s*(?:启用地点|考试地区|录入地区|考区|实际考试市)",
            r"\s*以\s*(?P<record>校对页|录入单|考试安排表|收卷登记表|封面)\s*为准$",
        ))
        .unwrap()
    });
    Some(AUTHORITY.captures(clause)?.name("record")?.as_str())
}

fn recorded_region<'a>(record: &str, clause: &'a str) -> Option<&'a str> {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s*(?:填写(?:的是|为)?|填(?:的是|为)?|写(?:着|的是|明|为)?|注明(?:为)?|登记(?:为)?|[:：])\s*(?P<value>.+)$").unwrap()
    });
    let rest = clause.strip_prefix(record)?;
    Some(FIELD.captures(rest)?.name("value")?.as_str().trim())
}

fn exact_city(value: &str, options: &PaperOptions) -> bool {
    let value = value.split_whitespace().collect::<String>();
    options.provinces.iter().any(|province| {
        let city_value = value
            .strip_prefix(&province.choice.label)
            .filter(|suffix| !suffix.is_empty())
            .unwrap_or(&value);
        province.cities.iter().any(|city| {
            city_value
                .strip_prefix(&city.choice.label)
                .is_some_and(|suffix| {
                    suffix.is_empty()
                        || city
                            .districts
                            .iter()
                            .any(|district| district.label == suffix)
                })
        })
    })
}

fn clauses(line: &str) -> impl Iterator<Item = &str> {
    line.split(['。', '.', '；', ';', '，', ',']).map(str::trim)
}

fn uncertain(value: &str) -> bool {
    [
        "待定",
        "待确认",
        "未定",
        "未确认",
        "未确定",
        "未决定",
        "未核定",
        "尚无定论",
        "存疑",
        "备选",
        "仅供参考",
    ]
    .iter()
    .any(|marker| value.contains(marker))
}
