use super::*;

#[test]
#[ignore = "requires an installed Chromium browser"]
fn information_acquisition_uploads_question_audio_to_the_card_and_source_audio_to_the_section()
-> Result<()> {
    check_information_card("人教", "What did you hear? (A duck. / A bird. / A cat.)")
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn waiyan_information_card_keeps_options_on_the_second_line() -> Result<()> {
    check_information_card("外研", "What did you hear?\n(A duck. / A bird. / A cat.)")
}

fn check_information_card(edition: &str, expected_prompt: &str) -> Result<()> {
    let body = r#"<!doctype html><meta charset="utf-8">
                <style>
                    .editor-content {min-height: 25px; border: 1px solid silver; white-space: pre-wrap}
                    .qBox,.addOptionBtn,.deleteBtn {cursor: pointer}
                    .deleteBtn {width: 24px; height: 20px; background: silver}
                </style>
                <body><main>
                <nav>
                    <div class="partName">二、信息获取</div>
                    <div class="subsections">
                    <div class="oneWord">第一节 听选信息（共3分）</div>
                    <div class="qBox" onclick="if (!event.isTrusted) {document.querySelector('.isSelectBox').classList.remove('isSelectBox');this.classList.add('isSelectBox');document.getElementById('questions').hidden=false}">第2题(录音题)</div>
                    <div class="qBox">第3题(录音题)</div>
                    <div class="oneWord">第二节 回答问题（共1.5分）</div><div class="qBox isSelectBox">第4题(录音题)</div>
                    </div>
                </nav>
                <div id="questions" hidden>
                <section hidden><div><span>原文音频</span><div class="examAudioContent"><input type="file"></div></div></section>
                <section><div><span>听力原文</span><div id="recording" class="editor-content" contenteditable="true"></div></div>
                <div><span>原文音频</span><div class="examAudioContent"><input id="shared" type="file" onchange="document.getElementById('shared-name').textContent=this.files[0]?.name||'';document.getElementById('shared-count').textContent=String(Number(document.getElementById('shared-count').textContent)+1)"><span class="showNameContent" id="shared-name"></span></div></div>
                <span id="shared-count" style="display:none">0</span></section>
                <section class="optionBack"><div class="topContent"><span class="twoWord">小题 2(录音题)</span></div>
                <div><span>题干</span><div id="question" class="editor-content" contenteditable="true"></div></div>
                <div><label>题干音频<span>*</span></label><div class="examAudioContent"><input id="stem" type="file" onchange="document.getElementById('stem-name').textContent=this.files[0]?.name||''"><span class="showNameContent" id="stem-name"></span></div></div>
                <div><span>参考答案</span><div id="answers1"></div>
                <div class="addOptionBtn" onclick="document.getElementById('answers1').innerHTML='<div><span class=oneWord>答案1</span><input id=answer placeholder=请输入></div>'">添加答案</div></div>
                <div class="weightInputContent"><span>关键词得分权重</span><input id="weight" value="0.8"></div>
                <div><span>关键词</span><input id="keyword" placeholder="请输入关键词"></div>
                <div><span>错误回答</span><input id="wrong" placeholder="请输入错误回答"></div>
                <div><span>分数</span><input></div>
                <div><span>答题时长(秒)</span><input id="timing" value="8"></div></section>
                <section class="optionBack"><div class="topContent"><span class="twoWord">小题 3(录音题)</span></div>
                <div><span>题干</span><div id="question2" class="editor-content" contenteditable="true"></div></div>
                <div><span>参考答案</span><div><span class="oneWord">答案1</span><input id="answer2" placeholder="请输入"></div>
                <div><span class="oneWord">答案2</span><div class="el-input"><input id="extra-answer" value="stale" placeholder="请输入"></div>
                <div class="deleteBtn" onclick="this.parentElement.remove()"></div></div><div class="addOptionBtn">添加答案</div></div>
                <div class="weightInputContent"><span>关键词得分权重</span><input id="weight2" value="0.6"></div>
                <div><span>关键词</span><input id="keyword2" value="stale"></div>
                <div><span>错误回答</span><input id="wrong2" value="stale"></div>
                <div><span>分数</span><input></div>
                <div><span>答题时长(秒)</span><input id="timing2" value="8"></div></section>
                </div></main>"#;
    let (address, stop, page_fixture) = serve_fixture(body.to_owned())?;
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let shared_material = || ReviewMaterial {
        segment_id: 1,
        source: None,
        plays: None,
        part: None,
        sheet_column: None,
        role: None,
        question_prompt: false,
    };
    let group = ReviewGroup {
        title: "听选信息".into(),
        entries: vec![
            ReviewEntry {
                number: Some(1),
                prompt: "What did you hear?".into(),
                options: [("A", "A duck."), ("B", "A bird."), ("C", "A cat.")]
                    .map(|(label, text)| ReviewOption {
                        label: label.into(),
                        text: text.into(),
                        correct: label == "A",
                    })
                    .into(),
                answers: vec!["A duck.".into()],
                scoring: test_scoring(
                    "report*messages||reporting*messages",
                    Some("teacher||parents"),
                ),
                score: Some(1.5),
                answer_seconds: Some(9),
                materials: vec![
                    shared_material(),
                    ReviewMaterial {
                        segment_id: 2,
                        question_prompt: true,
                        ..shared_material()
                    },
                ],
                ..Default::default()
            },
            ReviewEntry {
                number: Some(2),
                prompt: "What did the girl say?".into(),
                answers: vec!["A duck.".into()],
                scoring: test_scoring("one hour||an hour", None),
                score: Some(1.0),
                answer_seconds: Some(8),
                materials: vec![shared_material()],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let job = test_paper_job(&store, Uuid::new_v4(), group.clone())?;
    let mut config = test_paper_config();
    config.template_name = format!("佛山{edition}八年级试卷模板（新）");
    let layout = ChoiceLayout::for_paper(&job, &config, &group.title);
    let result = (|| -> Result<()> {
        let mut browser = Browser::open_headless(
            &directory.path().join("browser"),
            &format!("http://{address}/"),
        )?;
        let mut page = browser.page();
        page.wait_for_text_timeout("第一节 听选信息（共3分）", Duration::from_secs(10))?;
        fill_group(&mut page, &store, &job, &group, layout)?;
        let actual = page.eval(
            r#"[
                document.querySelector('#recording').innerText,
                document.querySelector('#question').innerText,
                document.querySelector('#shared').files[0]?.name,
                document.querySelector('#stem').files[0]?.name,
                document.querySelector('#shared-name').textContent,
                document.querySelector('#shared-count').textContent,
                document.querySelector('#stem-name').textContent,
                document.querySelector('#answer').value,
                document.querySelector('#timing').value,
                document.querySelector('#weight').value,
                document.querySelector('#keyword').value,
                document.querySelector('#wrong').value,
                document.querySelector('#question2').innerText,
                document.querySelector('#answer2').value,
                document.querySelector('#extra-answer') === null,
                document.querySelector('#keyword2').value,
                document.querySelector('#wrong2').value,
                document.querySelector('#weight2').value,
                Array.from(document.querySelectorAll('.examAudioContent')).filter(el => el.getBoundingClientRect().width > 0).length,
            ]"#,
        )?;
        assert_eq!(
            actual,
            json!([
                "Recording 1.",
                expected_prompt,
                "0001.mp3",
                "0002.mp3",
                "0001.mp3",
                "1",
                "0002.mp3",
                "A duck.",
                "8",
                "0.8",
                "report*messages||reporting*messages",
                "teacher||parents",
                "What did the girl say?",
                "A duck.",
                true,
                "one hour||an hour",
                "",
                "0.6",
                2
            ])
        );
        verify_saved_groups(&mut page, &job, &group, layout)?;
        if edition == "外研" {
            let editor = "document.querySelector('#question')";
            page.fill_expression(editor, &expected_prompt.replace('\n', " "))?;
            let error = verify_saved_groups(&mut page, &job, &group, layout)
                .expect_err("题干和选项保存后变回同一行时不能确认录入");
            assert!(format!("{error:#}").contains("分行"), "{error:#}");
            page.fill_expression(editor, expected_prompt)?;
        }
        page.fill_expression("document.querySelector('#wrong')", "teacher|parents")?;
        let error = verify_saved_groups(&mut page, &job, &group, layout).unwrap_err();
        assert!(format!("{error:#}").contains("「错误回答」与文稿不一致"));
        page.fill_expression("document.querySelector('#wrong')", "teacher||parents")?;
        page.eval("document.querySelector('#shared-name').textContent = ''")?;
        let error = verify_saved_groups(&mut page, &job, &group, layout).unwrap_err();
        assert!(
            format!("{error:#}").contains("缺少已保存的音频"),
            "保存后的页面缺少音频时必须判定失败：{error:#}"
        );
        let _ = browser.close();
        Ok(())
    })();
    stop.store(true, Ordering::Relaxed);
    page_fixture.join().unwrap()?;
    result
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn missing_stem_audio_field_does_not_borrow_a_sibling_card_region() -> Result<()> {
    let body = r#"<!doctype html><meta charset="utf-8">
                <style>.editor-content {min-height: 25px; border: 1px solid silver; white-space: pre-wrap}</style>
                <body><button>第一节听选信息</button>
                <section><div><span>听力原文</span><div id="recording" class="editor-content" contenteditable="true"></div></div>
                <div><span>原文音频</span><div class="examAudioContent"><input id="shared" type="file" onchange="document.getElementById('shared-name').textContent=this.files[0]?.name||''"><span class="showNameContent" id="shared-name"></span></div></div></section>
                <section class="cards">
                <div class="card"><span>小题 1(录音题)</span>
                <div><span>题干</span><div id="q1" class="editor-content" contenteditable="true"></div></div>
                <div><label>题干音频<span>*</span></label><div class="examAudioContent"><input id="stem1" type="file" onchange="document.getElementById('stem1-name').textContent=this.files[0]?.name||''"><span class="showNameContent" id="stem1-name"></span></div></div>
                <div><span>答案1</span><input id="a1"></div><button>添加答案</button>
                <div><span>分数</span><input></div>
                <div><span>答题时长(秒)</span><input id="t1" value="8"></div></div>
                <div class="card"><span>小题 2(录音题)</span>
                <div><span>题干</span><div id="q2" class="editor-content" contenteditable="true"></div></div>
                <div><span>题干音频</span></div>
                <div><span>答案1</span><input id="a2"></div><button>添加答案</button></div>
                </section>"#;
    let (address, stop, page_fixture) = serve_fixture(body.to_owned())?;
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let material = |segment_id: u32, question_prompt: bool| ReviewMaterial {
        segment_id,
        source: None,
        plays: None,
        part: None,
        sheet_column: None,
        role: None,
        question_prompt,
    };
    let group = ReviewGroup {
        title: "听选信息".into(),
        entries: vec![
            ReviewEntry {
                number: Some(1),
                prompt: "What did you hear?".into(),
                answers: vec!["A duck.".into()],
                score: Some(1.0),
                answer_seconds: Some(8),
                materials: vec![material(1, false), material(2, true)],
                ..Default::default()
            },
            ReviewEntry {
                number: Some(2),
                prompt: "What did the girl say?".into(),
                answers: vec!["A duck.".into()],
                score: Some(1.0),
                answer_seconds: Some(8),
                materials: vec![material(3, true)],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let job = segmented_paper_job(&store, Uuid::new_v4(), group.clone(), 3)?;
    let result = (|| -> Result<()> {
        let mut browser = Browser::open_headless(
            &directory.path().join("browser"),
            &format!("http://{address}/"),
        )?;
        let mut page = browser.page();
        page.wait_for_text_timeout("第一节听选信息", Duration::from_secs(10))?;
        let error = fill_group(&mut page, &store, &job, &group, ChoiceLayout::Inline)
            .expect_err("题卡内缺少题干音频字段时不能借用兄弟题卡的控件");
        let message = format!("{error:#}");
        assert!(message.contains("第2题"), "{message}");
        assert!(message.contains("题干音频"), "{message}");
        assert!(message.contains("没有找到"), "{message}");
        assert_eq!(
            page.eval("document.getElementById('stem1-name').textContent")?
                .as_str(),
            Some("0002.mp3"),
            "兄弟题卡的题干音频不能被覆盖"
        );
        assert_eq!(
            page.eval("document.getElementById('stem1').files[0]?.name")?
                .as_str(),
            Some("0002.mp3")
        );
        assert_eq!(
            page.eval("document.getElementById('shared-name').textContent")?
                .as_str(),
            Some("0001.mp3")
        );
        assert_eq!(
            page.eval("document.body.innerText.includes('0003.mp3')")?
                .as_bool(),
            Some(false),
            "缺失字段不能把第三段音频传到任何现有控件"
        );
        assert_eq!(
            page.eval(
                "(() => { const card = document.querySelectorAll('.card')[1]; const label = Array.from(card.querySelectorAll('span')).find(el => el.textContent.trim() === '题干音频'); let node = label; let found = 0; for (let i = 0; i < 8 && node; i++) { node = node.parentElement; found = node ? node.querySelectorAll('.examAudioContent').length : 0; if (found === 1) break; } return found; })()"
            )?
            .as_u64(),
            Some(1),
            "反例页面必须存在一个越界可达的兄弟题卡音频控件（旧行为会误用它）"
        );
        let _ = browser.close();
        Ok(())
    })();
    stop.store(true, Ordering::Relaxed);
    page_fixture.join().unwrap()?;
    result
}
