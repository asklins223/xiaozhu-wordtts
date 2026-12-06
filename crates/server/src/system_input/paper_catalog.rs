//! 平台模板目录同步：观察模板管理页两个页签发出的只读列表响应，把题型
//! 模板和试卷模板整理成带真实 ID、适用范围与启用状态的目录并缓存到本机。
//!
//! 页面只做导航、页签切换和翻页点击，模板行只来自平台自己发出的 GET 列表
//! 响应；两个页签都读取成功后才替换缓存，任一页签失败保留原有缓存。浏览器
//! 只在手动同步或自动录入需要更新目录时打开。

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use wordtts_protocol::{MAX_JSON_RESPONSE_BYTES, PaperTemplate, PaperTemplateCatalog};

use crate::store::{Store, now, read_json, write_json};

mod browser;
mod source;

#[cfg(test)]
mod tests;

const PLATFORM_URL: &str = "https://admin.lexuejun.cn/#/resource/template";
const API_ORIGIN: &str = "https://api.lexuejun.cn";
const CATALOG_FILE: &str = "paper-template-catalog.json";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

/// 读取本机缓存的平台模板目录；尚未同步过时返回 `None`，不会打开浏览器。
pub(crate) fn load(store: &Store) -> Result<Option<PaperTemplateCatalog>> {
    let path = catalog_path(store);
    if !path.is_file() {
        return Ok(None);
    }
    read_json(&path).map(Some)
}

/// 打开可见浏览器读取两个页签并替换缓存。
pub(crate) fn sync(
    store: &Store,
    check: Option<&dyn Fn() -> Result<()>>,
) -> Result<PaperTemplateCatalog> {
    sync_with(
        store,
        PLATFORM_URL,
        API_ORIGIN,
        LOGIN_TIMEOUT,
        RESPONSE_TIMEOUT,
        check,
    )
}

fn sync_with(
    store: &Store,
    page_url: &str,
    api_origin: &str,
    login_timeout: Duration,
    response_timeout: Duration,
    check: Option<&dyn Fn() -> Result<()>>,
) -> Result<PaperTemplateCatalog> {
    let rows = browser::collect_rows(
        &store.root.join("browser-profile"),
        page_url,
        api_origin,
        login_timeout,
        response_timeout,
        check,
    )?;
    if let Some(check) = check {
        check()?;
    }
    publish(
        store,
        source::normalize(&rows.question_types, &rows.papers)?,
    )
}

fn publish(store: &Store, templates: Vec<PaperTemplate>) -> Result<PaperTemplateCatalog> {
    ensure!(
        !templates.is_empty(),
        "模板管理页面没有返回可用模板，请确认登录账号有模板查看权限"
    );
    let catalog = PaperTemplateCatalog {
        synced_at: now(),
        templates,
    };
    ensure!(
        serde_json::to_vec(&catalog)?.len() as u64 <= MAX_JSON_RESPONSE_BYTES,
        "同步得到的平台模板目录超过本机可读取大小"
    );
    write_json(&catalog_path(store), &catalog).context("无法保存平台模板目录缓存")?;
    Ok(catalog)
}

fn catalog_path(store: &Store) -> PathBuf {
    store.root.join(CATALOG_FILE)
}
