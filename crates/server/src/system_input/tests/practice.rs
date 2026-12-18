use std::collections::{BTreeMap, BTreeSet};

use wordtts_protocol::{
    PaperCategory, PaperChoice, PaperConfig, PaperEntryMode, PaperTemplate, PaperTemplateCatalog,
};

use super::*;

const FOSHAN: &str = "佛山外研八上U6（综合）.docx";

fn choice(id: &str, label: &str) -> PaperChoice {
    PaperChoice {
        id: id.into(),
        label: label.into(),
    }
}

fn exam(job: &Job) -> PaperConfig {
    PaperConfig {
        name: job.manuscript.title.clone(),
        category: PaperCategory::ListeningExam,
        entry_mode: PaperEntryMode::Whole,
        province_id: "440000".into(),
        province_label: "广东省".into(),
        city_id: "440600".into(),
        city_label: "佛山市".into(),
        district_ids: Vec::new(),
        district_labels: Vec::new(),
        stage_id: "2".into(),
        stage_label: "初中".into(),
        grade_id: "8".into(),
        grade_label: "八年级".into(),
        year: 2026,
        answer_time_minutes: 20,
        template_id: "exam".into(),
        template_name: "佛山外研八年级试卷模板（新）".into(),
        paper_type_id: Some("unit".into()),
        paper_type_label: Some("单元测试".into()),
    }
}

fn split(mut config: PaperConfig) -> PaperConfig {
    config.category = PaperCategory::QuestionPractice;
    config.clear_template();
    config.paper_type_id = None;
    config.paper_type_label = None;
    config.entry_mode = PaperEntryMode::BySection {
        templates: Default::default(),
        names: Default::default(),
    };
    config
}

fn request(job: &Job, config: PaperConfig) -> SystemInputRequest {
    SystemInputRequest {
        expected_version: job.version,
        kind: EntryKind::Paper,
        config: SystemInputConfig::Paper(config),
    }
}

fn clips_for_unit<'a>(
    job: &'a Job,
    unit: &wordtts_protocol::EntryUnit,
) -> Vec<Option<(Option<&'a str>, u64)>> {
    unit.segment_ids
        .iter()
        .map(|id| {
            job.audio
                .iter()
                .find(|clip| clip.segment_id == *id)
                .map(|clip| (clip.sha256.as_deref(), clip.bytes))
        })
        .collect()
}

#[test]
fn real_suites_split_at_major_headings_and_keep_their_audio() -> Result<()> {
    for (file, count) in [
        (FOSHAN, 3),
        ("佛山七上U6（综合）(1).docx", 3),
        ("武汉新题型-U4.docx", 4),
        ("七上Starter Unit 1 听说测试题（2026新题型）.docx", 4),
    ] {
        let job = parsed_job(file)?;
        let whole = plan::build(&job, request(&job, exam(&job)))?;
        assert_eq!(whole.units.len(), 1, "{file}");
        let sections = job.manuscript.paper_practice_sections();
        assert_eq!(sections.len(), count, "{file}: {sections:?}");
        let mut config = split(exam(&job));
        config.entry_mode = PaperEntryMode::BySection {
            templates: sections
                .iter()
                .map(|section| (section.id.clone(), choice(&section.id, &section.title)))
                .collect(),
            names: Default::default(),
        };
        let split = plan::build(&job, request(&job, config.clone()))?;
        assert_eq!(split.units.len(), count, "{file}");
        assert_eq!(
            split
                .units
                .iter()
                .flat_map(|unit| &unit.segment_ids)
                .collect::<BTreeSet<_>>(),
            whole.units[0].segment_ids.iter().collect::<BTreeSet<_>>(),
            "{file}"
        );
        for (section, unit) in sections.iter().zip(&split.units) {
            assert_eq!(unit.group_path, section.group_path);
            assert_eq!(unit.question_id, None);
            let group = plan::group_for_unit(&job, unit)?;
            assert_eq!(group.title, section.title);
            let target = split.paper_target(unit).context("缺少专项配置")?;
            assert_eq!(target.category, PaperCategory::QuestionPractice);
            assert_eq!(target.template_id, unit.id);
            assert_eq!(
                split.searchable_name(unit).as_deref(),
                Some(target.name.as_str())
            );
        }
        if file == FOSHAN {
            let groups = split
                .units
                .iter()
                .map(|unit| plan::group_for_unit(&job, unit))
                .collect::<Result<Vec<_>>>()?;
            assert_eq!(
                groups
                    .iter()
                    .map(|group| group.title.as_str())
                    .collect::<Vec<_>>(),
                ["模仿朗读", "信息获取", "信息转述及询问"]
            );
            assert_eq!(
                groups[1]
                    .groups
                    .iter()
                    .map(|group| group.title.as_str())
                    .collect::<Vec<_>>(),
                ["听选信息", "回答问题"]
            );
            assert_eq!(
                groups[2]
                    .groups
                    .iter()
                    .map(|group| group.title.as_str())
                    .collect::<Vec<_>>(),
                ["信息转述", "询问信息"]
            );

            let mut missing_audio = job.clone();
            let missing = split.units[1].segment_ids[0];
            missing_audio
                .audio
                .retain(|clip| clip.segment_id != missing);
            let error = plan::build(&missing_audio, request(&missing_audio, config)).unwrap_err();
            assert!(error.to_string().contains("信息获取"), "{error}");
        }
    }
    Ok(())
}

#[test]
fn practice_names_change_only_their_record_and_survive_serialization() -> Result<()> {
    let job = parsed_job(FOSHAN)?;
    let mut config = split(exam(&job));
    config.entry_mode = PaperEntryMode::BySection {
        templates: job
            .manuscript
            .paper_practice_sections()
            .into_iter()
            .map(|section| (section.id.clone(), choice(&section.id, &section.title)))
            .collect(),
        names: Default::default(),
    };
    let original = plan::build(&job, request(&job, config.clone()))?;
    let custom_name = "外研八上 U6 信息获取巩固练习";
    let set_names = |config: &mut PaperConfig, overrides: &[(&str, &str)]| {
        let PaperEntryMode::BySection { names, .. } = &mut config.entry_mode else {
            unreachable!()
        };
        *names = overrides
            .iter()
            .map(|(id, name)| ((*id).into(), (*name).into()))
            .collect();
    };
    set_names(&mut config, &[("0/1", custom_name)]);
    let synced: PaperConfig = serde_json::from_value(serde_json::to_value(&config)?)?;
    let updated = plan::build(&job, request(&job, synced))?;
    let unit = &updated.units[1];
    assert_eq!(updated.paper_target(unit).unwrap().name, custom_name);
    assert_eq!(updated.searchable_name(unit).as_deref(), Some(custom_name));
    assert_eq!(updated.audio_revision, original.audio_revision);
    for (old, updated_unit) in original.units.iter().zip(&updated.units) {
        assert_eq!(old, updated_unit);
        assert_eq!(
            original.unit_payloads[&updated_unit.id] == updated.unit_payloads[&updated_unit.id],
            updated_unit.id != unit.id
        );
    }
    assert_eq!(
        updated.searchable_name(&updated.units[0]).as_deref(),
        Some(config.default_section_name("模仿朗读").as_str())
    );

    for (overrides, error) in [
        (vec![("0/1", " \n")], "专项名称无效"),
        (vec![("1/0", custom_name)], "专项名称与文稿的大题不一致"),
        (
            vec![("0/0", custom_name), ("0/1", custom_name)],
            "已被本卷另一项使用",
        ),
    ] {
        set_names(&mut config, &overrides);
        let plan_error = plan::build(&job, request(&job, config.clone())).unwrap_err();
        assert!(plan_error.to_string().contains(error), "{plan_error:#}");
    }

    config.name.clear();
    set_names(&mut config, &[("0/1", custom_name)]);
    let without_common_name = plan::build(&job, request(&job, config))?;
    assert_eq!(
        without_common_name
            .searchable_name(&without_common_name.units[0])
            .as_deref(),
        Some("模仿朗读")
    );
    Ok(())
}

#[test]
fn each_practice_requires_a_matching_template_and_retains_its_receipt() -> Result<()> {
    let job = parsed_job(FOSHAN)?;
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    store.create(&job, Vec::new(), None, None)?;
    let imitation = choice("imitation", "模仿朗读");
    let acquisition = choice("acquisition", "信息获取");
    let retelling = choice("retelling", "信息转述及询问");
    let alternate = choice("alternate", "信息转述及询问-新");
    let catalog = PaperTemplateCatalog {
        synced_at: 1,
        templates: [&imitation, &acquisition, &retelling, &alternate]
            .into_iter()
            .map(|choice| PaperTemplate {
                choice: choice.clone(),
                enabled: true,
                category: PaperCategory::QuestionPractice,
                province: Some(PaperChoice {
                    id: "440000".into(),
                    label: "广东省".into(),
                }),
                city: Some(PaperChoice {
                    id: "440600".into(),
                    label: "佛山市".into(),
                }),
                stage: None,
                grade: None,
                question_types: Vec::new(),
            })
            .collect(),
    };
    write_json(&store.root.join("paper-template-catalog.json"), &catalog)?;
    let mut config = split(exam(&job));
    let available = paper_options::review_practice_templates(&job, &catalog, &config);
    assert_eq!(available["0/0"].recommended.as_ref(), Some(&imitation));
    assert_eq!(available["0/1"].recommended.as_ref(), Some(&acquisition));
    assert_eq!(
        available["0/2"].choices,
        [retelling.clone(), alternate.clone()]
    );
    assert!(available["0/2"].recommended.is_none());
    assert!(paper_options::validate_target(&store, &job, &config).is_err());
    config.entry_mode = PaperEntryMode::BySection {
        templates: [
            ("0/0".into(), imitation),
            ("0/1".into(), acquisition.clone()),
            ("0/2".into(), acquisition),
        ]
        .into(),
        names: Default::default(),
    };
    assert!(paper_options::validate_target(&store, &job, &config).is_err());
    let set_retelling = |config: &mut PaperConfig, choice| {
        let PaperEntryMode::BySection { templates, .. } = &mut config.entry_mode else {
            unreachable!()
        };
        templates.insert("0/2".into(), choice);
    };
    set_retelling(&mut config, retelling);
    paper_options::validate_target(&store, &job, &config)?;
    let mut original = start(&store, &job, request(&job, config.clone()))?;
    assert_eq!(original.plan.units.len(), 3);
    original.units[0].status = InputUnitStatus::Confirmed;
    original.units[0].receipt = Some(EntryReceipt {
        external_record_id: "mock-imitation-record".into(),
        canonical_key: original.units[0].unit.id.clone(),
        evidence_hash: "verified".into(),
        verified_at: 1,
        manual: false,
    });
    original.status = InputRunStatus::Partial;
    original.units[2].status = InputUnitStatus::FailedRetryable;
    original.units[2].attempts = 1;
    original.units[2].error = Some("未提交".into());
    let submitted_unit = &original.units[0].unit;
    let target = original
        .plan
        .paper_target(submitted_unit)
        .context("缺少已提交专项")?;
    let prior_fields = (
        EntryKind::Paper,
        submitted_unit,
        target,
        clips_for_unit(&job, submitted_unit),
    );
    original.plan.unit_payloads.insert(
        submitted_unit.id.clone(),
        hash_bytes(&serde_json::to_vec(&prior_fields)?),
    );
    save(&store, job.id, &original)?;
    let change = PlanUpdate::Revise {
        expected_input_version: original.version,
    };
    assert!(original.can_revise_paper());
    let mut touches_submitted = config.clone();
    touches_submitted.answer_time_minutes += 1;
    let error = configure(&store, &job, request(&job, touches_submitted), change).unwrap_err();
    assert!(error.to_string().contains("尚未提交"), "{error}");
    set_retelling(&mut config, alternate);
    let mut remaining_catalog = catalog;
    remaining_catalog
        .templates
        .retain(|item| item.choice.id != "imitation");
    write_json(
        &store.root.join("paper-template-catalog.json"),
        &remaining_catalog,
    )?;
    paper_options::validate_target(&store, &job, &config)?;
    let resumed = configure(&store, &job, request(&job, config.clone()), change)?;
    assert!(configure(&store, &job, request(&job, config), change).is_err());
    let revised = &resumed.plan;
    assert_eq!(
        original.plan.paper_target(submitted_unit),
        revised.paper_target(submitted_unit)
    );
    assert_eq!(
        original.plan.unit_payloads["0/1"],
        revised.unit_payloads["0/1"]
    );
    assert_ne!(
        original.plan.unit_payloads["0/2"],
        revised.unit_payloads["0/2"]
    );
    assert_eq!(resumed.units[0].status, InputUnitStatus::Confirmed);
    assert_eq!(
        resumed.units[0]
            .receipt
            .as_ref()
            .unwrap()
            .external_record_id,
        "mock-imitation-record"
    );
    assert!(
        resumed.units[1..]
            .iter()
            .all(|unit| unit.status.can_attempt())
    );
    assert_eq!(resumed.units[2].status, InputUnitStatus::Pending);
    assert_eq!(resumed.units[2].attempts, 0);
    assert!(resumed.units[2].error.is_none());
    let whole = plan::build(&job, request(&job, exam(&job)))?;
    assert!(plan::replan::units(&whole, Some(&original)).is_err());
    Ok(())
}

#[test]
fn mismatched_whole_template_cannot_start_an_old_plan() -> Result<()> {
    let job = parsed_job("武汉新题型-U4.docx")?;
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    store.create(&job, Vec::new(), None, None)?;
    let mut config = exam(&job);
    config.province_id = "420000".into();
    config.province_label = "湖北省".into();
    config.city_id = "420100".into();
    config.city_label = "武汉市".into();
    config.grade_id = "7".into();
    config.grade_label = "七年级".into();
    config.paper_type_id = Some("3".into());
    config.paper_type_label = Some("单元测试题".into());
    let old = choice("old", "人教版 听说测试题模板");
    let new = choice("new", "人教听说测试题模板(新题型)");
    let templates = [
        (old.clone(), "听后记录并转述信息"),
        (new.clone(), "听后转述-新题型"),
    ]
    .into_iter()
    .map(|(name, retelling)| PaperTemplate {
        choice: name,
        enabled: true,
        category: PaperCategory::ListeningExam,
        province: Some(choice(&config.province_id, &config.province_label)),
        city: Some(choice(&config.city_id, &config.city_label)),
        stage: Some(choice(&config.stage_id, &config.stage_label)),
        grade: Some(choice(&config.grade_id, &config.grade_label)),
        question_types: [
            "听后选择-新题型",
            "听后应答-新题型",
            "模仿朗读-新题型",
            retelling,
        ]
        .map(|label| choice(label, label))
        .into(),
    })
    .collect();
    write_json(
        &store.root.join("paper-template-catalog.json"),
        &PaperTemplateCatalog {
            synced_at: 1,
            templates,
        },
    )?;
    config.template_id = old.id;
    config.template_name = old.label;
    let error = paper_options::validate_target(&store, &job, &config).unwrap_err();
    assert!(error.to_string().contains("题型与文稿不符"), "{error}");
    // A journal created before template validation must also stop before opening the browser.
    let saved = start(&store, &job, request(&job, config.clone()))?;
    assert!(begin_run(&store, &job, saved.version).is_err());
    assert_eq!(load(&store, job.id)?.unwrap().status, InputRunStatus::Ready);
    config.template_id = new.id;
    config.template_name = new.label;
    paper_options::validate_target(&store, &job, &config)?;
    let revised = configure(
        &store,
        &job,
        request(&job, config),
        PlanUpdate::Revise {
            expected_input_version: saved.version,
        },
    )?;
    assert_eq!(revised.run_id, saved.run_id);
    assert!(revised.can_run());
    let unit = &revised.units[0].unit;
    let target = revised.plan.paper_target(unit).context("缺少整套模板")?;
    let sorted: BTreeMap<String, serde_json::Value> =
        serde_json::from_value(serde_json::to_value(target)?)?;
    let clips = clips_for_unit(&job, unit);
    let expected = hash_bytes(&serde_json::to_vec(&(
        EntryKind::Paper,
        unit,
        sorted,
        clips,
    ))?);
    assert_eq!(revised.plan.unit_payloads[&unit.id], expected);
    Ok(())
}

#[test]
fn real_practice_documents_never_enter_whole_or_split_suite_mode() -> Result<()> {
    for file in [
        "江门九上U5（套卷）信息转述题改写.docx",
        "信息转述及询问信息 7上- U1.docx",
        "7上-U2-信息获取.docx",
        "Unit5 Play by the rules信息获取专项.docx",
        "模仿朗读-7上-U5-U6.docx",
        "九上Unit1模仿朗读(1).docx",
        "S1-听后应答.docx",
        "听后选择-7上 Starter Unit 1 Hello!.docx",
        "七上Starter Unit 1 Hello听后记录并转述信息专项-答案扩展(1).docx",
    ] {
        let job = parsed_job(file)?;
        assert!(
            job.manuscript.paper_practice_sections().is_empty(),
            "{file} 应识别为题型专项，不应出现套卷分开录入"
        );
        assert_eq!(
            job.manuscript.default_paper_category(),
            Some(PaperCategory::QuestionPractice),
            "{file}"
        );
        let split_error = plan::build(&job, request(&job, split(exam(&job)))).unwrap_err();
        assert!(
            split_error.to_string().contains("没有可拆分的套卷大题"),
            "{file}: {split_error}"
        );
        let mut practice_config = exam(&job);
        practice_config.category = PaperCategory::QuestionPractice;
        practice_config.paper_type_id = None;
        practice_config.paper_type_label = None;
        practice_config.template_id = "practice-template".into();
        practice_config.template_name = "专项模板".into();
        let built = plan::build(&job, request(&job, practice_config))?;
        assert!(!built.units.is_empty(), "{file}");
        for unit in &built.units {
            let target = built.paper_target(unit).context("缺少专项目标配置")?;
            assert_eq!(target.category, PaperCategory::QuestionPractice, "{file}");
            assert!(target.entry_mode.is_whole(), "{file}");
        }
    }
    Ok(())
}
