use super::*;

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
                <div class="weightInputContent"><span>关键词得分权重</span><input id="w1"></div>
                <div><span>关键词 1</span><input id="k1"></div><button>添加关键词</button>
                <div><span>错误回答1</span><input id="e1"></div><button>添加错误回答</button>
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
                keywords: vec!["duck".into()],
                wrong_answers: vec!["dog".into()],
                keyword_weight: Some(0.8),
                score: Some(1.0),
                answer_seconds: Some(8),
                materials: vec![material(1, false), material(2, true)],
                ..Default::default()
            },
            ReviewEntry {
                number: Some(2),
                prompt: "What did the girl say?".into(),
                answers: vec!["A duck.".into()],
                keywords: vec!["quack".into()],
                wrong_answers: vec!["meow".into()],
                keyword_weight: Some(0.5),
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
        let error = fill_group(&mut page, &store, &job, &group)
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
