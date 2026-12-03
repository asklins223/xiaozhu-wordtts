use super::*;
use crate::system_input::{begin_run, finish_run, load, start};
use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;
use wordtts_protocol::InputUnitStatus;
use wordtts_protocol::{
    AudioClip, AudioFormat, EntryKind, Language, Manuscript, ManuscriptReview, ReviewEntry,
    ReviewGroup, ReviewKind, ReviewMaterial, ReviewOption, Segment, SourceFormat,
    SystemInputRequest, VoiceSettings,
};

mod audio;
mod controls;

fn test_paper_config() -> wordtts_protocol::PaperConfig {
    wordtts_protocol::PaperConfig {
        name: "测试试卷".into(),
        category: wordtts_protocol::PaperCategory::QuestionPractice,
        province_id: "1".into(),
        province_label: "湖北省".into(),
        city_id: "2".into(),
        city_label: "武汉市".into(),
        district_ids: Vec::new(),
        district_labels: Vec::new(),
        stage_id: "3".into(),
        stage_label: "初中".into(),
        grade_id: "4".into(),
        grade_label: "八年级".into(),
        year: 2026,
        answer_time_minutes: 20,
        template_id: "测试听说模板".into(),
        template_name: "测试听说模板".into(),
        paper_type_id: None,
        paper_type_label: None,
    }
}

fn test_paper_job(store: &Store, id: Uuid, group: ReviewGroup) -> Result<Job> {
    segmented_paper_job(store, id, group, 2)
}

fn segmented_paper_job(store: &Store, id: Uuid, group: ReviewGroup, count: u32) -> Result<Job> {
    let segments = (1..=count)
        .map(|number| Segment {
            id: number,
            location: number.to_string(),
            text: format!("Recording {number}."),
            language: Language::English,
            kind: Default::default(),
            included: true,
            filename_stem: Some(format!("{number:04}")),
            voice_role: None,
            script: Vec::new(),
        })
        .collect();
    let audio = (1..=count)
        .map(|segment_id| AudioClip {
            segment_id,
            duration_ms: 100,
            bytes: 3,
            peaks: vec![1],
            format: AudioFormat::Mp3,
            sha256: None,
            voices: Vec::new(),
        })
        .collect();
    let job = Job {
        id,
        created_at: 0,
        version: 1,
        stage: wordtts_protocol::Stage::Accepted,
        archived: false,
        manuscript: Manuscript {
            filename: "paper.docx".into(),
            title: "测试试卷".into(),
            format: SourceFormat::Docx,
            segments,
            review: Some(ManuscriptReview::new(
                ReviewKind::Paper,
                vec![ReviewGroup {
                    title: "测试试卷".into(),
                    groups: vec![group],
                    ..Default::default()
                }],
            )),
        },
        settings: VoiceSettings::default(),
        voice_snapshot: Vec::new(),
        generation: 1,
        generation_paused: false,
        audio,
        error: None,
    };
    fs::create_dir_all(store.generation_dir(&job))?;
    for segment_id in 1..=count {
        fs::write(store.clip_path(&job, segment_id), b"mp3")?;
    }
    start(
        store,
        &job,
        SystemInputRequest {
            expected_version: job.version,
            kind: EntryKind::Paper,
            config: SystemInputConfig::Paper(test_paper_config()),
        },
    )?;
    Ok(job)
}

fn serve_fixture(
    body: String,
) -> Result<(
    std::net::SocketAddr,
    Arc<AtomicBool>,
    thread::JoinHandle<Result<()>>,
)> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let server_stop = stop.clone();
    let handle = thread::spawn(move || -> Result<()> {
        while !server_stop.load(Ordering::Relaxed) {
            let (mut stream, _) = match listener.accept() {
                Ok(client) => client,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_millis(300)))?;
            let mut request = [0_u8; 4096];
            if stream.read(&mut request).is_ok_and(|length| length > 0) {
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        }
        Ok(())
    });
    Ok((address, stop, handle))
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn information_acquisition_uploads_question_audio_to_the_card_and_source_audio_to_the_section()
-> Result<()> {
    let body = r#"<!doctype html><meta charset="utf-8">
                <style>.editor-content {min-height: 25px; border: 1px solid silver; white-space: pre-wrap}</style>
                <body><button>第一节听选信息</button>
                <section hidden><div><span>原文音频</span><div class="examAudioContent"><input type="file"></div></div></section>
                <section><div><span>听力原文</span><div id="recording" class="editor-content" contenteditable="true"></div></div>
                <div><span>原文音频</span><div class="examAudioContent"><input id="shared" type="file" onchange="document.getElementById('shared-name').textContent=this.files[0]?.name||'';document.getElementById('shared-count').textContent=String(Number(document.getElementById('shared-count').textContent)+1)"><span class="showNameContent" id="shared-name"></span></div></div>
                <span id="shared-count" style="display:none">0</span></section>
                <section><span>小题 1(录音题)</span>
                <div><span>题干</span><div id="question" class="editor-content" contenteditable="true"></div></div>
                <div><label>题干音频<span>*</span></label><div class="examAudioContent"><input id="stem" type="file" onchange="document.getElementById('stem-name').textContent=this.files[0]?.name||''"><span class="showNameContent" id="stem-name"></span></div></div>
                <div><span>答案1</span><input id="answer"></div><button>添加答案</button>
                <div class="weightInputContent"><span>关键词得分权重</span><input id="weight"></div>
                <div><span>关键词 1</span><input id="keyword"></div><button>添加关键词</button>
                <div><span>错误回答1</span><input id="wrong1"></div>
                <button onclick="this.insertAdjacentHTML('beforebegin','<div><span>错误回答 2</span><input id=wrong2></div>')">添加错误回答</button>
                <div><span>分数</span><input></div>
                <div><span>答题时长(秒)</span><input id="timing" value="8"></div></section>
                <section><span>小题 2(录音题)</span>
                <div><span>题干</span><div id="question2" class="editor-content" contenteditable="true"></div></div>
                <div><span>答案1</span><input id="answer2"></div><button>添加答案</button>
                <div class="weightInputContent"><span>关键词得分权重</span><input id="weight2"></div>
                <div><span>关键词 1</span><input id="keyword2"></div><button>添加关键词</button>
                <div><span>错误回答1</span><input id="wrong21"></div>
                <button>添加错误回答</button>
                <div><span>分数</span><input></div>
                <div><span>答题时长(秒)</span><input id="timing2" value="8"></div></section>"#;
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
                options: vec![ReviewOption {
                    label: "A".into(),
                    text: "A duck.".into(),
                    correct: true,
                }],
                answers: vec!["A duck.".into()],
                keywords: vec!["duck".into()],
                wrong_answers: vec!["dog".into(), "goat".into()],
                keyword_weight: Some(0.8),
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
                keywords: vec!["quack".into()],
                wrong_answers: vec!["meow".into()],
                keyword_weight: Some(0.5),
                score: Some(1.0),
                answer_seconds: Some(8),
                materials: vec![shared_material()],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let job = test_paper_job(&store, Uuid::new_v4(), group.clone())?;
    let result = (|| -> Result<()> {
        let mut browser = Browser::open_headless(
            &directory.path().join("browser"),
            &format!("http://{address}/"),
        )?;
        let mut page = browser.page();
        page.wait_for_text_timeout("第一节听选信息", Duration::from_secs(10))?;
        fill_group(&mut page, &store, &job, &group)?;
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
                document.querySelector('#wrong1').value,
                document.querySelector('#wrong2').value,
                document.querySelector('#question2').innerText,
                document.querySelector('#answer2').value,
                Array.from(document.querySelectorAll('.examAudioContent')).filter(el => el.getBoundingClientRect().width > 0).length,
            ]"#,
        )?;
        assert_eq!(
            actual,
            json!([
                "Recording 1.",
                "What did you hear?\nA. A duck.",
                "0001.mp3",
                "0002.mp3",
                "0001.mp3",
                "1",
                "0002.mp3",
                "A duck.",
                "8",
                "0.8",
                "duck",
                "dog",
                "goat",
                "What did the girl say?",
                "A duck.",
                2
            ])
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
fn material_audio_wait_ignores_the_same_file_name_elsewhere() -> Result<()> {
    let body = r#"<!doctype html><meta charset="utf-8">
                <style>.editor-content {min-height: 25px; border: 1px solid silver; white-space: pre-wrap}</style>
                <body><button>第一节听选信息</button>
                <div id="decoy">0001.mp3</div>
                <section><div><span>听力原文</span><div id="recording" class="editor-content" contenteditable="true"></div></div>
                <div><span>原文音频</span><div class="examAudioContent"><input id="shared" type="file" onchange="document.getElementById('decoy').textContent=this.files[0]?.name||''"><span class="showNameContent" id="shared-name"></span></div></div></section>
                <section><span>小题 1(录音题)</span>
                <div><span>题干</span><div id="question" class="editor-content" contenteditable="true"></div></div>
                <div><span>答案1</span><input id="answer"></div><button>添加答案</button></section>"#;
    let (address, stop, page_fixture) = serve_fixture(body.to_owned())?;
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let group = ReviewGroup {
        title: "听选信息".into(),
        entries: vec![ReviewEntry {
            number: Some(1),
            prompt: "What did you hear?".into(),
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
    };
    let job = test_paper_job(&store, Uuid::new_v4(), group.clone())?;
    let result = (|| -> Result<()> {
        let mut browser = Browser::open_headless(
            &directory.path().join("browser"),
            &format!("http://{address}/"),
        )?;
        let mut page = browser.page();
        page.wait_for_text_timeout("第一节听选信息", Duration::from_secs(10))?;
        let error = fill_group(&mut page, &store, &job, &group)
            .expect_err("整页别处的同名文本不能证明材料音频字段已绑定");
        let message = format!("{error:#}");
        assert!(message.contains("原文音频"), "{message}");
        assert!(message.contains("没有显示文件"), "{message}");
        assert_eq!(
            page.eval("document.body.innerText.includes('0001.mp3')")?
                .as_bool(),
            Some(true),
            "反例页面必须在别处显示同名文件"
        );
        assert_eq!(
            page.eval("document.getElementById('shared-name').textContent")?
                .as_str(),
            Some("")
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
fn stem_audio_wait_ignores_the_same_file_name_elsewhere() -> Result<()> {
    let body = r#"<!doctype html><meta charset="utf-8">
                <style>.editor-content {min-height: 25px; border: 1px solid silver; white-space: pre-wrap}</style>
                <body><button>第一节听选信息</button>
                <div id="decoy">0002.mp3</div>
                <section><span>小题 1(录音题)</span>
                <div><span>题干</span><div id="question" class="editor-content" contenteditable="true"></div></div>
                <div><span>题干音频</span><div class="examAudioContent"><input id="stem" type="file" onchange="document.getElementById('decoy').textContent=this.files[0]?.name||''"><span class="showNameContent" id="stem-name"></span></div></div>
                <div><span>答案1</span><input id="answer"></div><button>添加答案</button></section>"#;
    let (address, stop, page_fixture) = serve_fixture(body.to_owned())?;
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let group = ReviewGroup {
        title: "听选信息".into(),
        entries: vec![ReviewEntry {
            number: Some(1),
            prompt: "What did you hear?".into(),
            materials: vec![ReviewMaterial {
                segment_id: 2,
                source: None,
                plays: None,
                part: None,
                sheet_column: None,
                role: None,
                question_prompt: true,
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let job = test_paper_job(&store, Uuid::new_v4(), group.clone())?;
    let result = (|| -> Result<()> {
        let mut browser = Browser::open_headless(
            &directory.path().join("browser"),
            &format!("http://{address}/"),
        )?;
        let mut page = browser.page();
        page.wait_for_text_timeout("第一节听选信息", Duration::from_secs(10))?;
        let error = fill_group(&mut page, &store, &job, &group)
            .expect_err("整页别处的同名文本不能证明题干音频字段已绑定");
        let message = format!("{error:#}");
        assert!(message.contains("题干音频"), "{message}");
        assert!(message.contains("没有显示文件"), "{message}");
        assert_eq!(
            page.eval("document.getElementById('stem-name').textContent")?
                .as_str(),
            Some("")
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
fn enters_paper_through_mock_platform_and_captures_receipt() -> Result<()> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let saved = Arc::new(AtomicBool::new(false));
    let server_saved = saved.clone();
    let server = thread::spawn(move || -> Result<()> {
        for _ in 0..120 {
            let (mut stream, _) = listener.accept()?;
            let mut request = [0_u8; 4096];
            let read = stream.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..read]);
            if request.starts_with("GET /admin-api/system/paper/page") {
                let body =
                    r#"{"code":200,"data":{"records":[{"paperId":987654,"title":"测试试卷"}]}}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                continue;
            }
            if request.starts_with("GET /admin-api/system/paper/content/get") {
                let after_save = server_saved.load(Ordering::Relaxed);
                let data = if after_save {
                    json!({"paperId": 987654, "content": saved_choice_content()})
                } else {
                    serde_json::Value::Null
                };
                let body = json!({"code": 200, "data": data}).to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                if after_save {
                    break;
                }
                continue;
            }
            if request.starts_with("POST /admin-api/system/paper/create")
                || request.starts_with("POST /admin-api/system/paper/content/update")
            {
                let body = r#"{"code":200,"data":{"id":987654}}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                if request.starts_with("POST /admin-api/system/paper/content/update") {
                    server_saved.store(true, Ordering::Relaxed);
                }
                continue;
            }
            if server_saved.load(Ordering::Relaxed) {
                let body = r#"<!doctype html><html><head><meta charset="utf-8"></head><body>
<h1>试卷列表</h1><button>新增试卷</button>
<input placeholder="请输入试卷名称"><button id="search">查询</button>
<div class="el-table__row" data-paper-id="1987654"><span>测试试卷</span><span>1987654</span><button onclick="throw new Error('打开了旧试卷')">编辑</button></div>
<div class="el-table__row" data-paper-id="987654"><span>测试试卷</span><span>987654</span><button onclick="document.body.insertAdjacentHTML('beforeend','<h2>第一步：配置基础属性与题型</h2><button id=next onclick=&quot;fetch(\'/admin-api/system/paper/content/get?paperId=987654\').then(r=>r.json()).then(data=>document.body.insertAdjacentHTML(\'beforeend\',\'<h2>第二步：录入试卷内容</h2><div id=content>\'+data.data.content+\'</div>\'))&quot;>下一步：录入试题内容</button>')">编辑</button></div>
<script>
document.querySelector('#search').onclick=()=> {
  fetch('/admin-api/system/paper/page?title=' + encodeURIComponent(document.querySelector('input').value));
};
</script></body></html>"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                continue;
            }
            let body = r#"<!doctype html><html><head><meta charset="utf-8"><style>.el-select,.cardContent{display:inline-block;width:180px;height:36px;border:1px solid #ddd}.el-select-dropdown__item{display:block;width:180px;height:28px}.editor-content{min-height:30px;min-width:120px;border:1px solid #ddd}.card{border:1px solid #ddd;padding:8px}</style></head><body>
<button id="new" onclick="document.getElementById('form').style.display='block'">新增试卷</button>
<div id="form" style="display:none">
<div class="selectContent" onclick="if(!this.querySelector('.el-select-dropdown__item'))this.insertAdjacentHTML('beforeend','<div class=el-select onclick=event.stopPropagation()><div class=el-select-dropdown__item onclick=this.parentElement.parentElement.insertAdjacentText(\'beforeend\',this.textContent)>题型专项</div></div>')">试卷分类</div>
<div class="inputContent"><span>试卷名称</span><input></div>
<div class="selectContent" onclick="if(!this.querySelector('.el-select-dropdown__item'))this.insertAdjacentHTML('beforeend','<div class=el-select onclick=event.stopPropagation()><div class=el-select-dropdown__item onclick=this.parentElement.parentElement.insertAdjacentText(\'beforeend\',this.textContent)>湖北省</div></div>')">省份</div>
<div class="selectContent">城市<div class="el-select" id="city" aria-controls="city-options">请选择</div></div><div id="city-options"></div>
<div class="selectContent" onclick="if(!this.querySelector('.el-select-dropdown__item'))this.insertAdjacentHTML('beforeend','<div class=el-select onclick=event.stopPropagation()><div class=el-select-dropdown__item onclick=this.parentElement.parentElement.insertAdjacentText(\'beforeend\',this.textContent)>初中</div></div>')">学段</div>
<div class="selectContent" onclick="if(!this.querySelector('.el-select-dropdown__item'))this.insertAdjacentHTML('beforeend','<div class=el-select onclick=event.stopPropagation()><div class=el-select-dropdown__item onclick=this.parentElement.parentElement.insertAdjacentText(\'beforeend\',this.textContent)>八年级</div></div>')">年级</div>
<div class="inputContent"><span>年份</span><input></div><div class="inputContent"><span>大约答题时长（分钟）</span><input></div>
<div class="cardContent"><span class="nameFont">测试听说模板</span><button role="radio" onclick="document.querySelector('#next').setAttribute('aria-disabled','false');document.querySelector('#form input').value='';this.parentElement.replaceWith(this.parentElement.cloneNode(true))">选择</button></div>
<div id="next" role="button" aria-disabled="true" style="cursor:pointer" onclick="if(this.getAttribute('aria-disabled')==='true'||document.querySelector('#form input').value!=='测试试卷'||document.querySelector('#city').dataset.selected!=='2')return;fetch('/admin-api/system/paper/create',{method:'POST'}).then(()=>fetch('/admin-api/system/paper/content/get?paperId=987654')).then(()=>{document.querySelector('#form').style.display='none';document.querySelector('#paper-content').style.display='block';document.querySelector('#group').style.display='inline-block';})">下一步: 录入试题内容</div></div>
<div id="paper-content" style="display:none"><h2>第二步：录入试卷内容</h2>
<button id="group" style="display:none" onclick="document.getElementById('material').style.display='block';document.getElementById('cards').style.display='block'">听后选择</button>
<div id="material" style="display:none"><div><span>听力原文</span><div class="rich-text-editor"><div class="editor-content" contenteditable="true"></div></div></div><div><span>原文音频</span><div class="examAudioContent"><input type="file" onchange="this.parentElement.querySelector('.showNameContent').textContent=this.files[0]?.name||''"><span class="showNameContent"></span></div></div></div>
<div id="cards" style="display:none"><div class="card"><div>小题 1(选择题)</div><div><span>题干</span><div class="rich-text-editor"><div class="editor-content" data-placeholder="请输入题干" contenteditable="true"></div></div></div><div><span>选项</span><div class="rich-text-editor"><div class="editor-content" data-placeholder="请输入选项" contenteditable="true"></div></div><div class="rich-text-editor"><div class="editor-content" data-placeholder="请输入选项" contenteditable="true"></div></div></div><div><span>分数</span><input></div><button class="answerNormal" onclick="this.className='answerSelected'">A</button><button class="answerNormal" onclick="this.className='answerSelected'">B</button></div></div>
<button id="save" onclick="if(!document.body.innerText.includes('Library')||!document.body.innerText.includes('Park')||!document.querySelector('.answerSelected'))return;fetch('/admin-api/system/paper/content/update',{method:'POST'}).then(()=>document.body.append(document.createTextNode('保存成功')))">保存试卷</button></div>
<script>
const city=document.querySelector('#city'), menu=document.querySelector('#city-options');
city.onclick=()=>{
  menu.innerHTML='<button role="option" data-value="old" onclick="city.dataset.selected=\'old\';menu.replaceChildren()">武汉市</button>';
  setTimeout(()=>{menu.innerHTML='<button role="option" data-value="2" onclick="city.dataset.selected=\'2\';city.textContent=this.textContent;menu.replaceChildren()">武汉市</button>'},400);
};
</script></body></html>"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
        }
        Ok(())
    });
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let id = Uuid::new_v4();
    fs::create_dir_all(store.job_dir(id))?;
    let job = Job {
        id,
        created_at: 0,
        version: 1,
        stage: wordtts_protocol::Stage::Accepted,
        archived: false,
        manuscript: Manuscript {
            filename: "paper.docx".into(),
            title: "测试试卷".into(),
            format: SourceFormat::Docx,
            segments: vec![Segment {
                id: 1,
                location: "1".into(),
                text: "Where are you going?".into(),
                language: Language::English,
                kind: Default::default(),
                included: true,
                filename_stem: Some("0001".into()),
                voice_role: None,
                script: Vec::new(),
            }],
            review: Some(ManuscriptReview::new(
                ReviewKind::Paper,
                vec![ReviewGroup {
                    title: "测试试卷".into(),
                    groups: vec![ReviewGroup {
                        title: "听后选择".into(),
                        entries: vec![ReviewEntry {
                            id: 1,
                            number: Some(1),
                            prompt: "Where are you going?".into(),
                            score: Some(2.0),
                            options: vec![
                                ReviewOption {
                                    label: "A".into(),
                                    text: "Library".into(),
                                    correct: false,
                                },
                                ReviewOption {
                                    label: "B".into(),
                                    text: "Park".into(),
                                    correct: true,
                                },
                            ],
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
                    }],
                    ..Default::default()
                }],
            )),
        },
        settings: VoiceSettings::default(),
        voice_snapshot: Vec::new(),
        generation: 1,
        generation_paused: false,
        audio: vec![AudioClip {
            segment_id: 1,
            duration_ms: 100,
            bytes: 3,
            peaks: vec![1],
            format: AudioFormat::Mp3,
            sha256: None,
            voices: Vec::new(),
        }],
        error: None,
    };
    fs::create_dir_all(store.generation_dir(&job))?;
    fs::write(store.clip_path(&job, 1), b"mp3")?;
    let config = wordtts_protocol::PaperConfig {
        name: "测试试卷".into(),
        category: wordtts_protocol::PaperCategory::QuestionPractice,
        province_id: "1".into(),
        province_label: "湖北省".into(),
        city_id: "2".into(),
        city_label: "武汉市".into(),
        district_ids: Vec::new(),
        district_labels: Vec::new(),
        stage_id: "3".into(),
        stage_label: "初中".into(),
        grade_id: "4".into(),
        grade_label: "八年级".into(),
        year: 2026,
        answer_time_minutes: 20,
        template_id: "测试听说模板".into(),
        template_name: "测试听说模板".into(),
        paper_type_id: None,
        paper_type_label: None,
    };
    start(
        &store,
        &job,
        SystemInputRequest {
            expected_version: job.version,
            kind: EntryKind::Paper,
            config: SystemInputConfig::Paper(config),
        },
    )?;
    let version = load(&store, id)?.context("缺少录入状态")?.version;
    begin_run(&store, &job, version)?;
    let state = finish_run(
        &store,
        id,
        run_at(&store, &job, &format!("http://{address}/")),
    )?;
    assert_eq!(
        state.status,
        wordtts_protocol::InputRunStatus::Succeeded,
        "{:?}",
        state.units[0].error
    );
    assert_eq!(
        state.units[0].status,
        InputUnitStatus::Confirmed,
        "{:?}",
        state.units[0].error
    );
    assert_eq!(
        state.units[0].receipt.as_ref().unwrap().external_record_id,
        "987654"
    );
    server
        .join()
        .map_err(|_| anyhow::anyhow!("模拟平台线程异常"))??;
    Ok(())
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn enters_record_and_retelling_sections_without_sharing_card_cursor() -> Result<()> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let saved = Arc::new(AtomicBool::new(false));
    let server_saved = saved.clone();
    let server = thread::spawn(move || -> Result<()> {
        for _ in 0..120 {
            let (mut stream, _) = listener.accept()?;
            let mut request = [0_u8; 4096];
            let read = stream.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..read]);
            if request.starts_with("GET /admin-api/system/paper/page") {
                let body =
                    r#"{"code":200,"data":{"records":[{"paperId":456789,"title":"测试试卷"}]}}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                continue;
            }
            if request.starts_with("GET /admin-api/system/paper/content/get") {
                let after_save = server_saved.load(Ordering::Relaxed);
                let content = if after_save {
                    saved_retelling_content()
                } else {
                    String::new()
                };
                let body = json!({"code": 200, "data": {"paperId": 456789, "content": content}})
                    .to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                if after_save {
                    break;
                }
                continue;
            }
            if request.starts_with("POST /admin-api/system/paper/create")
                || request.starts_with("POST /admin-api/system/paper/content/update")
            {
                let body = r#"{"code":200,"data":{"id":456789}}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                if request.starts_with("POST /admin-api/system/paper/content/update") {
                    server_saved.store(true, Ordering::Relaxed);
                }
                continue;
            }
            if server_saved.load(Ordering::Relaxed) {
                let body = r#"<!doctype html><html><head><meta charset="utf-8"></head><body>
<h1>试卷列表</h1><button>新增试卷</button>
<input placeholder="请输入试卷名称"><button id="search">查询</button>
<div class="el-table__row" data-paper-id="456789"><span>测试试卷</span><span>456789</span><button onclick="fetch('/admin-api/system/paper/content/get?paperId=456789').then(r=>r.json()).then(data=>document.body.insertAdjacentHTML('beforeend','<h2>第二步：录入试卷内容</h2><div id=content>'+data.data.content+'</div>'))">编辑</button></div>
<script>
document.querySelector('#search').onclick=()=> {
  fetch('/admin-api/system/paper/page?title=' + encodeURIComponent(document.querySelector('input').value));
};
</script></body></html>"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                continue;
            }
            let body = r#"<!doctype html><html><head><meta charset="utf-8"><style>.el-select,.cardContent{display:inline-block;width:180px;height:36px;border:1px solid #ddd}.el-select-dropdown__item{display:block;width:180px;height:28px}.editor-content{min-height:30px;min-width:120px;border:1px solid #ddd}.card{border:1px solid #ddd;padding:8px;margin:6px}</style></head><body>
<button id="new" onclick="document.getElementById('form').style.display='block'">新增试卷</button>
<div id="form" style="display:none">
<div class="selectContent" onclick="if(!this.querySelector('.el-select-dropdown__item'))this.insertAdjacentHTML('beforeend','<div class=el-select onclick=event.stopPropagation()><div class=el-select-dropdown__item onclick=this.parentElement.parentElement.insertAdjacentText(\'beforeend\',this.textContent)>题型专项</div></div>')">试卷分类</div>
<div class="inputContent"><span>试卷名称</span><input></div>
<div class="selectContent" onclick="if(!this.querySelector('.el-select-dropdown__item'))this.insertAdjacentHTML('beforeend','<div class=el-select onclick=event.stopPropagation()><div class=el-select-dropdown__item onclick=this.parentElement.parentElement.insertAdjacentText(\'beforeend\',this.textContent)>湖北省</div></div>')">省份</div>
<div class="selectContent" onclick="if(!this.querySelector('.el-select-dropdown__item'))this.insertAdjacentHTML('beforeend','<div class=el-select onclick=event.stopPropagation()><div class=el-select-dropdown__item onclick=this.parentElement.parentElement.insertAdjacentText(\'beforeend\',this.textContent)>武汉市</div></div>')">城市</div>
<div class="selectContent" onclick="if(!this.querySelector('.el-select-dropdown__item'))this.insertAdjacentHTML('beforeend','<div class=el-select onclick=event.stopPropagation()><div class=el-select-dropdown__item onclick=this.parentElement.parentElement.insertAdjacentText(\'beforeend\',this.textContent)>初中</div></div>')">学段</div>
<div class="selectContent" onclick="if(!this.querySelector('.el-select-dropdown__item'))this.insertAdjacentHTML('beforeend','<div class=el-select onclick=event.stopPropagation()><div class=el-select-dropdown__item onclick=this.parentElement.parentElement.insertAdjacentText(\'beforeend\',this.textContent)>八年级</div></div>')">年级</div>
<div class="inputContent"><span>年份</span><input></div><div class="inputContent"><span>大约答题时长（分钟）</span><input></div>
<div class="cardContent" onclick="this.className='cardContent is-selected'"><span class="nameFont">测试听说模板</span></div>
<button onclick="if(!document.querySelector('.is-selected'))return;fetch('/admin-api/system/paper/create',{method:'POST'}).then(()=>fetch('/admin-api/system/paper/content/get?paperId=456789')).then(()=>{document.querySelector('#form').style.display='none';document.querySelector('#paper-content').style.display='block';document.querySelector('#group').style.display='inline-block';})">下一步：录入试题内容</button></div>
<div id="paper-content" style="display:none"><h2>第二步：录入试卷内容</h2>
<button id="group" style="display:none" onclick="document.getElementById('record').style.display='block'">听后记录并转述信息</button>
<button id="retelling" style="display:none" onclick="document.getElementById('record').style.display='none';document.getElementById('repeat').style.display='block'">信息转述</button>
<div id="record" style="display:none">
<div><span>听力原文</span><div class="rich-text-editor"><div class="editor-content" contenteditable="true"></div></div></div><div><span>原文音频</span><div class="examAudioContent"><input type="file" onchange="this.parentElement.querySelector('.showNameContent').textContent=this.files[0]?.name||''"><span class="showNameContent"></span></div></div>
<div><span>听力原文</span><div class="rich-text-editor"><div class="editor-content" contenteditable="true"></div></div></div><div><span>原文音频</span><div class="examAudioContent"><input type="file" onchange="this.parentElement.querySelector('.showNameContent').textContent=this.files[0]?.name||''"><span class="showNameContent"></span></div></div>
<div class="card"><div>小题 1(填空题)</div><div><span>题干</span><div class="rich-text-editor"><div class="editor-content" contenteditable="true"></div></div></div><div><span>分数</span><input></div><div class="weightInputContent"><input value="old"></div><div><span>答题时长(秒)</span><input></div><div><span>答案1</span><input value="old"></div><button>添加答案</button><div><span>关键词1</span><input value="old"></div><button>添加关键词</button><div><span>错误回答1</span><input value="old"></div><button>添加错误回答</button></div>
<div class="card"><div>小题 2(填空题)</div><div><span>题干</span><div class="rich-text-editor"><div class="editor-content" contenteditable="true"></div></div></div><div><span>分数</span><input></div><div class="weightInputContent"><input value="old"></div><div><span>答题时长(秒)</span><input></div><div><span>答案1</span><input value="old"></div><button>添加答案</button><div><span>关键词1</span><input value="old"></div><button>添加关键词</button><div><span>错误回答1</span><input value="old"></div><button>添加错误回答</button></div>
</div>
<div id="repeat" style="display:none"><div><span>听力原文</span><div class="rich-text-editor"><div class="editor-content" contenteditable="true"></div></div></div><div><span>原文音频</span><div class="examAudioContent"><input type="file" onchange="this.parentElement.querySelector('.showNameContent').textContent=this.files[0]?.name||''"><span class="showNameContent"></span></div></div><div class="card"><div>小题 1(录音题)</div><div><span>题干</span><div class="rich-text-editor"><div class="editor-content" contenteditable="true"></div></div></div><div><span>分数</span><input></div><div class="weightInputContent"><input value="old"></div><div><span>答题时长(秒)</span><input></div><div><span>答案1</span><input value="old"></div><button>添加答案</button><div><span>关键词1</span><input value="old"></div><button>添加关键词</button><div><span>错误回答1</span><input value="old"></div><button>添加错误回答</button></div></div>
<script>document.getElementById('group').onclick=function(){document.getElementById('record').style.display='block';document.getElementById('retelling').style.display='inline-block'};</script>
<button id="save" onclick="const values=['Answer 1.','Answer 2.','Answer 3.','keyword 1','keyword 2','keyword 3','Wrong 1.','Wrong 2.','Wrong 3.','0.8'];const text=Array.from(document.querySelectorAll('input')).map(input=>input.value).join('|');const missing=values.filter(value=>!text.includes(value));if(missing.length){document.body.append(document.createTextNode('缺少:'+missing.join('|')));return;}fetch('/admin-api/system/paper/content/update',{method:'POST'}).then(()=>document.body.append(document.createTextNode('保存成功')))">保存试卷</button></div>
</body></html>"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
        }
        Ok(())
    });
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let id = Uuid::new_v4();
    fs::create_dir_all(store.job_dir(id))?;
    let entry = |number: u32, segment_id: u32, prompt: &str, score: f32| ReviewEntry {
        id: number,
        number: Some(number as u16),
        prompt: prompt.into(),
        score: Some(score),
        answer_seconds: Some(10),
        answers: vec![format!("Answer {number}.")],
        keywords: vec![format!("keyword {number}")],
        wrong_answers: vec![format!("Wrong {number}.")],
        keyword_weight: Some(0.8),
        materials: vec![ReviewMaterial {
            segment_id,
            source: None,
            plays: None,
            part: None,
            sheet_column: None,
            role: None,
            question_prompt: false,
        }],
        ..Default::default()
    };
    let group = ReviewGroup {
        title: "听后记录并转述信息".into(),
        groups: vec![
            ReviewGroup {
                title: "第一节 · 听后记录".into(),
                entries: vec![entry(1, 1, "Fill one", 3.0), entry(2, 2, "Fill two", 4.0)],
                ..Default::default()
            },
            ReviewGroup {
                title: "第二节 · 信息转述".into(),
                entries: vec![entry(3, 1, "Retell the recording", 5.0)],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let job = test_paper_job(&store, id, group)?;
    let version = load(&store, id)?.context("缺少录入状态")?.version;
    begin_run(&store, &job, version)?;
    let state = finish_run(
        &store,
        id,
        run_at(&store, &job, &format!("http://{address}/")),
    )?;
    assert_eq!(
        state.status,
        wordtts_protocol::InputRunStatus::Succeeded,
        "{state:#?}"
    );
    assert_eq!(
        state.units[0].status,
        InputUnitStatus::Confirmed,
        "{state:#?}"
    );
    assert_eq!(
        state.units[0].receipt.as_ref().unwrap().external_record_id,
        "456789"
    );
    server
        .join()
        .map_err(|_| anyhow::anyhow!("模拟平台线程异常"))??;
    Ok(())
}

fn saved_choice_content() -> String {
    r#"<button>听后选择</button>
<div><span>听力原文</span><div class="rich-text-editor"><div class="editor-content" contenteditable="true">Where are you going?</div></div></div>
<div class="card"><div>小题 1(选择题)</div>
<div><span>题干</span><div class="rich-text-editor"><div class="editor-content" contenteditable="true">Where are you going?</div></div></div>
<div class="rich-text-editor"><div class="editor-content" data-placeholder="请输入选项" contenteditable="true">Library</div></div>
<div class="rich-text-editor"><div class="editor-content" data-placeholder="请输入选项" contenteditable="true">Park</div></div>
<div><span>分数</span><input value="2"></div><button class="answerNormal">A</button><button class="answerSelected">B</button></div>"#
        .into()
}

fn saved_retelling_content() -> String {
    let editor = |label: &str, text: &str| {
        format!(
            r#"<div><span>{label}</span><div class="rich-text-editor"><div class="editor-content" contenteditable="true">{text}</div></div></div>"#
        )
    };
    let card = |kind: &str, index: u32, number: u32, prompt: &str, score: u8| {
        let prompt = editor("题干", prompt);
        format!(
            r#"<div class="card"><div>小题 {index}({kind})</div>{prompt}
<div><span>分数</span><input value="{score}"></div><div class="weightInputContent"><input value="0.8"></div>
<div><span>答题时长(秒)</span><input value="10"></div><div><span>答案1</span><input value="Answer {number}."></div>
<button>添加答案</button><div><span>关键词1</span><input value="keyword {number}"></div>
<div><span>错误回答1</span><input value="Wrong {number}."></div></div>"#
        )
    };
    let recording = [
        editor("听力原文", "Recording 1."),
        editor("听力原文", "Recording 2."),
        card("填空题", 1, 1, "Fill one", 3),
        card("填空题", 2, 2, "Fill two", 4),
    ]
    .join("");
    let repeat =
        editor("听力原文", "Recording 1.") + &card("录音题", 1, 3, "Retell the recording", 5);
    format!(
        r#"<button onclick="document.querySelector('#read-record').style.display='block';document.querySelector('#read-repeat').style.display='none'">听后记录并转述信息</button>
<button onclick="document.querySelector('#read-repeat').style.display='block';document.querySelector('#read-record').style.display='none'">信息转述</button>
<div id="read-record" style="display:none">{recording}</div><div id="read-repeat" style="display:none">{repeat}</div>"#
    )
}

fn response_group() -> ReviewGroup {
    let first = (1..=5_u16)
        .map(|number| ReviewEntry {
            id: u32::from(number),
            number: Some(number),
            prompt: format!("Listen to sentence {number}."),
            options: vec![
                ReviewOption {
                    label: "A".into(),
                    text: "Yes, I do.".into(),
                    correct: false,
                },
                ReviewOption {
                    label: "B".into(),
                    text: "No problem.".into(),
                    correct: true,
                },
                ReviewOption {
                    label: "C".into(),
                    text: "That's right.".into(),
                    correct: false,
                },
            ],
            answers: vec!["No problem.".into()],
            score: Some(1.0),
            answer_seconds: Some(5),
            keyword_weight: Some(0.8),
            materials: vec![ReviewMaterial {
                segment_id: u32::from(number),
                source: None,
                plays: Some(1),
                part: None,
                sheet_column: None,
                role: None,
                question_prompt: false,
            }],
            ..Default::default()
        })
        .collect();
    let second = (1..=5_u16)
        .map(|number| ReviewEntry {
            id: 100 + u32::from(number),
            number: Some(number),
            prompt: format!("What is question {number}?"),
            answers: vec![
                format!("Answer {number}."),
                format!("Answer {number} again."),
            ],
            score: Some(1.0),
            answer_seconds: Some(5),
            keyword_weight: Some(0.8),
            materials: vec![ReviewMaterial {
                segment_id: u32::from(number) + 5,
                source: None,
                plays: Some(1),
                part: None,
                sheet_column: None,
                role: None,
                question_prompt: false,
            }],
            ..Default::default()
        })
        .collect();
    ReviewGroup {
        title: "听后应答".into(),
        groups: vec![
            ReviewGroup {
                title: "第一节".into(),
                entries: first,
                ..Default::default()
            },
            ReviewGroup {
                title: "第二节".into(),
                entries: second,
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

fn response_fixture_page() -> String {
    response_fixture_page_with_misdirected_audio(false)
}

fn response_fixture_page_with_misdirected_audio(misdirected: bool) -> String {
    let card = |prefix: &str, number: u32, second: bool, audio_target: &str, shown: &str| {
        let guidance = if second {
            format!(
                r#"<div class="textAudioContent">
<div><span>题目指导文字</span><div class="rich-text-editor"><div class="editor-content" id="{prefix}-guide" contenteditable="true">Q: 旧问题</div></div></div>
<div><span>题目指导文字音频</span><input type="file" id="{prefix}-guide-audio"></div></div>"#
            )
        } else {
            String::new()
        };
        let prompt = if second { "旧题干" } else { "" };
        format!(
            r#"<div class="rightMiddleContent" id="{prefix}">
<div>小题 {number}(录音题)</div>{guidance}
<div><span>听力原文</span><div class="rich-text-editor"><div class="editor-content" id="{prefix}-text" contenteditable="true"></div></div></div>
<div><span>原文音频</span><div class="examAudioContent"><input type="file" id="{prefix}-audio" onchange="document.getElementById('{audio_target}').textContent=this.files[0]?.name||''"><span class="showNameContent" id="{prefix}-name">{shown}</span></div></div>
<div><span>原文播放次数(次)</span><input id="{prefix}-plays"></div>
<div><span>题干</span><div class="rich-text-editor"><div class="editor-content" id="{prefix}-prompt" contenteditable="true">{prompt}</div></div></div>
<div><span>答案1</span><input id="{prefix}-a1"><button onclick="this.parentElement.remove()">删除</button></div>
<div><span>答案2</span><input id="{prefix}-a2"><button onclick="this.parentElement.remove()">删除</button></div>
<button onclick="addAnswer(this,'{prefix}')">添加答案</button>
<div class="weightInputContent"><input id="{prefix}-weight"></div>
<div><span>分数</span><input id="{prefix}-score"></div>
<div><span>答题时长(秒)</span><input id="{prefix}-time"></div>
</div>"#
        )
    };
    let mut outline = String::from(
        r#"<div class="partName">二、听后应答</div><div class="oneWord">第一节 听句子，朗读正确应答语</div>"#,
    );
    for number in 1..=5 {
        outline.push_str(&format!(
            r#"<div class="qBox" onclick="mount('first')">第{number}题(录音题)</div>"#
        ));
    }
    outline.push_str(r#"<div class="oneWord">第二节 听对话，口头回答问题</div>"#);
    for number in 1..=5 {
        outline.push_str(&format!(
            r#"<div class="qBox" onclick="mount('second')">第{number}题(录音题)</div>"#
        ));
    }
    let first: String = (1..=5)
        .map(|number| {
            let prefix = format!("s1c{number}");
            let own = format!("{prefix}-name");
            let (audio_target, shown) = match (misdirected, number) {
                (true, 1) => (String::from("s1c2-name"), ""),
                (true, 2) => (own, "0001.mp3"),
                _ => (own, ""),
            };
            card(&prefix, number, false, &audio_target, shown)
        })
        .collect();
    let second: String = (1..=5)
        .map(|number| {
            let prefix = format!("s2c{number}");
            card(&prefix, number, true, &format!("{prefix}-name"), "")
        })
        .collect();
    format!(
        r#"<!doctype html><meta charset="utf-8">
<style>
.qBox {{ display: block; width: 160px; height: 24px; cursor: pointer; }}
.panel {{ display: none; }}
.rightMiddleContent {{ display: block; border: 1px solid #ddd; margin: 6px; padding: 4px; }}
.editor-content {{ min-height: 24px; min-width: 120px; border: 1px solid silver; white-space: pre-wrap; }}
</style>
<body><div id="outline">{outline}</div><div id="log"></div>
<div id="first" class="panel">{first}</div>
<div id="second" class="panel">{second}</div>
<script>
function mount(id) {{
  document.querySelectorAll('.panel').forEach(panel => panel.style.display = 'none');
  document.getElementById(id).style.display = 'block';
  document.getElementById('log').append(id + ';');
}}
function addAnswer(button, prefix) {{
  const count = document.querySelectorAll('[id^="' + prefix + '-a"]').length + 1;
  button.insertAdjacentHTML('beforebegin', '<div><span>答案' + count + '</span><input id="' + prefix + '-a' + count + '"><button onclick="this.parentElement.remove()">删除</button></div>');
}}
</script></body>"#
    )
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn fills_response_sections_in_their_question_page_scope_and_reads_back() -> Result<()> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let server_stop = stop.clone();
    let body = response_fixture_page();
    let page_fixture = thread::spawn(move || -> Result<()> {
        while !server_stop.load(Ordering::Relaxed) {
            let (mut stream, _) = match listener.accept() {
                Ok(client) => client,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_millis(300)))?;
            let mut request = [0_u8; 4096];
            if stream.read(&mut request).is_ok_and(|length| length > 0) {
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        }
        Ok(())
    });
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let job = segmented_paper_job(&store, Uuid::new_v4(), response_group(), 10)?;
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
        fill_group(&mut page, &store, &job, &suite)?;
        let actual = page.eval(
            r#"(() => {
                const text = id => document.getElementById(id)?.innerText ?? null;
                const value = id => document.getElementById(id)?.value ?? null;
                const file = id => document.getElementById(id)?.files[0]?.name ?? null;
                const files = id => document.getElementById(id)?.files?.length ?? -1;
                return {
                    log: document.getElementById('log').innerText,
                    firstPrompt: text('s1c1-prompt'),
                    firstText: text('s1c1-text'),
                    firstAudio: file('s1c1-audio'),
                    firstAudioName: text('s1c1-name'),
                    firstPlays: value('s1c1-plays'),
                    firstAnswer: value('s1c1-a1'),
                    firstRemoved: value('s1c1-a2'),
                    firstWeight: value('s1c1-weight'),
                    firstScore: value('s1c1-score'),
                    firstTime: value('s1c1-time'),
                    secondPrompt: text('s2c1-prompt'),
                    secondGuide: text('s2c1-guide'),
                    secondGuideAudio: files('s2c1-guide-audio'),
                    secondText: text('s2c1-text'),
                    secondAudio: file('s2c1-audio'),
                    secondPlays: value('s2c1-plays'),
                    secondAnswer1: value('s2c1-a1'),
                    secondAnswer2: value('s2c1-a2')
                };
            })()"#,
        )?;
        let text = |key: &str| actual[key].as_str().map(str::to_owned);
        assert_eq!(text("log").as_deref(), Some("first;second;first;second;"));
        assert_eq!(
            text("firstPrompt").as_deref(),
            Some("Yes, I do. No problem. That's right.")
        );
        assert_eq!(text("firstText").as_deref(), Some("Recording 1."));
        assert_eq!(text("firstAudio").as_deref(), Some("0001.mp3"));
        assert_eq!(text("firstAudioName").as_deref(), Some("0001.mp3"));
        assert_eq!(text("firstPlays").as_deref(), Some("1"));
        assert_eq!(text("firstAnswer").as_deref(), Some("No problem."));
        assert_eq!(actual["firstRemoved"].as_str(), None);
        assert_eq!(text("firstWeight").as_deref(), Some("0.8"));
        assert_eq!(text("firstScore").as_deref(), Some("1"));
        assert_eq!(text("firstTime").as_deref(), Some("5"));
        assert_eq!(text("secondPrompt").as_deref(), Some(""));
        assert_eq!(
            text("secondGuide").as_deref(),
            Some("Q: What is question 1?")
        );
        assert_eq!(actual["secondGuideAudio"].as_u64(), Some(0));
        assert_eq!(text("secondText").as_deref(), Some("Recording 6."));
        assert_eq!(text("secondAudio").as_deref(), Some("0006.mp3"));
        assert_eq!(text("secondPlays").as_deref(), Some("1"));
        assert_eq!(text("secondAnswer1").as_deref(), Some("Answer 1."));
        assert_eq!(text("secondAnswer2").as_deref(), Some("Answer 1 again."));
        verify_saved_groups(&mut page, &job, &suite)?;
        page.fill_expression("document.getElementById('s2c1-plays')", "2")?;
        let error = verify_saved_groups(&mut page, &job, &suite)
            .expect_err("回读应发现本题播放次数与文稿不一致");
        assert!(format!("{error:#}").contains("播放次数"), "{error:#}");
        page.fill_expression("document.getElementById('s2c1-plays')", "1")?;
        page.fill_expression("document.getElementById('s2c1-prompt')", "旧题干")?;
        let error = verify_saved_groups(&mut page, &job, &suite)
            .expect_err("回读应发现第二节卡片题干被写回");
        assert!(format!("{error:#}").contains("题干"), "{error:#}");
        page.fill_expression("document.getElementById('s2c1-prompt')", "")?;
        page.fill_expression("document.getElementById('s2c1-guide')", "Q: 被改动")?;
        let error =
            verify_saved_groups(&mut page, &job, &suite).expect_err("回读应发现屏幕问题被改动");
        assert!(format!("{error:#}").contains("屏幕问题"), "{error:#}");
        Ok(())
    })();
    let _ = browser.close();
    stop.store(true, Ordering::Relaxed);
    page_fixture.join().unwrap()?;
    result
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn audio_wait_ignores_the_same_file_name_on_another_question() -> Result<()> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let server_stop = stop.clone();
    let body = response_fixture_page_with_misdirected_audio(true);
    let page_fixture = thread::spawn(move || -> Result<()> {
        while !server_stop.load(Ordering::Relaxed) {
            let (mut stream, _) = match listener.accept() {
                Ok(client) => client,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_millis(300)))?;
            let mut request = [0_u8; 4096];
            if stream.read(&mut request).is_ok_and(|length| length > 0) {
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        }
        Ok(())
    });
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let job = segmented_paper_job(&store, Uuid::new_v4(), response_group(), 10)?;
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
        let error = fill_group(&mut page, &store, &job, &suite)
            .expect_err("整页别题的同名文件不能证明本题音频字段已绑定");
        let message = format!("{error:#}");
        assert!(
            message.contains("原文音频上传后页面没有显示文件"),
            "{message}"
        );
        assert!(message.contains("第1题"), "{message}");
        let same_name_elsewhere = page.eval("document.body.innerText.includes('0001.mp3')")?;
        assert_eq!(
            same_name_elsewhere.as_bool(),
            Some(true),
            "反例页面必须在别题显示同名文件"
        );
        Ok(())
    })();
    let _ = browser.close();
    stop.store(true, Ordering::Relaxed);
    page_fixture.join().unwrap()?;
    result
}

fn parsed_paper_job(store: &Store, id: Uuid, manuscript: Manuscript) -> Result<Job> {
    let audio = manuscript
        .segments
        .iter()
        .map(|segment| AudioClip {
            segment_id: segment.id,
            duration_ms: 100,
            bytes: 3,
            peaks: vec![1],
            format: AudioFormat::Mp3,
            sha256: None,
            voices: Vec::new(),
        })
        .collect();
    let job = Job {
        id,
        created_at: 0,
        version: 1,
        stage: wordtts_protocol::Stage::Accepted,
        archived: false,
        manuscript,
        settings: VoiceSettings::default(),
        voice_snapshot: Vec::new(),
        generation: 1,
        generation_paused: false,
        audio,
        error: None,
    };
    fs::create_dir_all(store.generation_dir(&job))?;
    for segment in &job.manuscript.segments {
        fs::write(store.clip_path(&job, segment.id), b"mp3")?;
    }
    start(
        store,
        &job,
        SystemInputRequest {
            expected_version: job.version,
            kind: EntryKind::Paper,
            config: SystemInputConfig::Paper(test_paper_config()),
        },
    )?;
    Ok(job)
}

fn standalone_response_fixture_page(count: usize) -> String {
    let card = |number: usize| {
        let prefix = format!("q{number}");
        format!(
            r#"<div class="card" id="{prefix}">
<div>小题 {number}(录音题)</div>
<div><span>听力原文</span><div class="rich-text-editor"><div class="editor-content" id="{prefix}-text" contenteditable="true"></div></div></div>
<div><span>原文音频</span><div class="examAudioContent"><input type="file" id="{prefix}-audio" onchange="document.getElementById('{prefix}-name').textContent=this.files[0]?.name||''"><span class="showNameContent" id="{prefix}-name"></span></div></div>
<div><span>原文播放次数(次)</span><input id="{prefix}-plays"></div>
<div><span>题干</span><div class="rich-text-editor"><div class="editor-content" id="{prefix}-prompt" contenteditable="true"></div></div></div>
<div><span>答案1</span><input id="{prefix}-a1"><button onclick="this.parentElement.remove()">删除</button></div>
<button onclick="addAnswer(this,'{prefix}')">添加答案</button>
<div><span>分数</span><input id="{prefix}-score"></div>
<div><span>答题时长(秒)</span><input id="{prefix}-time"></div>
</div>"#
        )
    };
    let mut outline = String::from(r#"<div class="partName">二、听后应答</div>"#);
    for number in 1..=count {
        outline.push_str(&format!(
            r#"<div class="qBox" onclick="mount()">第{number}题(录音题)</div>"#
        ));
    }
    let cards: String = (1..=count).map(card).collect();
    format!(
        r#"<!doctype html><meta charset="utf-8">
<style>
.qBox {{ display: block; width: 160px; height: 24px; cursor: pointer; }}
.panel {{ display: none; }}
.card {{ display: block; border: 1px solid #ddd; margin: 6px; padding: 4px; }}
.editor-content {{ min-height: 24px; min-width: 120px; border: 1px solid silver; white-space: pre-wrap; }}
</style>
<body><div id="outline">{outline}</div>
<div id="panel" class="panel">{cards}</div>
<script>
function mount() {{
  document.getElementById('panel').style.display = 'block';
}}
function addAnswer(button, prefix) {{
  const count = document.querySelectorAll('[id^="' + prefix + '-a"]').length + 1;
  button.insertAdjacentHTML('beforebegin', '<div><span>答案' + count + '</span><input id="' + prefix + '-a' + count + '"><button onclick="this.parentElement.remove()">删除</button></div>');
}}
</script></body>"#
    )
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn standalone_response_fills_real_manuscript_and_reports_readback_errors() -> Result<()> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/documents")
        .join("S1-听后应答.docx");
    let parsed = crate::source::parse(&path, "S1-听后应答.docx".into(), SourceFormat::Docx)?;
    let manuscript = parsed.manuscript;
    {
        let review = manuscript.review.as_ref().context("S1 未识别为试卷")?;
        assert_eq!(review.kind, ReviewKind::Paper);
        let suite = &review.groups[0];
        assert_eq!(suite.groups.len(), 1);
        let group = &suite.groups[0];
        assert_eq!(group.title, "听后应答");
        assert_eq!(group.entries.len(), 7);
        assert!(group.groups.is_empty());
        for entry in &group.entries {
            assert_eq!(entry.options.len(), 2);
            assert_eq!(entry.answers.len(), 1);
            assert_eq!(entry.score, Some(1.0));
            assert_eq!(entry.materials.len(), 1);
            assert_eq!(entry.materials[0].plays, Some(1));
        }
        assert_eq!(group.entries[0].prompt, "Good morning, class.");
        assert_eq!(group.entries[0].answers, ["Good morning, Ms Gao."]);
        assert_eq!(manuscript.segments.len(), 7);
    }

    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let server_stop = stop.clone();
    let body = standalone_response_fixture_page(7);
    let page_fixture = thread::spawn(move || -> Result<()> {
        while !server_stop.load(Ordering::Relaxed) {
            let (mut stream, _) = match listener.accept() {
                Ok(client) => client,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_millis(300)))?;
            let mut request = [0_u8; 4096];
            if stream.read(&mut request).is_ok_and(|length| length > 0) {
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        }
        Ok(())
    });
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let job = parsed_paper_job(&store, Uuid::new_v4(), manuscript)?;
    let suite = job
        .manuscript
        .review
        .as_ref()
        .context("缺少核对结构")?
        .groups[0]
        .clone();
    let group = suite
        .groups
        .iter()
        .find(|group| group.title == "听后应答")
        .context("缺少听后应答组")?
        .clone();
    let mut browser = Browser::open_headless(
        &directory.path().join("browser"),
        &format!("http://{address}/"),
    )?;
    let result = (|| -> Result<()> {
        let mut page = browser.page();
        page.wait_for_text_timeout("第1题(录音题)", Duration::from_secs(10))?;
        fill_group(&mut page, &store, &job, &suite)?;
        let actual = page.eval(
            r#"(() => {
                const text = id => document.getElementById(id)?.innerText ?? null;
                const value = id => document.getElementById(id)?.value ?? null;
                const file = id => document.getElementById(id)?.files[0]?.name ?? null;
                return [1, 2, 3].map(number => {
                    const prefix = 'q' + number;
                    return {
                        prompt: text(prefix + '-prompt'),
                        text: text(prefix + '-text'),
                        audio: file(prefix + '-audio'),
                        name: text(prefix + '-name'),
                        plays: value(prefix + '-plays'),
                        answer: value(prefix + '-a1'),
                        score: value(prefix + '-score'),
                        time: value(prefix + '-time')
                    };
                });
            })()"#,
        )?;
        for (index, entry) in group.entries.iter().take(3).enumerate() {
            let material = &entry.materials[0];
            let segment = job
                .manuscript
                .segments
                .iter()
                .find(|segment| segment.id == material.segment_id)
                .context("缺少听力段落")?;
            let clip = store.clip_path(&job, material.segment_id);
            let clip_name = clip.file_name().unwrap().to_string_lossy().into_owned();
            let prompt = entry
                .options
                .iter()
                .map(|option| option.text.trim())
                .collect::<Vec<_>>()
                .join(" ");
            assert_eq!(actual[index]["prompt"].as_str(), Some(prompt.as_str()));
            assert_eq!(actual[index]["text"].as_str(), Some(segment.text.as_str()));
            assert_eq!(actual[index]["audio"].as_str(), Some(clip_name.as_str()));
            assert_eq!(actual[index]["name"].as_str(), Some(clip_name.as_str()));
            assert_eq!(actual[index]["plays"].as_str(), Some("1"));
            assert_eq!(
                actual[index]["answer"].as_str(),
                Some(entry.answers[0].as_str())
            );
            assert_eq!(actual[index]["score"].as_str(), Some("1"));
            assert_eq!(actual[index]["time"].as_str(), Some("5"));
        }
        verify_saved_groups(&mut page, &job, &suite)?;
        page.fill_expression("document.getElementById('q2-a1')", "wrong answer")?;
        let error = verify_saved_groups(&mut page, &job, &suite)
            .expect_err("保存后回读应报告参考答案不一致");
        assert!(format!("{error:#}").contains("答案"), "{error:#}");
        Ok(())
    })();
    let _ = browser.close();
    stop.store(true, Ordering::Relaxed);
    page_fixture.join().unwrap()?;
    result
}
