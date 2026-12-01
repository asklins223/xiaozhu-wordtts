use gpui::{Context, Div, div, prelude::*, px};
use wordtts_protocol::SpeechLoginChallenge;

use crate::components::{Palette, Tone, caption};
use crate::{Desktop, Overlay};

impl Desktop {
    /// 登录在可见浏览器内完成；收到挑战只提示，收到空值（登录成功或任务结束）自动收起。
    pub(crate) fn receive_speech_login(&mut self, next: Option<SpeechLoginChallenge>) {
        let Some(next) = next else {
            self.speech_login = None;
            self.speech_login_dismissed = None;
            if self.overlay == Some(Overlay::SpeechLogin) {
                self.overlay = None;
                self.focus_after_render = Some("generation-stop");
            }
            return;
        };
        if self
            .speech_login
            .as_ref()
            .is_none_or(|current| current.id != next.id)
        {
            self.speech_login_dismissed = None;
            self.focus_after_render = Some("speech-login-close");
        }
        self.speech_login = Some(next);
        // 不抢占用户正在用的设置/历史等弹层；当前没有弹层时才自动展开，
        // 收起其它弹层后的下一轮轮询会再把它带出来。
        if self.speech_login_dismissed.is_none()
            && self.overlay.is_none()
            && self.focus_after_render != Some("speech-login-close")
        {
            self.overlay = Some(Overlay::SpeechLogin);
            self.focus_after_render = Some("speech-login-close");
        }
    }

    /// 关闭提示只收起面板，不打断浏览器里的登录和后台生成。
    pub(super) fn dismiss_speech_login(&mut self, cx: &mut Context<Self>) {
        self.speech_login_dismissed = self.speech_login.as_ref().map(|login| login.id);
        if self.overlay == Some(Overlay::SpeechLogin) {
            self.overlay = None;
            self.focus_after_render = Some("generation-stop");
        }
        cx.notify();
    }

    pub(super) fn speech_login_panel(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let close = self.control(
            "speech-login-close",
            "关闭",
            Tone::Primary,
            true,
            palette,
            cx,
            |this, window, cx| this.dismiss_overlay(window, cx),
        );
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(caption(
                "请在浏览器中登录讯飞账号，登录完成后会自动继续生成。",
                palette.muted,
            ))
            .child(div().flex().justify_end().child(close))
    }
}
