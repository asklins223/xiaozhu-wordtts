//! 将 CDP 的操作坐标投影为可穿透的页面指针；底部控制状态标识由原生窗口负责。

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

/// 指针宿主的定位属性；页面里只此一个节点，更新只改它的内联样式。
const POINTER_ATTRIBUTE: &str = "data-wordtts-pointer";
const POINTER_WIDTH: u32 = 18;
const POINTER_HEIGHT: u32 = 22;
/// 为描边和柔光预留透明边距。
const POINTER_MARGIN: u32 = 10;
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
            "contain: layout style paint;"
        ),
        width = POINTER_HOST_WIDTH,
        height = POINTER_HOST_HEIGHT,
    )
}

const REMOVE_EXPRESSION: &str = r#"(() => {
    document.querySelector('[data-wordtts-pointer]')?.remove();
    return true;
})()"#;

const HIDE_EXPRESSION: &str = r#"(() => {
    const el = document.querySelector('[data-wordtts-pointer]');
    if (el) {
        el.wordttsResetClick?.();
        el.style.setProperty('display', 'none', 'important');
    }
    return true;
})()"#;

#[derive(Default)]
pub(super) struct PagePointer {
    script: Option<String>,
    degraded: bool,
    cleanup_needed: bool,
    reduced_motion: bool,
}

pub(super) trait PointerHost {
    fn cdp(&mut self, method: &str, params: Value) -> Result<Value>;
}

impl PagePointer {
    pub(super) fn set_reduced_motion(&mut self, host: &mut dyn PointerHost, reduced: bool) {
        if self.reduced_motion != reduced {
            self.remove(host);
            self.reduced_motion = reduced;
        }
    }

    pub(super) fn move_to(&mut self, host: &mut dyn PointerHost, x: f64, y: f64) -> bool {
        position_expression(x, y, false).is_some_and(|expression| self.update(host, &expression))
    }

    pub(super) fn click_at(&mut self, host: &mut dyn PointerHost, x: f64, y: f64) -> bool {
        position_expression(x, y, true).is_some_and(|expression| self.update(host, &expression))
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
            let source = install_script(self.reduced_motion);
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
        Ok(evaluate(host, &install_script(self.reduced_motion))? && evaluate(host, expression)?)
    }
}

fn install_script(reduced_motion: bool) -> String {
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
                return {{ host, root }};
            }};
            const create = () => {{
                if (!document.body) return false;
                const pointer = mount('{pointer_attribute}', '{pointer_css}', '{pointer_markup}');
                const ring = pointer.root.querySelector('.click-ring');
                let flash;
                pointer.host.wordttsResetClick = () => flash?.cancel();
                pointer.host.wordttsClick = () => {{
                    flash?.cancel();
                    const still = {reduced_motion} || matchMedia('(prefers-reduced-motion: reduce)').matches;
                    flash = ring.animate([
                        {{ opacity: 0.75, transform: still ? 'scale(1)' : 'scale(0.72)' }},
                        {{ opacity: 0, transform: 'scale(1)' }}
                    ], {{ duration: 150, easing: 'cubic-bezier(0.23, 1, 0.32, 1)' }});
                }};
                return true;
            }};
            if (create()) return true;
            document.addEventListener('DOMContentLoaded', create, {{ once: true }});
            return false;
        }})()"#,
        pointer_attribute = POINTER_ATTRIBUTE,
        pointer_css = pointer_css,
        pointer_markup = arrow,
    )
}

fn arrow_svg() -> String {
    format!(
        r##"<span class="click-ring" style="position: absolute; left: {ring_inset}px; top: {ring_inset}px; box-sizing: border-box; width: 18px; height: 18px; border: 1.5px solid #68ADFF; border-radius: 50%; opacity: 0; pointer-events: none;"></span><svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" aria-hidden="true" style="position: absolute; left: {margin}px; top: {margin}px; display: block; overflow: visible; pointer-events: none; filter: drop-shadow(0 0 3px rgba(9, 106, 255, 0.60));"><path d="{arrow}" fill="#096AFF" stroke="#F8FBFF" stroke-width="1.2" stroke-linejoin="round"/></svg>"##,
        width = POINTER_WIDTH,
        height = POINTER_HEIGHT,
        margin = POINTER_MARGIN,
        ring_inset = POINTER_MARGIN - 9,
        arrow = ARROW_PATH,
    )
}

fn position_expression(x: f64, y: f64, clicked: bool) -> Option<String> {
    // 宿主四周预留了 POINTER_MARGIN，尖端在宿主内的 `(margin, margin)`。
    let x = css_number(x - f64::from(POINTER_MARGIN))?;
    let y = css_number(y - f64::from(POINTER_MARGIN))?;
    let flash = if clicked { "el.wordttsClick?.();" } else { "" };
    Some(format!(
        r#"(() => {{
            const el = document.querySelector('[{POINTER_ATTRIBUTE}]');
            if (!el) return false;
            el.style.setProperty('display', 'block', 'important');
            el.style.setProperty('transform', 'translate3d({x}px, {y}px, 0)', 'important');
            {flash}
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
