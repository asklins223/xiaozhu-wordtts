//! 教材目录同步：观察可见浏览器发出的只读列表响应，把平台目录整理成
//! 版本→学段→年级→册别→单元→课时路径并缓存到本机。
//!
//! 页面只做导航和翻页点击，目录行只来自平台自己发出的 GET 列表响应；
//! 同步成功后才替换缓存，失败时保留原有缓存。浏览器只在用户触发的
//! `sync` 中打开，本模块不在启动或后台自动同步。

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use wordtts_protocol::{MAX_JSON_RESPONSE_BYTES, TextbookCatalog, TextbookCatalogPath};

use crate::store::{Store, now, read_json, write_json};

pub(super) mod browser;
mod source;

#[cfg(test)]
mod tests;

const PLATFORM_URL: &str = "https://admin.lexuejun.cn/#/textbook";
const API_ORIGIN: &str = "https://api.lexuejun.cn";
const CATALOG_FILE: &str = "textbook-catalog.json";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

/// 读取本机缓存的教材目录；尚未同步过时返回 `None`，不会打开浏览器。
pub(crate) fn load(store: &Store) -> Result<Option<TextbookCatalog>> {
    let path = catalog_path(store);
    if !path.is_file() {
        return Ok(None);
    }
    read_json(&path).map(Some)
}

/// 用户触发的教材目录同步：打开可见浏览器读取平台列表，成功后替换缓存。
pub(crate) fn sync(store: &Store) -> Result<TextbookCatalog> {
    sync_with(
        store,
        PLATFORM_URL,
        API_ORIGIN,
        LOGIN_TIMEOUT,
        RESPONSE_TIMEOUT,
    )
}

fn sync_with(
    store: &Store,
    page_url: &str,
    api_origin: &str,
    login_timeout: Duration,
    response_timeout: Duration,
) -> Result<TextbookCatalog> {
    let rows = browser::collect_rows(
        &store.root.join("browser-profile"),
        page_url,
        api_origin,
        login_timeout,
        response_timeout,
    )?;
    publish(store, source::normalize(&rows)?)
}

fn publish(store: &Store, paths: Vec<TextbookCatalogPath>) -> Result<TextbookCatalog> {
    ensure!(
        !paths.is_empty(),
        "教材页面没有返回可用列表数据，请确认登录账号有教材查看权限"
    );
    let catalog = TextbookCatalog {
        synced_at: now(),
        paths,
    };
    ensure!(
        serde_json::to_vec(&catalog)?.len() as u64 <= MAX_JSON_RESPONSE_BYTES,
        "同步得到的教材目录超过本机可读取大小"
    );
    write_json(&catalog_path(store), &catalog).context("无法保存教材目录缓存")?;
    Ok(catalog)
}

fn catalog_path(store: &Store) -> PathBuf {
    store.root.join(CATALOG_FILE)
}
