use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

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
const MAX_ASSET_CACHE_BYTES: u64 = 256 * 1024 * 1024;
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

// Live catalog assets are served from these provider-owned storage domains.
const PROVIDER_DOMAINS: [&str; 2] = ["xfyousheng.com", "peiyinge.com"];

type CatalogCache = HashMap<PathBuf, (u64, SystemTime, Arc<Vec<Voice>>)>;
static CATALOG_CACHE: OnceLock<Mutex<CatalogCache>> = OnceLock::new();

fn catalog_cache() -> MutexGuard<'static, CatalogCache> {
    CATALOG_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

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
    let mut voices = load(root)
        .map(|voices| (*voices).clone())
        .unwrap_or_default();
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
    let previous = load(root).map_or_else(Vec::new, |voices| (*voices).clone());
    let mut voices = build_voices(&common, &flat, &previous);
    ensure!(!voices.is_empty(), "讯飞目录缺少可识别的音色");
    sort_voices(&mut voices);
    let cache = Cache {
        version: CACHE_VERSION,
        voices: voices.clone(),
    };
    let path = root.join(CACHE_FILE);
    write_json(&path, &cache).context("无法保存讯飞音色目录")?;
    catalog_cache().remove(&path);
    Ok(voices)
}

fn load(root: &Path) -> Option<Arc<Vec<Voice>>> {
    let path = root.join(CACHE_FILE);
    let Ok(metadata) = std::fs::metadata(&path) else {
        catalog_cache().remove(&path);
        return None;
    };
    if !metadata.is_file() {
        catalog_cache().remove(&path);
        return None;
    }
    let key = metadata
        .modified()
        .ok()
        .map(|modified| (metadata.len(), modified));
    if let Some((len, modified)) = key
        && let Some((cached_len, cached_modified, voices)) = catalog_cache().get(&path)
        && *cached_len == len
        && *cached_modified == modified
    {
        return Some(voices.clone());
    }
    match read_json::<Cache>(&path) {
        Ok(cache) if cache.version == CACHE_VERSION && !cache.voices.is_empty() => {
            let voices = Arc::new(cache.voices);
            if let Some((len, modified)) = key {
                let mut map = catalog_cache();
                if map.len() >= 16 && !map.contains_key(&path) {
                    map.clear();
                }
                map.insert(path, (len, modified, voices.clone()));
            }
            Some(voices)
        }
        Ok(_) => {
            catalog_cache().remove(&path);
            None
        }
        Err(error) => {
            catalog_cache().remove(&path);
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
    prune_assets(&directory, MAX_ASSET_CACHE_BYTES, Some(&path));
    Ok((path, mime))
}

fn prune_assets(directory: &Path, max_bytes: u64, keep: Option<&Path>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut files = Vec::new();
    let mut total = 0_u64;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let name = entry.file_name();
        if name.to_str().is_some_and(|name| name.ends_with(".part")) {
            continue;
        }
        let len = metadata.len();
        total = total.saturating_add(len);
        let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        files.push((modified, path, len));
    }
    if total <= max_bytes {
        return;
    }
    files.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    for (_, path, len) in files {
        if total <= max_bytes {
            break;
        }
        if keep.is_some_and(|kept| kept == path) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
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
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .and_then(|file| file.set_modified(SystemTime::now()));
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
mod tests;
