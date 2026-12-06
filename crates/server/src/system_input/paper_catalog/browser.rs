//! 模板管理页两个页签的分页读取：只点击页签和下一页，观察平台自己发出
//! 的 GET 列表响应；题型模板与试卷模板共用一套分页收集器。

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;
use tungstenite::http::Uri;

use super::super::textbook_catalog::browser::{
    ListCollection, ListRoute, Relogin, Shell, api_uri, reload_and_wait,
};
use crate::browser::{Browser, Page, text_control};

const QUESTION_TYPE_TEMPLATE_PAGE_PATH: &str = "/admin-api/system/question-type-template/page";
const QUESTION_TYPE_LIBRARY_PAGE_PATH: &str =
    "/admin-api/system/paper-template/question-type-library/page";
const PAPER_TEMPLATE_PAGE_PATH: &str = "/admin-api/system/paper-template/page";
const FALLBACK_PATH_PREFIX: &str = "/admin-api/system/";
const TAB_TIMEOUT: Duration = Duration::from_secs(5);

const TEMPLATE_SHELL: Shell<'static> = Shell {
    route: "#/resource/template",
    markers: &["题型模板管理", "试卷模板管理"],
    title: "模板管理",
};

/// 模板管理的两个页签；已知接口路径优先，未知的模板列表接口归到当前页签。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TemplateList {
    QuestionType,
    Paper,
}

impl TemplateList {
    fn tab_label(self) -> &'static str {
        match self {
            Self::QuestionType => "题型模板管理",
            Self::Paper => "试卷模板管理",
        }
    }
}

impl ListRoute for TemplateList {
    fn observes(url: &str, api_origin: &Uri) -> bool {
        api_uri(url, api_origin).is_some_and(|uri| is_template_list_path(uri.path()))
    }

    fn route(url: &str, api_origin: &Uri, active: Self) -> Option<Self> {
        let uri = api_uri(url, api_origin)?;
        Some(match uri.path() {
            QUESTION_TYPE_TEMPLATE_PAGE_PATH | QUESTION_TYPE_LIBRARY_PAGE_PATH => {
                Self::QuestionType
            }
            PAPER_TEMPLATE_PAGE_PATH => Self::Paper,
            _ => active,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::QuestionType => "题型模板列表",
            Self::Paper => "试卷模板列表",
        }
    }

    fn reopen(page: &mut Page<'_>, page_url: &str, login_timeout: Duration) -> Result<()> {
        reload_and_wait(page, page_url, &TEMPLATE_SHELL, login_timeout)
    }
}

fn is_template_list_path(path: &str) -> bool {
    if matches!(
        path,
        QUESTION_TYPE_TEMPLATE_PAGE_PATH
            | QUESTION_TYPE_LIBRARY_PAGE_PATH
            | PAPER_TEMPLATE_PAGE_PATH
    ) {
        return true;
    }
    let key = path.to_ascii_lowercase();
    key.starts_with(FALLBACK_PATH_PREFIX) && key.contains("template") && key.ends_with("/page")
}

pub(super) struct TemplateRows {
    pub(super) question_types: Vec<Value>,
    pub(super) papers: Vec<Value>,
}

pub(super) fn collect_rows(
    profile: &Path,
    page_url: &str,
    api_origin: &str,
    login_timeout: Duration,
    response_timeout: Duration,
    check: Option<&dyn Fn() -> Result<()>>,
) -> Result<TemplateRows> {
    let mut browser = Browser::open(profile, page_url)?;
    let collected = (|| {
        let mut page = browser.page();
        page.set_control(check);
        reload_and_wait(&mut page, page_url, &TEMPLATE_SHELL, login_timeout)?;
        open_tab(&mut page, TemplateList::QuestionType)?;
        let question_types = collect_list(
            &mut page,
            page_url,
            api_origin,
            TemplateList::QuestionType,
            response_timeout,
        )?;
        open_tab(&mut page, TemplateList::Paper)?;
        let papers = collect_list(
            &mut page,
            page_url,
            api_origin,
            TemplateList::Paper,
            response_timeout,
        )?;
        Ok(TemplateRows {
            question_types,
            papers,
        })
    })();
    let _ = browser.close();
    collected
}

fn collect_list(
    page: &mut Page<'_>,
    page_url: &str,
    api_origin: &str,
    kind: TemplateList,
    response_timeout: Duration,
) -> Result<Vec<Value>> {
    // 页签切换到重载会丢失，登录失效直接失败，由用户重试同步。
    let mut collection = ListCollection::new(
        kind,
        api_origin,
        page_url,
        response_timeout,
        Relogin::Denied,
    )?;
    collection.wait_for_first_page(page)?;
    collection.collect(page, response_timeout)
}

fn open_tab(page: &mut Page<'_>, kind: TemplateList) -> Result<()> {
    let label = kind.tab_label();
    page.wait_for_text_timeout(label, TAB_TIMEOUT)
        .with_context(|| format!("模板管理页面缺少{label}"))?;
    let wanted = serde_json::to_string(label)?;
    let fallback = text_control(label)?;
    let expression = format!(
        r#"(() => {{
            const tabs = document.querySelectorAll('.topContent .selectBtnNormal,.el-tabs__item');
            return Array.from(tabs).find(el => el.getClientRects().length > 0
                && getComputedStyle(el).visibility === 'visible'
                && el.innerText.replace(/\s+/g, '') === {wanted}) || ({fallback});
        }})()"#
    );
    super::super::pacing::before_read(page)?;
    page.click_expression(&expression)
        .with_context(|| format!("无法点击{label}页签"))
}
