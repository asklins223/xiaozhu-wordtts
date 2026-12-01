use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use ureq::ResponseExt;
use wordtts_protocol::{
    Language, Voice, VoiceAssetKind, VoiceCatalogStatus, VoiceRole, XUNFEI_AMANDA, XUNFEI_GEORGE,
    xunfei_common_id,
};

use crate::store::{read_json, write_json};

const COMMON_LIST_URL: &str =
    "https://peiyin.xunfei.cn/video-api/proxy-zhizuo/api/asset/speaker/common/list";
const FLAT_LIST_URL: &str =
    "https://peiyin.xunfei.cn/video-api/proxy-zhizuo/api/asset/speaker/flat/list";
const COMMON_PAGE_SIZE: usize = 20;
const FLAT_PAGE_SIZE: usize = 40;
const CACHE_VERSION: u8 = 4;
const MAX_PAGES: usize = 50;
const MAX_RECORDS: usize = 2_000;
const CACHE_FILE: &str = "xunfei-voices.json";
const ASSET_DIR: &str = "xunfei-assets";
const MAX_AVATAR_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SAMPLE_BYTES: u64 = 8 * 1024 * 1024;
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

// Live catalog assets are served from these provider-owned storage domains.
const PROVIDER_DOMAINS: [&str; 2] = ["xfyousheng.com", "peiyinge.com"];

#[derive(Deserialize, Serialize)]
struct Cache {
    version: u8,
    voices: Vec<Voice>,
}

pub(super) fn status(root: &Path) -> VoiceCatalogStatus {
    VoiceCatalogStatus {
        needs_sync: load(root).is_none(),
    }
}

pub(super) fn cached(root: &Path) -> Vec<Voice> {
    let mut voices = load(root).map(|cache| cache.voices).unwrap_or_default();
    sort_voices(&mut voices);
    voices
}

pub(super) fn refresh(root: &Path) -> Result<Vec<Voice>> {
    refresh_at(root, COMMON_LIST_URL, FLAT_LIST_URL)
}

fn refresh_at(root: &Path, common_url: &str, flat_url: &str) -> Result<Vec<Voice>> {
    let (common, flat) = thread::scope(|scope| -> Result<_> {
        let flat = scope.spawn(|| fetch_records(flat_url, FLAT_PAGE_SIZE, Some("common")));
        let common = fetch_records(common_url, COMMON_PAGE_SIZE, None);
        let flat = flat
            .join()
            .map_err(|_| anyhow::anyhow!("讯飞样音目录读取中断"))
            .and_then(|result| result);
        Ok((
            common.context("讯飞音色目录请求失败")?,
            flat.unwrap_or_else(|error| {
                eprintln!("讯飞样音目录刷新失败，保留已有样音：{error:#}");
                Vec::new()
            }),
        ))
    })?;
    ensure!(!common.is_empty(), "讯飞音色目录为空");
    let previous = load(root).map_or_else(Vec::new, |cache| cache.voices);
    let mut voices = build_voices(&common, &flat, &previous);
    ensure!(!voices.is_empty(), "讯飞目录缺少可识别的音色");
    sort_voices(&mut voices);
    let cache = Cache {
        version: CACHE_VERSION,
        voices: voices.clone(),
    };
    write_json(&root.join(CACHE_FILE), &cache).context("无法保存讯飞音色目录")?;
    Ok(voices)
}

fn load(root: &Path) -> Option<Cache> {
    let path = root.join(CACHE_FILE);
    if !path.is_file() {
        return None;
    }
    match read_json::<Cache>(&path) {
        Ok(cache) if cache.version == CACHE_VERSION && !cache.voices.is_empty() => Some(cache),
        Ok(_) => None,
        Err(error) => {
            eprintln!("忽略损坏的讯飞音色缓存：{error:#}");
            None
        }
    }
}

fn sort_voices(voices: &mut [Voice]) {
    voices.sort_by_key(|voice| (language_priority(voice), default_priority(voice)));
}

fn language_priority(voice: &Voice) -> u8 {
    if default_priority(voice) < 2 {
        return 0;
    }
    let haystack =
        format!("{} {} {}", voice.name, voice.locale, voice.tags.join(" ")).to_lowercase();
    if voice.locale.starts_with("en") || haystack.contains("英语") || haystack.contains("english")
    {
        0
    } else if haystack.contains("多语种") || haystack.contains("multilingual") {
        1
    } else {
        2
    }
}

fn default_priority(voice: &Voice) -> u8 {
    match voice.id.as_str() {
        XUNFEI_AMANDA => 0,
        XUNFEI_GEORGE => 1,
        _ => 2,
    }
}

fn fetch_records(url: &str, size: usize, scope: Option<&str>) -> Result<Vec<Value>> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(7)))
        .build()
        .new_agent();
    let mut records = Vec::new();
    let mut total = None;
    let deadline = Instant::now() + Duration::from_secs(25);
    for page in 1..=MAX_PAGES {
        let data = fetch_page(&agent, url, page, size, scope, deadline)?;
        let payload = data
            .get("data")
            .and_then(Value::as_object)
            .context("讯飞音色接口缺少数据")?;
        let current = payload
            .get("records")
            .and_then(Value::as_array)
            .context("讯飞音色接口缺少列表")?;
        if current.is_empty() {
            break;
        }
        records.extend(current.iter().cloned());
        ensure!(records.len() <= MAX_RECORDS, "讯飞音色目录过大");
        total = count(payload.get("total")).or(total);
        let pages = count(payload.get("pages"));
        let finished = total.is_some_and(|total| records.len() as u64 >= total)
            || pages.is_some_and(|pages| page as u64 >= pages)
            || (total.is_none() && pages.is_none() && current.len() < size);
        if finished {
            break;
        }
    }
    ensure!(
        total.is_none_or(|expected| records.len() as u64 >= expected),
        "讯飞音色目录返回不完整"
    );
    Ok(records)
}

fn fetch_page(
    agent: &ureq::Agent,
    url: &str,
    page: usize,
    size: usize,
    scope: Option<&str>,
    deadline: Instant,
) -> Result<Value> {
    let mut error = None;
    for attempt in 0..2 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        ensure!(!remaining.is_zero(), "读取讯飞音色目录超时");
        match fetch_page_once(agent, url, page, size, scope, remaining) {
            Ok(data) => return Ok(data),
            Err(failure) => {
                error = Some(failure);
                if attempt == 0 {
                    thread::sleep(Duration::from_millis(350));
                }
            }
        }
    }
    Err(error.expect("至少尝试一次"))
}

fn fetch_page_once(
    agent: &ureq::Agent,
    url: &str,
    page: usize,
    size: usize,
    scope: Option<&str>,
    remaining: Duration,
) -> Result<Value> {
    let mut request = agent
        .get(url)
        .config()
        .timeout_global(Some(remaining.min(Duration::from_secs(7))))
        .build()
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json, text/plain, */*")
        .header("Referer", "https://peiyin.xunfei.cn/make")
        .header("Origin", "https://peiyin.xunfei.cn")
        .query("current", page.to_string())
        .query("size", size.to_string());
    if let Some(scope) = scope {
        request = request.query("scope", scope);
    }
    let mut response = request.call().context("讯飞音色接口无法连接")?;
    let text = response
        .body_mut()
        .with_config()
        .limit(10 * 1024 * 1024)
        .read_to_string()?;
    let data: Value = serde_json::from_str(&text).context("讯飞音色接口返回了非 JSON 内容")?;
    ensure!(
        success_code(data.get("code")),
        "讯飞音色接口返回失败：{}",
        data.get("message")
            .and_then(Value::as_str)
            .unwrap_or("未知错误")
    );
    Ok(data)
}

fn success_code(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Number(code)) => matches!(code.as_i64(), Some(0) | Some(200)),
        Some(Value::String(code)) => matches!(code.trim(), "0" | "000000" | "200"),
        _ => false,
    }
}

fn count(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(value) => value.as_u64(),
        Value::String(value) => value.trim().parse().ok(),
        _ => None,
    }
}

fn build_voices(common: &[Value], flat: &[Value], previous: &[Voice]) -> Vec<Voice> {
    let mut groups: HashMap<String, Vec<&Value>> = HashMap::new();
    let mut names: HashMap<String, Vec<&Value>> = HashMap::new();
    for record in flat {
        if let Some(id) = common_id(record) {
            groups.entry(id).or_default().push(record);
        }
        if let Some(name) = flat_base_name(record) {
            names.entry(name.to_lowercase()).or_default().push(record);
        }
    }
    // A display name shared by different stable ids cannot safely borrow an
    // id-less variant: the same sample would be attached to two voices.
    let mut first_id_by_name: HashMap<String, String> = HashMap::new();
    let mut ambiguous_names = HashSet::new();
    for record in common {
        let (Some(name), Some(stable_id)) = (text(record, "speakerName"), common_id(record)) else {
            continue;
        };
        let key = name.to_lowercase();
        match first_id_by_name.get(&key) {
            Some(first) if *first != stable_id => {
                ambiguous_names.insert(key);
            }
            Some(_) => {}
            None => {
                first_id_by_name.insert(key, stable_id);
            }
        }
    }
    let previous_by_id: HashMap<&str, &Voice> = previous
        .iter()
        .map(|voice| (voice.id.as_str(), voice))
        .collect();
    let mut voices = Vec::new();
    let mut seen = HashSet::new();
    for record in common {
        let Some(voice) = build_voice(record, &groups, &names, &ambiguous_names, &previous_by_id)
        else {
            continue;
        };
        if seen.insert(voice.id.clone()) {
            voices.push(voice);
        }
    }
    voices
}

fn build_voice(
    record: &Value,
    groups: &HashMap<String, Vec<&Value>>,
    names: &HashMap<String, Vec<&Value>>,
    ambiguous_names: &HashSet<String>,
    previous: &HashMap<&str, &Voice>,
) -> Option<Voice> {
    let stable_id = common_id(record)?;
    let name = text(record, "speakerName")?;
    let id = format!("xunfei:common:{stable_id}");
    xunfei_common_id(&id)?;
    let mut variants = groups.get(&stable_id).cloned().unwrap_or_default();
    if variants.is_empty()
        && let Some(unique) = unique_name_variant(record, names, ambiguous_names)
    {
        variants.push(unique);
    }
    let cached = previous.get(id.as_str());
    let avatar = provider_asset(first_text(record, &["imgUrl", "img_url"]))
        .or_else(|| {
            variants
                .iter()
                .find_map(|variant| provider_asset(first_text(variant, &["imgUrl", "img_url"])))
        })
        .or_else(|| {
            cached
                .and_then(|voice| voice.avatar_url.clone())
                .filter(|url| provider_url(url).is_ok())
        });
    // The provider lists the page-default variant first; keeping that order
    // makes the preview sample match the voice the editor would select.
    let sample = variants
        .iter()
        .find_map(|variant| sample_url(variant))
        .or_else(|| {
            cached
                .and_then(|voice| voice.sample_url.clone())
                .filter(|url| sample_ok(url))
        });
    let language_text = text(record, "speakerLanguage")
        .or_else(|| text(record, "languageName"))
        .or_else(|| text(record, "language"))
        .unwrap_or_default();
    Some(Voice {
        id,
        locale: locale(&language_text),
        language: language_kind(&name, &language_text),
        gender: gender(record),
        name,
        avatar_url: avatar,
        sample_url: sample,
        tags: tags(record),
    })
}

fn unique_name_variant<'a>(
    record: &Value,
    names: &HashMap<String, Vec<&'a Value>>,
    ambiguous_names: &HashSet<String>,
) -> Option<&'a Value> {
    let name = text(record, "speakerName")?;
    let key = name.to_lowercase();
    if ambiguous_names.contains(&key) {
        return None;
    }
    let candidates = names.get(&key)?;
    if candidates.len() != 1 {
        return None;
    }
    // The name fallback only fills records the provider left without an id;
    // a differing id on both sides would risk pairing another base voice.
    match (common_id(record), common_id(candidates[0])) {
        (Some(want), Some(found)) if want != found => None,
        _ => Some(candidates[0]),
    }
}

fn flat_base_name(record: &Value) -> Option<String> {
    common_speaker(record)
        .and_then(|speaker| speaker.get("speakerName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| text(record, "composite_name"))
        .or_else(|| text(record, "common_name"))
        .or_else(|| text(record, "commonName"))
        .or_else(|| text(record, "speakerName"))
}

fn provider_asset(url: Option<String>) -> Option<String> {
    url.filter(|url| provider_url(url).is_ok())
}

fn sample_url(record: &Value) -> Option<String> {
    let url = first_text(
        record,
        &[
            "audioUrl",
            "audio_url",
            "previewAudioUrl",
            "preview_audio_url",
        ],
    )?;
    sample_ok(&url).then_some(url)
}

fn sample_ok(url: &str) -> bool {
    let path = url_path(url);
    let name = path.rsplit('/').next().unwrap_or_default();
    !name.is_empty()
        && name.rsplit_once('.').is_none_or(|(_, extension)| {
            matches!(extension.to_ascii_lowercase().as_str(), "mp3" | "wav")
        })
        && provider_url(url).is_ok()
}

fn tags(record: &Value) -> Vec<String> {
    let mut result = Vec::new();
    for key in ["tag", "label", "speakerStyle", "speakerSpecialty"] {
        for value in [
            record.get(key),
            common_speaker(record).and_then(|speaker| speaker.get(key)),
        ]
        .into_iter()
        .flatten()
        {
            let Some(value) = value.as_str() else {
                continue;
            };
            for part in value.split(['|', '、', ',', '，', '/', ';']) {
                let part = part.split_whitespace().collect::<Vec<_>>().join(" ");
                if part.is_empty()
                    || part.chars().count() > 32
                    || part.chars().all(|character| character.is_ascii_digit())
                {
                    continue;
                }
                if !result.contains(&part) {
                    result.push(part);
                }
                if result.len() >= 12 {
                    return result;
                }
            }
        }
    }
    result
}

fn gender(record: &Value) -> Option<VoiceRole> {
    match field(record, "speakerGender").or_else(|| field(record, "gender"))? {
        Value::Number(value) => match value.as_i64()? {
            1 => Some(VoiceRole::Male),
            2 => Some(VoiceRole::Female),
            _ => None,
        },
        Value::String(value) => match value.trim().to_lowercase().as_str() {
            "1" | "male" | "man" | "男" | "男声" => Some(VoiceRole::Male),
            "2" | "female" | "woman" | "女" | "女声" => Some(VoiceRole::Female),
            _ => None,
        },
        _ => None,
    }
}

fn language_kind(name: &str, language: &str) -> Language {
    let combined = format!("{name} {language}").to_lowercase();
    if combined.contains("英语") || combined.contains("english") {
        Language::English
    } else {
        Language::Chinese
    }
}

fn locale(language: &str) -> String {
    let lower = language.to_ascii_lowercase();
    let english = lower.contains("英语") || lower.contains("english");
    let chinese = ["普通话", "中文", "国语", "粤语", "mandarin", "chinese"]
        .iter()
        .any(|name| lower.contains(name));
    if english && chinese || lower.contains("中英双语") || lower.contains("中英混读") {
        return "mul".into();
    }
    for token in language.split(['、', '，', ',', '/', '|']) {
        let token = token.trim();
        let code = match token {
            "英语" => "en-US",
            "普通话" | "国语" | "中文" | "方言" => "zh-CN",
            "粤语" | "广东话" => "zh-HK",
            "日语" => "ja-JP",
            "韩语" => "ko-KR",
            "俄语" => "ru-RU",
            "法语" => "fr-FR",
            "德语" => "de-DE",
            "西班牙语" => "es-ES",
            "意大利语" => "it-IT",
            "葡萄牙语" => "pt-PT",
            "阿拉伯语" => "ar-SA",
            "泰语" => "th-TH",
            "马来语" => "ms-MY",
            "印尼语" => "id-ID",
            "菲律宾语" => "fil-PH",
            "越南语" => "vi-VN",
            "波兰语" => "pl-PL",
            "藏语" => "bo-CN",
            "维吾尔语" => "ug-CN",
            _ => continue,
        };
        return code.into();
    }
    "zh-CN".into()
}

fn field<'a>(record: &'a Value, key: &str) -> Option<&'a Value> {
    record
        .get(key)
        .or_else(|| common_speaker(record).and_then(|speaker| speaker.get(key)))
}

fn common_speaker(record: &Value) -> Option<&Value> {
    record
        .get("commonSpeaker")
        .filter(|value| value.is_object())
}

fn text(record: &Value, key: &str) -> Option<String> {
    record.get(key).and_then(scalar_text).or_else(|| {
        common_speaker(record)
            .and_then(|speaker| speaker.get(key))
            .and_then(scalar_text)
    })
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(value) => {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        }
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

fn first_text(record: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| text(record, key))
}

fn common_id(record: &Value) -> Option<String> {
    let raw = first_text(record, &["commonId", "common_id"])?;
    // Integral JSON floats can surface as "10001009.0"; the provider id itself
    // is always a plain number.
    let raw = raw.strip_suffix(".0").unwrap_or(&raw);
    (!raw.is_empty()).then(|| raw.to_owned())
}

pub(super) fn download_asset(
    root: &Path,
    voice: &Voice,
    kind: VoiceAssetKind,
) -> Result<(PathBuf, &'static str)> {
    let url = match kind {
        VoiceAssetKind::Avatar => voice.avatar_url.as_deref().context("音色缺少头像资源")?,
        VoiceAssetKind::Sample => voice.sample_url.as_deref().context("音色缺少试听样音")?,
    };
    provider_url(url)?;
    if matches!(kind, VoiceAssetKind::Sample) {
        ensure!(sample_ok(url), "试听样音地址无效");
    }
    let directory = root.join(ASSET_DIR);
    std::fs::create_dir_all(&directory)?;
    // Key by URL as well so a refreshed catalog re-downloads rotated assets.
    let stem = format!(
        "{}-{}",
        kind.as_str(),
        asset_hash(&format!("{}\n{url}", voice.id))
    );
    if let Some(hit) = cached_asset(&directory, &stem, kind) {
        return Ok(hit);
    }
    let limit = max_bytes(kind);
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .new_agent();
    let response = agent.get(url).call().context("无法下载音色资源")?;
    let final_url = response.get_uri().to_string();
    provider_url(&final_url).context("音色资源跳转到了非讯飞存储域名")?;
    if matches!(kind, VoiceAssetKind::Sample) {
        ensure!(sample_ok(&final_url), "试听样音地址无效");
    }
    if let Some(length) = response.body().content_length() {
        ensure!(length <= limit, "音色资源超过大小限制");
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
        });
    let mut body = response.into_body();
    let bytes = match body.with_config().limit(limit).read_to_vec() {
        Ok(bytes) => bytes,
        Err(ureq::Error::BodyExceedsLimit(_)) => anyhow::bail!("音色资源超过大小限制"),
        Err(error) => return Err(error.into()),
    };
    let (bytes, mime, extension) = match kind {
        VoiceAssetKind::Avatar => {
            let (mime, extension) = image_kind(&bytes).context("头像资源类型不受支持")?;
            ensure!(
                content_type.as_deref().is_none_or(|declared| matches!(
                    declared,
                    "application/octet-stream"
                        | "image/png"
                        | "image/jpeg"
                        | "image/jpg"
                        | "image/webp"
                )),
                "头像资源声明类型不受支持"
            );
            (bytes, mime, extension)
        }
        VoiceAssetKind::Sample => {
            let bytes = normalize_sample(&directory, bytes, content_type.as_deref())?;
            (bytes, "audio/mpeg", "mp3")
        }
    };
    let path = directory.join(format!("{stem}.{extension}"));
    let staged = directory.join(format!(".{stem}.{}.part", uuid::Uuid::new_v4().simple()));
    std::fs::write(&staged, &bytes)?;
    if let Err(error) = std::fs::rename(&staged, &path) {
        let _ = std::fs::remove_file(&staged);
        return Err(error.into());
    }
    for other in ["png", "jpg", "webp"] {
        if other != extension {
            let _ = std::fs::remove_file(directory.join(format!("{stem}.{other}")));
        }
    }
    Ok((path, mime))
}

fn normalize_sample(directory: &Path, bytes: Vec<u8>, mime: Option<&str>) -> Result<Vec<u8>> {
    let allowed = mime.is_none_or(|mime| {
        matches!(
            mime,
            "application/octet-stream"
                | "audio/mpeg"
                | "audio/mp3"
                | "audio/x-mpeg"
                | "audio/wav"
                | "audio/wave"
                | "audio/x-wav"
                | "audio/vnd.wave"
        )
    });
    ensure!(allowed, "试听样音类型不受支持");
    if looks_like_mp3(&bytes) {
        return Ok(bytes);
    }
    ensure!(
        bytes.get(..4) == Some(b"RIFF") && bytes.get(8..12) == Some(b"WAVE"),
        "试听样音不是有效的音频"
    );
    let scratch = tempfile::tempdir_in(directory)?;
    let source = scratch.path().join("source.wav");
    let pcm = scratch.path().join("pcm.wav");
    let output = scratch.path().join("sample.mp3");
    std::fs::write(&source, bytes)?;
    super::decode_to_wav(&source, &pcm)?;
    super::encode_mp3(&pcm, &output)?;
    ensure!(
        output.metadata()?.len() <= MAX_SAMPLE_BYTES,
        "试听样音超过大小限制"
    );
    Ok(std::fs::read(output)?)
}

fn cached_asset(
    directory: &Path,
    stem: &str,
    kind: VoiceAssetKind,
) -> Option<(PathBuf, &'static str)> {
    let candidates: &[(&str, &'static str)] = match kind {
        VoiceAssetKind::Avatar => &[
            ("png", "image/png"),
            ("jpg", "image/jpeg"),
            ("webp", "image/webp"),
        ],
        VoiceAssetKind::Sample => &[("mp3", "audio/mpeg")],
    };
    for (extension, mime) in candidates {
        let path = directory.join(format!("{stem}.{extension}"));
        let Ok(metadata) = path.metadata() else {
            continue;
        };
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > max_bytes(kind) {
            continue;
        }
        let Ok(mut file) = File::open(&path) else {
            continue;
        };
        let mut head = [0_u8; 16];
        let Ok(read) = file.read(&mut head) else {
            continue;
        };
        let head = &head[..read];
        let valid = match kind {
            VoiceAssetKind::Avatar => image_kind(head).is_some_and(|(sniffed, _)| sniffed == *mime),
            VoiceAssetKind::Sample => looks_like_mp3(head),
        };
        if valid {
            return Some((path, *mime));
        }
    }
    None
}

fn max_bytes(kind: VoiceAssetKind) -> u64 {
    match kind {
        VoiceAssetKind::Avatar => MAX_AVATAR_BYTES,
        VoiceAssetKind::Sample => MAX_SAMPLE_BYTES,
    }
}

fn asset_hash(id: &str) -> String {
    Sha256::digest(id.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn image_kind(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(("image/png", "png"));
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(("image/jpeg", "jpg"));
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(("image/webp", "webp"));
    }
    None
}

pub(super) fn looks_like_mp3(bytes: &[u8]) -> bool {
    bytes.starts_with(b"ID3")
        || (bytes.len() >= 4
            && bytes[0] == 0xFF
            && bytes[1] & 0xE0 == 0xE0
            && (bytes[1] >> 1) & 0x03 != 0)
}

fn provider_url(raw: &str) -> Result<()> {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix("https://") {
        ensure!(
            host_allowed(authority(rest)),
            "音色资源域名不在讯飞存储域名白名单"
        );
        return Ok(());
    }
    #[cfg(test)]
    {
        if let Some(rest) = raw.strip_prefix("http://") {
            let host = authority(rest).split(':').next().unwrap_or_default();
            if matches!(host, "127.0.0.1" | "localhost") {
                return Ok(());
            }
        }
    }
    anyhow::bail!("音色资源只允许 HTTPS 讯飞存储域名")
}

fn host_allowed(authority: &str) -> bool {
    if authority.is_empty() || authority.contains('@') || authority.starts_with('[') {
        return false;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|character| character.is_ascii_digit()) => {
            (host, Some(port))
        }
        _ => (authority, None),
    };
    if port.is_some_and(|port| port != "443") {
        return false;
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    PROVIDER_DOMAINS
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

fn authority(rest: &str) -> &str {
    rest.split(['/', '?', '#']).next().unwrap_or_default()
}

fn url_path(raw: &str) -> &str {
    let after_scheme = raw.split_once("://").map(|(_, rest)| rest).unwrap_or(raw);
    let after_authority = after_scheme
        .split_once('/')
        .map(|(_, path)| path)
        .unwrap_or_default();
    after_authority.split(['?', '#']).next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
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
}
