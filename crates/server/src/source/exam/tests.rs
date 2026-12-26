use super::*;
use anyhow::Context;
use wordtts_protocol::{
    MAX_SEGMENT_CHARS, ReviewFigureContent, ReviewGroup, ReviewImageFormat, SegmentKind,
    SourceFormat, VoiceRole,
};

fn sample(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/documents")
        .join(name)
}

fn parse_sample(name: &str) -> Result<(Docx, ManuscriptReview, Segments)> {
    let docx = super::super::docx::read(&sample(name))?;
    let mut segments = Segments::default();
    let review = parse(&docx, name, &mut segments)?.ok_or_else(|| anyhow::anyhow!("未识别试卷"))?;
    Ok((docx, review, segments))
}

#[test]
fn record_retelling_extension_keeps_long_answers_and_shared_recording() -> Result<()> {
    let (docx, review, segments) =
        parse_sample("七上Starter Unit 1 Hello听后记录并转述信息专项-答案扩展(1).docx")?;
    let long = docx
        .paragraphs
        .iter()
        .find(|paragraph| paragraph.number == 32)
        .expect("第 32 段参考答案");
    assert!(long.text.chars().count() > 6000);
    assert!(
        segments
            .items
            .iter()
            .all(|segment| segment.text.chars().count() <= MAX_SEGMENT_CHARS)
    );
    let major = &review.groups[0].groups[0];
    assert_eq!(major.title, "听后记录并转述信息");
    assert!(major.entries.is_empty());
    assert_eq!(
        major
            .groups
            .iter()
            .map(|group| group.title.as_str())
            .collect::<Vec<_>>(),
        ["第一节 · 听后记录", "第二节 · 信息转述"]
    );
    let recorded = &major.groups[0];
    assert_eq!(recorded.entries.len(), 3);
    assert_eq!(
        recorded
            .entries
            .iter()
            .map(|entry| entry.number)
            .collect::<Vec<_>>(),
        [Some(17), Some(18), Some(19)]
    );
    assert_eq!(recorded.entries[0].answers, ["greet"]);
    assert_eq!(recorded.entries[1].answers, ["spell"]);
    assert_eq!(recorded.entries[2].answers, ["conversation"]);
    assert!(
        recorded
            .entries
            .iter()
            .all(|entry| entry.answer_source.is_some())
    );
    let retelling = &major.groups[1].entries[0];
    assert_eq!(retelling.number, Some(20));
    assert_eq!(retelling.answers.len(), 15);
    assert!(retelling.answer_source.unwrap().contains(long.number));
    assert!(retelling.answers.iter().all(|answer| {
        answer.starts_with("Amy Lee helps make English name cards")
            && answer.ends_with("takes it to his reading group.")
            && answer.chars().count() > 300
    }));
    let shared = recorded.entries[0].materials[0].segment_id;
    assert!(
        recorded
            .entries
            .iter()
            .all(|entry| entry.materials[0].segment_id == shared)
    );
    assert_eq!(retelling.materials[0].segment_id, shared);
    assert_eq!(segments.items.len(), 1);
    assert!(segments.items[0].text.starts_with("(W)Hello, I'm Amy Lee."));
    Ok(())
}

#[test]
fn record_retelling_preview_keeps_both_sections() -> Result<()> {
    let (_, review, segments) = parse_sample("七上Starter Unit 1 听说测试题（2026新题型）.docx")?;
    let major = &review.groups[0].groups[3];
    assert_eq!(major.title, "听后记录并转述信息");
    assert!(major.entries.is_empty());
    assert_eq!(
        major
            .groups
            .iter()
            .map(|group| group.title.as_str())
            .collect::<Vec<_>>(),
        ["第一节 · 听后记录", "第二节 · 信息转述"]
    );
    let recorded = &major.groups[0];
    assert_eq!(
        recorded
            .entries
            .iter()
            .map(|entry| entry.number)
            .collect::<Vec<_>>(),
        [Some(17), Some(18), Some(19)]
    );
    assert_eq!(recorded.entries[0].answers, ["classmate"]);
    let retelling = &major.groups[1].entries[0];
    assert_eq!(retelling.number, Some(20));
    assert_eq!(
        retelling.prompt,
        "Peter Brown is at his new school in Wuhan."
    );
    assert_eq!(review.counts().entries, 20);
    assert_eq!(segments.items.len(), 15);
    assert_eq!(
        recorded.entries[0].materials[0].segment_id,
        retelling.materials[0].segment_id
    );
    Ok(())
}

#[test]
fn numbered_imitation_keeps_each_question_text_and_position() -> Result<()> {
    let (_, review, segments) = parse_sample("九上Unit1模仿朗读(1).docx")?;
    let major = &review.groups[0].groups[0];
    assert_eq!(major.title, "模仿朗读");
    assert_eq!(major.entries.len(), 2);
    assert_eq!(
        major
            .entries
            .iter()
            .map(|entry| entry.number)
            .collect::<Vec<_>>(),
        [Some(16), Some(17)]
    );
    assert!(major.entries.iter().all(|entry| entry.prompt == "模仿朗读"
        && entry.preparation_seconds == Some(90)
        && entry.answer_seconds == Some(90)
        && entry.materials[0].plays == Some(2)));
    assert_eq!(segments.items.len(), 2);
    let first = &major.entries[0];
    assert_eq!(first.source, Some(SourceSpan { first: 2, last: 10 }));
    assert_eq!(
        first.materials[0].source,
        Some(SourceSpan { first: 5, last: 5 })
    );
    assert!(
        segments.items[0]
            .text
            .starts_with("In 2017, the new 480-kilometre")
    );
    let second = &major.entries[1];
    assert_eq!(
        second.source,
        Some(SourceSpan {
            first: 13,
            last: 21
        })
    );
    assert_eq!(
        second.materials[0].source,
        Some(SourceSpan {
            first: 16,
            last: 16
        })
    );
    assert!(
        segments.items[1]
            .text
            .starts_with("Great changes have taken place")
    );
    assert_ne!(
        first.materials[0].segment_id,
        second.materials[0].segment_id
    );
    assert!(
        segments
            .items
            .iter()
            .all(|segment| segment.language == Language::English)
    );
    Ok(())
}

#[test]
fn one_question_imitation_uses_its_section_score() -> Result<()> {
    fn find_group<'a>(groups: &'a [ReviewGroup], title: &str) -> Option<&'a ReviewGroup> {
        groups.iter().find_map(|group| {
            (group.title == title)
                .then_some(group)
                .or_else(|| find_group(&group.groups, title))
        })
    }

    let (_, review, _) = parse_sample("七上StarterUnit2听说测试题-信息转述答案扩展版.docx")?;
    let imitation = find_group(&review.groups, "模仿朗读").context("缺少模仿朗读")?;
    assert_eq!(imitation.entries.len(), 1);
    assert_eq!(imitation.entries[0].score, Some(7.0));
    Ok(())
}

#[test]
fn synthesized_segments_keep_the_character_limit() {
    let mut segments = Segments::default();
    let error = segments
        .append(
            &"a".repeat(MAX_SEGMENT_CHARS + 1),
            String::from("第 1 段"),
            SegmentKind::Text,
        )
        .unwrap_err();
    assert!(error.to_string().contains("文字过长"));
    assert!(segments.items.is_empty());
}

fn paragraph(number: u32, text: &str) -> Paragraph {
    Paragraph {
        number,
        text: text.to_owned(),
        heading: false,
        heading_format: false,
        centered: false,
        table: false,
        automatic_number: false,
        numbering_number: None,
        marked_red: Vec::new(),
        source_path: None,
    }
}

#[test]
fn recognizes_numbered_family_headings_without_a_parent_title() -> Result<()> {
    let mut docx = Docx {
        paragraphs: [
            "第一节 听选信息",
            "1. Who is speaking?",
            "A. Anna. B. Jack.",
            "录音稿：W: This is Anna.",
            "第２节 回答问题",
            "2. When is school?",
            "录音稿：School starts at eight.",
            "第3节：听后记录",
            "（W）Listen carefully.",
            "听后选择：Part 1",
            "3. Where is Anna?\nA. At home. B. At school.\n录音稿：W: I am at school.\n解析：3. B",
        ]
        .into_iter()
        .enumerate()
        .map(|(index, text)| paragraph(index as u32 + 1, text))
        .collect(),
        figures: Vec::new(),
        images: Vec::new(),
        drawings: Default::default(),
    };
    let mut segments = Segments::default();
    let review = parse(&docx, "专项", &mut segments)?.unwrap();
    let groups = &review.groups[0].groups;
    assert_eq!(groups[0].title, "信息获取");
    assert_eq!(groups[0].groups[0].title, "听选信息");
    assert_eq!(groups[0].groups[1].title, "回答问题");
    assert_eq!(groups[1].title, "听后记录并转述信息");
    assert_eq!(groups[1].groups[0].entries[0].materials.len(), 1);
    assert_eq!(groups[2].title, "听后选择");
    assert_eq!(
        groups[2].entries[0].materials[0].source,
        Some(SourceSpan::paragraph(11))
    );
    assert!(
        !segments
            .items
            .iter()
            .any(|segment| segment.text.contains("解析"))
    );

    docx.paragraphs = [
        "第一节：听句应答",
        "（计算机语音提示）听下面 2 个句子。",
        "1. Good morning.\n2. How are you?",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, text)| paragraph(index as u32 + 1, text))
    .collect();
    let mut segments = Segments::default();
    let review = parse(&docx, "应答", &mut segments)?.unwrap();
    assert_eq!(review.groups[0].groups[0].groups[0].entries.len(), 2);
    assert_eq!(
        segments
            .items
            .iter()
            .map(|segment| segment.text.as_str())
            .collect::<Vec<_>>(),
        ["Good morning.", "How are you?",]
    );
    Ok(())
}

#[test]
fn real_legacy_info_documents_keep_their_question_boundaries() -> Result<()> {
    let parse_document = |name: &str| -> Result<ManuscriptReview> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/documents")
            .join(name);
        let docx = super::super::docx::read(&path)?;
        parse(&docx, name, &mut Segments::default())?.ok_or_else(|| anyhow::anyhow!("未识别试卷"))
    };
    let info = parse_document("7上-U2-信息获取.docx")?;
    let major = &info.groups[0].groups[0];
    assert_eq!(major.title, "信息获取");
    assert_eq!(major.groups.len(), 2);
    assert_eq!(major.groups[0].title, "听选信息");
    assert_eq!(major.groups[0].entries.len(), 6);
    assert_eq!(major.groups[1].title, "回答问题");
    assert_eq!(major.groups[1].entries.len(), 4);
    let entries = major
        .groups
        .iter()
        .flat_map(|group| &group.entries)
        .collect::<Vec<_>>();
    assert_eq!(
        entries.iter().map(|entry| entry.number).collect::<Vec<_>>(),
        (1..=10).map(Some).collect::<Vec<_>>()
    );
    assert!(entries[6].inferred_number && entries[7].inferred_number && entries[8].inferred_number);
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.materials[0].segment_id)
            .collect::<HashSet<_>>()
            .len(),
        4
    );
    assert_eq!(
        entries[0].materials[0].segment_id,
        entries[1].materials[0].segment_id
    );
    assert_eq!(
        entries[2].materials[0].segment_id,
        entries[3].materials[0].segment_id
    );
    assert_eq!(
        entries[4].materials[0].segment_id,
        entries[5].materials[0].segment_id
    );
    assert_eq!(entries[0].prompt, "What are Emma’s favourite stories?");
    assert_eq!(entries[0].options[0].text, "Fairy tales.");
    assert!(entries[0].options[0].correct);
    assert_eq!(entries[0].options[2].text, "Science stories.");
    assert_eq!(entries[0].answers.len(), 8);
    assert_eq!(entries[0].answers[0], "Fairy tales.");
    assert_eq!(entries[6].answers, ["The shadow play club."]);
    assert_eq!(entries[7].answers, ["Every Thursday."]);
    assert_eq!(entries[8].answers, ["Mr. Lin."]);
    assert_eq!(entries[9].answers, ["On the school stage."]);
    assert!(entries.iter().all(|entry| entry.score == Some(1.5)));
    assert!(entries.iter().all(|entry| entry.answer_seconds.is_none()));

    let filename = "7上-U6-信息获取(1).docx";
    let manuscript = super::super::parse(
        &sample(filename),
        filename.to_owned(),
        wordtts_protocol::SourceFormat::Docx,
    )?
    .manuscript;
    let u6 = manuscript.review.unwrap();
    let groups = &u6.groups[0].groups[0].groups;
    let choices = &groups[0].entries;
    assert_eq!(choices.len(), 6);
    assert_eq!(choices[0].prompt, "What are the two goats doing?");
    assert_eq!(choices[0].options.len(), 3);
    assert_eq!(
        choices
            .iter()
            .flat_map(|entry| &entry.options)
            .filter(|option| option.correct)
            .map(|option| option.label.as_str())
            .collect::<Vec<_>>(),
        ["B", "A", "B", "C", "A", "C"]
    );
    assert_eq!(choices[0].answers, ["Running around a big box."]);
    let responses = &groups[1].entries;
    assert_eq!(responses.len(), 4);
    assert_eq!(responses[0].answers, ["The Animal Helpers Program."]);
    assert_eq!(
        responses[3].answers,
        ["Because they help people walk safely."]
    );
    assert!(responses.iter().all(|entry| entry.answer_source.is_some()));
    assert_eq!(u6.counts().recordings, 4);
    assert_eq!(u6.counts().materials, 14);
    for entry in choices.iter().chain(responses) {
        let [_, stem] = entry.materials.as_slice() else {
            panic!("题目缺少录音稿或题干音频")
        };
        let number = entry.number.unwrap();
        assert!(stem.question_prompt);
        let segment = manuscript
            .segments
            .iter()
            .find(|segment| segment.id == stem.segment_id)
            .unwrap();
        assert_eq!(segment.text, entry.prompt);
        assert_eq!(
            segment.filename_stem.as_deref(),
            Some(format!("问题{number}").as_str())
        );
        assert_eq!(
            segment.utterances().next().unwrap().slot,
            if number % 2 == 1 {
                wordtts_protocol::VoiceSlot::EnglishMale
            } else {
                wordtts_protocol::VoiceSlot::EnglishFemale
            }
        );
    }

    let (_, retelling, retelling_audio) = parse_sample("信息转述及询问信息 7上- U1.docx")?;
    let major = &retelling.groups[0].groups[0];
    assert_eq!(major.title, "信息转述及询问");
    assert_eq!(major.groups.len(), 2);
    assert_eq!(major.groups[0].title, "信息转述");
    assert_eq!(major.groups[0].entries.len(), 1);
    assert_eq!(major.groups[0].entries[0].score, Some(6.0));
    let entry = &major.groups[0].entries[0];
    assert_eq!(entry.materials.len(), 3);
    assert!(entry.materials[0].role.is_none());
    assert!(
        entry.materials[1..]
            .iter()
            .all(|part| part.role.as_deref() == Some(wordtts_protocol::QUESTION_STEM_ROLE))
    );
    assert!(entry.prompt.starts_with("你的介绍可以这样开始"));
    let spoken_cues: Vec<_> = entry.materials[1..]
        .iter()
        .map(|material| {
            retelling_audio
                .items
                .iter()
                .find(|segment| segment.id == material.segment_id)
                .unwrap()
                .text
                .as_str()
        })
        .collect();
    assert_eq!(
        spoken_cues,
        [
            "你将听到 Emma 介绍她的计划卡，录音播放两遍。请根据所听到的内容，选择思维导图中的正确信息，在 50 秒钟内转述介绍，包含以下要点。",
            "你的介绍可以这样开始：Let me tell you about Emma’s plan card."
        ]
    );
    assert_eq!(major.groups[1].title, "询问信息");
    assert_eq!(major.groups[1].entries.len(), 2);
    assert!(
        major.groups[1]
            .entries
            .iter()
            .all(|entry| entry.score == Some(1.5))
    );
    assert_eq!(major.groups[1].entries[0].number, Some(11));
    assert_eq!(major.groups[1].entries[1].number, Some(12));
    assert!(major.groups[1].entries.iter().all(|entry| {
        entry.materials.is_empty()
            && entry.preparation_seconds.is_none()
            && entry.answer_seconds.is_none()
    }));
    assert!(major.groups[1].entries[0].guidance_text.is_some());
    assert_eq!(
        major.groups[1].entries[0].answers,
        ["What problem may you have with your plan?"]
    );
    assert_eq!(
        major.groups[1].entries[1].answers,
        ["How will you make your plan better?"]
    );
    assert_eq!(retelling.counts().entries, 3);
    Ok(())
}

#[test]
fn info_answer_questions_keep_alternatives_in_one_field() -> Result<()> {
    let paragraphs = vec![
        paragraph(1, "第一节 回答问题（1.5 分）"),
        paragraph(2, "听下面一段独白，请口头回答问题。"),
        paragraph(3, "9. How long did it take her?"),
        paragraph(
            4,
            "参考答案：One hour. / An hour.\n关键词：one hour||an hour",
        ),
        paragraph(5, "录音稿：W: It took me one hour."),
    ];
    let mut group = ReviewGroup::default();
    info_acquisition(
        &paragraphs,
        &mut group,
        &[],
        &mut Segments::default(),
        false,
    )?;
    assert_eq!(group.groups[0].entries.len(), 1);
    let entry = &group.groups[0].entries[0];
    assert_eq!(entry.number, Some(9));
    assert_eq!(entry.score, Some(1.5));
    assert_eq!(entry.answers, ["One hour.", "An hour."]);
    let keyword = entry.scoring.keyword.as_ref().unwrap();
    assert_eq!(keyword.text, "one hour||an hour");
    assert_eq!(keyword.source, SourceSpan::paragraph(4));
    assert!(entry.scoring.wrong_answer.is_none());
    Ok(())
}

#[test]
fn rubric_appendix_binds_to_the_numbered_answer_above_each_rule() -> Result<()> {
    let lines = [
        "第一节 听选信息（共2小题，每小题1.5分）",
        "听下面一段录音，回答第1-2两个问题。",
        "1. Where is Lucy going?",
        "(To the zoo. / To the park. / To the museum.)",
        "2. Who is busy?",
        "(Lucy. / Lucy's parents. / The boy's parents.)",
        "听力原文：W: I'm going to the zoo.",
        "参考答案：",
        "1. To the zoo. / The zoo.",
        "关键词：go*zoo||visit*zoo",
        "错误回答：park||visit*museum",
        "错误回答1：ignored legacy row",
        "2. The boy's parents.",
        "关键词：boy's parents",
        "错误答案：Lucy",
        "第二节 回答问题（共1小题，每小题1.5分）",
        "3. How old is Tommy?",
        "录音稿：(W) Tommy is thirteen.",
        "参考答案：3. Thirteen. / He is thirteen.",
        "关键词：thirteen",
    ];
    let paragraphs: Vec<_> = lines
        .iter()
        .enumerate()
        .map(|(index, text)| paragraph(index as u32 + 1, text))
        .collect();
    let mut group = ReviewGroup::default();
    let mut segments = Segments::default();
    info_acquisition(&paragraphs, &mut group, &[], &mut segments, false)?;
    let [first, second] = group.groups[0].entries.as_slice() else {
        panic!("听选信息应保留两道题");
    };
    assert_eq!(first.answers, ["To the zoo.", "The zoo."]);
    let keyword = first.scoring.keyword.as_ref().unwrap();
    let wrong_answer = first.scoring.wrong_answer.as_ref().unwrap();
    assert_eq!(keyword.text, "go*zoo||visit*zoo");
    assert_eq!(keyword.source, SourceSpan::paragraph(10));
    assert_eq!(wrong_answer.text, "park||visit*museum");
    assert_eq!(wrong_answer.source, SourceSpan::paragraph(11));
    assert_eq!(first.score, Some(1.5));
    assert_eq!(second.answers, ["The boy's parents."]);
    assert_eq!(
        second.scoring.keyword.as_ref().unwrap().text,
        "boy's parents"
    );
    let wrong_answer = second.scoring.wrong_answer.as_ref().unwrap();
    assert_eq!(wrong_answer.text, "Lucy");
    assert_eq!(wrong_answer.source, SourceSpan::paragraph(15));
    let third = &group.groups[1].entries[0];
    assert_eq!(third.answers, ["Thirteen.", "He is thirteen."]);
    assert_eq!(third.scoring.keyword.as_ref().unwrap().text, "thirteen");
    assert!(third.scoring.wrong_answer.is_none());
    assert!(
        segments.items.iter().all(|item| {
            !item.text.contains("关键词") && !item.text.contains("错误回答")
        })
    );
    Ok(())
}

#[test]
fn preserves_paper_scoring_keywords_and_wrong_answers() {
    let paragraphs = vec![
        paragraph(1, "1. 听下面一段对话，回答以下问题。共2小题，每小题5分"),
        paragraph(2, "录音原文：M: Where did you go last night?"),
        paragraph(3, "W: I went to the library."),
        paragraph(4, "Q: What did the woman do last night?"),
        paragraph(5, "关键词：library"),
        paragraph(6, "错误回答：watched*TV||stayed*home"),
        paragraph(7, "参考答案：She went to the library."),
    ];
    let mut group = ReviewGroup::default();
    let mut segments = Segments::default();
    response(&paragraphs, &mut group, &[], &mut segments, "应答", false).unwrap();
    assert_eq!(group.entries.len(), 1);
    let entry = &group.entries[0];
    assert_eq!(entry.score, Some(5.0));
    assert_eq!(entry.scoring.keyword.as_ref().unwrap().text, "library");
    assert_eq!(
        entry.scoring.wrong_answer.as_ref().unwrap().text,
        "watched*TV||stayed*home"
    );
    assert_eq!(entry.answers, ["She went to the library."]);
    assert_eq!(entry.answer_source, Some(SourceSpan::paragraph(7)));
}

#[test]
fn retelling_preserves_question_specific_scoring_and_rubrics() {
    let paragraphs = vec![
        paragraph(1, "听后转述：本题10分"),
        paragraph(
            2,
            "录音原文：M: Our school will hold a sports meeting on Friday.",
        ),
        paragraph(3, "请根据以下要点转述：school sports meeting"),
        paragraph(4, "关键词：Friday*sports meeting"),
        paragraph(5, "错误回答：Sunday||canceled"),
        paragraph(
            6,
            "参考答案：Our school will hold a sports meeting on Friday.",
        ),
    ];
    let mut segments = Segments::default();
    let entry = retelling(&paragraphs, "听后转述", &[], &mut segments, None).unwrap();
    assert_eq!(entry.score, Some(10.0));
    assert_eq!(
        entry.scoring.keyword.as_ref().unwrap().text,
        "Friday*sports meeting"
    );
    assert_eq!(
        entry.scoring.wrong_answer.as_ref().unwrap().text,
        "Sunday||canceled"
    );
    assert_eq!(entry.materials.len(), 1);
    assert_eq!(
        segments.items[0].text,
        "M: Our school will hold a sports meeting on Friday."
    );
    assert_eq!(
        entry.answers,
        ["Our school will hold a sports meeting on Friday."]
    );
}

#[test]
fn standalone_answer_key_does_not_become_a_new_question() -> Result<()> {
    let paragraphs = vec![
        paragraph(1, "听下面一段录音，回答第1小题。"),
        paragraph(2, "1. What will she buy?"),
        paragraph(3, "A. A pen. B. A notebook."),
        paragraph(4, "录音稿：I will buy a notebook."),
        paragraph(5, "答案："),
        paragraph(6, "1. B"),
    ];
    let entries = selection(
        &paragraphs,
        "听后选择",
        &[],
        &mut Segments::default(),
        false,
    )?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].number, Some(1));
    assert_eq!(entries[0].answers, ["A notebook."]);
    assert!(entries[0].options[1].correct);
    assert_eq!(entries[0].answer_source, Some(SourceSpan::paragraph(6)));
    Ok(())
}

#[test]
fn foshan_bundle_keeps_all_three_shared_recordings_and_answer_sources() -> Result<()> {
    let (_, review, _) = parse_sample("佛山七上Starter 1.docx")?;
    let suite = &review.groups[0];
    let imitation = &suite.groups[0].entries[0];
    assert_eq!(imitation.answers.len(), 1);
    assert!(imitation.answers[0].starts_with("Good morning, everyone!"));
    assert_eq!(imitation.answer_source, imitation.materials[0].source);

    let selection = &suite.groups[1].groups[0].entries;
    assert_eq!(selection.len(), 6);
    let counts = [6, 5, 3, 5, 5, 5];
    for (index, (entry, count)) in selection.iter().zip(counts).enumerate() {
        assert_eq!(entry.number, Some(index as u16 + 1));
        assert_eq!(entry.answers.len(), count);
        assert!(entry.answer_source.is_some());
        assert_eq!(
            entry.options.iter().filter(|option| option.correct).count(),
            1
        );
    }
    let scripts: Vec<_> = selection
        .chunks_exact(2)
        .map(|pair| {
            assert_eq!(
                pair[0].materials[0].segment_id,
                pair[1].materials[0].segment_id
            );
            pair[0].materials[0].segment_id
        })
        .collect();
    assert!(scripts.windows(2).all(|pair| pair[0] != pair[1]));
    Ok(())
}

fn synthetic(paragraphs: &[&str]) -> Docx {
    Docx {
        paragraphs: paragraphs
            .iter()
            .enumerate()
            .map(|(index, text)| paragraph(index as u32 + 1, text))
            .collect(),
        figures: Vec::new(),
        images: Vec::new(),
        drawings: Default::default(),
    }
}

#[test]
fn record_score_note_is_not_a_major_heading() -> Result<()> {
    let docx = synthetic(&[
        "听后选择：Part 1",
        "1. Where is Anna?",
        "A. At home. B. At school.",
        "录音稿：W: I am at school.",
        "听后记录共30分",
        "2. Who is Anna?",
        "A. A teacher. B. A student.",
        "录音稿：W: I am a student.",
    ]);
    let mut segments = Segments::default();
    let review = parse(&docx, "专项", &mut segments)?.unwrap();
    assert_eq!(review.groups[0].groups.len(), 1);
    let group = &review.groups[0].groups[0];
    assert_eq!(group.title, "听后选择");
    assert_eq!(
        group
            .entries
            .iter()
            .map(|entry| entry.number)
            .collect::<Vec<_>>(),
        [Some(1), Some(2)]
    );
    assert_eq!(segments.items.len(), 2);
    Ok(())
}

#[test]
fn a_numbered_foshan_heading_keeps_its_questions_without_score_parentheses() -> Result<()> {
    let (mut docx, original, original_audio) = parse_sample("佛山外研八上U6（综合）.docx")?;
    let first = docx
        .paragraphs
        .iter_mut()
        .find(|paragraph| paragraph.text.starts_with("一、模仿朗读"))
        .context("缺少模仿朗读标题")?;
    first.text = "一、模仿朗读 共1题，满分6分".into();
    let mut audio = Segments::default();
    let parsed = parse(&docx, "佛山外研八上U6（综合）", &mut audio)?.context("未识别套卷")?;
    assert!(parsed.paper_input_issue().is_none());
    assert_eq!(parsed.counts().entries, original.counts().entries);
    assert_eq!(parsed.groups[0].groups.len(), 3);
    assert_eq!(parsed.groups[0].groups[0].title, "模仿朗读");
    assert_eq!(parsed.groups[0].groups[0].entries[0].score, Some(6.0));
    assert_eq!(audio.items.len(), 24);
    for (old, actual) in original_audio.items.iter().zip(&audio.items) {
        assert_eq!((old.id, &old.text), (actual.id, &actual.text));
    }
    Ok(())
}

#[test]
fn locates_an_unsupported_numbered_paper_section() -> Result<()> {
    let docx = synthetic(&[
        "一、听后选择（共1题）",
        "1. Where is Anna?",
        "A. At home. B. At school.",
        "录音稿：W: I am at school.",
        "二、听后填空（共1题）",
        "2. Fill in the missing word.",
    ]);
    let mut audio = Segments::default();
    let review = parse(&docx, "听说测试题", &mut audio)?.context("未识别套卷")?;
    let issue = review.paper_input_issue().context("未报出无法拆分的大题")?;
    assert!(issue.message.contains("听后填空"));
    assert_eq!(issue.source, Some(docx.paragraphs[4].span()));
    assert_eq!(review.groups[0].groups.len(), 1);
    Ok(())
}

#[test]
fn latin_section_heading_cuts_the_previous_question_group() -> Result<()> {
    let docx = synthetic(&[
        "听后选择：Part 1",
        "1. Where is Anna?",
        "A. At home. B. At school.",
        "录音稿：W: I am at school.",
        "Section A",
        "2. Who is Anna?",
        "A. A teacher. B. A student.",
        "录音稿：W: I am a student.",
    ]);
    let mut segments = Segments::default();
    let review = parse(&docx, "专项", &mut segments)?.unwrap();
    assert_eq!(review.groups[0].groups.len(), 1);
    let group = &review.groups[0].groups[0];
    assert_eq!(group.entries.len(), 1);
    assert_eq!(group.entries[0].number, Some(1));
    assert_eq!(segments.items.len(), 1);
    assert_eq!(segments.items[0].text, "W: I am at school.");
    Ok(())
}

#[test]
fn record_retelling_without_second_section_keeps_answers_out_of_the_recording() -> Result<()> {
    let docx = synthetic(&[
        "听后记录并转述信息（共3小题，每小题1分，满分3分）",
        "第一节 听后记录",
        "(W) Hello, I'm Amy Lee.",
        "答题区域",
        "参考答案：",
        "17. greet",
        "18. spell",
        "19. conversation",
    ]);
    let mut segments = Segments::default();
    let review = parse(&docx, "专项", &mut segments)?.unwrap();
    let major = &review.groups[0].groups[0];
    assert_eq!(major.title, "听后记录并转述信息");
    assert_eq!(major.groups.len(), 1);
    let recorded = &major.groups[0];
    assert_eq!(recorded.source, Some(SourceSpan { first: 2, last: 4 }));
    assert_eq!(
        recorded
            .entries
            .iter()
            .map(|entry| entry.number)
            .collect::<Vec<_>>(),
        [Some(17), Some(18), Some(19)]
    );
    assert_eq!(recorded.entries[2].answers, ["conversation"]);
    assert_eq!(segments.items.len(), 1);
    assert_eq!(segments.items[0].text, "(W) Hello, I'm Amy Lee.");
    Ok(())
}

// 基线：旧版 question_types 解析器实跑输出（examples/baselines）。
#[test]
fn real_listening_choice_sample_matches_the_legacy_baseline() -> Result<()> {
    use anyhow::Context;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let baseline: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            root.join("baselines/parse/20260830-listening-choice-questions/docs/听后选择-7上 Starter Unit 1 Hello!.json"),
        )
        .context("读取听后选择基线失败")?,
    )?;
    let legacy = &baseline["parse_results"][0];
    let legacy_scripts: Vec<String> = legacy["items"]
        .as_array()
        .context("基线缺少录音稿")?
        .iter()
        .map(|item| item["text"].as_str().unwrap_or_default().to_owned())
        .collect();
    let legacy_questions = legacy["questions"].as_array().context("基线缺少题目")?;

    let filename = "听后选择-7上 Starter Unit 1 Hello!.docx";
    let (docx, review, segments) = parse_sample(filename)?;
    let _ = docx;
    let suite = &review.groups[0];
    let selection = suite
        .groups
        .iter()
        .find(|group| group.title == "听后选择")
        .context("未识别听后选择大题")?;
    assert_eq!(selection.entries.len(), legacy_questions.len());
    let mut materials = Vec::new();
    for entry in &selection.entries {
        let stem = entry.materials[0].segment_id;
        let segment = segments
            .items
            .iter()
            .find(|segment| segment.id == stem)
            .context("题目缺少录音稿")?;
        if !materials.contains(&segment.text) {
            materials.push(segment.text.clone());
        }
        assert_eq!(entry.options.len(), 3);
    }
    assert_eq!(materials, legacy_scripts);
    assert_eq!(
        selection
            .entries
            .iter()
            .map(|entry| entry.number)
            .collect::<Vec<_>>(),
        (1..=legacy_questions.len() as u16)
            .map(Some)
            .collect::<Vec<_>>()
    );
    Ok(())
}

#[test]
fn foshan_u6_final_document_separates_audio_and_platform_entry_data() -> Result<()> {
    fn find_group<'a>(groups: &'a [ReviewGroup], title: &str) -> Option<&'a ReviewGroup> {
        groups.iter().find_map(|group| {
            (group.title == title)
                .then_some(group)
                .or_else(|| find_group(&group.groups, title))
        })
    }

    let filename = "佛山七上U6（综合）(1).docx";
    let (_docx, review, parsed_segments) = parse_sample(filename)?;
    let imitation = find_group(&review.groups, "模仿朗读").context("缺少模仿朗读")?;
    assert_eq!(imitation.entries.len(), 1);
    assert_eq!(imitation.entries[0].number, None);
    assert!(
        !review
            .issues
            .iter()
            .any(|issue| issue.entry_id == Some(imitation.entries[0].id)
                && issue.message == "这道题缺少题号")
    );
    let acquisition = find_group(&review.groups, "听选信息").context("缺少听选信息")?;
    assert_eq!(acquisition.entries.len(), 6);
    assert_eq!(
        acquisition.entries[0]
            .options
            .iter()
            .map(|option| option.text.as_str())
            .collect::<Vec<_>>(),
        ["The elephant.", "The blue whale.", "The white whale."]
    );
    let answers = find_group(&review.groups, "回答问题").context("缺少回答问题")?;
    assert_eq!(answers.entries.len(), 4);
    assert_eq!(answers.entries[0].number, Some(7));

    let retelling = find_group(&review.groups, "信息转述").context("缺少信息转述")?;
    let entry = retelling.entries.first().context("缺少转述题")?;
    assert_eq!(entry.number, None);
    assert!(!review.issues.iter().any(|issue| {
        issue.entry_id == Some(entry.id) && issue.message == "这道题缺少题号"
    }));
    assert_eq!(entry.figure_ids.len(), 2);
    let diagram = review
        .figures
        .iter()
        .find(|figure| {
            entry.figure_ids.contains(&figure.id)
                && matches!(&figure.content, ReviewFigureContent::Diagram { .. })
        })
        .context("思维导图没有关联到转述题")?;
    let reading_prompt = entry
        .materials
        .iter()
        .filter_map(|material| {
            parsed_segments
                .items
                .iter()
                .find(|segment| segment.id == material.segment_id)
        })
        .find(|segment| segment.filename_stem.as_deref() == Some("信息转述阅图提示-1"))
        .context("未识别阅读思维导图提示语")?;
    assert_eq!(reading_prompt.text, "现在你有15秒钟的时间阅读思维导图。");
    let reading_span = entry
        .materials
        .iter()
        .find(|material| material.segment_id == reading_prompt.id)
        .and_then(|material| material.source)
        .context("阅图提示缺少原文位置")?;
    let captioned_diagram = review
        .figures
        .iter()
        .find(|figure| {
            entry.figure_ids.contains(&figure.id)
                && matches!(&figure.content, ReviewFigureContent::ParagraphRange { .. })
                && figure.source.contains(reading_span.first)
        })
        .context("第一张提示图未关联到阅图提示")?;
    assert!(captioned_diagram.source.contains(reading_span.first));
    assert!(matches!(
        &captioned_diagram.content,
        ReviewFigureContent::ParagraphRange { .. }
    ));
    assert_eq!(entry.figure_ids[0], captioned_diagram.id);
    assert_eq!(entry.figure_ids[1], diagram.id);

    let asking = find_group(&review.groups, "询问信息").context("缺少询问信息")?;
    assert_eq!(asking.entries.len(), 2);
    assert!(asking.entries[0].guidance_text.is_none());
    assert_eq!(asking.entries[0].preparation_seconds, Some(15));
    assert_eq!(asking.entries[0].answer_seconds, Some(8));
    assert_eq!(asking.entries[0].materials.len(), 2);
    assert_eq!(asking.entries[1].materials.len(), 1);

    let mut audio_manuscript = wordtts_protocol::Manuscript {
        filename: filename.into(),
        title: filename.into(),
        format: SourceFormat::Docx,
        segments: parsed_segments.items,
        review: Some(review),
    };
    super::super::speakers::populate(&mut audio_manuscript);
    let audio_source = audio_manuscript
        .segments
        .iter()
        .find(|segment| segment.filename_stem.as_deref() == Some("信息转述-1"))
        .context("音频生成解析缺少转述原文")?;
    assert!(audio_source.text.starts_with("(W)"));
    assert_eq!(audio_source.script[0].role, Some(VoiceRole::Female));
    assert!(audio_source.script[0].text.starts_with("I'm Lucy."));
    Ok(())
}

#[test]
fn region_title_does_not_override_retelling_source_structure() -> Result<()> {
    fn find_group<'a>(groups: &'a [ReviewGroup], title: &str) -> Option<&'a ReviewGroup> {
        groups.iter().find_map(|group| {
            (group.title == title)
                .then_some(group)
                .or_else(|| find_group(&group.groups, title))
        })
    }

    let filename = "佛山七上U6（综合）(1).docx";
    let docx = super::super::docx::read(&sample(filename))?;
    for title in [
        "佛山七上U6（综合）",
        "外研版七上U6（综合）",
        "江门七上U6（综合）",
    ] {
        let mut segments = Segments::default();
        let review = parse(&docx, title, &mut segments)?.context("未识别试卷")?;
        let entry = find_group(&review.groups, "信息转述")
            .and_then(|group| group.entries.first())
            .context("地区标题改变了信息转述识别")?;
        assert_eq!(entry.figure_ids.len(), 2, "{title}");
        let reading_cues = entry
            .materials
            .iter()
            .filter_map(|material| {
                segments
                    .items
                    .iter()
                    .find(|segment| segment.id == material.segment_id)
            })
            .filter(|segment| segment.filename_stem.as_deref() == Some("信息转述阅图提示-1"))
            .collect::<Vec<_>>();
        assert_eq!(reading_cues.len(), 1, "{title}");
        assert_eq!(reading_cues[0].text, "现在你有15秒钟的时间阅读思维导图。");
    }
    Ok(())
}

#[test]
fn every_demo_retelling_map_has_a_full_image() -> Result<()> {
    fn collect_groups<'a>(groups: &'a [ReviewGroup], output: &mut Vec<&'a ReviewGroup>) {
        for group in groups {
            output.push(group);
            collect_groups(&group.groups, output);
        }
    }

    let directory =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/documents");
    let dump_directory =
        std::env::var_os("WORDTTS_DRAWING_AUDIT_DIR").map(std::path::PathBuf::from);
    if let Some(directory) = &dump_directory {
        std::fs::create_dir_all(directory)?;
    }
    let mut checked = Vec::new();
    for file in std::fs::read_dir(&directory)? {
        let path = file?.path();
        if path.extension().and_then(|value| value.to_str()) != Some("docx") {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .context("示例文档文件名无效")?
            .to_owned();
        let docx = super::super::docx::read(&path)?;
        let mut segments = Segments::default();
        let Some(review) = parse(&docx, &name, &mut segments)? else {
            continue;
        };
        let mut groups = Vec::new();
        collect_groups(&review.groups, &mut groups);
        let retelling_groups = groups
            .into_iter()
            .filter(|group| group.is_information_retelling())
            .collect::<Vec<_>>();
        if retelling_groups.is_empty() {
            continue;
        }
        let rendered = crate::source::parse(&path, name.clone(), SourceFormat::Docx)?;
        if let (Some(directory), Some(pages)) = (&dump_directory, &rendered.pages) {
            for (index, page) in pages.pages.iter().enumerate() {
                std::fs::write(
                    directory.join(format!("{name}-page-{}.png", index + 1)),
                    page,
                )?;
            }
        }
        let directory = tempfile::tempdir()?;
        let store = crate::store::Store::open(directory.path().to_owned())?;
        let job = wordtts_protocol::Job {
            id: uuid::Uuid::now_v7(),
            created_at: 0,
            version: 1,
            stage: wordtts_protocol::Stage::Draft,
            archived: false,
            manuscript: rendered.manuscript,
            settings: Default::default(),
            voice_snapshot: Vec::new(),
            generation: 0,
            generation_paused: false,
            generation_stopped: false,
            approval: None,
            audio: Vec::new(),
            error: None,
        };
        store.create(&job, rendered.images, rendered.pages, None)?;
        for group in retelling_groups {
            for entry in &group.entries {
                let has_reading_cue = entry.materials.iter().any(|material| {
                    segments
                        .items
                        .iter()
                        .find(|segment| segment.id == material.segment_id)
                        .and_then(|segment| segment.filename_stem.as_deref())
                        .is_some_and(|stem| stem.starts_with("信息转述阅图提示-"))
                });
                let referenced = entry
                    .figure_ids
                    .iter()
                    .filter_map(|id| review.figures.iter().find(|figure| figure.id == *id))
                    .collect::<Vec<_>>();
                let map = referenced
                    .iter()
                    .find(|figure| match &figure.content {
                        ReviewFigureContent::ParagraphRange { points } => !points.is_empty(),
                        _ => true,
                    })
                    .with_context(|| format!("{name} 的信息转述题缺少导图或文字要点"))?;
                if has_reading_cue {
                    let prompt = referenced
                        .iter()
                        .find(|figure| {
                            matches!(&figure.content, ReviewFigureContent::ParagraphRange { points } if points.is_empty())
                        })
                        .context("带阅图提示的试卷缺少提示语区域")?;
                    anyhow::ensure!(prompt.id != map.id, "提示语和思维导图不能引用同一图块");
                }
                let asset = match &map.content {
                    ReviewFigureContent::ParagraphRange { .. } => {
                        crate::system_input::review_figure_path(&store, &job, map.id)?
                    }
                    ReviewFigureContent::Image { format } => {
                        store.review_image_path(job.id, map.id, *format)
                    }
                    _ => store.review_image_path(job.id, map.id, ReviewImageFormat::Png),
                };
                let decoded = image::open(&asset)
                    .with_context(|| format!("{name} 的阅读材料配图无法解码"))?
                    .into_rgba8();
                if let Some(directory) = &dump_directory {
                    decoded.save(directory.join(format!("{name}-{}.png", map.id)))?;
                }
                if matches!(&map.content, ReviewFigureContent::Diagram { .. }) {
                    anyhow::ensure!(
                        (1..=1800).contains(&decoded.width())
                            && (1..=1600).contains(&decoded.height()),
                        "{name} 的思维导图尺寸异常：{}×{}",
                        decoded.width(),
                        decoded.height()
                    );
                }
                if matches!(&map.content, ReviewFigureContent::ParagraphRange { .. }) {
                    assert_eq!(decoded.dimensions(), (1800, 800), "{name}");
                }
                let visible = decoded
                    .pixels()
                    .filter(|pixel| pixel.0[..3].iter().any(|color| *color < 245))
                    .count();
                anyhow::ensure!(visible > 100, "{name} 的阅读材料配图没有可见图形或文字");
                checked.push(name.clone());
            }
        }
    }
    assert!(
        !checked.is_empty(),
        "demo 文档中没有找到带阅图提示的信息转述题"
    );
    println!("检查了信息转述导图 demo：{}", checked.join("、"));
    Ok(())
}

#[test]
fn legacy_no_points_retelling_keeps_text_only_asking_guidance() -> Result<()> {
    fn find_group<'a>(groups: &'a [ReviewGroup], title: &str) -> Option<&'a ReviewGroup> {
        groups.iter().find_map(|group| {
            (group.title == title)
                .then_some(group)
                .or_else(|| find_group(&group.groups, title))
        })
    }

    let (_, review, segments) = parse_sample("信息转述及询问信息 7上- U1.docx")?;
    let asking = find_group(&review.groups, "询问信息").context("缺少询问信息")?;
    assert_eq!(asking.entries.len(), 2);
    assert_eq!(
        asking.entries[0].guidance_text.as_deref(),
        Some(
            "你希望了解更多，请根据以下提示向 Emma 提两个问题。每个问题有 15 秒钟的准备时间和 8 秒钟的提问时间。"
        )
    );
    assert!(asking.entries.iter().all(|entry| {
        entry.materials.is_empty()
            && entry.preparation_seconds.is_none()
            && entry.answer_seconds.is_none()
    }));
    let retelling = find_group(&review.groups, "信息转述")
        .and_then(|group| group.entries.first())
        .context("缺少信息转述题")?;
    assert!(retelling.preparation_seconds.is_none());
    assert!(retelling.answer_seconds.is_none());
    assert_eq!(segments.items.len(), 3);
    assert!(segments.items.iter().all(|segment| {
        !segment.text.contains("请你准备第一个问题")
            && !segment.text.contains("请你准备第二个问题")
            && !segment.text.contains("你希望了解更多")
            && !segment.text.contains("现在，你有 15 秒钟的时间准备")
    }));
    Ok(())
}

#[test]
fn docx_extraction_removes_legacy_zero_width_characters() -> Result<()> {
    let (_, _, segments) = parse_sample("模仿朗读-7上-U5-U6.docx")?;
    let text = segments
        .items
        .iter()
        .find(|segment| segment.text.contains("place the seed gently"))
        .context("缺少外网朗读段落")?;
    assert!(
        !text
            .text
            .contains(['\u{200b}', '\u{200c}', '\u{200d}', '\u{feff}', '\u{2060}'])
    );
    assert!(text.text.contains("place the seed gently"));
    Ok(())
}

#[test]
fn wuhan_response_keeps_option_lines_separate_from_scoring_markers() -> Result<()> {
    let mut docx = synthetic(&[
        "一、听后应答（共2小题，每小题1分）",
        "11. 听下面一个句子。",
        "Do you like fish?",
        "11.★Yes, I do.",
        "☆No, I'm not.",
        "*Yes, I can.\n答案：Yes, I do.\n关键字：yes*do||yes*like\n错误答案：no||can",
        "12. 听下面一个句子。",
        "Can you swim?",
        "★Yes, I do. ★Yes, I can.\n关键词：yes*can\n错误回答：do",
    ]);
    let offset = docx.paragraphs[8].text.find("Yes, I can.").unwrap();
    docx.paragraphs[8]
        .marked_red
        .push(offset..offset + "Yes, I can.".len());
    let mut segments = Segments::default();
    let review = parse(&docx, "应答专项", &mut segments)?.unwrap();
    let entries = &review.groups[0].groups[0].entries;
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[0].response_stem().as_deref(),
        Some("★Yes, I do. ★No, I'm not. ★Yes, I can.")
    );
    assert_eq!(entries[0].answers, ["Yes, I do."]);
    assert!(entries[0].options[0].correct);
    assert_eq!(
        entries[0].scoring.keyword.as_ref().unwrap().text,
        "yes*do||yes*like"
    );
    assert_eq!(
        entries[0].scoring.wrong_answer.as_ref().unwrap().text,
        "no||can"
    );
    assert_eq!(entries[1].answers, ["Yes, I can."]);
    assert_eq!(
        entries[1].response_stem().as_deref(),
        Some("★Yes, I do. ★Yes, I can.")
    );
    assert_eq!(entries[1].scoring.keyword.as_ref().unwrap().text, "yes*can");
    assert_eq!(segments.items.len(), 2);
    Ok(())
}

#[test]
fn response_answer_ignores_trailing_period_and_normalizes_scoring_spacing() -> Result<()> {
    let docx = synthetic(&[
        "一、听后应答（共1小题，每小题1分）",
        "11. 听下面一个句子。",
        "What club is he in?",
        "11.★The sports club.★The nature club.★The art club.",
        "答案：The nature club\n关键词：every Tuesday* Friday afternoon\n错误回答: sports || art",
    ]);
    let mut segments = Segments::default();
    let review = parse(&docx, "应答专项", &mut segments)?.unwrap();
    let entries = &review.groups[0].groups[0].entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].options.iter().position(|option| option.correct),
        Some(1)
    );
    assert_eq!(entries[0].answers, ["The nature club"]);
    assert_eq!(
        entries[0].scoring.keyword.as_ref().unwrap().text,
        "every Tuesday*Friday afternoon"
    );
    assert_eq!(
        entries[0].scoring.wrong_answer.as_ref().unwrap().text,
        "sports||art"
    );
    Ok(())
}

#[test]
fn payload_before_control_handles_fullwidth_bracket_with_space_without_panic() {
    assert_eq!(
        payload_before_control("Hello world（ 计算机屏幕显示）"),
        Some("Hello world")
    );
    assert_eq!(
        payload_before_control("Take notes 【 屏幕显示内容】"),
        Some("Take notes")
    );
    assert_eq!(
        payload_before_control("Answer here( 参考答案：yes)"),
        Some("Answer here")
    );
}

#[test]
fn letter_options_does_not_bleed_trailing_red_space_into_next_option() {
    let text = "A. apple   B. banana   C. orange";
    let b_start = text.find("B.").unwrap();
    let paragraph = Paragraph {
        number: 1,
        text: text.to_owned(),
        heading: false,
        heading_format: false,
        centered: false,
        table: false,
        automatic_number: false,
        numbering_number: None,
        marked_red: vec![0..b_start],
        source_path: None,
    };
    let options = letter_options(&paragraph);
    assert_eq!(options.len(), 3);
    assert!(options[0].correct);
    assert!(!options[1].correct);
    assert!(!options[2].correct);
}
