use super::*;
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use wordtts_protocol::XUNFEI_XIAOYAN;

struct Mock {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    hits: Arc<AtomicUsize>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Mock {
    fn start(routes: Vec<(&'static str, &'static str, Vec<u8>)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicUsize::new(0));
        let server_stop = stop.clone();
        let server_hits = hits.clone();
        let thread = thread::spawn(move || {
            while !server_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut reader = BufReader::new(&mut stream);
                        let mut request = String::new();
                        if !reader.read_line(&mut request).is_ok_and(|size| size > 0) {
                            continue;
                        }
                        let mut header = String::new();
                        loop {
                            header.clear();
                            if !reader.read_line(&mut header).is_ok_and(|size| size > 2) {
                                break;
                            }
                        }
                        let target = request.split_whitespace().nth(1).unwrap_or("/");
                        server_hits.fetch_add(1, Ordering::SeqCst);
                        let response = match routes
                            .iter()
                            .find(|(path, _, _)| target.starts_with(path))
                        {
                            Some((_, content_type, body)) => {
                                let mut response = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                )
                                .into_bytes();
                                response.extend_from_slice(body);
                                response
                            }
                            None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                        };
                        let _ = stream.write_all(&response);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            address,
            stop,
            hits,
            thread: Some(thread),
        }
    }

    fn base(&self) -> String {
        format!("http://{}", self.address)
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.address);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn page(records: Vec<Value>) -> Vec<u8> {
    json!({"code": 0, "message": "操作成功", "data": {"records": records, "total": 1, "pages": 1}})
        .to_string()
        .into_bytes()
}

fn png() -> Vec<u8> {
    b"\x89PNG\r\n\x1a\nfixture".to_vec()
}

fn mp3() -> Vec<u8> {
    b"ID3\x04\x00\x00\x00\x00\x00\x00fixture".to_vec()
}

#[test]
fn refresh_builds_catalog_from_common_list_with_variant_samples() -> Result<()> {
    let mock = Mock::start(vec![]);
    let sample = format!("{}/speaker/mp3", mock.base());
    let wav = format!("{}/speaker/wav.wav", mock.base());
    let common = page(vec![
        json!({"commonId": 10001009, "speakerName": "英语-Amanda", "speakerGender": 2, "speakerLanguage": "英语", "speakerStyle": "亲切温和", "speakerSpecialty": "多语种", "tag": "多语种|英语|女声", "imgUrl": "https://openstorage.xfyousheng.com/asset/amanda.png"}),
        json!({"commonId": 10000023, "speakerName": "晓燕", "speakerGender": 2, "speakerLanguage": "普通话", "tag": "资讯|女声|新闻播报", "imgUrl": "https://pygfile.peiyinge.com/manageweb/speaker/xiaoyan.jpg"}),
        json!({"commonId": 10002000, "speakerName": "欣畅", "speakerGender": 2, "speakerLanguage": "普通话", "tag": "|商业广告|女声|普通话|", "imgUrl": "https://openstorage.xfyousheng.com/asset/xinchang.png"}),
        json!({"commonId": 10003000, "speakerName": "重复名", "speakerGender": 1, "speakerLanguage": "普通话", "tag": "男声"}),
        json!({"commonId": 10004000, "speakerName": "错配", "speakerGender": 1, "speakerLanguage": "普通话", "tag": "男声"}),
        json!({"commonId": 10005000, "speakerName": "唯一名", "speakerGender": 1, "speakerLanguage": "普通话", "tag": "男声"}),
        json!({"commonId": 10009999, "speakerName": "内部测试", "speakerGender": 1, "speakerLanguage": "", "tag": ""}),
    ]);
    let flat = page(vec![
        json!({"speakerNo": 1, "speakerName": "Amanda-兼容", "audioUrl": wav, "commonSpeaker": {"commonId": 10001009, "speakerName": "英语-Amanda"}}),
        json!({"speakerNo": 2, "speakerName": "Amanda", "audioUrl": format!("{sample}-amanda.mp3"), "commonSpeaker": {"commonId": 10001009, "speakerName": "英语-Amanda"}}),
        json!({"speakerNo": 3, "speakerName": "欣畅-Pro+", "audioUrl": format!("{sample}-xinchang.mp3"), "commonSpeaker": {"commonId": 10002000, "speakerName": "欣畅"}}),
        json!({"speakerNo": 4, "speakerName": "重复名", "audioUrl": format!("{sample}-dup1.mp3"), "commonSpeaker": {"speakerName": "重复名"}}),
        json!({"speakerNo": 5, "speakerName": "重复名", "audioUrl": format!("{sample}-dup2.mp3"), "commonSpeaker": {"speakerName": "重复名"}}),
        json!({"speakerNo": 6, "speakerName": "错配", "audioUrl": format!("{sample}-wrong.mp3"), "commonSpeaker": {"commonId": 10004001, "speakerName": "错配"}}),
        json!({"speakerNo": 7, "speakerName": "唯一名-v1", "audioUrl": format!("{sample}-unique.mp3"), "commonSpeaker": {"speakerName": "唯一名"}}),
    ]);
    let server = Mock::start(vec![
        ("/common/list", "application/json", common),
        ("/flat/list", "application/json", flat),
    ]);
    let directory = tempfile::tempdir()?;
    let voices = refresh_at(
        directory.path(),
        &format!("{}/common/list", server.base()),
        &format!("{}/flat/list", server.base()),
    )?;
    assert_eq!(voices.len(), 7, "{voices:#?}");
    let amanda = voices
        .iter()
        .find(|voice| voice.id == XUNFEI_AMANDA)
        .context("缺少 Amanda")?;
    assert_eq!(amanda.name, "英语-Amanda");
    assert_eq!(amanda.locale, "en-US");
    assert_eq!(amanda.gender, Some(VoiceRole::Female));
    assert_eq!(
        amanda.sample_url.as_deref(),
        Some(wav.as_str()),
        "样例音频必须沿用提供方的变体顺序"
    );
    assert_eq!(
        amanda.avatar_url.as_deref(),
        Some("https://openstorage.xfyousheng.com/asset/amanda.png")
    );
    assert!(amanda.tags.contains(&"多语种".to_owned()));
    assert!(!voices.iter().any(|voice| voice.id == XUNFEI_GEORGE));
    assert!(voices.iter().any(|voice| voice.id == XUNFEI_XIAOYAN));
    let xinchang = voices
        .iter()
        .find(|voice| voice.id == "xunfei:common:10002000")
        .context("缺少欣畅")?;
    let xinchang_sample = format!("{sample}-xinchang.mp3");
    assert_eq!(
        xinchang.sample_url.as_deref(),
        Some(xinchang_sample.as_str())
    );
    assert!(xinchang.tags.contains(&"商业广告".to_owned()));
    let unique = voices
        .iter()
        .find(|voice| voice.id == "xunfei:common:10005000")
        .context("缺少唯一名")?;
    let unique_sample = format!("{sample}-unique.mp3");
    assert_eq!(unique.sample_url.as_deref(), Some(unique_sample.as_str()));
    let duplicated = voices
        .iter()
        .find(|voice| voice.id == "xunfei:common:10003000")
        .context("缺少重复名")?;
    assert!(duplicated.sample_url.is_none(), "重名兜底必须放弃");
    let mismatched = voices
        .iter()
        .find(|voice| voice.id == "xunfei:common:10004000")
        .context("缺少错配")?;
    assert!(mismatched.sample_url.is_none(), "跨 ID 不得配对");
    let internal = voices
        .iter()
        .find(|voice| voice.id == "xunfei:common:10009999")
        .context("缺少内部测试")?;
    assert_eq!(internal.locale, "zh-CN");
    assert!(internal.avatar_url.is_none());
    let ids = voices
        .iter()
        .map(|voice| voice.id.clone())
        .collect::<HashSet<_>>();
    assert_eq!(ids.len(), voices.len(), "音色 id 必须唯一");
    let cached_voices = cached(directory.path());
    assert_eq!(
        cached_voices
            .iter()
            .map(|voice| &voice.id)
            .collect::<Vec<_>>(),
        voices.iter().map(|voice| &voice.id).collect::<Vec<_>>()
    );
    drop(server);
    let offline = cached(directory.path());
    assert!(
        offline
            .iter()
            .any(|voice| voice.id == "xunfei:common:10002000")
    );
    assert!(!status(directory.path()).needs_sync);
    Ok(())
}

#[test]
fn refresh_keeps_common_voices_when_preview_catalog_is_unavailable() -> Result<()> {
    let common = Mock::start(vec![(
        "/common/list",
        "application/json",
        page(vec![json!({
            "commonId": 10002000, "speakerName": "欣畅",
            "speakerGender": 2, "speakerLanguage": "普通话"
        })]),
    )]);
    let directory = tempfile::tempdir()?;
    let voices = refresh_at(
        directory.path(),
        &format!("{}/common/list", common.base()),
        &format!("{}/missing/flat/list", common.base()),
    )?;
    assert_eq!(voices.len(), 1);
    assert_eq!(voices[0].name, "欣畅");
    assert!(voices[0].sample_url.is_none());
    Ok(())
}

#[test]
fn refresh_failure_keeps_the_previous_cache() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let first = Mock::start(vec![
        (
            "/common/list",
            "application/json",
            page(vec![
                json!({"commonId": 10002000, "speakerName": "欣畅", "speakerGender": 2, "speakerLanguage": "普通话"}),
            ]),
        ),
        (
            "/flat/list",
            "application/json",
            page(vec![json!({
                "speakerNo": 3, "speakerName": "欣畅", "commonId": 10002000
            })]),
        ),
    ]);
    refresh_at(
        directory.path(),
        &format!("{}/common/list", first.base()),
        &format!("{}/flat/list", first.base()),
    )?;
    drop(first);
    let before = std::fs::read(directory.path().join(CACHE_FILE))?;
    let failing = Mock::start(vec![(
        "/common/list",
        "application/json",
        json!({"code": 1, "message": "失败"})
            .to_string()
            .into_bytes(),
    )]);
    let result = refresh_at(
        directory.path(),
        &format!("{}/common/list", failing.base()),
        &format!("{}/flat/list", failing.base()),
    );
    assert!(result.is_err());
    assert_eq!(before, std::fs::read(directory.path().join(CACHE_FILE))?);
    Ok(())
}

#[test]
fn cached_is_empty_without_a_valid_cache() -> Result<()> {
    let directory = tempfile::tempdir()?;
    assert!(cached(directory.path()).is_empty());
    assert!(status(directory.path()).needs_sync);
    std::fs::write(directory.path().join(CACHE_FILE), "{broken")?;
    assert!(cached(directory.path()).is_empty());
    assert!(status(directory.path()).needs_sync);
    Ok(())
}

#[test]
fn load_caches_parsed_catalog_and_invalidates_on_change() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join(CACHE_FILE);
    let voice = Voice {
        id: XUNFEI_AMANDA.into(),
        name: "英语-Amanda".into(),
        locale: "en-US".into(),
        language: Language::English,
        gender: Some(VoiceRole::Female),
        avatar_url: None,
        sample_url: None,
        tags: Vec::new(),
    };
    write_json(
        &path,
        &Cache {
            version: CACHE_VERSION,
            voices: vec![voice.clone()],
        },
    )?;
    let first = load(directory.path()).context("应命中有效缓存")?;
    let second = load(directory.path()).context("二次读取应命中内存缓存")?;
    assert!(
        Arc::ptr_eq(&first, &second),
        "未变更时应复用内存中的解析结果"
    );
    assert!(!status(directory.path()).needs_sync);

    let mut voice2 = voice;
    voice2.id = XUNFEI_GEORGE.into();
    voice2.name = "英语-George".into();
    write_json(
        &path,
        &Cache {
            version: CACHE_VERSION,
            voices: vec![voice2.clone(), voice2],
        },
    )?;
    let reloaded = load(directory.path()).context("文件变更后应重新解析")?;
    assert!(!Arc::ptr_eq(&first, &reloaded));
    assert_eq!(reloaded.len(), 2);

    std::fs::remove_file(&path)?;
    assert!(load(directory.path()).is_none());
    Ok(())
}

#[test]
fn prune_assets_evicts_oldest_files_over_budget_while_keeping_recent() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let now = SystemTime::now();
    let oldest = directory.path().join("oldest.mp3");
    let middle = directory.path().join("middle.mp3");
    let newest = directory.path().join("newest.mp3");
    for (path, age_secs) in [(&oldest, 300), (&middle, 150), (&newest, 10)] {
        std::fs::write(path, vec![0_u8; 100])?;
        let file = std::fs::OpenOptions::new().write(true).open(path)?;
        file.set_modified(now - Duration::from_secs(age_secs))?;
    }
    prune_assets(directory.path(), 200, Some(&newest));
    assert!(!oldest.exists(), "最旧文件应被淘汰");
    assert!(middle.exists(), "剩余文件未超上限应保留");
    assert!(newest.exists(), "当前写入的文件应保留");
    Ok(())
}

#[test]
fn downloads_only_verified_provider_assets_and_reuses_the_cache() -> Result<()> {
    let mock = Mock::start(vec![
        ("/avatar.png", "image/png", png()),
        ("/avatar-wrong.png", "image/png", b"not an image".to_vec()),
        ("/sample.mp3", "audio/mpeg", mp3()),
        ("/sample-wrong.mp3", "text/html", mp3()),
        (
            "/huge.png",
            "image/png",
            vec![0_u8; (MAX_AVATAR_BYTES + 1) as usize],
        ),
    ]);
    let directory = tempfile::tempdir()?;
    let base = mock.base();
    let voice = Voice {
        id: "xunfei:common:10002000".into(),
        name: "欣畅".into(),
        locale: "zh-CN".into(),
        language: Language::Chinese,
        gender: Some(VoiceRole::Female),
        avatar_url: Some(format!("{base}/avatar.png")),
        sample_url: Some(format!("{base}/sample.mp3")),
        tags: Vec::new(),
    };
    let (avatar, mime) = download_asset(directory.path(), &voice, VoiceAssetKind::Avatar)?;
    assert_eq!(mime, "image/png");
    assert_eq!(std::fs::read(&avatar)?, png());
    let hits = mock.hits();
    let (again, _) = download_asset(directory.path(), &voice, VoiceAssetKind::Avatar)?;
    assert_eq!(again, avatar);
    assert_eq!(mock.hits(), hits, "缓存命中不应再次下载");
    let (sample, mime) = download_asset(directory.path(), &voice, VoiceAssetKind::Sample)?;
    assert_eq!(mime, "audio/mpeg");
    assert_eq!(std::fs::read(&sample)?, mp3());
    assert_eq!(
        sample.extension().and_then(|value| value.to_str()),
        Some("mp3")
    );
    let mut wrong = voice.clone();
    wrong.avatar_url = Some(format!("{base}/avatar-wrong.png"));
    assert!(download_asset(directory.path(), &wrong, VoiceAssetKind::Avatar).is_err());
    let mut wrong = voice.clone();
    wrong.sample_url = Some(format!("{base}/sample-wrong.mp3"));
    assert!(download_asset(directory.path(), &wrong, VoiceAssetKind::Sample).is_err());
    let mut huge = voice.clone();
    huge.avatar_url = Some(format!("{base}/huge.png"));
    assert!(download_asset(directory.path(), &huge, VoiceAssetKind::Avatar).is_err());
    let mut external = voice.clone();
    external.avatar_url = Some("https://example.com/avatar.png".into());
    assert!(download_asset(directory.path(), &external, VoiceAssetKind::Avatar).is_err());
    let mut plain = voice.clone();
    plain.sample_url = Some("http://pygfile.peiyinge.com/sample.mp3".into());
    assert!(download_asset(directory.path(), &plain, VoiceAssetKind::Sample).is_err());
    Ok(())
}

#[test]
fn provider_wav_sample_is_normalized_to_cached_mp3() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut wav = std::io::Cursor::new(Vec::new());
    let mut writer = hound::WavWriter::new(
        &mut wav,
        hound::WavSpec {
            channels: 1,
            sample_rate: 22_050,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    for index in 0..10_000 {
        writer.write_sample((15_000. * (index as f32 * 0.09).sin()) as i16)?;
    }
    writer.finalize()?;
    let mock = Mock::start(vec![("/sample.wav", "audio/wav", wav.into_inner())]);
    let mut voice = Voice {
        id: XUNFEI_AMANDA.into(),
        name: "英语-Amanda".into(),
        locale: "en-US".into(),
        language: Language::English,
        gender: Some(VoiceRole::Female),
        avatar_url: None,
        sample_url: None,
        tags: Vec::new(),
    };
    voice.sample_url = Some(format!("{}/sample.wav", mock.base()));
    let (path, mime) = download_asset(directory.path(), &voice, VoiceAssetKind::Sample)?;
    assert_eq!(mime, "audio/mpeg");
    assert_eq!(path.extension().unwrap(), "mp3");
    assert!(looks_like_mp3(&std::fs::read(&path)?));
    let hits = mock.hits();
    assert_eq!(
        download_asset(directory.path(), &voice, VoiceAssetKind::Sample)?.0,
        path
    );
    assert_eq!(mock.hits(), hits);
    Ok(())
}

#[test]
fn refresh_reuses_cached_assets_for_the_same_stable_id() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let sample = "https://pygfile.peiyinge.com/manageweb/speaker/amanda.wav";
    let first = Mock::start(vec![
        (
            "/common/list",
            "application/json",
            page(vec![
                json!({"commonId": 10001009, "speakerName": "英语-Amanda",
                "speakerGender": 2, "speakerLanguage": "英语",
                "imgUrl": "https://openstorage.xfyousheng.com/asset/amanda.png"}),
            ]),
        ),
        (
            "/flat/list",
            "application/json",
            page(vec![json!({"speakerNo": 2, "speakerName": "Amanda",
                "previewAudioUrl": sample,
                "commonSpeaker": {"commonId": 10001009, "speakerName": "英语-Amanda"}})]),
        ),
    ]);
    let first_voices = refresh_at(
        directory.path(),
        &format!("{}/common/list", first.base()),
        &format!("{}/flat/list", first.base()),
    )?;
    let amanda = first_voices
        .iter()
        .find(|voice| voice.id == XUNFEI_AMANDA)
        .context("缺少 Amanda")?;
    assert_eq!(amanda.name, "英语-Amanda");
    assert_eq!(amanda.sample_url.as_deref(), Some(sample));
    assert_eq!(
        amanda.avatar_url.as_deref(),
        Some("https://openstorage.xfyousheng.com/asset/amanda.png")
    );
    drop(first);

    // The provider may drop optional asset fields on a later refresh; the
    // unchanged stable id must keep the previously cached avatar and sample.
    let second = Mock::start(vec![
        (
            "/common/list",
            "application/json",
            page(vec![
                json!({"commonId": 10001009, "speakerName": "英语-Amanda",
                "speakerGender": 2, "speakerLanguage": "英语"}),
            ]),
        ),
        (
            "/flat/list",
            "application/json",
            page(vec![json!({"speakerNo": 3, "speakerName": "晓燕",
                "audioUrl": "https://pygfile.peiyinge.com/manageweb/speaker/xiaoyan.mp3",
                "commonSpeaker": {"commonId": 10000023, "speakerName": "晓燕"}})]),
        ),
    ]);
    let voices = refresh_at(
        directory.path(),
        &format!("{}/common/list", second.base()),
        &format!("{}/flat/list", second.base()),
    )?;
    let amanda = voices
        .iter()
        .find(|voice| voice.id == XUNFEI_AMANDA)
        .context("缺少 Amanda")?;
    assert_eq!(amanda.id, XUNFEI_AMANDA);
    assert_eq!(amanda.sample_url.as_deref(), Some(sample));
    assert_eq!(
        amanda.avatar_url.as_deref(),
        Some("https://openstorage.xfyousheng.com/asset/amanda.png")
    );
    Ok(())
}

#[test]
fn duplicate_display_names_keep_distinct_ids_and_skip_ambiguous_assets() -> Result<()> {
    let mock = Mock::start(vec![]);
    let sample = format!("{}/speaker/mp3", mock.base());
    let common = page(vec![
        json!({"commonId": 20000001, "speakerName": "同名音色", "speakerGender": 1, "speakerLanguage": "普通话"}),
        json!({"commonId": 20000002, "speakerName": "同名音色", "speakerGender": 1, "speakerLanguage": "普通话"}),
        json!({"commonId": 30000001.0, "speakerName": "浮点 ID", "speakerGender": 1, "speakerLanguage": "普通话"}),
        json!({"commonId": 10002000, "speakerName": "欣畅", "speakerGender": 2, "speakerLanguage": "普通话"}),
    ]);
    let flat = page(vec![
        json!({"speakerNo": 5, "speakerName": "同名-甲", "audioUrl": format!("{sample}-a.mp3"),
            "commonSpeaker": {"speakerName": "同名音色"}}),
        json!({"speakerNo": 6, "speakerName": "同名-乙", "audio_url": format!("{sample}-b.mp3"),
            "commonSpeaker": {"common_id": 20000002, "speakerName": "同名音色"}}),
        json!({"speakerNo": 7, "speakerName": "欣畅-Pro+", "audioUrl": format!("{sample}-x.mp3"),
            "commonSpeaker": {"commonId": 10002000, "speakerName": "欣畅"}}),
    ]);
    let server = Mock::start(vec![
        ("/common/list", "application/json", common),
        ("/flat/list", "application/json", flat),
    ]);
    let directory = tempfile::tempdir()?;
    let voices = refresh_at(
        directory.path(),
        &format!("{}/common/list", server.base()),
        &format!("{}/flat/list", server.base()),
    )?;
    let first = voices
        .iter()
        .find(|voice| voice.id == "xunfei:common:20000001")
        .context("缺少第一个同名音色")?;
    let second = voices
        .iter()
        .find(|voice| voice.id == "xunfei:common:20000002")
        .context("缺少第二个同名音色")?;
    assert_eq!(first.name, "同名音色");
    assert_eq!(second.name, "同名音色");
    assert!(
        first.sample_url.is_none(),
        "同名基础音色的样例音频不能跨条目误配"
    );
    assert_eq!(
        second.sample_url.as_deref(),
        Some(format!("{sample}-b.mp3").as_str())
    );
    assert!(
        voices
            .iter()
            .any(|voice| voice.id == "xunfei:common:30000001")
    );
    let xinchang = voices
        .iter()
        .find(|voice| voice.id == "xunfei:common:10002000")
        .context("缺少欣畅")?;
    assert_eq!(xinchang.name, "欣畅");
    assert_eq!(
        xinchang.sample_url.as_deref(),
        Some(format!("{sample}-x.mp3").as_str())
    );
    Ok(())
}

#[test]
fn same_name_with_distinct_common_ids_disables_the_name_only_fallback() -> Result<()> {
    let mock = Mock::start(vec![]);
    let sample = format!("{}/speaker/mp3", mock.base());
    let duplicate = page(vec![
        json!({"commonId": 20000001, "speakerName": "同名音色", "speakerGender": 1, "speakerLanguage": "普通话"}),
        json!({"commonId": 20000002, "speakerName": "同名音色", "speakerGender": 1, "speakerLanguage": "普通话"}),
    ]);
    let orphan = page(vec![json!({"speakerNo": 5, "speakerName": "同名音色",
        "audioUrl": format!("{sample}-orphan.mp3"),
        "commonSpeaker": {"speakerName": "同名音色"}})]);
    let server = Mock::start(vec![
        ("/common/list", "application/json", duplicate),
        ("/flat/list", "application/json", orphan),
    ]);
    let directory = tempfile::tempdir()?;
    let voices = refresh_at(
        directory.path(),
        &format!("{}/common/list", server.base()),
        &format!("{}/flat/list", server.base()),
    )?;
    for id in ["xunfei:common:20000001", "xunfei:common:20000002"] {
        let voice = voices
            .iter()
            .find(|voice| voice.id == id)
            .with_context(|| format!("缺少 {id}"))?;
        assert!(
            voice.sample_url.is_none(),
            "{id} 不能复用只按名称匹配的歧义样例"
        );
    }
    drop(server);

    // The same orphan variant is still usable when the display name maps
    // to exactly one stable id; the guard is ambiguity, not missing ids.
    let single = Mock::start(vec![
        (
            "/common/list",
            "application/json",
            page(vec![
                json!({"commonId": 20000001, "speakerName": "同名音色",
                "speakerGender": 1, "speakerLanguage": "普通话"}),
            ]),
        ),
        (
            "/flat/list",
            "application/json",
            page(vec![json!({"speakerNo": 5, "speakerName": "同名音色",
                "audioUrl": format!("{sample}-orphan.mp3"),
                "commonSpeaker": {"speakerName": "同名音色"}})]),
        ),
    ]);
    let voices = refresh_at(
        directory.path(),
        &format!("{}/common/list", single.base()),
        &format!("{}/flat/list", single.base()),
    )?;
    let voice = voices
        .iter()
        .find(|voice| voice.id == "xunfei:common:20000001")
        .context("缺少唯一同名音色")?;
    assert_eq!(
        voice.sample_url.as_deref(),
        Some(format!("{sample}-orphan.mp3").as_str())
    );
    Ok(())
}

#[test]
fn keeps_real_provider_names_languages_genders_and_tags() {
    let record = json!({
        "commonId": 42,
        "speakerName": "英语-Grant",
        "speakerGender": 1,
        "speakerLanguage": "英语",
        "speakerStyle": "稳重磁性",
        "tag": "多语种|英语|男声|最新"
    });
    let voice = build_voice(
        &record,
        &HashMap::new(),
        &HashMap::new(),
        &HashSet::new(),
        &HashMap::new(),
    )
    .expect("音色应可用");
    assert_eq!(voice.id, "xunfei:common:42");
    assert_eq!(voice.name, "英语-Grant");
    assert_eq!(voice.language, Language::English);
    assert_eq!(voice.gender, Some(VoiceRole::Male));
    assert_eq!(voice.locale, "en-US");
    assert_eq!(
        voice.tags,
        vec!["多语种", "英语", "男声", "最新", "稳重磁性"]
    );
}
