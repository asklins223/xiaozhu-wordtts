use anyhow::Result;
use serde_json::json;
use uuid::Uuid;
use wordtts_protocol::{
    AudioClip, Language, Manuscript, ManuscriptReview, PaperSection, PaperTemplate, ReviewEntry,
    ReviewGroup, ReviewKind, ReviewMaterial, ReviewParagraph, ReviewReading, Segment, SourceFormat,
    Stage, TextbookCatalogChoice, VoiceSettings,
};

use super::*;
use crate::system_input::{paper_options, textbook_catalog::titles};

fn job(title: &str, kind: ReviewKind, groups: Vec<ReviewGroup>) -> Job {
    Job {
        id: Uuid::new_v4(),
        created_at: 0,
        version: 1,
        stage: Stage::Accepted,
        archived: false,
        manuscript: Manuscript {
            filename: format!("{title}.docx"),
            title: title.into(),
            format: SourceFormat::Docx,
            review: Some(ManuscriptReview::new(kind, groups)),
            segments: vec![Segment {
                id: 1,
                location: "p1".into(),
                text: "Sample text.".into(),
                language: Language::English,
                kind: Default::default(),
                included: true,
                filename_stem: None,
                voice_role: None,
                script: Vec::new(),
            }],
        },
        settings: VoiceSettings::default(),
        voice_snapshot: Vec::new(),
        generation: 1,
        generation_paused: false,
        generation_stopped: false,
        audio: vec![AudioClip {
            segment_id: 1,
            duration_ms: 100,
            bytes: 100,
            peaks: Vec::new(),
            format: Default::default(),
            sha256: None,
            voices: Vec::new(),
        }],
        error: None,
    }
}

fn paper_choice(id: &str, label: &str) -> PaperChoice {
    PaperChoice {
        id: id.into(),
        label: label.into(),
    }
}

#[test]
fn only_fills_districts_attached_to_the_selected_city() -> Result<()> {
    let options = paper_options::options()?;
    let mut province = blank_paper();
    paper_region::suggest(
        &mut province,
        options,
        &["2028年吉林省九年级英语"],
        true,
        None,
        true,
    );
    assert_eq!(province.province_label, "吉林省");
    assert!(province.city_id.is_empty());

    let mut exact = blank_paper();
    paper_region::suggest(
        &mut exact,
        options,
        &["2028年吉林省长春市南关区八年级英语听说测试"],
        true,
        None,
        true,
    );
    assert_eq!(exact.city_label, "长春市");
    assert_eq!(exact.district_labels, ["南关区"]);

    let mut manual = blank_paper();
    paper_region::suggest(
        &mut manual,
        options,
        &["2028年吉林省长春市南关区八年级英语听说测试"],
        true,
        None,
        false,
    );
    assert_eq!(manual.city_label, "长春市");
    assert!(manual.district_ids.is_empty());

    let mut ambiguous = blank_paper();
    paper_region::suggest(
        &mut ambiguous,
        options,
        &["广东省广州市天河区、广州市越秀区听说测试题"],
        true,
        None,
        true,
    );
    assert_eq!(ambiguous.city_label, "广州市");
    assert!(ambiguous.district_ids.is_empty());
    Ok(())
}

#[test]
fn whole_paper_duration_requires_explicit_evidence_or_a_saved_value() -> Result<()> {
    let mut source = job("2028年八年级英语听说测试", ReviewKind::Paper, Vec::new());
    assert_eq!(declared_duration(&source), None);
    source.manuscript.title.push_str("（考试时间：３５分钟）");
    assert_eq!(declared_duration(&source), Some(35));
    let options = paper_options::options()?;
    let result = paper(&source, None, true, options, None, None).unwrap();
    let SystemInputConfig::Paper(mut config) = result.config else {
        panic!("expected paper");
    };
    assert_eq!(config.answer_time_minutes, 35);
    config.answer_time_minutes = 30;
    let result = paper(
        &source,
        Some(SystemInputConfig::Paper(config)),
        true,
        options,
        None,
        None,
    )
    .unwrap();
    let SystemInputConfig::Paper(config) = result.config else {
        panic!("expected paper");
    };
    assert_eq!(config.answer_time_minutes, 30);

    source.manuscript.filename = "2028英语听说测试（考试时间：40分钟）.docx".into();
    let result = paper(&source, None, true, options, None, None).unwrap();
    let SystemInputConfig::Paper(config) = result.config else {
        panic!("expected paper");
    };
    assert_eq!(config.answer_time_minutes, 30);
    Ok(())
}

#[test]
fn paper_defaults_and_document_facts_fill_uncertain_fields() -> Result<()> {
    let groups = [
        ("模仿朗读", PaperSection::Imitation),
        ("信息获取", PaperSection::InfoAcquisition),
    ]
    .into_iter()
    .map(|(title, section)| ReviewGroup {
        paper_section: Some(section),
        entries: vec![ReviewEntry::default()],
        ..ReviewGroup::named(title, None)
    })
    .collect();
    let source = job(
        "佛山七上U6（综合）",
        ReviewKind::Paper,
        vec![ReviewGroup {
            groups,
            ..ReviewGroup::named("整卷", None)
        }],
    );
    let result = paper(&source, None, false, paper_options::options()?, None, None)?;
    let SystemInputConfig::Paper(config) = result.config else {
        panic!("expected paper");
    };
    assert_eq!(config.category, PaperCategory::ListeningExam);
    assert_eq!(config.year, current_year());
    assert_eq!(config.answer_time_minutes, 30);
    assert_eq!(config.province_label, "广东省");
    assert_eq!(config.city_label, "佛山市");
    assert_eq!(config.grade_label, "七年级");
    assert_eq!(config.paper_type_label.as_deref(), Some("单元测试题"));
    assert_ne!(result.waiting.as_deref(), Some("请确认试卷分类后继续"));
    Ok(())
}

#[test]
fn preamble_declarations_distinguish_entry_scope_from_reference_material() -> Result<()> {
    let mut source = job("英语期中听说考试", ReviewKind::Paper, Vec::new());
    let notes = |lines: &[&str]| {
        lines
            .iter()
            .enumerate()
            .map(|(index, text)| ReviewParagraph {
                number: index as u32 + 1,
                text: (*text).into(),
                heading: false,
                centered: false,
                table: false,
                automatic_number: false,
                source_path: Vec::new(),
                marked_red: Vec::new(),
            })
            .collect()
    };
    source.manuscript.review.as_mut().unwrap().paragraphs = notes(&[
        "Filed for schools sitting the exam in 扬州市; the previous paper was used in 常德市.",
        "本卷供Ｇ８的学生完成。录音中的参观者读七年级。",
    ]);
    let options = paper_options::options()?;
    let SystemInputConfig::Paper(config) = paper(&source, None, true, options, None, None)?.config
    else {
        panic!("expected paper");
    };
    assert_eq!(config.city_label, "扬州市");
    assert_eq!(config.grade_label, "八年级");

    source.manuscript.filename = "武汉市九年级英语期中考试.docx".into();
    source.manuscript.review.as_mut().unwrap().paragraphs = notes(&[
        "录入地区：待确认，备选武汉市和宜昌市",
        "题头写九年级。",
        "另附八年级的适用通知，尚未确认。",
    ]);
    let SystemInputConfig::Paper(config) = paper(&source, None, true, options, None, None)?.config
    else {
        panic!("expected paper");
    };
    assert!(config.city_id.is_empty() && config.grade_id.is_empty());
    Ok(())
}

#[test]
fn conflicting_title_fields_are_kept_for_manual_confirmation() -> Result<()> {
    struct UnexpectedModel;

    impl Decider for UnexpectedModel {
        fn choose(
            &self,
            _task: Task,
            _evidence: &str,
            _options: &[&str],
        ) -> Result<Answer, ServiceError> {
            panic!("conflicting source metadata must wait for a user choice");
        }
    }

    let mut source = job(
        "湖北省武汉市七上期中 U6 听说考试",
        ReviewKind::Paper,
        vec![ReviewGroup {
            groups: vec![ReviewGroup {
                paper_section: Some(PaperSection::Imitation),
                entries: vec![ReviewEntry::default()],
                ..ReviewGroup::named("模仿朗读", None)
            }],
            ..ReviewGroup::named("试卷", None)
        }],
    );
    source.manuscript.filename = "浙江省杭州市８上期中 U6 听说考试.docx".into();
    let result = paper(
        &source,
        None,
        false,
        paper_options::options()?,
        None,
        Some(&UnexpectedModel),
    )?;
    let SystemInputConfig::Paper(config) = result.config else {
        panic!("expected paper");
    };
    assert!(config.city_id.is_empty() && config.grade_id.is_empty());
    assert_eq!(
        result.waiting.as_deref(),
        Some("试卷标题与题型结构有冲突，请确认试卷分类")
    );
    assert_eq!(
        crate::automation::assess(&source)
            .facts
            .iter()
            .find(|fact| fact.key == "entry.paper_type")
            .map(|fact| fact.value.as_str()),
        Some("阶段测试题"),
    );
    Ok(())
}

#[test]
fn selects_only_catalog_templates_that_fit_the_parsed_paper() -> Result<()> {
    let mut config = blank_paper();
    config.province_id = "420000".into();
    config.province_label = "湖北省".into();
    config.city_id = "420100".into();
    config.city_label = "武汉市".into();
    config.stage_id = "2".into();
    config.stage_label = "初中".into();
    config.grade_id = "9".into();
    config.grade_label = "九年级".into();
    let options = paper_options::options()?;
    let paper_type = options.paper_types.first().unwrap();
    config.paper_type_id = Some(paper_type.id.clone());
    config.paper_type_label = Some(paper_type.label.clone());
    let template = |id: &str, label: &str, final_section: &str| PaperTemplate {
        choice: paper_choice(id, label),
        category: PaperCategory::ListeningExam,
        enabled: true,
        province: Some(paper_choice("420000", "湖北省")),
        city: Some(paper_choice("420100", "武汉市")),
        stage: Some(paper_choice("2", "初中")),
        grade: Some(paper_choice("9", "九年级")),
        question_types: [
            "听后选择-新题型",
            "听后应答-新题型",
            "模仿朗读-新题型",
            final_section,
        ]
        .into_iter()
        .map(|name| paper_choice(name, name))
        .collect(),
    };
    let old = template("old", "人教版听说测试题模版", "听后记录并转述信息");
    let new = template("new", "人教听说测试题模板（新题型）", "听后转述-新题型");
    let other = template("other", "听说测试备用模板", "听后转述-新题型");
    let groups = [
        ("听后选择", PaperSection::Selection),
        ("听后应答", PaperSection::Response),
        ("模仿朗读", PaperSection::Imitation),
        ("听后转述", PaperSection::Retelling),
    ]
    .into_iter()
    .map(|(title, section)| ReviewGroup {
        paper_section: Some(section),
        entries: vec![ReviewEntry::default()],
        ..ReviewGroup::named(title, None)
    })
    .collect();
    let job = job(
        "九年级听说测试题2026",
        ReviewKind::Paper,
        vec![ReviewGroup {
            groups,
            ..ReviewGroup::named("整卷", None)
        }],
    );
    let suggest = |job: &Job, config: PaperConfig, templates| {
        paper(
            job,
            Some(SystemInputConfig::Paper(config)),
            true,
            options,
            Some(&PaperTemplateCatalog {
                synced_at: 1,
                templates,
            }),
            None,
        )
        .unwrap()
    };
    let selection = |suggestion: InputSuggestion| {
        let SystemInputConfig::Paper(config) = suggestion.config else {
            panic!("expected paper")
        };
        (config.template_id, suggestion.refresh_catalog)
    };
    assert_eq!(
        selection(suggest(
            &job,
            config.clone(),
            vec![old.clone(), new.clone()]
        )),
        ("new".into(), false)
    );
    assert_eq!(
        selection(suggest(&job, config.clone(), vec![old.clone()])),
        (String::new(), true)
    );
    let ambiguous = suggest(&job, config.clone(), vec![new.clone(), other.clone()]);
    let decision = ambiguous
        .decisions
        .iter()
        .find(|decision| decision.field == "paper.template")
        .unwrap();
    assert_eq!(decision.candidates.len(), 2);
    assert!(decision.suggested.is_none());
    assert!(decision.confidence.is_none());
    assert_eq!(decision.matches(Some("new")), None);
    assert_eq!(selection(ambiguous), (String::new(), false));

    let mut marked_new = job.clone();
    marked_new.manuscript.filename = "九年级听说测试题2026（新题型）.docx".into();
    assert_eq!(
        selection(suggest(
            &marked_new,
            config.clone(),
            vec![new.clone(), other.clone()]
        )),
        ("new".into(), false),
    );

    let mut named = job.clone();
    named.manuscript.title = new.choice.label.clone();
    let mut unverified = new.clone();
    unverified.question_types.clear();
    assert_eq!(
        selection(suggest(&named, config.clone(), vec![unverified])),
        (String::new(), false),
        "标题与模板同名，但题型未经核验"
    );
    assert_eq!(
        selection(suggest(
            &named,
            config.clone(),
            vec![new.clone(), other.clone()]
        )),
        (String::new(), false),
        "标题相似不足以消除多个兼容模板"
    );
    let mut same_label = old.clone();
    same_label.choice.label = "人教 听说测试题模板（新题型）".into();
    assert_eq!(
        selection(suggest(&job, config.clone(), vec![new.clone(), same_label])),
        (String::new(), false),
        "平台视为同名的模板需要人工核对"
    );

    named
        .manuscript
        .review
        .as_mut()
        .unwrap()
        .paragraphs
        .push(ReviewParagraph {
            number: 1,
            text: "试卷模板：人教 听说测试题模板 (新题型)".into(),
            heading: false,
            centered: false,
            table: false,
            automatic_number: false,
            source_path: Vec::new(),
            marked_red: Vec::new(),
        });
    assert_eq!(
        selection(suggest(
            &named,
            config.clone(),
            vec![new.clone(), other.clone()]
        )),
        ("new".into(), false),
        "明确指定的模板通过题型核对后可直接选中"
    );
    assert_eq!(
        selection(suggest(&named, config.clone(), vec![other])),
        (String::new(), true),
        "指定的模板缺失时先同步目录"
    );

    config.template_id = old.choice.id.clone();
    config.template_name = old.choice.label.clone();
    assert_eq!(
        selection(suggest(&job, config, vec![old, new])),
        ("old".into(), false)
    );
    Ok(())
}

fn textbook_path(unit_id: &str, unit_label: &str) -> TextbookCatalogPath {
    let choice = |id: &str, label: &str| {
        Some(TextbookCatalogChoice {
            id: id.into(),
            label: label.into(),
        })
    };
    TextbookCatalogPath {
        version: choice("100", "外研版"),
        stage: choice("2", "初中"),
        grade: choice("8", "八年级"),
        volume: choice("1", "上册"),
        unit: choice(unit_id, unit_label),
        lesson: choice("500", "Understanding ideas"),
    }
}

#[test]
fn resolves_a_published_chapter_alias_only_within_its_textbook_unit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let snapshot = dir.path().join("titles.json");
    let item = |id: &str, lesson: &str, title: &str, english: &str| {
        json!({
            "id": id, "textBookNameId": "100", "stageId": 2, "gradeId": 8, "volumeId": 1,
            "unitId": "400", "classHourId": lesson, "name": title, "englishName": english, "status": 1,
        })
    };
    let write = |records: Vec<serde_json::Value>| -> Result<_> {
        std::fs::write(
            &snapshot,
            serde_json::to_vec(&json!({
                "source":"https://api.lexuejun.cn/admin-api","method":"GET",
                "endpoints":{"text/page":{"complete":true,"reported_total":records.len(),"records":records}},
            }))?,
        )?;
        titles::import_snapshot(dir.path(), &snapshot)?;
        Ok(titles::load(dir.path())?.unwrap())
    };
    let titles = write(vec![
        item(
            "1",
            "501",
            "Writing for real life",
            "From the Lab to the Neighbourhood",
        ),
        item(
            "2",
            "501",
            "从实验室到社区",
            "From the Lab to the Neighbourhood",
        ),
    ])?;
    let path = |unit, id, label| TextbookCatalogPath {
        lesson: Some(TextbookCatalogChoice {
            id: id,
            label: label,
        }),
        ..textbook_path(unit, if unit == "400" { "Unit 1" } else { "Unit 2" })
    };
    let catalog = TextbookCatalog {
        synced_at: 1,
        paths: vec![
            path("400", "501".into(), "Writing Workshop".into()),
            path("400", "502".into(), "Reading Lab".into()),
            path("401", "503".into(), "Writing Workshop".into()),
        ],
    };
    let make = |unit: &str| {
        job(
            "外研八上课文跟读",
            ReviewKind::Textbook,
            vec![ReviewGroup {
                groups: vec![ReviewGroup {
                    entries: vec![ReviewEntry {
                        materials: vec![ReviewMaterial {
                            segment_id: 1,
                            source: None,
                            plays: None,
                            part: None,
                            sheet_column: None,
                            role: None,
                            question_prompt: false,
                        }],
                        reading: Some(ReviewReading {
                            text: "From the Lab to the Neighbourhood".into(),
                            heading: None,
                            standalone_heading: true,
                        }),
                        ..Default::default()
                    }],
                    ..ReviewGroup::named("段落跟读", None)
                }],
                ..ReviewGroup::named(format!("{unit} / Writing for real life"), None)
            }],
        )
    };
    let original = make("Unit 1");
    let result = textbook(&original, None, Some(&catalog), Some(&titles))?;
    assert!(result.waiting.is_none());
    assert!(!result.refresh_catalog);
    let SystemInputConfig::Textbook(mut config) = result.config else {
        panic!("expected a textbook")
    };
    assert_eq!(config.units[0].lesson, "Writing Workshop");
    assert_eq!(config.units[0].name_zh, "从实验室到社区");

    config.units[0].lesson = "Reading Lab".into();
    let result = textbook(
        &original,
        Some(SystemInputConfig::Textbook(config)),
        Some(&catalog),
        Some(&titles),
    )?;
    let SystemInputConfig::Textbook(config) = result.config else {
        panic!("expected a textbook")
    };
    assert_eq!(config.units[0].lesson, "Reading Lab");

    let missing = textbook(&make("Unit 2"), None, Some(&catalog), Some(&titles))?;
    assert!(missing.refresh_catalog);
    assert!(missing.waiting.is_some());

    let conflicting = write(vec![
        item(
            "1",
            "501",
            "Writing for real life",
            "From the Lab to the Neighbourhood",
        ),
        item("2", "502", "Writing for real life", "A different text"),
        item(
            "3",
            "501",
            "从实验室到社区",
            "From the Lab to the Neighbourhood",
        ),
    ])?;
    let review = textbook(&original, None, Some(&catalog), Some(&conflicting))?;
    assert!(!review.refresh_catalog);
    assert!(review.waiting.is_some());
    let SystemInputConfig::Textbook(config) = review.config else {
        panic!("expected a textbook")
    };
    assert_eq!(config.units[0].lesson, "Writing for real life");
    Ok(())
}

#[test]
fn matches_real_lesson_spelling_and_word_typography_in_scoped_titles() -> Result<()> {
    let path = tempfile::tempdir()?;
    let snapshot = path.path().join("snapshot.json");
    std::fs::write(
        &snapshot,
        serde_json::to_vec(&json!({
           "source":"https://api.lexuejun.cn/admin-api", "method":"GET",
           "endpoints":{"text/page":{"complete":true,"reported_total":1,"records":[{
               "id":"900000000000000001", "textBookNameId":"100", "stageId":2,"gradeId":8,
               "volumeId":1,"unitId":"400","classHourId":"500","status":1,
               "name":"一朵红红的玫瑰","englishName":"Reading \"A Red, Red Rose\""
           }]}}
        }))?,
    )?;
    assert_eq!(titles::import_snapshot(path.path(), &snapshot)?, 1);
    let saved = titles::load(path.path())?.unwrap();
    let reading = ReviewReading {
        text: "Reading “A Red， Red Rose”".into(),
        heading: None,
        standalone_heading: true,
    };
    let group = ReviewGroup {
        entries: vec![ReviewEntry {
            materials: vec![ReviewMaterial {
                segment_id: 1,
                source: None,
                plays: None,
                part: None,
                sheet_column: None,
                role: None,
                question_prompt: false,
            }],
            reading: Some(reading),
            ..Default::default()
        }],
        ..ReviewGroup::named("Rose", None)
    };
    let make = |unit: &str| {
        job(
            "外研八上课文跟读",
            ReviewKind::Textbook,
            vec![ReviewGroup {
                groups: vec![group.clone()],
                ..ReviewGroup::named(format!("{unit} / Understanding Idea"), None)
            }],
        )
    };
    let catalog = TextbookCatalog {
        synced_at: 1,
        paths: vec![
            textbook_path("400", "Unit 1"),
            textbook_path("401", "Unit 2"),
        ],
    };
    let original = make("Unit 01");
    let result = textbook(&original, None, Some(&catalog), Some(&saved))?;
    assert!(result.waiting.is_none());
    assert!(!result.refresh_catalog);
    let SystemInputConfig::Textbook(mut config) = result.config else {
        panic!("expected textbook")
    };
    assert_eq!(config.units[0].lesson, "Understanding ideas");
    assert_eq!(config.units[0].name_zh, "一朵红红的玫瑰");
    assert_eq!(config.units[0].name_en, "Reading “A Red， Red Rose”");

    config.units[0].name_zh = "人工核对的课名".into();
    let checked = textbook(
        &original,
        Some(SystemInputConfig::Textbook(config)),
        Some(&catalog),
        Some(&saved),
    )?;
    let SystemInputConfig::Textbook(config) = checked.config else {
        panic!("expected textbook")
    };
    assert_eq!(config.units[0].name_zh, "人工核对的课名");

    let different = textbook(&make("Unit 2"), None, Some(&catalog), Some(&saved))?;
    let SystemInputConfig::Textbook(config) = different.config else {
        panic!("expected textbook")
    };
    assert!(config.units[0].name_zh.is_empty());
    assert!(different.waiting.is_some());
    assert_eq!(
        textbook_lesson_key("Ｓｅｃｔｉｏｎ ０１"),
        textbook_lesson_key("Section 1")
    );
    assert_ne!(
        textbook_lesson_key("Section 01"),
        textbook_lesson_key("Section 10")
    );
    Ok(())
}
