//! 将自动化点击坐标投影为页面上的亮蓝指针。导航时以隐藏状态重新挂载，
//! 置于可穿透的独立样式层。边缘光可独立启用，控制权交回时两者一并隐藏。

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

/// 指针宿主的定位属性；页面里只此一个节点，更新只改它的内联样式。
const POINTER_ATTRIBUTE: &str = "data-wordtts-pointer";
/// 页面边缘光的宿主属性；与指针分开，避免边缘光裁切指针的柔光。
const OUTLINE_ATTRIBUTE: &str = "data-wordtts-outline";
const POINTER_WIDTH: u32 = 18;
const POINTER_HEIGHT: u32 = 22;
/// 为描边和柔光预留透明边距。
const POINTER_MARGIN: u32 = 6;
const POINTER_HOST_WIDTH: u32 = POINTER_WIDTH + 2 * POINTER_MARGIN;
const POINTER_HOST_HEIGHT: u32 = POINTER_HEIGHT + 2 * POINTER_MARGIN;
const MAX_COORDINATE: f64 = 1_000_000.0;

/// 尖端的路径坐标始终与点击原点重合。
const ARROW_PATH: &str =
    "M0 0 L15.65 5.72 Q17.45 6.38 15.75 7.26 L9.86 10.30 L7.25 17.10 Q6.58 18.85 5.90 17.06 Z";

fn host_css() -> String {
    format!(
        concat!(
            "all: initial; ",
            "position: fixed !important; ",
            "top: 0 !important; left: 0 !important; ",
            "width: {width}px !important; height: {height}px !important; ",
            "display: none !important; ",
            "pointer-events: none !important; ",
            "user-select: none !important; -webkit-user-select: none !important; ",
            "margin: 0 !important; padding: 0 !important; border: 0 !important; ",
            "background: transparent !important; ",
            "z-index: 2147483647 !important; ",
            "transform: translate3d(-40px, -40px, 0) !important; ",
            "will-change: transform; contain: layout style paint;"
        ),
        width = POINTER_HOST_WIDTH,
        height = POINTER_HOST_HEIGHT,
    )
}

const OUTLINE_CSS: &str = concat!(
    "all: initial; ",
    "position: fixed !important; ",
    "inset: 0 !important; ",
    "display: none !important; ",
    "pointer-events: none !important; ",
    "user-select: none !important; -webkit-user-select: none !important; ",
    "margin: 0 !important; padding: 0 !important; border: 0 !important; ",
    "background: transparent !important; ",
    "z-index: 2147483646 !important; ",
    "contain: layout style paint;"
);

/// 视口边缘的单圈柔光：1.5px 实线核心 + 10px 内阴影衰减，透明区域不遮正文。
/// 内层显式 `pointer-events: none`：`all: initial` 会把继承来的穿透重置回 `auto`。
const OUTLINE_MARKUP: &str = r##"<div style="all: initial; position: absolute; inset: 0; pointer-events: none; box-shadow: inset 0 0 0 1.5px rgba(9, 106, 255, 0.6), inset 0 0 10px 1px rgba(9, 106, 255, 0.3);"></div>"##;

const REMOVE_EXPRESSION: &str = r#"(() => {
    for (const attribute of ['data-wordtts-pointer', 'data-wordtts-outline']) {
        const el = document.querySelector('[' + attribute + ']');
        if (el) el.remove();
    }
    return true;
})()"#;

const SHOW_OUTLINE_EXPRESSION: &str = r#"(() => {
    const edge = document.querySelector('[data-wordtts-outline]');
    if (!edge) return false;
    edge.style.setProperty('display', 'block', 'important');
    return true;
})()"#;

const HIDE_EXPRESSION: &str = r#"(() => {
    for (const el of document.querySelectorAll('[data-wordtts-pointer], [data-wordtts-outline]')) {
        el.style.setProperty('display', 'none', 'important');
    }
    return true;
})()"#;

#[derive(Default)]
pub(super) struct PagePointer {
    script: Option<String>,
    degraded: bool,
    cleanup_needed: bool,
}

pub(super) trait PointerHost {
    fn cdp(&mut self, method: &str, params: Value) -> Result<Value>;
}

impl PagePointer {
    pub(super) fn move_to(
        &mut self,
        host: &mut dyn PointerHost,
        x: f64,
        y: f64,
        outline: bool,
    ) -> bool {
        position_expression(x, y, outline).is_some_and(|expression| self.update(host, &expression))
    }

    pub(super) fn show_outline(&mut self, host: &mut dyn PointerHost) -> bool {
        self.update(host, SHOW_OUTLINE_EXPRESSION)
    }

    /// 交还控制权时仍尝试隐藏已挂载标记，即使绘制已降级。
    pub(super) fn hide(&self, host: &mut dyn PointerHost) -> bool {
        self.script.is_some() && evaluate(host, HIDE_EXPRESSION).unwrap_or(false)
    }

    pub(super) fn remove(&mut self, host: &mut dyn PointerHost) -> bool {
        if let Some(identifier) = self.script.as_ref()
            && host
                .cdp(
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier": identifier}),
                )
                .is_ok()
        {
            self.script = None;
        }
        if self.cleanup_needed && evaluate(host, REMOVE_EXPRESSION).unwrap_or(false) {
            self.cleanup_needed = false;
        }
        self.degraded = false;
        self.script.is_none() && !self.cleanup_needed
    }

    fn update(&mut self, host: &mut dyn PointerHost, expression: &str) -> bool {
        if self.degraded {
            return false;
        }
        match self.apply(host, expression) {
            Ok(applied) => applied,
            Err(_) => {
                self.degraded = true;
                false
            }
        }
    }

    fn apply(&mut self, host: &mut dyn PointerHost, expression: &str) -> Result<bool> {
        if self.script.is_none() {
            let source = install_script();
            let registered = host.cdp(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source": source}),
            )?;
            let identifier = registered["identifier"]
                .as_str()
                .filter(|identifier| !identifier.is_empty())
                .context("浏览器未返回反馈脚本标识")?;
            self.script = Some(identifier.to_owned());
            self.cleanup_needed = true;
            return Ok(evaluate(host, &source)? && evaluate(host, expression)?);
        }
        if evaluate(host, expression)? {
            return Ok(true);
        }
        // 页面删除了标记，或导航后尚未完成挂载。
        Ok(evaluate(host, &install_script())? && evaluate(host, expression)?)
    }
}

fn install_script() -> String {
    let arrow = arrow_svg();
    let pointer_css = host_css();
    format!(
        r#"(() => {{
            if (self !== self.top) return false;
            const mount = (attribute, css, markup) => {{
                const previous = document.querySelector('[' + attribute + ']');
                if (previous) previous.remove();
                const host = document.createElement('div');
                host.setAttribute(attribute, '');
                host.setAttribute('aria-hidden', 'true');
                host.style.cssText = css;
                const root = host.attachShadow({{ mode: 'closed' }});
                root.innerHTML = markup;
                document.body.appendChild(host);
            }};
            const create = () => {{
                if (!document.body) return false;
                mount('{pointer_attribute}', '{pointer_css}', '{pointer_markup}');
                mount('{outline_attribute}', '{outline_css}', '{outline_markup}');
                return true;
            }};
            if (create()) return true;
            document.addEventListener('DOMContentLoaded', create, {{ once: true }});
            return false;
        }})()"#,
        pointer_attribute = POINTER_ATTRIBUTE,
        pointer_css = pointer_css,
        pointer_markup = arrow,
        outline_attribute = OUTLINE_ATTRIBUTE,
        outline_css = OUTLINE_CSS,
        outline_markup = OUTLINE_MARKUP,
    )
}

fn arrow_svg() -> String {
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" aria-hidden="true" style="position: absolute; left: {margin}px; top: {margin}px; display: block; overflow: visible; pointer-events: none; filter: drop-shadow(0 0 3px rgba(9, 106, 255, 0.60));"><path d="{arrow}" fill="#096AFF" stroke="#F8FBFF" stroke-width="1.2" stroke-linejoin="round"/></svg>"##,
        width = POINTER_WIDTH,
        height = POINTER_HEIGHT,
        margin = POINTER_MARGIN,
        arrow = ARROW_PATH,
    )
}

fn position_expression(x: f64, y: f64, outline: bool) -> Option<String> {
    // 宿主四周预留了 POINTER_MARGIN，尖端在宿主内的 `(margin, margin)`。
    let x = css_number(x - f64::from(POINTER_MARGIN))?;
    let y = css_number(y - f64::from(POINTER_MARGIN))?;
    let display = if outline { "block" } else { "none" };
    Some(format!(
        r#"(() => {{
            const el = document.querySelector('[{POINTER_ATTRIBUTE}]');
            const edge = document.querySelector('[{OUTLINE_ATTRIBUTE}]');
            if (!el || !edge) return false;
            edge.style.setProperty('display', '{display}', 'important');
            el.style.setProperty('display', 'block', 'important');
            el.style.setProperty('transform', 'translate3d({x}px, {y}px, 0)', 'important');
            return true;
        }})()"#
    ))
}

fn css_number(value: f64) -> Option<String> {
    (value.is_finite() && value.abs() <= MAX_COORDINATE).then(|| format!("{value}"))
}

fn evaluate(host: &mut dyn PointerHost, expression: &str) -> Result<bool> {
    let response = host.cdp(
        "Runtime.evaluate",
        json!({"expression": expression, "returnByValue": true}),
    )?;
    ensure!(
        response.get("exceptionDetails").is_none(),
        "页面反馈脚本执行失败"
    );
    Ok(response["result"]["value"].as_bool() == Some(true))
}

#[cfg(test)]
#[path = "feedback/tests.rs"]
mod tests;
