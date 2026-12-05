use super::*;
use wordtts_protocol::{MAX_SEGMENT_CHARS, SegmentKind};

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
        drawing_owners: Default::default(),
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
    assert_eq!(entries[9].answers[0], "On the school stage.");
    assert!(entries.iter().all(|entry| entry.score == Some(1.5)));
    assert!(entries.iter().all(|entry| entry.answer_seconds == Some(8)));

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
    assert_eq!(entry.materials.len(), 6);
    assert!(entry.materials[0].role.is_none());
    assert!(
        entry.materials[1..]
            .iter()
            .all(|part| part.role.as_deref() == Some(wordtts_protocol::QUESTION_STEM_ROLE))
    );
    assert!(entry.prompt.starts_with("你的介绍可以这样开始"));
    let spoken_cues: Vec<_> = entry.materials[2..5]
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
            "现在，你有 15 秒钟的时间准备。",
            "下面请听录音两遍。",
            "下面你有 50 秒钟的时间准备。"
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
    assert_eq!(major.groups[1].entries[0].materials.len(), 2);
    assert_eq!(major.groups[1].entries[1].materials.len(), 1);
    assert!(
        major.groups[1]
            .entries
            .iter()
            .all(|entry| entry.preparation_seconds == Some(15) && entry.answer_seconds == Some(8))
    );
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
    info_acquisition(&paragraphs, &mut group, &[], &mut Segments::default())?;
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
    info_acquisition(&paragraphs, &mut group, &[], &mut segments)?;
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
    response(&paragraphs, &mut group, &[], &mut segments, "应答").unwrap();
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
    let entries = selection(&paragraphs, "听后选择", &[], &mut Segments::default())?;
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
        drawing_owners: Default::default(),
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
