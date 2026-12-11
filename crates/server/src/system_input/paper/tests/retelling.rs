use super::*;
use anyhow::Result;
use std::time::Duration;
use wordtts_protocol::{
    Language, ReviewDocumentBlock, ReviewDocumentPage, ReviewDocumentRender, ReviewEntry,
    ReviewFigure, ReviewFigureContent, ReviewGroup, ReviewImageFormat, ReviewKind, ReviewLayout,
    ReviewMaterial, Segment, SourceSpan,
};

fn segment(id: u32, stem: &str, text: &str) -> Segment {
    Segment {
        id,
        location: format!("第{id}段"),
        text: text.into(),
        language: Language::Chinese,
        kind: Default::default(),
        included: true,
        filename_stem: Some(stem.into()),
        voice_role: None,
        script: Vec::new(),
    }
}

fn material(segment_id: u32, question_prompt: bool) -> ReviewMaterial {
    ReviewMaterial {
        segment_id,
        source: None,
        plays: None,
        part: None,
        sheet_column: None,
        role: None,
        question_prompt,
    }
}

fn inquiry_card(number: u16, prefix: &str, prompt: &str) -> String {
    r#"
<div class="rightMiddleContent" id="root-{prefix}">
  <div class="textAudioContent">
    <span class="textWord">题目指导文字</span>
    <div class="rich-text-editor"><div class="editor-content" contenteditable="true">旧准备提示</div></div>
    <span class="textWord">题目指导文字音频</span>
    <div class="examAudioContent"><input type="file" onchange="audioChanged(this)"><span class="showNameContent"></span></div>
    <span class="textWord">题目指导文字播放次数(次)</span><input value="99">
  </div>
  <div><span class="textWord">等待时长(秒)</span><input id="{prefix}-preparation" value="99"></div>
  <div class="optionBack" id="{prefix}">
    <span>小题 {number}(录音题)</span>
    <span>题干</span><div class="rich-text-editor"><div class="editor-content" contenteditable="true">旧题干</div></div>
    <div class="answer-row"><span>答案1</span><input id="{prefix}-answer-1" value="旧答案"></div>
    <button onclick="addAnswer(this,'{prefix}')">添加答案</button>
    <div><span>分数</span><input id="{prefix}-score" value="99"></div>
    <div><span>答题时长(秒)</span><input id="{prefix}-answer-time" value="99"></div>
    <div class="weightInputContent"><input placeholder="请输入关键词"></div>
    <input placeholder="请输入错误回答">
  </div>
</div>"#
        .replace("{number}", &number.to_string())
        .replace("{prefix}", prefix)
        .replace("旧题干", prompt)
}

fn inquiry_fixture() -> String {
    format!(
        r#"<!doctype html><meta charset="utf-8">
<style>.rightMiddleContent {{ display:block; width:1100px; min-height:180px; margin:8px; padding:8px; }}
.editor-content {{ display:block; min-height:24px; min-width:200px; border:1px solid #ddd; }}
.answer-row {{ display:block; }}
.examAudioContent {{ display:block; width:240px; height:32px; }}
.showNameContent {{ display:inline-block; min-width:100px; }}</style>
<body>
<div class="rightMiddleContent" id="page1"><span>页面1</span>
  <div class="textAudioContent">
    <span class="textWord">题目指导文字</span>
    <div class="rich-text-editor"><div id="total-guidance" class="editor-content" contenteditable="true">旧总提示</div></div>
    <span class="textWord">题目指导文字音频</span>
    <div class="examAudioContent"><input type="file" onchange="audioChanged(this)"><span class="showNameContent"></span></div>
    <span class="textWord">题目指导文字播放次数(次)</span><input value="99">
  </div>
</div>
{q12}{q13}{q14}
<script>
function rerender() {{
  document.querySelectorAll('.editor-content[contenteditable="true"]:not(#q12 .editor-content)').forEach(el => el.textContent = '');
  document.querySelectorAll('input:not([type="file"]):not(#q12-score)').forEach(el => el.value = '');
}}
function audioChanged(input) {{
  rerender();
  input.closest('.examAudioContent').querySelector('.showNameContent').textContent = input.files[0]?.name || '';
}}
function addAnswer(button, prefix) {{
  const number = document.querySelectorAll('#' + prefix + ' .answer-row').length + 1;
  button.insertAdjacentHTML('beforebegin', '<div class="answer-row"><span>答案' + number + '</span><input></div>');
}}
</script></body>"#,
        q12 = inquiry_card(12, "q12", "前一题的干扰卡片？"),
        q13 = inquiry_card(13, "q13", "你能做中餐吗？"),
        q14 = inquiry_card(14, "q14", "你最喜欢做什么菜？")
    )
}

fn retelling_fixture() -> String {
    r#"<!doctype html><meta charset="utf-8">
<style>.rightMiddleContent {{ display:block; width:1100px; min-height:180px; margin:8px; padding:8px; }}
.editor-content {{ display:block; min-height:24px; min-width:200px; border:1px solid #ddd; }}
.answer-row {{ display:block; }} .examAudioContent {{ display:block; width:240px; height:32px; }}
.showNameContent {{ display:inline-block; min-width:100px; }}
.contentImgBorder {{ display:inline-block; }} .contentImgBorder img {{ width:120px; height:80px; }}</style>
<body>
<div class="rightMiddleContent" id="page1"><span>页面1</span>
  <span class="textWord">图片音频</span>
  <div class="examAudioContent"><input type="file" onchange="audioChanged(this)"><span class="showNameContent"></span></div>
  <div><span class="textWord">图片音频播放次数(次)</span><input id="image-plays" value="99"></div>
  <div><span class="textWord">等待提示文本</span><input id="wait-text" value="旧提示"></div>
  <div><span class="textWord">等待时长(秒)</span><input id="wait-seconds" value="99"></div>
  <div class="figureField"><input type="file" accept="image/png" onchange="imageChanged(this)"><div class="contentImgBorder"><img id="image-page1" src="old-page1"></div></div>
</div>
<div class="rightMiddleContent" id="page2"><span>页面2</span>
  <div class="optionBack" id="retelling-card">
    <span>小题 12(录音题)</span>
    <div class="answer-row"><span>答案1</span><input id="answer-1" value="旧答案"></div>
    <button onclick="addAnswer(this)">添加答案</button>
    <div><span>分数</span><input id="score" value="99"></div>
    <div><span>答题时长(秒)</span><input id="answer-time" value="99"></div>
    <div class="weightInputContent"><input placeholder="请输入关键词"></div>
    <input placeholder="请输入错误回答">
  </div>
  <div class="figureField"><input type="file" accept="image/png" onchange="imageChanged(this)"><div class="contentImgBorder"><img id="image-page2" src="old-page2"></div></div>
</div>
<div class="rightMiddleContent" id="page3"><span>页面3</span>
  <div class="textAudioContent">
    <span class="textWord">题目指导文字</span>
    <div class="rich-text-editor"><div id="retelling-starter" class="editor-content" contenteditable="true">旧示范句</div></div>
    <span class="textWord">题目指导文字音频</span>
    <div class="examAudioContent"><input type="file" onchange="audioChanged(this)"><span class="showNameContent"></span></div>
    <span class="textWord">题目指导文字播放次数(次)</span><input id="starter-plays" value="99">
  </div>
  <div class="figureField"><input type="file" accept="image/png" onchange="imageChanged(this)"><div class="contentImgBorder"><img id="image-page3" src="old-page3"></div></div>
</div>
<script>
let imageNumber = 0;
function rerender() {{
  document.querySelectorAll('.editor-content[contenteditable="true"]').forEach(el => el.textContent = '');
  document.querySelectorAll('input:not([type="file"])').forEach(el => el.value = '');
}}
function audioChanged(input) {{
  rerender();
  input.closest('.examAudioContent').querySelector('.showNameContent').textContent = input.files[0]?.name || '';
}}
function imageChanged(input) {{
  rerender();
  input.parentElement.querySelector('img').setAttribute('src', 'updated-image-' + (++imageNumber));
}}
function addAnswer(button) {{
  button.insertAdjacentHTML('beforebegin', '<div class="answer-row"><span>答案2</span><input id="answer-2"></div>');
}}
</script></body>"#
        .replace("{{", "{")
        .replace("}}", "}")
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn inquiry_audio_rerenders_before_answers_and_scores_are_written() -> Result<()> {
    let answers_13 = vec![
        "Can you cook Chinese food?".to_owned(),
        "Are you able to cook Chinese food?".to_owned(),
        "Do you know how to cook Chinese food?".to_owned(),
    ];
    let answers_14 = vec![
        "What is your favourite dish?".to_owned(),
        "Which dish do you like best?".to_owned(),
    ];
    let entry = |number, prompt: &str, answers: Vec<String>, materials| ReviewEntry {
        number: Some(number),
        prompt: prompt.into(),
        answers,
        score: Some(1.5),
        preparation_seconds: Some(15),
        answer_seconds: Some(8),
        materials,
        ..Default::default()
    };
    let group = ReviewGroup {
        title: "询问信息".into(),
        entries: vec![
            entry(
                11,
                "你能做中餐吗？",
                answers_13.clone(),
                vec![material(1, true), material(2, true)],
            ),
            entry(
                12,
                "你最喜欢做什么菜？",
                answers_14.clone(),
                vec![material(3, true)],
            ),
        ],
        ..Default::default()
    };
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let id = Uuid::new_v4();
    let mut job = super::test_paper_job(&store, id, group.clone())?;
    job.manuscript.segments = vec![
        segment(
            1,
            "询问信息题目指导文字-1",
            "你希望了解更多关于Susan的情况，请根据提示向她提两个问题。",
        ),
        segment(2, "询问信息准备指导文字-13", "请你准备第一个问题。"),
        segment(3, "询问信息准备指导文字-14", "请你准备第二个问题。"),
    ];
    std::fs::write(store.clip_path(&job, 3), b"mp3")?;
    let preceding_questions = ReviewGroup {
        title: "前置题".into(),
        entries: vec![ReviewEntry::default(); 12],
        ..Default::default()
    };
    let paper = ReviewGroup {
        title: "试卷".into(),
        groups: vec![preceding_questions, group.clone()],
        ..Default::default()
    };
    job.manuscript.review = Some(ManuscriptReview::new(ReviewKind::Paper, vec![paper]));

    let (address, stop, server) = super::serve_fixture(inquiry_fixture())?;
    let result = (|| -> Result<()> {
        let mut browser = Browser::open_headless(
            &directory.path().join("browser"),
            &format!("http://{address}/"),
        )?;
        let run: Result<()> = {
            let mut page = browser.page();
            page.wait_for_text_timeout("页面1", Duration::from_secs(10))?;
            let record = &job.manuscript.review.as_ref().unwrap().groups[0];
            crate::system_input::paper::retelling::fill(&mut page, &store, &job, record, &group)?;
            assert_eq!(
                page.eval("document.querySelector('#total-guidance').innerText")?
                    .as_str(),
                Some("你希望了解更多关于Susan的情况，请根据提示向她提两个问题。")
            );
            assert_eq!(
                page.eval("document.querySelector('#q13-score').value")?
                    .as_str(),
                Some("1.5")
            );
            assert_eq!(
                page.eval("document.querySelector('#q14-score').value")?
                    .as_str(),
                Some("1.5")
            );
            assert_eq!(
                page.eval("document.querySelector('#q12-score').value")?
                    .as_str(),
                Some("99"),
                "题号定位不能把前一题的录音题卡当成询问信息"
            );
            assert_eq!(
                page.eval("document.querySelector('#q12 .editor-content').innerText")?
                    .as_str(),
                Some("前一题的干扰卡片？"),
                "题号定位不能把前一题的题干当成询问信息"
            );
            let actual_13: Vec<String> = serde_json::from_value(page.eval(
                "Array.from(document.querySelectorAll('#q13 .answer-row input')).map(input => input.value)",
            )?)?;
            let actual_14: Vec<String> = serde_json::from_value(page.eval(
                "Array.from(document.querySelectorAll('#q14 .answer-row input')).map(input => input.value)",
            )?)?;
            assert_eq!(actual_13, answers_13);
            assert_eq!(actual_14, answers_14);
            assert_eq!(
                page.eval("document.querySelector('#q13-preparation').value")?
                    .as_str(),
                Some("15")
            );
            assert_eq!(
                page.eval("document.querySelector('#q14-preparation').value")?
                    .as_str(),
                Some("15")
            );
            assert_eq!(
                page.eval("document.querySelector('#q13-answer-time').value")?
                    .as_str(),
                Some("8")
            );
            Ok(())
        };
        let close = browser.close();
        run?;
        close?;
        Ok(())
    })();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    server
        .join()
        .map_err(|_| anyhow::anyhow!("模拟平台线程异常"))??;
    result
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn retelling_uploads_map_before_filling_wait_prompt_and_answers() -> Result<()> {
    let cue = "现在你有15秒钟的时间阅读思维导图。";
    let starter = "One Sunday, Susan was at home with her family...";
    let answers = vec![
        "Susan was doing her homework.".to_owned(),
        "She was doing her homework.".to_owned(),
    ];
    let entry = ReviewEntry {
        number: Some(12),
        prompt: starter.into(),
        answers: answers.clone(),
        score: Some(6.0),
        answer_seconds: Some(50),
        figure_ids: vec![1, 2],
        materials: vec![material(1, true), material(2, true)],
        ..Default::default()
    };
    let group = ReviewGroup {
        title: "信息转述".into(),
        entries: vec![entry],
        ..Default::default()
    };
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let id = Uuid::new_v4();
    let mut job = super::test_paper_job(&store, id, group.clone())?;
    job.manuscript.segments = vec![
        segment(1, "信息转述阅图提示-1", cue),
        segment(2, "信息转述题干-1", starter),
    ];
    let figures = vec![
        ReviewFigure {
            id: 1,
            source: SourceSpan::paragraph(111),
            content: ReviewFigureContent::Diagram {
                rows: vec![vec!["Susan's experience".into()]],
            },
        },
        ReviewFigure {
            id: 2,
            source: SourceSpan {
                first: 110,
                last: 111,
            },
            content: ReviewFigureContent::ParagraphRange { points: Vec::new() },
        },
    ];
    let preceding_questions = ReviewGroup {
        title: "前置题".into(),
        entries: vec![ReviewEntry::default(); 11],
        ..Default::default()
    };
    let paper = ReviewGroup {
        title: "试卷".into(),
        groups: vec![preceding_questions, group.clone()],
        ..Default::default()
    };
    let mut review = wordtts_protocol::ManuscriptReview::new(ReviewKind::Paper, vec![paper]);
    review.figures = figures;
    job.manuscript.review = Some(review);

    let figure_path = store.review_image_path(id, 1, ReviewImageFormat::Png);
    std::fs::create_dir_all(figure_path.parent().unwrap())?;
    image::RgbaImage::from_pixel(500, 240, image::Rgba([240, 245, 255, 255])).save(&figure_path)?;
    let page_path = store.review_page_path(id, 1);
    std::fs::create_dir_all(page_path.parent().unwrap())?;
    image::RgbaImage::from_pixel(1000, 800, image::Rgba([255, 255, 255, 255])).save(&page_path)?;
    let layout = ReviewLayout {
        paragraphs: Vec::new(),
        rows: Vec::new(),
        render: Some(ReviewDocumentRender {
            pages: vec![ReviewDocumentPage {
                width: 1000.0,
                height: 800.0,
                blocks: vec![
                    ReviewDocumentBlock {
                        paragraph: 110,
                        figure_id: None,
                        x: 60.0,
                        y: 120.0,
                        width: 500.0,
                        height: 80.0,
                    },
                    ReviewDocumentBlock {
                        paragraph: 111,
                        figure_id: Some(1),
                        x: 60.0,
                        y: 220.0,
                        width: 500.0,
                        height: 300.0,
                    },
                ],
            }],
        }),
    };
    std::fs::write(store.review_layout_path(id), serde_json::to_vec(&layout)?)?;

    let (address, stop, server) = super::serve_fixture(retelling_fixture())?;
    let result = (|| -> Result<()> {
        let mut browser = Browser::open_headless(
            &directory.path().join("browser"),
            &format!("http://{address}/"),
        )?;
        let run: Result<()> = {
            let mut page = browser.page();
            page.wait_for_text_timeout("页面1", Duration::from_secs(10))?;
            let record = &job.manuscript.review.as_ref().unwrap().groups[0];
            crate::system_input::paper::retelling::fill(&mut page, &store, &job, record, &group)?;
            assert_eq!(
                page.eval("document.querySelector('#wait-text').value")?
                    .as_str(),
                Some(cue)
            );
            assert_eq!(
                page.eval("document.querySelector('#wait-seconds').value")?
                    .as_str(),
                Some("15")
            );
            assert_eq!(
                page.eval("document.querySelector('#image-plays').value")?
                    .as_str(),
                Some("1")
            );
            assert_eq!(
                page.eval("document.querySelector('#retelling-starter').innerText")?
                    .as_str(),
                Some(starter)
            );
            assert_eq!(
                page.eval("document.querySelector('#starter-plays').value")?
                    .as_str(),
                Some("1")
            );
            assert_eq!(
                page.eval(
                    "document.querySelector('#retelling-card .editor-content')?.textContent ?? null"
                )?
                .as_str(),
                None
            );
            assert_eq!(
                page.eval("document.querySelector('#score').value")?
                    .as_str(),
                Some("6")
            );
            let actual: Vec<String> = serde_json::from_value(page.eval(
                "Array.from(document.querySelectorAll('#retelling-card .answer-row input')).map(input => input.value)",
            )?)?;
            assert_eq!(actual, answers);
            for selector in ["#image-page1", "#image-page2", "#image-page3"] {
                let src = page.eval(&format!(
                    "document.querySelector('{selector}').getAttribute('src')"
                ))?;
                assert!(
                    src.as_str()
                        .unwrap_or_default()
                        .starts_with("updated-image-")
                );
            }
            Ok(())
        };
        let close = browser.close();
        run?;
        close?;
        Ok(())
    })();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    server
        .join()
        .map_err(|_| anyhow::anyhow!("模拟平台线程异常"))??;
    result
}
