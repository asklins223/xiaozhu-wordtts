use super::*;

#[test]
fn imports_existing_audio_and_saves_mp3_without_review() -> Result<()> {
    let server = Server::start()?;
    let job = server.import_bytes(DOCX, &textbook_docx("This is the original sentence.")?)?;
    let first = job.manuscript.segments[0].id;
    let pending = start_import(&server, &job, "1.wav")?;
    assert_eq!(pending.phase, RecordingPhase::Preparing);
    let batch = format!("/jobs/{}/audio-import/{}", job.id, pending.id);
    let done = until(|| {
        let progress: RecordingImport = json(server.get(&batch)?)?;
        ensure!(
            progress.phase != RecordingPhase::Failed,
            "{:?}",
            progress.message
        );
        Ok((progress.phase == RecordingPhase::Completed).then_some(progress))
    })?;
    assert_eq!(done.phase, RecordingPhase::Completed);
    assert_eq!(
        server.get(&format!("{batch}/commit"))?.status(),
        StatusCode::NOT_FOUND
    );
    let imported: Job = json(server.get(&format!("/jobs/{}", job.id))?)?;
    assert_eq!(imported.stage, Stage::Ready);
    assert_eq!(imported.audio.len(), 1);
    assert_eq!(imported.audio[0].segment_id, first);
    assert_eq!(imported.audio[0].format, wordtts_protocol::AudioFormat::Mp3);
    assert!((995..=1005).contains(&imported.audio[0].duration_ms));
    assert!(imported.audio[0].sha256.is_some());
    let response = server.get(&format!("/jobs/{}/export", job.id))?;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(response.into_body().read_to_vec()?))?;
    assert_eq!(zip.len(), 3);
    assert!(zip.by_name("朗读清单.txt").is_ok());
    assert!(zip.by_name("SHA256SUMS.txt").is_ok());

    let clip_path = server
        .directory
        .path()
        .join("jobs")
        .join(job.id.to_string())
        .join(format!("audio-{}", imported.generation))
        .join(format!("{first:04}.mp3"));
    let original = fs::read(&clip_path)?;
    let mut damaged = original.clone();
    damaged[0] ^= 0xff;
    fs::write(&clip_path, &damaged)?;
    assert_eq!(
        server.get(&format!("/jobs/{}/export", job.id))?.status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(
        server
            .post(
                &format!("/jobs/{}/accept", job.id),
                &VersionRequest {
                    expected_version: imported.version,
                },
            )?
            .status(),
        StatusCode::CONFLICT
    );
    fs::write(&clip_path, &original)?;

    let accepted: Job = json(server.post(
        &format!("/jobs/{}/accept", job.id),
        &VersionRequest {
            expected_version: imported.version,
        },
    )?)?;
    assert_eq!(accepted.stage, Stage::Accepted);
    let mut draft: wordtts_protocol::TextbookInputDraft =
        json(server.get(&format!("/jobs/{}/system-input/textbook-draft", job.id))?)?;
    assert_eq!(
        draft.config.units[0].form,
        wordtts_protocol::TextbookForm::RolePlay
    );
    draft.config.classification = wordtts_protocol::TextbookClassification {
        version: "人教版".into(),
        stage: "初中".into(),
        grade: "七年级".into(),
        volume: "上册".into(),
        unit: "第三单元".into(),
    };
    draft.config.units[0].name_zh = "测试课文".into();
    draft.config.units[0].name_en = "Test text".into();
    draft.config.units[0].lesson = "第一课时".into();
    let mut input: wordtts_protocol::SystemInputState = json(server.post(
        &format!("/jobs/{}/system-input", job.id),
        &SystemInputRequest {
            expected_version: accepted.version,
            kind: EntryKind::Textbook,
            config: SystemInputConfig::Textbook(draft.config),
        },
    )?)?;
    assert_eq!(input.plan.units.len(), 1);
    assert_eq!(input.units.len(), 1);
    assert_eq!(
        input.units[0].status,
        wordtts_protocol::InputUnitStatus::Pending
    );
    assert!(!input.plan.payload_hash.is_empty());

    let status = || -> Result<wordtts_protocol::CollectionStatus> {
        json(server.get("/collection/status")?)
    };
    assert_eq!(status()?.eligible, 0);
    input.status = wordtts_protocol::InputRunStatus::Succeeded;
    input.units[0].status = wordtts_protocol::InputUnitStatus::Confirmed;
    input.units[0].receipt = Some(wordtts_protocol::EntryReceipt {
        external_record_id: "fixture-id".into(),
        canonical_key: "fixture-key".into(),
        evidence_hash: "fixture-hash".into(),
        verified_at: 1,
        manual: false,
    });
    let input_path = clip_path
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("system-input.json");
    fs::write(&input_path, serde_json::to_vec(&input)?)?;
    assert_eq!(status()?.eligible, 0, "receipt belongs to another unit");
    input.units[0].receipt.as_mut().unwrap().canonical_key = input.plan.units[0].id.clone();
    fs::write(input_path, serde_json::to_vec(&input)?)?;
    assert_eq!(status()?.eligible, 1);
    fs::write(&clip_path, damaged)?;
    assert_eq!(status()?.eligible, 0);
    fs::write(&clip_path, original)?;
    assert_eq!(status()?.eligible, 1);
    Ok(())
}

#[test]
fn reports_unmatched_segments_without_installing_a_model() -> Result<()> {
    use wordtts_protocol::{ExtensionsStatus, RecordingMatchIssue, RecordingMatchIssueKind};

    let server = Server::start()?;
    let job = server.import(DOCX)?;
    let segments = job
        .manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
        .collect::<Vec<_>>();
    let stem = segments[0]
        .filename_stem
        .as_deref()
        .context("fixture has no audio filename")?;
    let pending = start_import(&server, &job, &format!("{stem}.wav"))?;
    let result = finished_import(&server, &job, &pending)?;
    assert_eq!(result.phase, RecordingPhase::Failed);
    assert!(result.needs_asr);
    // A single recording for a multi-segment document requires recognition.
    assert!(
        result
            .message
            .as_deref()
            .is_some_and(|message| message.contains("下载模型"))
    );

    let mut archive = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut archive));
        let audio = test_wav()?;
        for segment in &segments[..2] {
            let stem = segment
                .filename_stem
                .as_deref()
                .context("fixture has no audio filename")?;
            zip.start_file(
                format!("{stem}.wav"),
                zip::write::SimpleFileOptions::default(),
            )?;
            std::io::Write::write_all(&mut zip, &audio)?;
        }
        zip.finish()?;
    }
    let pending = send_archive(&server, &job, &archive)?;
    let result = finished_import(&server, &job, &pending)?;
    assert_eq!(result.phase, RecordingPhase::Failed);
    assert!(!result.needs_asr);
    assert_eq!(
        result.match_issues,
        segments[2..]
            .iter()
            .map(|segment| RecordingMatchIssue {
                segment_id: segment.id,
                kind: RecordingMatchIssueKind::Missing,
            })
            .collect::<Vec<_>>()
    );
    let current: Job = json(server.get(&format!("/jobs/{}", job.id))?)?;
    assert_eq!(current.version, job.version);
    assert_eq!(current.stage, Stage::Draft);
    assert!(current.audio.is_empty());
    let extension: ExtensionsStatus = json(server.get("/extensions")?)?;
    assert!(!extension.asr.installed);
    assert!(!extension.asr.busy);
    assert!(!server.directory.path().join("recognition").exists());
    Ok(())
}

pub(super) fn finished_import(
    server: &Server,
    job: &Job,
    pending: &RecordingImport,
) -> Result<RecordingImport> {
    let batch = format!("/jobs/{}/audio-import/{}", job.id, pending.id);
    until(|| {
        let progress: RecordingImport = json(server.get(&batch)?)?;
        Ok((!progress.phase.is_processing()).then_some(progress))
    })
}

pub(super) fn start_import(server: &Server, job: &Job, name: &str) -> Result<RecordingImport> {
    send_archive(server, job, &test_archive(name)?)
}

pub(super) fn test_archive(name: &str) -> Result<Vec<u8>> {
    test_archive_for([name])
}

fn test_archive_for<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<Vec<u8>> {
    let wav = test_wav()?;
    let mut archive = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut archive));
        for name in names {
            zip.start_file(
                name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )?;
            std::io::Write::write_all(&mut zip, &wav)?;
        }
        zip.start_file("__MACOSX/._1.wav", zip::write::SimpleFileOptions::default())?;
        std::io::Write::write_all(&mut zip, b"AppleDouble metadata")?;
        zip.finish()?;
    }
    Ok(archive)
}

pub(super) fn import_all_recordings(server: &Server, job: &Job) -> Result<RecordingImport> {
    let names: Vec<_> = job
        .manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
        .map(|segment| {
            segment.filename_stem.as_ref().map_or_else(
                || format!("{}.wav", segment.id),
                |stem| format!("{stem}.wav"),
            )
        })
        .collect();
    let archive = test_archive_for(names.iter().map(String::as_str))?;
    let pending = send_archive(server, job, &archive)?;
    finished_import(server, job, &pending)
}

fn send_archive(server: &Server, job: &Job, archive: &[u8]) -> Result<RecordingImport> {
    json(
        server
            .agent
            .post(server.url(&format!("/jobs/{}/audio-import", job.id)))
            .query("expected_version", &job.version.to_string())
            .header("Authorization", server.auth())
            .header("Content-Type", "application/zip")
            .send(archive)?,
    )
}

fn test_wav() -> Result<Vec<u8>> {
    let mut wav = Vec::new();
    let mut writer = hound::WavWriter::new(
        std::io::Cursor::new(&mut wav),
        hound::WavSpec {
            channels: 1,
            sample_rate: 22_050,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    for index in 0..22_050 {
        writer.write_sample(((index as f32 * 0.04).sin() * 8_000.0) as i16)?;
    }
    writer.finalize()?;
    Ok(wav)
}

#[test]
fn plain_recordings_use_selected_ids_and_commit_only_after_matching() -> Result<()> {
    let server = Server::start()?;
    let job = server.import_bytes(
        "plain.docx",
        &paragraph_docx(&["One", "Two", "Three", "Four"])?,
    )?;
    let route = format!("/jobs/{}", job.id);
    let post = |mask: &str, archive: &[u8]| -> Result<Response<Body>> {
        Ok(server
            .agent
            .post(server.url(&format!("{route}/audio-import")))
            .query("expected_version", job.version.to_string())
            .query("selection", mask)
            .header("Authorization", server.auth())
            .header("Content-Type", "application/zip")
            .send(archive)?)
    };
    let single = test_archive("03.wav")?;
    for mask in ["0000", "01", "00a1"] {
        assert_eq!(
            post(mask, &single)?.status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    let pending: RecordingImport = json(post("1010", &single)?)?;
    assert!(finished_import(&server, &job, &pending)?.needs_asr);
    let same: Job = json(server.get(&route)?)?;
    assert_eq!(same.version, job.version);
    assert!(same.manuscript.segments.iter().all(|s| s.included));
    let archive = test_archive_for(["03.wav", "01.wav"])?;
    let pending: RecordingImport = json(post("1010", &archive)?)?;
    assert_eq!(
        finished_import(&server, &job, &pending)?.phase,
        RecordingPhase::Completed
    );
    let saved: Job = json(server.get(&route)?)?;
    assert_eq!(
        saved.audio.iter().map(|c| c.segment_id).collect::<Vec<_>>(),
        [1, 3]
    );
    assert_eq!(
        saved
            .manuscript
            .segments
            .iter()
            .map(|s| s.included)
            .collect::<Vec<_>>(),
        [true, false, true, false]
    );
    Ok(())
}
