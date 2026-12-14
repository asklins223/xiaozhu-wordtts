use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use ureq::{
    Agent, Body,
    http::{Response, StatusCode},
};
use uuid::Uuid;
use wordtts_protocol::{
    API_VERSION, ENDPOINT_FILE, Endpoint, EntryKind, GenerateRequest, Health, Job, JobPage,
    JobProgress, Language, RecordingImport, RecordingPhase, ReviewEntry, ReviewFigureContent,
    ReviewKind, ReviewLayout, SegmentEdit, SourceFormat, Stage, SystemInputConfig,
    SystemInputRequest, VersionRequest, Voice, VoiceRole, VoiceSettings, XUNFEI_AMANDA,
    XUNFEI_GEORGE, XUNFEI_XIAOYAN,
};

#[path = "local_workflow/automation.rs"]
mod automation;
#[path = "local_workflow/manual.rs"]
mod manual;
#[path = "local_workflow/mcp.rs"]
mod mcp;

#[path = "local_workflow/recordings.rs"]
mod recordings;

#[path = "local_workflow/runtime_stub.rs"]
mod runtime_stub;

#[path = "local_workflow/scoring.rs"]
mod scoring;

#[cfg(unix)]
#[path = "local_workflow/shutdown.rs"]
mod shutdown;

const DOCX: &str = "课文跟读-G7-3.docx";
const XLSX: &str = "U6单词导入模板.xlsx";

struct Server {
    directory: TempDir,
    child: Option<Child>,
    agent: Agent,
    endpoint: Option<Endpoint>,
}

impl Server {
    fn start() -> Result<Self> {
        let mut server = Self {
            directory: tempfile::tempdir()?,
            child: None,
            endpoint: None,
            agent: Agent::config_builder()
                .http_status_as_error(false)
                .proxy(None)
                // 真实文档的解析和原文渲染在慢核 CI 机上可能超过半分钟，
                // 这道闸只用来发现后端挂死，不限制正常的大文档导入。
                .timeout_global(Some(Duration::from_secs(120)))
                .build()
                .new_agent(),
        };
        seed_voice_cache(server.directory.path())?;
        #[cfg(unix)]
        runtime_stub::install(server.directory.path())?;
        server.restart()?;
        Ok(server)
    }

    fn restart(&mut self) -> Result<()> {
        self.stop();
        let endpoint_file = self.directory.path().join(ENDPOINT_FILE);
        if endpoint_file.is_file() {
            fs::remove_file(&endpoint_file)?;
        }
        self.child = Some(
            Command::new(env!("CARGO_BIN_EXE_wordtts-server"))
                .env("WORDTTS_DATA_DIR", self.directory.path())
                .stdout(Stdio::null())
                .spawn()?,
        );
        until(|| {
            if let Some(status) = self.child.as_mut().unwrap().try_wait()? {
                bail!("server exited unexpectedly: {status}");
            }
            if endpoint_file.is_file() {
                self.endpoint = Some(serde_json::from_slice(&fs::read(&endpoint_file)?)?);
                let health: Health = json(self.get("/health")?)?;
                ensure!(health.version == API_VERSION, "API version mismatch");
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
    }

    fn get(&self, endpoint: &str) -> Result<Response<Body>> {
        Ok(self
            .agent
            .get(self.url(endpoint))
            .header("Authorization", self.auth())
            .call()?)
    }

    fn post(&self, endpoint: &str, value: &impl Serialize) -> Result<Response<Body>> {
        Ok(self
            .agent
            .post(self.url(endpoint))
            .header("Authorization", self.auth())
            .send_json(value)?)
    }

    fn import(&self, filename: &str) -> Result<Job> {
        let path = sample(filename);
        self.import_bytes(
            filename,
            &fs::read(&path).with_context(|| format!("missing sample {path:?}"))?,
        )
    }

    fn import_bytes(&self, filename: &str, bytes: &[u8]) -> Result<Job> {
        let response = self
            .agent
            .post(self.url("/jobs"))
            .query("filename", filename)
            .header("Authorization", self.auth())
            .header("Content-Type", "application/octet-stream")
            .send(bytes)?;
        ensure!(
            response.status() == StatusCode::CREATED,
            "import failed: {:?}",
            response.status()
        );
        json(response)
    }

    fn url(&self, endpoint: &str) -> String {
        format!(
            "http://{}/api/v1{endpoint}",
            self.endpoint.as_ref().unwrap().address
        )
    }

    fn auth(&self) -> String {
        format!("Bearer {}", self.endpoint.as_ref().unwrap().token)
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/documents")
        .join(name)
}

/// 乐学双语课名缓存缺失时，录入流程会强制同步教材目录并打开真实浏览器。
/// 集成测试写入一份刚同步过的空缓存，避免触碰外部平台。
fn seed_title_cache(root: &Path) -> Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    fs::write(
        root.join("lexue-title-cache.json"),
        serde_json::to_vec(&serde_json::json!({"pairs": [], "synced_at": now}))?,
    )?;
    Ok(())
}

fn seed_voice_cache(root: &Path) -> Result<()> {
    let voices = vec![
        Voice {
            id: XUNFEI_AMANDA.into(),
            name: "英语-Amanda".into(),
            locale: "en-US".into(),
            language: Language::English,
            gender: Some(VoiceRole::Female),
            avatar_url: Some("https://example.invalid/amanda.png".into()),
            sample_url: None,
            tags: vec!["英语".into(), "女声".into()],
        },
        Voice {
            id: XUNFEI_GEORGE.into(),
            name: "英语-George".into(),
            locale: "en-US".into(),
            language: Language::English,
            gender: Some(VoiceRole::Male),
            avatar_url: Some("https://example.invalid/george.png".into()),
            sample_url: None,
            tags: vec!["英语".into(), "男声".into()],
        },
        Voice {
            id: XUNFEI_XIAOYAN.into(),
            name: "晓燕".into(),
            locale: "zh-CN".into(),
            language: Language::Chinese,
            gender: Some(VoiceRole::Female),
            avatar_url: None,
            sample_url: None,
            tags: vec!["普通话".into(), "女声".into()],
        },
    ];
    fs::write(
        root.join("xunfei-voices.json"),
        serde_json::to_vec(&serde_json::json!({"version": 4, "voices": voices}))?,
    )?;
    Ok(())
}

fn json<T: DeserializeOwned>(response: Response<Body>) -> Result<T> {
    if !response.status().is_success() {
        bail!(
            "{} {}",
            response.status(),
            response.into_body().read_to_string()?
        );
    }
    Ok(response.into_body().read_json()?)
}

/// 任务快照不再携带原文版式；断言原文段落或分页前，按桌面端同样的方式补拉一次。
fn with_layout(server: &Server, job: &mut Job) -> Result<()> {
    let layout: ReviewLayout = json(server.get(&format!("/jobs/{}/review-layout", job.id))?)?;
    if let Some(review) = job.manuscript.review.as_mut() {
        review.paragraphs = layout.paragraphs;
        review.rows = layout.rows;
        review.render = layout.render;
    }
    Ok(())
}

fn until<T>(mut probe: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(18);
    loop {
        if let Some(value) = probe()? {
            return Ok(value);
        }
        ensure!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(35));
    }
}

#[test]
fn imports_real_documents_and_restores_history() -> Result<()> {
    let mut server = Server::start()?;
    let unauthenticated = server.agent.get(server.url("/jobs")).call()?;
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);

    let mut docx = server.import(DOCX)?;
    let summary = docx
        .manuscript
        .review
        .as_ref()
        .context("缺少课文核对结果")?;
    assert!(summary.paragraphs.is_empty() && summary.render.is_none());
    let directory = server
        .directory
        .path()
        .join("jobs")
        .join(docx.id.to_string());
    let stored: Job = serde_json::from_slice(&fs::read(directory.join("job.json"))?)?;
    let stored_review = stored.manuscript.review.context("缺少落盘核对结果")?;
    assert!(stored_review.paragraphs.is_empty() && stored_review.render.is_none());
    assert!(directory.join("review-layout.json").is_file());
    with_layout(&server, &mut docx)?;
    assert_eq!(docx.manuscript.format, SourceFormat::Docx);
    assert!(
        docx.manuscript
            .segments
            .iter()
            .any(|part| part.text.contains("the love between a father") && part.included)
    );
    let textbook = docx.manuscript.review.as_ref().unwrap();
    assert_eq!(textbook.kind, ReviewKind::Textbook);
    assert_eq!(textbook.counts().materials, 71);
    assert!(
        textbook
            .paragraphs
            .iter()
            .any(|paragraph| paragraph.heading)
    );
    assert!(
        textbook
            .paragraphs
            .iter()
            .any(|paragraph| paragraph.centered)
    );
    let render = textbook.render.as_ref().unwrap();
    assert!(!render.pages.is_empty());
    assert!(render.pages.iter().flat_map(|page| &page.blocks).count() >= 50);
    assert_eq!(
        textbook
            .groups
            .iter()
            .map(|group| group.title.as_str())
            .collect::<Vec<_>>(),
        ["Understanding Idea", "Reading for writing"]
    );
    assert_eq!(
        textbook.groups[0].groups[0].entries[0]
            .translation
            .as_deref(),
        Some("这是一个关于父子之间爱的故事。")
    );
    assert_eq!(
        docx.manuscript.segments[0].filename_stem.as_deref(),
        Some("U-句子1")
    );
    let other_textbook = server.import("课文跟读-G7-1.docx")?;
    assert_eq!(
        other_textbook
            .manuscript
            .review
            .as_ref()
            .unwrap()
            .counts()
            .materials,
        82
    );

    let mut xlsx = server.import(XLSX)?;
    assert!(xlsx.manuscript.review.as_ref().unwrap().rows.is_empty());
    with_layout(&server, &mut xlsx)?;
    assert_eq!(xlsx.manuscript.format, SourceFormat::Xlsx);
    let words = &xlsx.manuscript.segments;
    let vocabulary = xlsx.manuscript.review.as_ref().unwrap();
    assert_eq!(vocabulary.kind, ReviewKind::Vocabulary);
    assert_eq!(
        (vocabulary.counts().words, vocabulary.counts().examples),
        (40, 40)
    );
    assert_eq!(vocabulary.groups[0].entries[0].sheet_row, Some(2));
    let layout = &vocabulary.sheets[0];
    assert_eq!(
        (
            layout.name.as_str(),
            layout.row_count,
            layout.column_widths.len()
        ),
        ("Sheet1", 41, 9)
    );
    assert!(layout.column_widths[7] > layout.column_widths[1]);
    assert_eq!(vocabulary.sheets.len(), 3);
    assert_eq!(
        vocabulary.groups[0].entries[0]
            .materials
            .iter()
            .map(|item| item.sheet_column)
            .collect::<Vec<_>>(),
        [Some(2), Some(7)],
    );
    assert!(
        vocabulary
            .rows
            .iter()
            .any(|row| { row.number == 2 && row.cells.iter().any(|cell| cell == "pigeon") })
    );
    assert!(vocabulary.rows.iter().any(|row| {
        row.cells
            .iter()
            .any(|cell| matches!(cell.as_str(), "单词名称" | "单词" | "词汇"))
    }));
    assert!(
        words
            .iter()
            .any(|part| part.text == "pigeon" && part.location.contains("第 2 行"))
    );
    assert!(
        words
            .iter()
            .any(|part| part.text == "A pigeon is standing near the window.")
    );
    assert!(!words.iter().any(|part| part.text == "鸽子"));
    assert_eq!(
        server.get(&format!("/jobs/{}/export", docx.id))?.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        server
            .post(
                &format!("/jobs/{}/entry", docx.id),
                &VersionRequest {
                    expected_version: docx.version
                }
            )?
            .status(),
        StatusCode::NOT_FOUND
    );

    server.restart()?;
    let history: JobPage = json(server.get("/jobs")?)?;
    assert_eq!(
        history.jobs.iter().map(|job| job.id).collect::<Vec<_>>(),
        [xlsx.id, other_textbook.id, docx.id]
    );
    assert_eq!(history.next_cursor, None);
    let restored: Job = json(server.get(&format!("/jobs/{}", docx.id))?)?;
    assert_eq!(restored.stage, Stage::Draft);
    assert_eq!(restored.manuscript.filename, DOCX);
    assert_eq!(restored.manuscript.review.unwrap().counts().materials, 71);
    assert_eq!(
        fs::read_dir(server.directory.path().join("staging"))?.count(),
        0
    );
    Ok(())
}

// 用户报障的真实文档：Reading Plus 直接跟在语篇跟读文章之后，
// 必须整篇导入为独立章节，正文、译文和原文段落都不能少。
#[test]
fn imports_reported_unit6_document_with_reading_plus_chapter() -> Result<()> {
    let server = Server::start()?;
    let name = "课文跟读-7上-Unit6 A Day in the Life.docx";
    let bytes = fs::read(sample(&format!("reported/{name}")))?;
    let mut job = server.import_bytes(name, &bytes)?;
    with_layout(&server, &mut job)?;
    let review = job.manuscript.review.as_ref().unwrap();
    assert_eq!(review.kind, ReviewKind::Textbook);
    assert_eq!(
        review
            .groups
            .iter()
            .map(|group| group.title.as_str())
            .collect::<Vec<_>>(),
        [
            "Unit 6 A Day in the Life / Section A",
            "Unit 6 A Day in the Life / Section B",
            "Unit 6 A Day in the Life / Reading Plus",
        ]
    );
    let reading_plus = review.groups.last().unwrap();
    assert_eq!(reading_plus.groups[0].title, "语篇跟读");
    let materials = reading_plus
        .groups
        .iter()
        .flat_map(|group| group.entries.iter())
        .flat_map(|entry| &entry.materials)
        .count()
        + reading_plus
            .groups
            .iter()
            .flat_map(|group| &group.groups)
            .flat_map(|article| &article.entries)
            .flat_map(|entry| &entry.materials)
            .count();
    assert_eq!(materials, 18);
    assert_eq!(job.manuscript.segments.len(), 93);
    // 原文对照的段落里保留 Reading Plus 正文与时间字符。
    assert!(
        review
            .paragraphs
            .iter()
            .any(|paragraph| paragraph.text.contains("6:30 pm"))
    );
    assert!(
        review
            .paragraphs
            .iter()
            .any(|paragraph| paragraph.text.contains("4:00 am"))
    );
    Ok(())
}

#[test]
fn document_content_is_read_only_and_changes_arrive_through_a_new_import() -> Result<()> {
    let mut server = Server::start()?;
    let filename = "跟读示例.docx";
    let original = textbook_docx("This is the original sentence.")?;
    let job = server.import_bytes(filename, &original)?;
    let source = server
        .directory
        .path()
        .join("jobs")
        .join(job.id.to_string())
        .join("source.docx");
    assert_eq!(fs::read(&source)?, original);
    let first = &job.manuscript.segments[0];
    let response = server
        .agent
        .patch(server.url(&format!("/jobs/{}/review", job.id)))
        .header("Authorization", server.auth())
        .send_json(serde_json::json!({
            "expected_version": job.version,
            "segments": [{"id": first.id, "text": "This must never be saved"}],
        }))?;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let revised = textbook_docx("This is the revised sentence.")?;
    let revised_job = server.import_bytes(filename, &revised)?;
    assert_ne!(job.id, revised_job.id);
    assert_eq!(
        revised_job.manuscript.segments[0].text,
        "This is the revised sentence."
    );
    server.restart()?;
    let restored: Job = json(server.get(&format!("/jobs/{}", job.id))?)?;
    assert_eq!(restored.manuscript.segments[0].text, first.text);
    assert_eq!(restored.version, job.version);
    assert_eq!(fs::read(source)?, original);
    Ok(())
}

#[test]
fn catalog_and_voice_settings_allow_only_xunfei() -> Result<()> {
    let server = Server::start()?;
    let voices: Vec<Voice> = json(server.get("/voices")?)?;
    assert!(voices.iter().any(|voice| voice.id == XUNFEI_AMANDA));
    assert!(
        voices
            .iter()
            .all(|voice| wordtts_protocol::xunfei_common_id(&voice.id).is_some())
    );
    let job = server.import_bytes(DOCX, &textbook_docx("A test sentence.")?)?;
    let settings = VoiceSettings {
        english_female: Some("com.apple.voice.compact.en-US.Samantha".into()),
        ..Default::default()
    };
    let segments = job
        .manuscript
        .segments
        .iter()
        .map(|segment| SegmentEdit {
            id: segment.id,
            included: segment.included,
        })
        .collect();
    let rejected = server.post(
        &format!("/jobs/{}/generate", job.id),
        &GenerateRequest {
            intent: Default::default(),
            expected_version: job.version,
            segments,
            settings: settings.clone(),
        },
    )?;
    assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let rejected = server
        .agent
        .put(server.url(&format!("/jobs/{}/voice-settings", job.id)))
        .header("Authorization", server.auth())
        .send_json(wordtts_protocol::VoiceSettingsRequest {
            expected_version: job.version,
            settings,
        })?;
    assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
    Ok(())
}

#[test]
fn textbook_preview_keeps_word_paragraphs_while_retaining_audio_material_links() -> Result<()> {
    let server = Server::start()?;
    let job = server.import("人教九上课文跟读U1.docx")?;
    let review = job.manuscript.review.as_ref().unwrap();
    let section = review
        .groups
        .iter()
        .find(|group| group.title == "Section A")
        .unwrap();
    let paragraph = section
        .groups
        .iter()
        .find(|group| group.title == "段落跟读")
        .unwrap();
    assert_eq!(paragraph.entries.len(), 9);
    assert!(paragraph.entries.iter().all(|entry| entry.number.is_none()));
    let first = paragraph.entries[0].reading.as_ref().unwrap();
    assert!(first.text.starts_with("Reporter: How has life changed"));
    let longer = &paragraph.entries[1];
    assert!(
        longer
            .reading
            .as_ref()
            .unwrap()
            .text
            .starts_with("Mr Yan: Oh, it has changed quite a lot! Many")
    );
    assert_eq!(longer.materials.len(), 1);
    let article = &review
        .groups
        .iter()
        .find(|group| group.title == "Reading Plus")
        .unwrap()
        .groups[0]
        .groups[0];
    assert!(
        article.entries[0]
            .reading
            .as_ref()
            .unwrap()
            .standalone_heading
    );
    assert_eq!(
        article.entries[0].reading.as_ref().unwrap().text,
        "Love My Hometown, Build My Hometown"
    );
    assert!(article.entries[0].materials.is_empty());
    assert_eq!(job.manuscript.segments.len(), 68);
    assert!(article.entries.iter().any(|entry| {
        entry.reading.as_ref().is_some_and(|reading| {
            reading.text == "The watermelon farmer" && reading.standalone_heading
        })
    }));
    Ok(())
}

fn textbook_docx(sentence: &str) -> Result<Vec<u8>> {
    textbook_docx_with_paragraphs(&["句子跟读", &format!("1. {sentence}")])
}

fn textbook_docx_with_paragraphs(paragraphs: &[&str]) -> Result<Vec<u8>> {
    paragraph_docx(&[&["课文跟读", "Section A"][..], paragraphs].concat())
}
fn paragraph_docx(paragraphs: &[&str]) -> Result<Vec<u8>> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut bytes);
    zip.start_file(
        "word/document.xml",
        zip::write::SimpleFileOptions::default(),
    )?;
    let paragraphs: String = paragraphs
        .iter()
        .map(|&text| {
            format!(
                "<w:p><w:r><w:t>{}</w:t></w:r></w:p>",
                quick_xml::escape::escape(text)
            )
        })
        .collect();
    let document = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
        <w:body>
        {paragraphs}
        </w:body></w:document>"#
    );
    std::io::Write::write_all(&mut zip, document.as_bytes())?;
    zip.finish()?;
    Ok(bytes.into_inner())
}

#[test]
fn migrates_legacy_session_audio_idempotently() -> Result<()> {
    let server = Server::start()?;
    let job = server.import(DOCX)?;
    let first = &job.manuscript.segments[0];
    let session = server.directory.path().join("legacy-session");
    fs::create_dir_all(session.join("audio"))?;
    fs::copy(sample(DOCX), session.join("source.docx"))?;
    fs::write(
        session.join("progress.json"),
        serde_json::to_vec(&serde_json::json!({
            "source_file": "source.docx",
            "items": [{
                "id": "legacy-1",
                "text": first.text,
                "filename": "1.wav",
                "status": "done"
            }]
        }))?,
    )?;
    let mut writer = hound::WavWriter::create(
        session.join("audio/1.wav"),
        hound::WavSpec {
            channels: 1,
            sample_rate: 22_050,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    for index in 0..4_410 {
        writer.write_sample(((index as f32 * 0.08).sin() * 6_000.0) as i16)?;
    }
    writer.finalize()?;
    let root = server.directory.path().join("migrated");
    let output = Command::new(env!("CARGO_BIN_EXE_wordtts-server"))
        .arg("--import-legacy")
        .arg(&session)
        .env("WORDTTS_DATA_DIR", &root)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let id = String::from_utf8(output.stdout)?.trim().to_owned();
    let id = Uuid::parse_str(&id)?;
    let migrated: Job = serde_json::from_slice(&fs::read(
        root.join("jobs").join(id.to_string()).join("job.json"),
    )?)?;
    assert_eq!(migrated.stage, Stage::Ready);
    assert_eq!(migrated.audio.len(), 1);
    assert!(
        root.join("jobs")
            .join(id.to_string())
            .join("legacy-session")
            .is_file()
    );
    let again = Command::new(env!("CARGO_BIN_EXE_wordtts-server"))
        .arg("--import-legacy")
        .arg(&session)
        .env("WORDTTS_DATA_DIR", &root)
        .output()?;
    assert!(again.status.success());
    assert_eq!(String::from_utf8(again.stdout)?.trim(), id.to_string());
    Ok(())
}

#[test]
fn exam_review_keeps_questions_recordings_answers_and_figures_separate() -> Result<()> {
    let mut server = Server::start()?;
    for (file, choice_key, response_key, answer_count) in [
        ("武汉新题型-U4.docx", "ABBCBCBCAC", "BAABC", 15),
        ("武汉新题型-U5-1.docx", "ABCABCABBB", "BCBCA", 20),
    ] {
        let mut job = server.import(file)?;
        with_layout(&server, &mut job)?;
        let review = job.manuscript.review.as_ref().unwrap();
        assert_eq!(review.kind, ReviewKind::Paper);
        assert_eq!(review.groups.len(), 1);
        let suite = &review.groups[0];
        assert_eq!(suite.groups.len(), 4);
        let counts = suite.counts(review.kind);
        assert_eq!(
            (counts.entries, counts.materials, counts.figures),
            (22, 19, 2)
        );
        assert_eq!(
            counts.numbers.into_iter().collect::<Vec<_>>(),
            (1..=22).collect::<Vec<_>>()
        );
        assert_eq!(job.manuscript.segments.len(), 19);
        let majors = &suite.groups;
        let selection = &majors[0].entries;
        assert_eq!(correct_key(selection), choice_key);
        assert!(selection.iter().all(|entry| entry.score == Some(1.0)));
        assert_eq!(
            selection
                .iter()
                .map(|item| item.materials[0].segment_id)
                .collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 5, 6, 6, 7, 7]
        );
        assert_eq!(selection[4].preparation_seconds, Some(5));
        let response = &majors[1].groups;
        assert_eq!(
            response
                .iter()
                .map(|section| section.title.as_str())
                .collect::<Vec<_>>(),
            ["第一节", "第二节"]
        );
        assert_eq!(
            (response[0].entries.len(), response[1].entries.len()),
            (5, 5)
        );
        assert_eq!(correct_key(&response[0].entries), response_key);
        assert!(
            response
                .iter()
                .flat_map(|section| &section.entries)
                .all(|entry| entry.score == Some(1.0))
        );
        let question_15 = &response[0].entries[4];
        let picture = review
            .figures
            .iter()
            .find(|figure| question_15.figure_ids.contains(&figure.id))
            .unwrap();
        let question_16 = &response[1].entries[0];
        assert_eq!(question_16.number, Some(16));
        assert!(question_16.inferred_number);
        assert_eq!(question_16.answer_seconds, Some(5));
        let render = review.render.as_ref().unwrap();
        assert!(
            render
                .pages
                .iter()
                .any(|page| page.blocks.iter().any(|block| {
                    block.figure_id == Some(picture.id)
                        && block.paragraph == picture.source.first
                        && block.width > 20.
                        && block.height > 20.
                }))
        );
        assert!(
            render
                .pages
                .iter()
                .all(|page| page.blocks.iter().all(|block| {
                    block.x >= 0.
                        && block.x + block.width <= page.width + 0.001
                        && block.y >= 0.
                        && block.y + block.height <= page.height + 0.001
                }))
        );
        assert!(
            render
                .pages
                .iter()
                .flat_map(|page| &page.blocks)
                .any(|block| { block.paragraph == question_16.source.unwrap().first })
        );
        assert!(
            review
                .issues
                .iter()
                .any(|issue| issue.entry_id == Some(question_16.id))
        );
        let origin = question_16.materials[0].source.unwrap();
        assert!(
            review
                .paragraphs
                .iter()
                .any(|p| origin.contains(p.number) && p.text.starts_with("W:"))
        );
        assert!(
            review
                .paragraphs
                .iter()
                .any(|paragraph| !paragraph.marked_red.is_empty())
        );
        let reading = &majors[2].entries[0];
        assert_eq!(reading.number, Some(21));
        assert_eq!(reading.materials[0].plays, Some(2));
        assert_eq!(reading.answer_seconds, Some(90));
        let retelling = &majors[3].entries[0];
        assert_eq!(retelling.answers.len(), answer_count);
        assert_eq!(retelling.materials[0].plays, Some(2));
        assert_eq!(retelling.answer_seconds, Some(90));
        if file.contains("U4") {
            let diagram = review
                .figures
                .iter()
                .find(|figure| {
                    retelling.figure_ids.contains(&figure.id)
                        && matches!(&figure.content, ReviewFigureContent::Diagram { rows } if rows.len() == 3
                            && rows[1] == ["What", "Where", "How", "Why"])
                })
                .context("missing retelling diagram")?;
            assert!(
                render
                    .pages
                    .iter()
                    .flat_map(|page| &page.blocks)
                    .any(|block| {
                        block.figure_id == Some(diagram.id)
                            && block.paragraph == diagram.source.first
                            && block.width > 200.
                            && block.height > 50.
                    })
            );
        }
        let page = server.get(&format!("/jobs/{}/review-pages/1", job.id))?;
        assert_eq!(page.status(), StatusCode::OK);
        assert!(
            page.into_body()
                .read_to_vec()?
                .starts_with(b"\x89PNG\r\n\x1a\n")
        );
        server.restart()?;
        let image = server.get(&format!("/jobs/{}/review-images/{}", job.id, picture.id))?;
        assert_eq!(image.status(), StatusCode::OK);
        assert_eq!(image.headers().get("Content-Type").unwrap(), "image/png");
        assert!(
            image
                .into_body()
                .read_to_vec()?
                .starts_with(b"\x89PNG\r\n\x1a\n")
        );
    }
    let mut starter = server.import("七上Starter Unit 1 听说测试题（2026新题型）.docx")?;
    with_layout(&server, &mut starter)?;
    let review = starter.manuscript.review.as_ref().unwrap();
    assert!(review.paper_input_issue().is_none());
    assert_eq!(
        (review.counts().entries, review.counts().materials),
        (20, 15)
    );
    let last = &review.groups[0].groups[3];
    assert!(last.entries.is_empty());
    assert_eq!(
        last.groups
            .iter()
            .map(|group| group.title.as_str())
            .collect::<Vec<_>>(),
        ["第一节 · 听后记录", "第二节 · 信息转述"]
    );
    let recorded = &last.groups[0];
    assert_eq!(recorded.entries[0].answers, ["classmate"]);
    assert_eq!(last.groups[1].entries[0].number, Some(20));
    let table = review
        .figures
        .iter()
        .find(|figure| {
            recorded.entries[0].figure_ids.contains(&figure.id)
                && matches!(figure.content, ReviewFigureContent::Table { .. })
        })
        .context("missing listening-record table")?;
    assert!(
        review
            .render
            .as_ref()
            .unwrap()
            .pages
            .iter()
            .flat_map(|page| &page.blocks)
            .any(|block| block.figure_id == Some(table.id)
                && block.paragraph == table.source.first
                && block.width > 100.
                && block.height > 20.)
    );
    let practice = server.import("模仿朗读-7上-U5-U6.docx")?;
    let review = practice.manuscript.review.as_ref().unwrap();
    assert_eq!(
        review
            .groups
            .iter()
            .map(|group| group.title.as_str())
            .collect::<Vec<_>>(),
        ["U5", "U6"]
    );
    assert_eq!(review.counts().materials, 6);
    Ok(())
}

#[test]
fn imports_answer_extension_and_numbered_imitation_samples() -> Result<()> {
    let server = Server::start()?;
    let extension =
        server.import("七上Starter Unit 1 Hello听后记录并转述信息专项-答案扩展(1).docx")?;
    let review = extension.manuscript.review.as_ref().unwrap();
    assert!(review.paper_input_issue().is_none());
    assert_eq!(review.counts().entries, 4);
    assert_eq!(extension.manuscript.segments.len(), 1);
    let major = &review.groups[0].groups[0];
    assert!(major.entries.is_empty());
    assert_eq!(major.groups.len(), 2);
    let recorded = &major.groups[0];
    let retelling = &major.groups[1].entries[0];
    assert_eq!(retelling.answers.len(), 15);
    assert_eq!(
        retelling.materials[0].segment_id,
        recorded.entries[0].materials[0].segment_id
    );

    let imitation = server.import("九上Unit1模仿朗读(1).docx")?;
    let review = imitation.manuscript.review.as_ref().unwrap();
    assert_eq!(review.counts().entries, 2);
    assert_eq!(imitation.manuscript.segments.len(), 2);
    let entries = &review.groups[0].groups[0].entries;
    assert_eq!(
        entries.iter().map(|entry| entry.number).collect::<Vec<_>>(),
        [Some(16), Some(17)]
    );
    assert_ne!(
        entries[0].materials[0].segment_id,
        entries[1].materials[0].segment_id
    );
    Ok(())
}

fn correct_key(entries: &[ReviewEntry]) -> String {
    entries
        .iter()
        .map(|entry| {
            entry
                .options
                .iter()
                .find(|option| option.correct)
                .map_or("?", |option| option.label.as_str())
        })
        .collect()
}

#[test]
#[ignore = "requires a real Xunfei account"]
fn interrupted_generation_restores_finished_audio_as_failed() -> Result<()> {
    let mut server = Server::start()?;
    let job = server.import(DOCX)?;
    let request = GenerateRequest {
        intent: Default::default(),
        expected_version: job.version,
        segments: job
            .manuscript
            .segments
            .iter()
            .map(|segment| SegmentEdit {
                id: segment.id,
                included: segment.included,
            })
            .collect(),
        settings: VoiceSettings::default(),
    };
    let generating: Job = json(server.post(&format!("/jobs/{}/generate", job.id), &request)?)?;
    assert_eq!(generating.stage, Stage::Generating);
    let paused = until(|| {
        let latest: Job = json(server.get(&format!("/jobs/{}", job.id))?)?;
        ensure!(latest.stage != Stage::Failed, "{:?}", latest.error);
        if latest.audio.is_empty() {
            return Ok(None);
        }
        let response = server.post(
            &format!("/jobs/{}/pause", job.id),
            &VersionRequest {
                expected_version: latest.version,
            },
        )?;
        if response.status() == StatusCode::CONFLICT {
            return Ok(None);
        }
        let paused: Job = json(response)?;
        Ok(Some(paused))
    })?;
    assert!(paused.generation_paused);
    assert!(!paused.audio.is_empty());
    server.restart()?;
    let restored: Job = json(server.get(&format!("/jobs/{}", job.id))?)?;
    assert_eq!(restored.stage, Stage::Failed);
    assert_eq!(restored.audio.len(), paused.audio.len());
    assert!(
        restored
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("中断")
    );
    Ok(())
}

#[test]
#[ignore = "requires a real Xunfei account"]
fn generates_accepts_exports_and_records_mp3() -> Result<()> {
    let mut server = Server::start()?;
    let voices: Vec<Voice> = json(server.get("/voices")?)?;
    let english = voices
        .iter()
        .find(|voice| voice.id == XUNFEI_AMANDA)
        .context("missing Amanda voice")?;
    let chinese = voices
        .iter()
        .find(|voice| voice.id == XUNFEI_XIAOYAN)
        .context("missing Xiaoyan voice")?;
    for filename in [DOCX, XLSX] {
        let job = server.import(filename)?;
        let id = job.id;
        let document = &job.manuscript.segments;
        let english_segment = document
            .iter()
            .find(|part| part.included && part.language == Language::English)
            .unwrap();
        let chinese_segment = document
            .iter()
            .find(|part| part.language == Language::Chinese && part.text.starts_with("中文："));
        let request = GenerateRequest {
            intent: Default::default(),
            expected_version: job.version,
            segments: document
                .iter()
                .map(|part| SegmentEdit {
                    id: part.id,
                    included: part.id == english_segment.id
                        || chinese_segment.is_some_and(|selected| part.id == selected.id),
                })
                .collect(),
            settings: VoiceSettings {
                english: Some(english.id.clone()),
                chinese: Some(chinese.id.clone()),
                english_male: None,
                english_female: None,
                speed_percent: 105,
                ..VoiceSettings::default()
            },
        };
        let begin = format!("/jobs/{id}/generate");
        let response = server.post(&begin, &request)?;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let accepted_request: Job = json(response)?;
        assert_eq!(accepted_request.stage, Stage::Generating);
        assert_eq!(
            server.post(&begin, &request)?.status(),
            StatusCode::CONFLICT
        );
        let job = generated(&server, id)?;
        assert_eq!(job.audio.len(), 1 + usize::from(chinese_segment.is_some()));
        assert_eq!(
            server.get(&format!("/jobs/{id}/export"))?.status(),
            StatusCode::OK
        );
        assert_eq!(
            server
                .post(
                    &format!("/jobs/{id}/entry"),
                    &VersionRequest {
                        expected_version: job.version,
                    }
                )?
                .status(),
            StatusCode::NOT_FOUND
        );

        let approve = format!("/jobs/{id}/accept");
        assert_eq!(
            server
                .post(
                    &approve,
                    &VersionRequest {
                        expected_version: 1
                    }
                )?
                .status(),
            StatusCode::CONFLICT
        );
        let approved: Job = json(server.post(
            &approve,
            &VersionRequest {
                expected_version: job.version,
            },
        )?)?;
        assert_eq!(approved.stage, Stage::Accepted);

        for clip in &approved.audio {
            assert!(clip.duration_ms > 150 && clip.peaks.iter().any(|peak| *peak > 0));
            let response = server.get(&format!("/jobs/{id}/audio/{}", clip.segment_id))?;
            assert_eq!(
                response.headers().get("Content-Type").unwrap(),
                "audio/mpeg"
            );
            let data = response.into_body().read_to_vec()?;
            assert_eq!(data.len() as u64, clip.bytes);
            assert_eq!(clip.format, wordtts_protocol::AudioFormat::Mp3);
            assert!(!clip.voices.is_empty());
            assert_eq!(
                clip.sha256.as_deref(),
                Some(
                    Sha256::digest(&data)
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>()
                        .as_str()
                )
            );
        }
        let response = server.get(&format!("/jobs/{id}/export"))?;
        assert_eq!(
            response.headers().get("Content-Type").unwrap(),
            "application/zip"
        );
        let zip = response.into_body().read_to_vec()?;
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(zip))?;
        assert_eq!(zip.len(), approved.audio.len() + 3);
        assert!(zip.by_name("SHA256SUMS.txt").is_ok());
        assert!(zip.by_name("未交付清单.txt").is_ok());
        for clip in &approved.audio {
            let name = approved
                .manuscript
                .segments
                .iter()
                .find(|segment| segment.id == clip.segment_id)
                .unwrap()
                .filename_stem
                .clone()
                .unwrap_or_else(|| format!("{:04}", clip.segment_id));
            let file = zip.by_name(&format!("音频/{name}.mp3"))?;
            assert_eq!(file.size(), clip.bytes);
        }

        server.restart()?;
        let actual: Job = json(server.get(&format!("/jobs/{id}"))?)?;
        assert_eq!(actual.stage, Stage::Accepted);
    }
    Ok(())
}

#[test]
#[ignore = "requires a real Xunfei account"]
fn voice_parameters_are_saved_per_role_and_reach_generated_mp3() -> Result<()> {
    use wordtts_protocol::{VoiceParams, VoiceSettingsRequest, VoiceSlot, speaker_key};

    let mut server = Server::start()?;
    let job = server.import("人教九上课文跟读U1.docx")?;
    let mut selected = std::collections::BTreeSet::new();
    for role in ["reporter", "mr yan"] {
        let segment = job
            .manuscript
            .segments
            .iter()
            .find(|segment| {
                segment.utterances().any(|utterance| {
                    utterance
                        .speaker
                        .is_some_and(|name| speaker_key(name) == role)
                })
            })
            .with_context(|| format!("未识别角色 {role}"))?;
        selected.insert(segment.id);
    }
    let voices: Vec<Voice> = json(server.get("/voices")?)?;
    let voice = voices
        .iter()
        .find(|voice| voice.id == XUNFEI_AMANDA)
        .context("missing Amanda voice")?;
    let role_params = [
        (
            "reporter".to_owned(),
            VoiceParams {
                rate: 62,
                pitch: 47,
                volume: 81,
            },
        ),
        (
            "mr yan".to_owned(),
            VoiceParams {
                rate: 39,
                pitch: 58,
                volume: 68,
            },
        ),
    ];
    let mut settings = VoiceSettings {
        english_female: Some(voice.id.clone()),
        english_male: Some(voice.id.clone()),
        role_voices: role_params
            .iter()
            .map(|(role, _)| (role.clone(), voice.id.clone()))
            .collect(),
        role_params: role_params.iter().cloned().collect(),
        ..VoiceSettings::default()
    };
    settings.slot_params.insert(
        VoiceSlot::EnglishMale,
        VoiceParams {
            rate: 33,
            ..VoiceParams::default()
        },
    );
    let path = format!("/jobs/{}/voice-settings", job.id);
    let saved: Job = json(
        server
            .agent
            .put(server.url(&path))
            .header("Authorization", server.auth())
            .send_json(VoiceSettingsRequest {
                expected_version: job.version,
                settings: settings.clone(),
            })?,
    )?;
    assert_eq!(saved.settings, settings);
    assert_eq!(saved.settings.params(VoiceSlot::EnglishFemale).rate, 50);
    assert_eq!(saved.settings.params(VoiceSlot::EnglishMale).rate, 33);
    server.restart()?;
    let reopened: Job = json(server.get(&format!("/jobs/{}", job.id))?)?;
    assert_eq!(reopened.settings, settings);

    let response = server.post(
        &format!("/jobs/{}/generate", job.id),
        &GenerateRequest {
            intent: Default::default(),
            expected_version: reopened.version,
            settings,
            segments: reopened
                .manuscript
                .segments
                .iter()
                .map(|segment| SegmentEdit {
                    id: segment.id,
                    included: selected.contains(&segment.id),
                })
                .collect(),
        },
    )?;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let ready = generated(&server, job.id)?;
    for (role, params) in role_params {
        assert!(
            ready
                .audio
                .iter()
                .flat_map(|clip| &clip.voices)
                .any(|used| {
                    speaker_key(&used.label) == role
                        && used.voice_id == voice.id
                        && used.params == Some(params)
                })
        );
    }
    assert!(
        ready
            .audio
            .iter()
            .all(|clip| clip.format == wordtts_protocol::AudioFormat::Mp3)
    );
    Ok(())
}

#[test]
#[ignore = "requires a real Xunfei account; local performance measurement"]
fn measures_document_fixture_generation_and_export() -> Result<()> {
    let startup_started = Instant::now();
    let server = Server::start()?;
    let startup_ms = startup_started.elapsed().as_millis();
    let import_started = Instant::now();
    let mut job = server.import("课文跟读-G7-1.docx")?;
    let import_ms = import_started.elapsed().as_millis();
    let import_rss_kb = process_rss(server.child.as_ref().unwrap().id())?;
    with_layout(&server, &mut job)?;
    let review = job.manuscript.review.as_ref().context("缺少核对结构")?;
    let pages = review
        .render
        .as_ref()
        .map_or(0, |render| render.pages.len());
    let selected = job
        .manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
        .count();
    let voices: Vec<Voice> = json(server.get("/voices")?)?;
    let english = voices
        .iter()
        .find(|voice| voice.id == XUNFEI_AMANDA)
        .context("missing Amanda voice")?;
    let chinese = voices
        .iter()
        .find(|voice| voice.id == XUNFEI_XIAOYAN)
        .context("missing Xiaoyan voice")?;
    let request = GenerateRequest {
        intent: Default::default(),
        expected_version: job.version,
        segments: job
            .manuscript
            .segments
            .iter()
            .map(|segment| SegmentEdit {
                id: segment.id,
                included: segment.included,
            })
            .collect(),
        settings: VoiceSettings {
            english: Some(english.id.clone()),
            chinese: Some(chinese.id.clone()),
            english_male: None,
            english_female: None,
            speed_percent: 105,
            ..VoiceSettings::default()
        },
    };
    let generation_started = Instant::now();
    let response = server.post(&format!("/jobs/{}/generate", job.id), &request)?;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let deadline = Instant::now() + Duration::from_secs(15 * 60);
    let mut last_reported = 0usize;
    let generated = loop {
        let progress: JobProgress = json(server.get(&format!("/jobs/{}/progress", job.id))?)?;
        if progress.generated != last_reported {
            println!(
                "PERF progress {}/{} in {} ms",
                progress.generated,
                progress.total,
                generation_started.elapsed().as_millis()
            );
            last_reported = progress.generated;
        }
        if progress.stage != Stage::Generating {
            let job: Job = json(server.get(&format!("/jobs/{}", job.id))?)?;
            ensure!(
                job.stage == Stage::Ready,
                "generation failed: {:?}",
                job.error
            );
            break job;
        }
        ensure!(Instant::now() < deadline, "generation exceeded 15 minutes");
        std::thread::sleep(Duration::from_millis(250));
    };
    let generation_ms = generation_started.elapsed().as_millis();
    assert_eq!(generated.audio.len(), selected);
    let rss_kb = process_rss(server.child.as_ref().unwrap().id())?;
    let memory_map = Command::new("vmmap")
        .args(["-summary", &server.child.as_ref().unwrap().id().to_string()])
        .output()?
        .stdout;
    let memory_map = String::from_utf8_lossy(&memory_map);
    for line in memory_map.lines().filter(|line| {
        line.contains("MALLOC")
            || line.contains("IOKit")
            || line.contains("AVAudio")
            || line.contains("Total")
    }) {
        println!("PERF memory {line}");
    }
    let export_started = Instant::now();
    let response = server.get(&format!("/jobs/{}/export", job.id))?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get("Content-Type").unwrap(),
        "application/zip"
    );
    let zip = response.into_body().read_to_vec()?;
    let export_ms = export_started.elapsed().as_millis();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip.clone()))?;
    let mp3_files = archive
        .file_names()
        .filter_map(|name| name.ok())
        .filter(|name| name.ends_with(".mp3"))
        .count();
    assert_eq!(mp3_files, selected);
    assert_eq!(archive.len(), selected + 2);
    assert!(archive.by_name("SHA256SUMS.txt").is_ok());
    let assets_bytes = directory_size(
        &server
            .directory
            .path()
            .join("jobs")
            .join(job.id.to_string()),
    )?;
    if let Ok(path) = std::env::var("WORDTTS_PERF_PAGE") {
        let page = server
            .get(&format!("/jobs/{}/review-pages/1", job.id))?
            .into_body()
            .read_to_vec()?;
        fs::write(path, page)?;
    }
    println!(
        "PERF {{\"profile\":\"{}\",\"startup_ms\":{},\"import_ms\":{},\"import_rss_kb\":{},\"pages\":{},\"segments\":{},\"generation_ms\":{},\"export_ms\":{},\"zip_bytes\":{},\"server_rss_kb\":{},\"job_assets_bytes\":{}}}",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        startup_ms,
        import_ms,
        import_rss_kb,
        pages,
        selected,
        generation_ms,
        export_ms,
        zip.len(),
        rss_kb,
        assets_bytes
    );
    Ok(())
}

fn process_rss(pid: u32) -> Result<u64> {
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()?
        .stdout;
    Ok(String::from_utf8_lossy(&output)
        .trim()
        .parse::<u64>()
        .unwrap_or_default())
}

fn directory_size(path: &Path) -> Result<u64> {
    let mut total = 0u64;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            total += directory_size(&entry.path())?;
        } else {
            total += metadata.len();
        }
    }
    Ok(total)
}

fn generated(server: &Server, id: Uuid) -> Result<Job> {
    until(|| {
        let progress: JobProgress = json(server.get(&format!("/jobs/{id}/progress"))?)?;
        if progress.stage != Stage::Generating {
            let job: Job = json(server.get(&format!("/jobs/{id}"))?)?;
            ensure!(
                job.stage == Stage::Ready,
                "generation failed: {:?}",
                job.error
            );
            Ok(Some(job))
        } else {
            Ok(None)
        }
    })
}
