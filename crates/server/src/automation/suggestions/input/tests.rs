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
        approval: None,
        audio: vec![AudioClip {
            origin: wordtts_protocol::ClipOrigin::Synthesized,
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
fn paper_type_distinguishes_unit_ranges_from_versions_and_leaves_conflicts_open() -> Result<()> {
    let options = paper_options::options()?;
    let mut source = job("英语听说录入稿", ReviewKind::Paper, Vec::new());
    for (filename, title, expected) in [
        ("外研八上-Us1-4 2A.docx", "Unit 1 英语听说测试", Some("1")),
        ("七下-U7-2.docx", "第2套听说测试", Some("3")),
        ("英语 Units 3–6.docx", "跨课听说作业", Some("1")),
        ("模仿朗读-U4～U7.docx", "英语口语检测", Some("1")),
        ("英语 Module 2 至 Module 4.docx", "英语口语检测", Some("1")),
        ("适用第3—5单元.docx", "录入稿", Some("1")),
        ("Us1-4.docx", "八年级学期末口试模拟", Some("2")),
        ("期中测试.docx", "八年级期末口试", None),
        ("听说录入稿.docx", "听说测试题", None),
    ] {
        source.manuscript.filename = filename.into();
        source.manuscript.title = title.into();
        let draft = SystemInputConfig::Paper(blank_paper());
        let result = paper(&source, Some(draft), true, options, None, None)?;
        let SystemInputConfig::Paper(config) = result.config else {
            panic!("expected paper");
        };
        assert_eq!(config.paper_type_id.as_deref(), expected, "{filename}");
        if expected.is_none() {
            assert!(
                result
                    .waiting
                    .is_some_and(|message| message.contains("试卷类型"))
            );
        }
    }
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

    for (line, expected) in [
        (
            "本卷启用地点以校对页为准，校对页填珠海市，题目里的车站在三明市。",
            "珠海市",
        ),
        (
            "三明市发送原稿供共享，收卷登记已写明盐城市为实际考试市。",
            "盐城市",
        ),
        ("校对页填珠海市，具体录入城市尚待确认。", ""),
        ("本卷以校对页为准，校对页填珠海市。", ""),
        ("本卷用于扬州市。收卷登记已写明盐城市为实际考试市。", ""),
    ] {
        source.manuscript.review.as_mut().unwrap().paragraphs = notes(&[line]);
        let SystemInputConfig::Paper(config) =
            paper(&source, None, true, options, None, None)?.config
        else {
            panic!("expected paper");
        };
        assert_eq!(config.city_label, expected, "{line}");
    }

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
        fn choose(&self, _input: &Input) -> Result<super::super::Inference, ServiceError> {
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

#[test]
fn selects_foshan_new_templates_from_the_retelling_reading_stage() -> Result<()> {
    let template =
        |id: &str, label: &str, grade: &str, grade_label: &str, retelling: &str| PaperTemplate {
            choice: paper_choice(id, label),
            category: PaperCategory::ListeningExam,
            enabled: true,
            province: Some(paper_choice("440000", "广东省")),
            city: Some(paper_choice("440600", "佛山市")),
            stage: Some(paper_choice("2", "初中")),
            grade: Some(paper_choice(grade, grade_label)),
            question_types: ["模仿朗读", "信息获取", retelling]
                .into_iter()
                .map(|name| paper_choice(name, name))
                .collect(),
        };
    let catalog = PaperTemplateCatalog {
        synced_at: 1,
        templates: vec![
            template(
                "old-7",
                "外研版 听说测试题模板",
                "7",
                "七年级",
                "信息转述及询问",
            ),
            template(
                "new-7",
                "佛山外研七年级试卷模板（新）",
                "7",
                "七年级",
                "信息转述及询问-新",
            ),
            template(
                "old-8",
                "外研听说测试题模板",
                "8",
                "八年级",
                "信息转述及询问",
            ),
            template(
                "new-8",
                "佛山外研八年级试卷模板（新）",
                "8",
                "八年级",
                "信息转述及询问-新",
            ),
        ],
    };
    let options = paper_options::options()?;
    let documents =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/documents");
    let suggest = |source: &Job, draft: Option<PaperConfig>| {
        paper(
            source,
            draft.map(SystemInputConfig::Paper),
            false,
            options,
            Some(&catalog),
            None,
        )
    };
    for (filename, expected) in [
        ("佛山七上Starter 1.docx", None),
        ("佛山七上U6（综合）(1).docx", Some("new-7")),
        ("佛山外研八上U6（综合）.docx", Some("new-8")),
    ] {
        let mut source = job("", ReviewKind::Paper, Vec::new());
        source.manuscript = crate::source::parse(
            &documents.join(filename),
            filename.into(),
            SourceFormat::Docx,
        )?
        .manuscript;
        let SystemInputConfig::Paper(config) = suggest(&source, None)?.config else {
            panic!("expected paper");
        };
        assert_eq!(
            config.template_id,
            expected.unwrap_or_default(),
            "{filename}"
        );
        let (review, _) = paper_template::review(&source, &catalog, &config, None);
        assert_eq!(review.choices.len(), 2, "{filename}");
        assert_eq!(
            review.recommended.as_ref().map(|choice| choice.id.as_str()),
            expected,
            "{filename}"
        );
        if expected == Some("new-7") {
            let mut draft = config.clone();
            draft.template_id = catalog.templates[0].choice.id.clone();
            draft.template_name = catalog.templates[0].choice.label.clone();
            let SystemInputConfig::Paper(saved) = suggest(&source, Some(draft))?.config else {
                panic!("expected paper");
            };
            assert_eq!(saved.template_id, "old-7", "手选模板保留");

            let mut mismatched_catalog = catalog.clone();
            mismatched_catalog.templates[1].question_types[2] =
                paper_choice("信息转述及询问", "信息转述及询问");
            assert!(
                paper_template::review(&source, &mismatched_catalog, &config, None)
                    .0
                    .recommended
                    .is_none(),
                "模板名称标新但没有新版转述题型"
            );

            let mut unscoped = source.clone();
            unscoped.manuscript.filename = "七上U6（综合）.docx".into();
            unscoped.manuscript.title = "七上U6（综合）".into();
            unscoped.manuscript.review.as_mut().unwrap().paragraphs[0].text =
                unscoped.manuscript.title.clone();
            assert_eq!(
                suggest(&unscoped, None)?.waiting.as_deref(),
                Some("请选择省份")
            );

            let mut mixed = source.clone();
            let suites = &mut mixed.manuscript.review.as_mut().unwrap().groups;
            let mut without_map = suites[0].clone();
            let group = without_map
                .groups
                .iter_mut()
                .find(|group| group.paper_section == Some(PaperSection::InfoRetellingAsk))
                .unwrap();
            let retelling = group
                .groups
                .iter_mut()
                .find(|section| section.title == "信息转述")
                .unwrap();
            retelling.entries[0].figure_ids.clear();
            suites.push(without_map);
            assert!(
                paper_template::review(&mixed, &catalog, &config, None)
                    .0
                    .recommended
                    .is_none(),
                "同一文档中每套试卷都要有新版流程的线索"
            );

            source.manuscript.filename = "佛山七上U6（旧题型）.docx".into();
            assert!(
                paper_template::review(&source, &catalog, &config, None)
                    .0
                    .recommended
                    .is_none(),
                "旧题型标记与阅图流程冲突"
            );
        }
    }
    Ok(())
}

#[test]
fn respects_grade_scopes_on_practice_templates() -> Result<()> {
    let practice = |id: &str, grade| PaperTemplate {
        choice: paper_choice(id, "信息获取"),
        category: PaperCategory::QuestionPractice,
        enabled: true,
        province: Some(paper_choice("440000", "广东省")),
        city: Some(paper_choice("440600", "佛山市")),
        stage: None,
        grade,
        question_types: Vec::new(),
    };
    let mut catalog = PaperTemplateCatalog {
        synced_at: 1,
        templates: vec![
            practice("g7", Some(paper_choice("7", "七年级"))),
            practice("g9", Some(paper_choice("9", "九年级"))),
        ],
    };
    let source = job(
        "佛山市七年级信息获取专项",
        ReviewKind::Paper,
        vec![ReviewGroup {
            groups: vec![ReviewGroup {
                paper_section: Some(PaperSection::InfoAcquisition),
                entries: vec![ReviewEntry::default()],
                ..ReviewGroup::named("信息获取", None)
            }],
            ..ReviewGroup::named("专项", None)
        }],
    );
    let options = paper_options::options()?;
    let SystemInputConfig::Paper(mut config) =
        paper(&source, None, false, options, Some(&catalog), None)?.config
    else {
        panic!("expected paper");
    };
    assert_eq!(config.template_id, "g7");
    assert!(catalog.contains_selection(&config));
    config.grade_id = "9".into();
    config.grade_label = "九年级".into();
    assert!(!catalog.contains_selection(&config));
    assert_eq!(catalog.choices_for(&config).next().unwrap().id, "g9");

    catalog.templates.clear();
    catalog.templates.push(practice("unrestricted", None));
    config.grade_id.clear();
    config.grade_label.clear();
    assert_eq!(
        catalog.choices_for(&config).next().unwrap().id,
        "unrestricted"
    );
    Ok(())
}

#[test]
fn single_section_practice_titled_as_suite_stays_practice_and_clears_stale_split_draft()
-> Result<()> {
    let practice_template = PaperTemplate {
        choice: paper_choice("jm-retell", "信息转述及询问"),
        category: PaperCategory::QuestionPractice,
        enabled: true,
        province: Some(paper_choice("440000", "广东省")),
        city: Some(paper_choice("440700", "江门市")),
        stage: None,
        grade: None,
        question_types: Vec::new(),
    };
    let exam_template = PaperTemplate {
        choice: paper_choice("jm-exam", "江门外研八年级听说套卷"),
        category: PaperCategory::ListeningExam,
        enabled: true,
        province: Some(paper_choice("440000", "广东省")),
        city: Some(paper_choice("440700", "江门市")),
        stage: Some(paper_choice("2", "初中")),
        grade: Some(paper_choice("8", "八年级")),
        question_types: ["模仿朗读", "信息获取", "信息转述及询问"]
            .into_iter()
            .map(|label| paper_choice(label, label))
            .collect(),
    };
    let catalog = PaperTemplateCatalog {
        synced_at: 1,
        templates: vec![practice_template.clone(), exam_template],
    };
    let mut source = job(
        "江门外研八上 U6 听说套卷 2",
        ReviewKind::Paper,
        vec![ReviewGroup {
            groups: vec![ReviewGroup {
                paper_section: Some(PaperSection::InfoRetellingAsk),
                groups: vec![
                    ReviewGroup {
                        entries: vec![ReviewEntry::default()],
                        ..ReviewGroup::named("信息转述", None)
                    },
                    ReviewGroup {
                        entries: vec![ReviewEntry::default(), ReviewEntry::default()],
                        ..ReviewGroup::named("询问信息", None)
                    },
                ],
                ..ReviewGroup::named("信息转述及询问", None)
            }],
            ..ReviewGroup::named("江门外研八上 U6 听说套卷 2", None)
        }],
    );
    source.manuscript.filename = "江门外研八上U6听说套卷2-信息转述及询问.docx".into();
    assert!(source.manuscript.paper_practice_sections().is_empty());

    let options = paper_options::options()?;
    let fresh = paper(&source, None, false, options, Some(&catalog), None)?;
    assert!(fresh.waiting.is_none(), "{:?}", fresh.waiting);
    let SystemInputConfig::Paper(config) = fresh.config else {
        panic!("expected paper");
    };
    assert_eq!(config.category, PaperCategory::QuestionPractice);
    assert!(config.entry_mode.is_whole());
    assert_eq!(config.city_label, "江门市");
    assert_eq!(config.grade_label, "八年级");
    assert!(config.paper_type_id.is_none());
    assert_eq!(config.template_id, practice_template.choice.id);

    // A stale draft saved under the old split-mode bug must recover to a normal practice config.
    let mut stale = config.clone();
    stale.clear_template();
    stale.entry_mode = PaperEntryMode::BySection {
        templates: [("0/0".into(), practice_template.choice.clone())].into(),
        names: Default::default(),
    };
    let recovered = paper(
        &source,
        Some(SystemInputConfig::Paper(stale)),
        true,
        options,
        Some(&catalog),
        None,
    )?;
    assert!(recovered.waiting.is_none(), "{:?}", recovered.waiting);
    let SystemInputConfig::Paper(recovered_config) = recovered.config else {
        panic!("expected paper");
    };
    assert_eq!(recovered_config.category, PaperCategory::QuestionPractice);
    assert!(recovered_config.entry_mode.is_whole());
    assert_eq!(recovered_config.template_id, practice_template.choice.id);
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
fn uses_another_chapter_to_scope_a_published_alias_when_the_edition_is_missing() -> Result<()> {
    let filename = "课文跟读-G7-1.docx";
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/documents")
        .join(filename);
    let mut source = job("", ReviewKind::Textbook, Vec::new());
    source.manuscript =
        crate::source::parse(&path, filename.into(), SourceFormat::Docx)?.manuscript;

    let sample_audio = source.audio[0].clone();
    source.audio = source
        .manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
        .map(|segment| AudioClip {
            origin: wordtts_protocol::ClipOrigin::Synthesized,
            segment_id: segment.id,
            ..sample_audio.clone()
        })
        .collect();
    let mut understanding = textbook_path("400", "Unit 1");
    understanding.grade = Some(TextbookCatalogChoice {
        id: "7".into(),
        label: "七年级".into(),
    });
    let mut writing = understanding.clone();
    writing.lesson = Some(TextbookCatalogChoice {
        id: "501".into(),
        label: "Developing ideas".into(),
    });
    let mut competing_edition = understanding.clone();
    competing_edition.version = Some(TextbookCatalogChoice {
        id: "101".into(),
        label: "人教版".into(),
    });
    let mut catalog = TextbookCatalog {
        synced_at: 1,
        paths: vec![understanding, writing],
    };
    let dir = tempfile::tempdir()?;
    let snapshot = dir.path().join("titles.json");
    let published = [
        (
            "901",
            "501",
            "Reading for writing",
            "Before your journey starts-段落",
            "同步课文",
        ),
        (
            "902",
            "501",
            "Reading for writing",
            "Before your journey starts-语篇",
            "段落",
        ),
        (
            "903",
            "501",
            "旅程开始之前",
            "Before your journey starts",
            "角色扮演",
        ),
        (
            "904",
            "500",
            "Understanding ideas",
            "The first lesson-段落",
            "同步课文",
        ),
        (
            "905",
            "500",
            "Understanding ideas",
            "The first lesson-语篇",
            "段落",
        ),
        ("906", "500", "第一课", "The first lesson", "角色扮演"),
    ]
    .map(|(id, lesson, chinese, english, form)| {
        json!({
            "id":id, "textBookNameId":"100", "stageId":2, "gradeId":7, "volumeId":1,
            "unitId":"400", "classHourId":lesson, "status":1, "textTypeName":form,
            "name":chinese, "englishName":english
        })
    });
    std::fs::write(
        &snapshot,
        serde_json::to_vec(&json!({
            "source":"https://api.lexuejun.cn/admin-api","method":"GET",
            "endpoints":{"text/page":{"complete":true,"reported_total":published.len(),"records":published}}
        }))?,
    )?;
    titles::import_snapshot(dir.path(), &snapshot)?;
    let bilingual = titles::load(dir.path())?.unwrap();
    let review =
        |catalog: &TextbookCatalog| textbook(&source, None, Some(catalog), Some(&bilingual));
    let SystemInputConfig::Textbook(matched) = review(&catalog)?.config else {
        panic!("expected a textbook");
    };
    let writing_records: Vec<_> = matched
        .units
        .iter()
        .filter(|record| record.lesson == "Developing ideas")
        .collect();
    assert_eq!(writing_records.len(), 3);
    assert!(
        writing_records
            .iter()
            .all(|record| { record.classification.as_ref().unwrap().version == "外研版" })
    );
    assert_eq!(writing_records[0].name_zh, "旅程开始之前");
    assert_eq!(writing_records[0].name_en, "Before your journey starts");
    assert_eq!(writing_records[1].name_zh, "旅程开始之前");
    assert_eq!(
        writing_records[1].name_en,
        "Before your journey starts-段落"
    );
    assert_eq!(
        writing_records[2].name_en,
        "Before your journey starts-语篇"
    );
    assert_eq!(writing_records[2].name_zh, "旅程开始之前");
    assert_eq!(matched.units[0].name_zh, "第一课");
    assert_eq!(matched.units[0].name_en, "The first lesson");
    assert_eq!(matched.units[2].name_en, "The first lesson-语篇");
    assert_eq!(matched.units[2].name_zh, "第一课");
    assert!(matched.units[3].name_en.is_empty());
    assert!(matched.units[3].name_zh.is_empty());

    let mut competing_text = source.clone();
    let draft =
        crate::system_input::textbook_draft(&source).map_err(|error| anyhow::anyhow!(error))?;
    let shared_title = draft.units[3].segment_ids[0];
    competing_text
        .manuscript
        .segments
        .iter_mut()
        .find(|segment| segment.id == shared_title)
        .unwrap()
        .text = "This is the first lesson from the radio.".into();
    let SystemInputConfig::Textbook(ambiguous) =
        textbook(&competing_text, None, Some(&catalog), Some(&bilingual))?.config
    else {
        panic!("expected a textbook");
    };
    assert!(
        ambiguous.units[2..4]
            .iter()
            .all(|unit| { unit.name_zh.is_empty() && unit.name_en.is_empty() }),
        "两个语篇都复现标题时继续留空"
    );

    let mut previous = matched.clone();
    for unit in &mut previous.units {
        unit.name_en.clear();
        unit.name_zh.clear();
    }
    previous.units[0].name_en = "Teacher's checked title".into();
    previous.units[1].name_en = "The first lesson-段落".into();
    previous.units[5].name_zh = "旅程开始之前".into();
    let SystemInputConfig::Textbook(reopened) = textbook(
        &source,
        Some(SystemInputConfig::Textbook(previous)),
        Some(&catalog),
        Some(&bilingual),
    )?
    .config
    else {
        panic!("expected a textbook");
    };
    assert_eq!(reopened.units[0].name_en, "Teacher's checked title");
    assert!(reopened.units[0].name_zh.is_empty());
    assert_eq!(reopened.units[1].name_zh, "第一课");
    assert_eq!(reopened.units[4].name_zh, "旅程开始之前");
    assert_eq!(
        reopened.units[5].name_en, "Before your journey starts-段落",
        "只采纳了中文名的段落仍应补出带跟读形式的英文课名"
    );

    catalog.paths.push(competing_edition);
    let SystemInputConfig::Textbook(unresolved) = review(&catalog)?.config else {
        panic!("expected a textbook");
    };
    assert_eq!(
        unresolved
            .units
            .iter()
            .filter(|record| record.lesson == "Reading for writing")
            .count(),
        3,
        "另一章无法区分版本时，已发布的课时别名不足以确定教材归属"
    );
    assert!(
        unresolved
            .units
            .iter()
            .all(|record| record.classification.is_none()),
        "重叠教材的版本仍待确认"
    );
    Ok(())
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
    assert_eq!(
        textbook_lesson_key("Section 1 Reading"),
        textbook_lesson_key("Section 1")
    );
    assert_ne!(
        textbook_lesson_key("Section 01"),
        textbook_lesson_key("Section 10")
    );
    Ok(())
}
