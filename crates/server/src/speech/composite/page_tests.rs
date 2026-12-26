//! 多人配音页面操作的 Chromium 模拟页回归。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use hound::{SampleFormat, WavSpec, WavWriter};
use wordtts_protocol::{
    Job, Language, Manuscript, Segment, SourceFormat, Stage, VoiceParams, VoiceSettings,
};

use super::page;
use super::plan::{Item, Row, plan};

const HTML: &str = r#"<!doctype html><meta charset="utf-8">
<style>
body{margin:0;font:14px sans-serif}
.ssml-editor{min-height:160px;border:1px solid #ccc;margin:60px 10px 10px}
.fixed{position:fixed;top:40px;left:40px;width:420px;height:360px;background:#fff;border:1px solid #999;z-index:10}
.draft{position:fixed;inset:0;z-index:40;background:#eee;display:grid;place-items:center}
input.w-12{width:60px}
</style>
<script>
window.getCookie = name => name === 'uid' ? '1001' : '';
</script>
<div class="ssml-editor" contenteditable="true" spellcheck="false"><p>Earlier draft.</p></div>
<button id="voices" disabled onclick="togglePanel()">多人配音</button>
<button onclick="insertPause()">2s</button>
<button id="generate" class="disabled" disabled onclick="document.querySelector('.ant-modal').style.display='block'">生成音频</button>
<div class="ant-modal" style="display:none">
  <label><input type="radio" name="format" checked>WAV</label>
  <label><input id="mp3" type="radio" name="format">MP3</label>
  <div><span>AI标识</span><div role="switch" aria-checked="false" onclick="this.setAttribute('aria-checked', this.getAttribute('aria-checked')==='true'?'false':'true')" style="display:inline-block;width:36px;height:18px;border:1px solid #999;border-radius:9px;cursor:pointer"></div></div>
  <button onclick="if(document.querySelector('#mp3').checked){generate();setTimeout(()=>this.parentElement.style.display='none',950)}">确认合成</button>
</div>
<div class="fixed" id="panel" style="display:none">
  <input placeholder="搜索主播 / 标签" hidden>
  <input id="voice-search" placeholder="搜索主播 / 标签">
  <button data-speaker-id="recent-amanda" data-name="英语-Amanda" onclick="pick(this)">英语-Amanda</button>
  <div id="voice-results"></div>
  <template id="voice-cards">
    <div class="cursor-pointer" data-common-id="10001009" data-speaker-id="sp-amanda" data-name="英语-Amanda" onclick="pick(this)"><img alt="英语-Amanda" width="16" height="16">英语-Amanda</div>
    <div class="cursor-pointer" data-common-id="10001011" data-speaker-id="sp-george" data-name="英语-George" onclick="pick(this)"><img alt="英语-George" width="16" height="16">英语-George</div>
  </template>
  <div><span>语速</span><input class="w-12" value="50"></div>
  <div><span>语调</span><input class="w-12" value="50"></div>
  <div><span>音量</span><input class="w-12" value="50"></div>
  <button onclick="applyVoice()">使用</button>
</div>
<script>
const editor = document.querySelector('.ssml-editor');
let picked = null;
let savedRange = null;
const queue = new Set();
let toolbarTimer;
let confirmCount = 0;
let ignoredGeorge = false;
const voiceButton = document.querySelector('#voices');
const voiceSearch = document.querySelector('#voice-search');
let voiceTimer;
voiceSearch.addEventListener('input', () => {
  const results = document.querySelector('#voice-results');
  const name = voiceSearch.value;
  results.innerHTML = '<div class="cursor-pointer" data-speaker-id="wrong-variant" onclick="pick(this)">'+ name + '-教育</div>';
  clearTimeout(voiceTimer);
  voiceTimer = setTimeout(() => {
    const card = Array.from(document.querySelector('#voice-cards').content.children).find(el => el.dataset.name === name);
    if (card) results.append(card.cloneNode(true));
  }, 400);
});
const updateToolbar = () => {
  voiceButton.disabled = true;
  clearTimeout(toolbarTimer);
  toolbarTimer = setTimeout(() => {
    const selection = window.getSelection();
    voiceButton.disabled = !(queue.size || (selection && !selection.isCollapsed && editor.contains(selection.anchorNode)));
  }, 180);
};
document.addEventListener('selectionchange', updateToolbar);
document.addEventListener('pointerup', event => {
  if (!(event.metaKey || event.ctrlKey)) return;
  const row = event.target.closest('.ssml-editor p');
  if (!row || window.getSelection().isCollapsed) return;
  queue.add(row);
  row.classList.add('msq-pending-range');
  updateToolbar();
});
function clearQueue() {
  queue.forEach(row => row.classList.remove('msq-pending-range'));
  queue.clear();
}
setTimeout(() => {
  const overlay = document.createElement('div');
  overlay.className = 'draft';
  overlay.innerHTML = '<section><h2>检测到本地编辑缓存</h2><div>是否清空本地编辑缓存？</div><button>恢复本地缓存</button> <button>清空缓存</button></section>';
  overlay.querySelector('button:last-child').onclick = () => setTimeout(() => { window.__clearedDraft = true; overlay.remove(); }, 230);
  document.body.appendChild(overlay);
}, 350);
const esc = value => value.replace(/[&<>]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;'}[c]));
function rebuild() {
  const rows = editor.innerText.split('\n').map(s => s.trim()).filter(Boolean);
  editor.innerHTML = rows.map(row => `<p>${esc(row)}</p>`).join('');
}
editor.addEventListener('input', () => { if (!editor.querySelector('.ssml-text-mark-speaker')) rebuild(); });
function togglePanel() {
  const panel = document.getElementById('panel');
  const opening = panel.style.display === 'none';
  panel.style.display = opening ? 'block' : 'none';
  if (opening) {
    const selection = window.getSelection();
    if (selection && selection.rangeCount) savedRange = selection.getRangeAt(0).cloneRange();
  }
}
document.addEventListener('keydown', event => {
  if (event.key === 'Escape') {
    document.getElementById('panel').style.display = 'none';
    clearQueue();
  }
});
function pick(el) { picked = { id: el.dataset.speakerId, name: el.dataset.name }; }
function applyVoice() {
  if (!picked) return;
  if (picked.id === 'sp-george' && !ignoredGeorge) { ignoredGeorge = true; return; }
  const params = Array.from(document.querySelectorAll('#panel input.w-12')).map(input => input.value);
  const selected = savedRange ? savedRange.cloneContents().textContent : (window.getSelection()?.toString() || '');
  if (!selected && !queue.size) return;
  const selectedRows = queue.size ? Array.from(queue) : Array.from(editor.querySelectorAll('p')).filter(row => selected.includes(row.textContent));
  window.__queueUsed = (window.__queueUsed || 0) + (queue.size > 0 ? 1 : 0);
  for (const paragraph of selectedRows) {
    const text = paragraph.textContent;
    paragraph.innerHTML = '';
    const outer = document.createElement('span');
    outer.className = 'ssml-text-mark-speaker';
    outer.setAttribute('data-speaker-id', picked.id);
    outer.setAttribute('data-rate', params[0]);
    outer.setAttribute('data-pitch', params[1]);
    outer.setAttribute('data-volume', params[2]);
    const inner = document.createElement('span');
    inner.className = 'range-annotation-content speaker-content';
    inner.textContent = text;
    outer.appendChild(inner);
    paragraph.appendChild(outer);
  }
  clearQueue();
  document.getElementById('panel').style.display = 'none';
}
function insertPause() {
  const selection = window.getSelection();
  if (!selection || !selection.anchorNode) return;
  const node = selection.anchorNode;
  const element = node.nodeType === 3 ? node.parentElement : node;
  const paragraph = element.closest('p');
  if (!paragraph) return;
  const pause = document.createElement('span');
  pause.className = 'ssml-tag-break';
  pause.setAttribute('data-type', 'break');
  pause.setAttribute('data-value', '2000');
  pause.textContent = '2s';
  paragraph.appendChild(pause);
  setTimeout(() => { document.querySelector('#generate').disabled = false; }, 3500);
}
function generate() {
  confirmCount++;
  const paragraphs = Array.from(editor.querySelectorAll('p'));
  window.__report = {
    rows: paragraphs.length, draftDismissed: window.__clearedDraft === true,
    queueUsed: window.__queueUsed, confirmCount,
    marks: paragraphs.map(p => {
      const mark = p.querySelector('.ssml-text-mark-speaker');
      return mark ? {
        id: mark.getAttribute('data-speaker-id'),
        rate: mark.getAttribute('data-rate'),
        pitch: mark.getAttribute('data-pitch'),
        volume: mark.getAttribute('data-volume'),
        text: p.textContent,
      } : null;
    }),
    pauses: Array.from(editor.querySelectorAll('[data-type="break"]')).map(node => node.getAttribute('data-value')),
  };
  window.__fetchState = 'pending';
  try {
    fetch('/video-api/synth/makeMultipleSpeakerWork', {method:'POST', headers:{'Content-Type':'application/json',authorization:'fixture-request-token'}, body: JSON.stringify({worksId: 'mock-1',base:{appid:'fixture-app',channelId:4096,osid:7,userId:'1001'}})})
      .then(response => {
        window.__fetchState = `HTTP ${response.status}`;
        setTimeout(() => fetch('/video-api/synth/order_gen', {method:'POST', body:'{}'}), 1400);
      })
      .catch(error => { window.__fetchState = String(error); });
  } catch (error) {
    window.__fetchState = `threw: ${error}`;
  }
  document.body.insertAdjacentHTML('beforeend', '已提交');
}
</script>"#;

struct Fixture {
    url: String,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    mp3: Vec<u8>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    fn start(mp3: Vec<u8>) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let serving = stop.clone();
        let audio = Arc::new(mp3.clone());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded_requests = requests.clone();
        let origin = format!("http://{address}");
        let thread_origin = origin.clone();
        let thread = std::thread::spawn(move || {
            let origin = thread_origin;
            let mut clients = Vec::new();
            while !serving.load(Ordering::Relaxed) {
                let (stream, _) = match listener.accept() {
                    Ok(stream) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                };
                let audio = audio.clone();
                let requests = recorded_requests.clone();
                let origin = origin.clone();
                clients.push(std::thread::spawn(move || {
                    serve_connection(stream, &audio, &requests, &origin);
                }));
            }
            for client in clients {
                let _ = client.join();
            }
        });
        Ok(Self {
            url: format!("{origin}/"),
            stop,
            thread: Some(thread),
            mp3,
            requests,
        })
    }
}

fn serve_connection(
    mut stream: TcpStream,
    audio: &[u8],
    recorded_requests: &Mutex<Vec<String>>,
    origin: &str,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut request = [0_u8; 8192];
    let Ok(read) = stream.read(&mut request) else {
        return;
    };
    if read == 0 {
        return;
    }
    let request = String::from_utf8_lossy(&request[..read]);
    if let Some(line) = request.lines().next()
        && let Ok(mut requests) = recorded_requests.lock()
    {
        requests.push(line.to_owned());
    }
    let path = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");
    if path == "/expired.mp3"
        || (path.ends_with("qry_works_synth_list")
            && !request.to_ascii_lowercase().contains("x-channel-no: 4096"))
    {
        let _ = stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    let (content_type, body) = if request.starts_with("POST /video-api/synth/get_work_sign_url") {
        (
            "application/json",
            format!(r#"{{"code":"200","data":{{"url":"{origin}/merged.mp3"}}}}"#),
        )
    } else if request.starts_with("POST /video-api/synth/makeMultipleSpeakerWork") {
        (
            "application/json",
            r#"{"retCode":200,"tempWorksId":"temp-mock-1"}"#.to_owned(),
        )
    } else if request.starts_with("POST /video-api/synth/order_gen") {
        (
            "application/json",
            r#"{"code":0,"data":{"payOrder":{"worksId":"mock-1"}}}"#.to_owned(),
        )
    } else if request.starts_with("GET /video-api/synth/qry_works_synth_list")
        || request.starts_with("POST /video-api/synth/qry_works_synth_list")
    {
        (
            "application/json",
            format!(
                r#"{{"code":"200","data":{{"userWorksList":[{{"id":"unrelated","audioUrl":"{origin}/other.mp3"}},{{"id":"mock-1","audioUrl":"{origin}/expired.mp3"}}]}}}}"#
            ),
        )
    } else if path == "/merged.mp3" {
        ("audio/mpeg", String::new())
    } else {
        ("text/html; charset=utf-8", HTML.to_owned())
    };
    if path == "/merged.mp3" {
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            audio.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(audio);
    } else {
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
}

#[test]
fn idle_connections_do_not_block_fixture_requests() -> Result<()> {
    let fixture = Fixture::start(Vec::new())?;
    let address = fixture
        .url
        .trim_start_matches("http://")
        .trim_end_matches('/');
    let mut idle = TcpStream::connect(address)?;
    let mut request = TcpStream::connect(address)?;
    request.set_read_timeout(Some(Duration::from_secs(1)))?;
    request.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut response = String::new();
    request.read_to_string(&mut response)?;
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    idle.set_read_timeout(Some(Duration::from_secs(3)))?;
    assert_eq!(idle.read(&mut [0; 1])?, 0);
    Ok(())
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn tone(rate: u32, ms: u32) -> Result<Vec<f32>> {
    let count = rate / 1000 * ms;
    Ok((0..count)
        .map(|index| {
            let phase = 2.0 * std::f64::consts::PI * 440.0 * index as f64 / f64::from(rate);
            (phase.sin() * 0.3) as f32
        })
        .collect())
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn composite_editor_applies_voices_pauses_and_captures_works_id() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let wav = directory.path().join("merged.wav");
    let mp3 = directory.path().join("merged.mp3");
    let rate = 22_050;
    let mut writer = WavWriter::create(
        &wav,
        WavSpec {
            channels: 1,
            sample_rate: rate,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        },
    )?;
    for sample in tone(rate, 1000)? {
        writer.write_sample((sample * 32767.0) as i16)?;
    }
    for _ in 0..rate * 2 {
        writer.write_sample(0_i16)?;
    }
    for sample in tone(rate, 1000)? {
        writer.write_sample((sample * 32767.0) as i16)?;
    }
    writer.finalize()?;
    crate::speech::encode_mp3(&wav, &mp3)?;
    let bytes = std::fs::read(&mp3)?;
    let fixture = Fixture::start(bytes)?;

    let amanda = Row {
        text: "Hello world!".into(),
        label: "默认女声".into(),
        voice_id: "xunfei:common:10001009".into(),
        voice_name: "英语-Amanda".into(),
        params: VoiceParams {
            rate: 50,
            pitch: 50,
            volume: 50,
        },
    };
    let george = Row {
        text: "It’s 6:30 pm.".into(),
        label: "默认男声".into(),
        voice_id: "xunfei:common:10001011".into(),
        voice_name: "英语-George".into(),
        params: VoiceParams {
            rate: 35,
            pitch: 55,
            volume: 65,
        },
    };
    let host = Row {
        label: "Host".into(),
        text: "Good night!".into(),
        ..amanda.clone()
    };
    let linda = Row {
        label: "Linda".into(),
        text: "See you tomorrow!".into(),
        params: VoiceParams {
            rate: 40,
            ..amanda.params
        },
        ..amanda.clone()
    };
    let works = plan(vec![
        Item::new(1, vec![amanda])?,
        Item::new(2, vec![george, host, linda])?,
    ])?;
    let work = works.first().context("缺少作品")?.clone();
    let root = directory.path().join("state");
    std::fs::create_dir_all(&root)?;

    let mut works_id = String::new();
    let mut merged = None;
    let mut confirmed = Vec::new();
    crate::speech::xunfei::with_page_at(
        &root,
        uuid::Uuid::new_v4(),
        &|| Ok(true),
        &fixture.url,
        |page, request_context| {
            works_id = page::prepare_and_submit(
                page,
                request_context,
                &work,
                &|| Ok(true),
                |phase| {
                    if let page::SubmitMark::Confirmed(id) = phase {
                        confirmed.push(id.to_owned());
                    }
                    Ok(())
                },
                &mut |_, _| {},
            )
            .map_err(|error| {
                let state = page
                    .eval("({report: window.__report || null, fetch: window.__fetchState || null, url: location.href, mp3: document.querySelector('#mp3')?.checked, modal: document.querySelector('.ant-modal')?.style.display})")
                    .unwrap_or_default();
                let requests = fixture.requests.lock().map(|items| items.clone()).unwrap_or_default();
                anyhow::anyhow!("{error:#}; fixture state: {state}; requests: {requests:?}")
            })?;
            let report = page.eval("window.__report")?;
            assert_eq!(report["rows"], 4);
            assert_eq!(report["draftDismissed"], true);
            assert_eq!(report["queueUsed"], 1);
            assert_eq!(report["confirmCount"], 1);
            let marks = report
                .get("marks")
                .and_then(serde_json::Value::as_array)
                .context("缺少标记报告")?;
            assert_eq!(marks[0]["id"], "sp-amanda");
            assert_eq!(marks[0]["rate"], "50");
            assert_eq!(marks[1]["id"], "sp-george");
            assert_eq!(marks[1]["rate"], "35");
            assert_eq!(marks[1]["pitch"], "55");
            assert_eq!(marks[1]["volume"], "65");
            assert_eq!(marks[1]["text"], "It’s 6:30 pm.");
            assert_eq!(marks[2]["id"], "sp-amanda");
            assert_eq!(marks[2]["rate"], "50");
            assert_eq!(marks[3]["id"], "sp-amanda");
            assert_eq!(marks[3]["rate"], "40");
            let pauses = report
                .get("pauses")
                .and_then(serde_json::Value::as_array)
                .context("缺少停顿报告")?;
            assert_eq!(pauses.len(), 1);
            assert_eq!(pauses[0], "2000");
            let output = directory.path().join("download.mp3");
            crate::speech::xunfei::download_work_audio(
                page,
                request_context,
                &works_id,
                &output,
                &|| Ok(true),
            )?;
            merged = Some(output);
            page.eval("window.previousOrderDialog = true; window.addEventListener('beforeunload', event => { event.preventDefault(); event.returnValue = true; }); true")?;
            Ok(())
        },
    )?;
    assert_eq!(works_id, "mock-1");
    assert_eq!(confirmed, ["mock-1"]);
    crate::speech::xunfei::with_page_at(
        &root,
        uuid::Uuid::new_v4(),
        &|| Ok(true),
        &fixture.url,
        |page, _| {
            assert_eq!(page.eval("window.previousOrderDialog === undefined")?, true);
            Ok(())
        },
    )?;
    let requests = fixture.requests.lock().unwrap().clone();
    assert_eq!(
        requests
            .iter()
            .filter(|line| line.contains("makeMultipleSpeakerWork"))
            .count(),
        1
    );
    assert!(
        requests
            .iter()
            .any(|line| line.contains("GET /expired.mp3"))
    );
    assert!(
        requests
            .iter()
            .any(|line| line.contains("get_work_sign_url"))
    );
    assert!(requests.iter().all(|line| !line.contains("GET /other.mp3")));
    let merged = merged.context("没有下载合并音频")?;
    ensure!(merged.metadata()?.len() > 100, "合并音频过小");
    assert_eq!(std::fs::read(&merged)?, fixture.mp3);
    let store = crate::store::Store::open(root)?;
    let job = Job {
        id: uuid::Uuid::new_v4(),
        created_at: 0,
        version: 1,
        stage: Stage::Generating,
        archived: false,
        manuscript: Manuscript {
            filename: "fixture.docx".into(),
            title: "Fixture".into(),
            format: SourceFormat::Docx,
            segments: work
                .items
                .iter()
                .map(|item| Segment {
                    id: item.segment_id,
                    location: item.segment_id.to_string(),
                    text: item
                        .rows
                        .iter()
                        .map(|row| row.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                    language: Language::English,
                    kind: Default::default(),
                    included: true,
                    filename_stem: None,
                    voice_role: None,
                    script: Vec::new(),
                })
                .collect(),
            review: None,
        },
        settings: VoiceSettings::default(),
        voice_snapshot: Vec::new(),
        generation: 1,
        generation_paused: false,
        generation_stopped: false,
        approval: None,
        audio: Vec::new(),
        error: None,
    };
    store.create(&job, Vec::new(), None, None)?;
    let audio_dir = store.generation_dir(&job);
    std::fs::create_dir_all(&audio_dir)?;
    assert!(crate::jobs::cut_work(
        &store,
        &job,
        &work,
        &merged,
        &audio_dir,
        &Default::default()
    )?);
    let result = store.read(job.id)?;
    assert_eq!(
        result
            .audio
            .iter()
            .map(|clip| clip.segment_id)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    for clip in &result.audio {
        let path = store.mp3_path(&result, clip.segment_id);
        assert_eq!(
            clip.sha256.as_deref(),
            Some(crate::speech::sha256_file(&path)?.as_str())
        );
    }
    assert_eq!(result.audio[0].voices.len(), 1);
    let voices = &result.audio[1].voices;
    assert_eq!(voices.len(), 3);
    assert_eq!(voices[1].label, "Host");
    assert_eq!(voices[2].label, "Linda");
    assert_eq!(voices[1].voice_id, voices[2].voice_id);
    assert_eq!(voices[1].params.unwrap().rate, 50);
    assert_eq!(voices[2].params.unwrap().rate, 40);
    Ok(())
}
