use super::*;

fn imitation_group() -> ReviewGroup {
    ReviewGroup {
        title: "模仿朗读".into(),
        entries: vec![ReviewEntry {
            id: 1,
            number: Some(1),
            prompt: "模仿朗读".into(),
            score: Some(6.0),
            preparation_seconds: Some(50),
            answer_seconds: Some(70),
            materials: vec![ReviewMaterial {
                segment_id: 1,
                source: None,
                plays: None,
                part: None,
                sheet_column: None,
                role: None,
                question_prompt: false,
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn imitation_fixture_page() -> String {
    r#"<!doctype html><meta charset="utf-8">
<style>
.qBox { display: block; width: 160px; height: 24px; cursor: pointer; }
.panel { display: none; }
.card { display: block; border: 1px solid #ddd; margin: 6px; padding: 4px; }
.editor-content { min-height: 24px; min-width: 120px; border: 1px solid silver; white-space: pre-wrap; }
</style>
<body>
<div class="partName">一、模仿朗读</div>
<div class="qBox" onclick="document.getElementById('panel').style.display='block'">第1题(录音题)</div>
<div id="panel" class="panel">
<div><span>听力原文</span><div class="rich-text-editor"><div class="editor-content" id="m-text" contenteditable="true"></div></div></div>
<div><span>原文音频</span><div class="examAudioContent"><input type="file" onchange="document.getElementById('m-name').textContent=this.files[0]?.name||''"><span class="showNameContent" id="m-name"></span></div></div>
<div class="card" id="c1">
<div>小题 1(录音题)</div>
<div><span>题干</span><div class="rich-text-editor"><div class="editor-content" id="c1-prompt" contenteditable="true"></div></div></div>
<div id="answers"></div>
<button onclick="addAnswer()">添加答案</button>
<div><span>分数</span><input id="c1-score"></div>
<div><span>答题时长(秒)</span><input id="c1-time"></div>
</div>
</div>
<script>
function addAnswer() {
  const count = document.querySelectorAll('#answers input').length + 1;
  document.getElementById('answers').insertAdjacentHTML('beforeend',
    '<div><span>答案' + count + '</span><input><button onclick="this.parentElement.remove()">删除</button></div>');
}
</script></body>"#
        .to_owned()
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn imitation_reading_fills_the_passage_into_reference_answers() -> Result<()> {
    let body = imitation_fixture_page();
    let (address, stop, page_fixture) = serve_fixture(body)?;
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let mut job = segmented_paper_job(&store, Uuid::new_v4(), imitation_group(), 1)?;
    let passage = "First line of the passage.\nSecond line of the passage.";
    job.manuscript.segments[0].text = passage.into();
    let suite = job
        .manuscript
        .review
        .as_ref()
        .context("缺少核对结构")?
        .groups[0]
        .clone();
    let mut browser = Browser::open_headless(
        &directory.path().join("browser"),
        &format!("http://{address}/"),
    )?;
    let result = (|| -> Result<()> {
        let mut page = browser.page();
        page.wait_for_text_timeout("第1题(录音题)", Duration::from_secs(10))?;
        fill_group(&mut page, &store, &job, &suite, ChoiceLayout::Inline)?;
        let actual = page.eval(
            r#"(() => {
                const value = selector => document.querySelector(selector)?.value ?? null;
                const text = id => document.getElementById(id)?.innerText ?? null;
                return {
                    prompt: text('c1-prompt'),
                    passage: text('m-text'),
                    audioName: text('m-name'),
                    answer: value('#answers input'),
                    score: value('#c1-score'),
                    time: value('#c1-time')
                };
            })()"#,
        )?;
        assert_eq!(actual["prompt"].as_str(), Some(""));
        assert_eq!(actual["passage"].as_str(), Some(passage));
        assert_eq!(actual["audioName"].as_str(), Some("0001.mp3"));
        assert_eq!(
            actual["answer"].as_str(),
            Some("First line of the passage. Second line of the passage.")
        );
        assert_eq!(actual["score"].as_str(), Some("6"));
        assert_eq!(actual["time"].as_str(), Some("70"));
        verify_saved_groups(&mut page, &job, &suite, ChoiceLayout::Inline)?;
        page.fill_expression("document.querySelector('#answers input')", "旧答案")?;
        let error = verify_saved_groups(&mut page, &job, &suite, ChoiceLayout::Inline)
            .expect_err("回读应发现参考答案与文稿不一致");
        assert!(format!("{error:#}").contains("答案"), "{error:#}");
        Ok(())
    })();
    let _ = browser.close();
    stop.store(true, Ordering::Relaxed);
    page_fixture.join().unwrap()?;
    result
}
