//! 教材目录同步：观察可见浏览器发出的只读列表响应，把平台目录整理成
//! 版本→学段→年级→册别→单元→课时路径并缓存到本机。
//!
//! 页面只做导航和翻页点击，目录行只来自平台自己发出的 GET 列表响应；
//! 同步成功后才替换缓存，失败时保留原有缓存。浏览器只在手动同步
//! 或自动录入需要更新目录时打开。

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use wordtts_protocol::{
    CatalogSync, MAX_JSON_RESPONSE_BYTES, TextbookCatalog, TextbookCatalogPath,
};

use crate::browser::Browser;
use crate::store::{Store, now, read_json, write_json};

pub(super) mod browser;
mod source;
pub(crate) mod titles;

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

pub(crate) fn titles_need_sync(store: &Store) -> bool {
    !titles::is_recent(&store.root)
}

/// 打开可见浏览器读取平台列表，成功后替换缓存。
pub(crate) fn sync(store: &Store, check: Option<&dyn Fn() -> Result<()>>) -> Result<CatalogSync> {
    let title_page = (check.is_none() || !titles::is_recent(&store.root))
        .then_some(super::textbook::TEXTBOOK_LIST);
    sync_with(
        store,
        PLATFORM_URL,
        API_ORIGIN,
        title_page,
        LOGIN_TIMEOUT,
        RESPONSE_TIMEOUT,
        check,
    )
}

fn sync_with(
    store: &Store,
    page_url: &str,
    api_origin: &str,
    title_page: Option<&str>,
    login_timeout: Duration,
    response_timeout: Duration,
    check: Option<&dyn Fn() -> Result<()>>,
) -> Result<CatalogSync> {
    let mut browser = Browser::open(&store.root.join("browser-profile"), page_url)?;
    let result = (|| {
        let mut page = browser.page();
        page.set_control(check);
        let rows = browser::collect_rows(
            &mut page,
            page_url,
            api_origin,
            login_timeout,
            response_timeout,
        )?;
        page.check_control()?;
        publish(
            store,
            source::normalize(&rows)?,
            source::all_off_shelf(&rows),
        )?;
        let Some(title_page) = title_page else {
            return Ok(CatalogSync::Ready);
        };
        let titles = browser::collect_titles(&mut page, title_page, api_origin, response_timeout);
        page.check_control()?;
        Ok(
            match titles.and_then(|rows| titles::publish_rows(&store.root, rows)) {
                Ok(_) => CatalogSync::Ready,
                Err(error) => CatalogSync::ReadyWithWarning {
                    message: format!("教材目录已更新，课名暂未同步（{error}）"),
                },
            },
        )
    })();
    let _ = browser.close();
    result
}

fn publish(
    store: &Store,
    paths: Vec<TextbookCatalogPath>,
    all_off_shelf: bool,
) -> Result<TextbookCatalog> {
    ensure!(
        !paths.is_empty() || all_off_shelf,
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
