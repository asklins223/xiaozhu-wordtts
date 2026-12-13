use std::time::Instant;

use gpui::{
    AnyElement, BoxShadow, ColorExt, Context, Div, FontWeight, Pixels, Point, Window, div, img,
    point, prelude::*, px, rgb_to_hsla,
};

use super::check::INSTALLED_VERSION;
use super::{
    BootProgress, LOGO_TRAVEL, LaunchIssue, LaunchState, PAGE_REVEAL, UpdateState, elapsed,
    installer_hint, lerp,
};
use crate::components::material::{Surface, backdrop, surface};
use crate::components::motion::{ease_in_out, ease_out, translated};
use crate::components::timeline::progress_track;
use crate::components::{Palette, Tone, caption};
use crate::view::{TITLE_LOGO_SIZE, title_bar_drag, title_logo_center};
use crate::{CloseWindow, Desktop, TabNext, TabPrevious, tray};

const HERO_LOGO_SIZE: f32 = 96.;

impl Desktop {
    pub(crate) fn startup_view(
        &mut self,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now = Instant::now();
        let reduced = self.appearance.reduced_motion;
        let size = window.viewport_size();
        let center = point(size.width / 2., size.height / 2. - px(54.));
        let mut shell = div()
            .id("wordtts-startup")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_color(palette.ink)
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| {
                if matches!(
                    this.startup.0,
                    LaunchState::Issue {
                        issue: LaunchIssue::RequiredUpdate(_),
                        ..
                    }
                ) {
                    cx.quit();
                } else {
                    tray::close_window(window);
                }
            }))
            .on_action(cx.listener(|this, _: &TabNext, window, cx| {
                this.keyboard_focus = true;
                window.focus_next(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &TabPrevious, window, cx| {
                this.keyboard_focus = true;
                window.focus_prev(cx);
                cx.notify();
            }))
            .child(backdrop(
                palette,
                crate::window_shape::corner_radius(window),
            ));
        match &self.startup.0 {
            LaunchState::Loading(progress) => {
                let value = progress.value(now, reduced);
                if (value - progress.phase.fraction()).abs() > 0.001 {
                    window.request_animation_frame();
                }
                shell = shell
                    .child(self.startup_title_bar(false, 0., true, window, palette))
                    .child(splash_caption(center, *progress, value, 1., palette))
                    .child(self.floating_logo(center, HERO_LOGO_SIZE, 1., 1., palette));
            }
            LaunchState::Landing {
                progress, started, ..
            } => {
                let duration = if reduced { PAGE_REVEAL } else { LOGO_TRAVEL };
                let time = elapsed(now, started.unwrap_or(now), duration);
                let fade = 1. - ease_out(time * 2.7);
                let top_alpha = if reduced {
                    time
                } else {
                    ((time - 0.72) / 0.28).clamp(0., 1.)
                };
                let value = progress.value(now, reduced);
                let logo = if reduced {
                    self.floating_logo(center, HERO_LOGO_SIZE, 1. - time, 0., palette)
                } else {
                    let eased = ease_in_out(time);
                    let position = logo_route(center, title_logo_center(), eased);
                    self.floating_logo(
                        position,
                        lerp(HERO_LOGO_SIZE, TITLE_LOGO_SIZE, eased),
                        1.,
                        fade,
                        palette,
                    )
                };
                shell = shell
                    .child(self.startup_title_bar(reduced, top_alpha, true, window, palette))
                    .child(splash_caption(center, *progress, value, fade, palette))
                    .child(logo);
            }
            LaunchState::Issue { issue, opened } => {
                let content = IssueContent::from(issue);
                let required = content.required;
                let time = elapsed(now, *opened, PAGE_REVEAL);
                if time < 1. {
                    window.request_animation_frame();
                }
                shell = shell.child(self.startup_title_bar(true, 1., !required, window, palette));
                if required {
                    shell = shell.child(div().absolute().inset_0().bg(palette.scrim));
                }
                shell =
                    shell.child(self.launch_issue(content, ease_out(time), reduced, palette, cx));
            }
            LaunchState::Ready => {}
        }
        shell.into_any_element()
    }

    fn startup_title_bar(
        &self,
        icon_visible: bool,
        opacity: f32,
        show_controls: bool,
        window: &Window,
        palette: Palette,
    ) -> Div {
        crate::view::title_bar_base()
            .child(self.title_bar_brand(icon_visible).opacity(opacity))
            .child(title_bar_drag(div().flex_1().h_full()))
            .children(
                show_controls
                    .then(|| crate::view::window_controls(window, palette))
                    .flatten(),
            )
    }

    fn floating_logo(
        &self,
        center: Point<Pixels>,
        size: f32,
        opacity: f32,
        halo: f32,
        palette: Palette,
    ) -> Div {
        let shape = px(size * 0.26);
        let radius = px(size);
        let left = center.x - radius / 2.;
        let top = center.y - radius / 2.;
        div()
            .absolute()
            .left(left)
            .top(top)
            .size(radius)
            .rounded(shape)
            .opacity(opacity)
            .when(halo > 0., |logo| {
                logo.shadow(vec![
                    BoxShadow {
                        color: rgb_to_hsla(palette.blue.opacity(0.25 * halo)),
                        offset: point(px(0.), px(10.)),
                        blur_radius: px(46.),
                        spread_radius: px(5.),
                        inset: false,
                    },
                    BoxShadow {
                        color: rgb_to_hsla(palette.shadow.opacity(halo)),
                        offset: point(px(0.), px(8.)),
                        blur_radius: px(15.),
                        spread_radius: px(0.),
                        inset: false,
                    },
                ])
            })
            .children(
                self.brand
                    .clone()
                    .map(|image| img(image).size_full().rounded(shape)),
            )
    }

    fn launch_issue(
        &mut self,
        content: IssueContent,
        opacity: f32,
        reduced: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let downloading = matches!(self.update_state, UpdateState::Downloading);
        let primary = if content.install {
            self.control(
                "startup-download",
                self.update_state.action_label(),
                Tone::Primary,
                !downloading,
                palette,
                cx,
                |this, _, cx| this.advance_update(cx),
            )
        } else if let Some(url) = content.download.clone() {
            self.control(
                "startup-download-installer",
                "下载安装包",
                Tone::Primary,
                true,
                palette,
                cx,
                move |_, _, _| crate::startup::open_external(&url),
            )
        } else {
            self.control(
                "startup-retry",
                "重新检查",
                Tone::Primary,
                true,
                palette,
                cx,
                |this, window, cx| {
                    window.focus(&this.focus, cx);
                    this.start_launch(cx);
                },
            )
        };
        let quit = self.control(
            "startup-quit",
            "退出",
            Tone::Quiet,
            true,
            palette,
            cx,
            |_, _, cx| cx.quit(),
        );
        let logo = self
            .brand
            .clone()
            .filter(|_| content.required)
            .map(|image| img(image).size(px(48.)).rounded(px(12.)));
        let panel = if content.required {
            surface(Surface::Sheet, palette).p(px(26.))
        } else {
            div()
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .px(px(30.))
            .pb(px(60.))
            .child(translated(
                panel
                    .w_full()
                    .max_w(px(474.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .opacity(opacity)
                    .children(logo)
                    .child(
                        div()
                            .text_size(px(if content.required { 23. } else { 31. }))
                            .line_height(px(if content.required { 31. } else { 38. }))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(content.title),
                    )
                    .child(
                        div()
                            .text_size(px(15.))
                            .line_height(px(23.))
                            .text_color(palette.muted)
                            .child(content.body),
                    )
                    .children(content.detail.map(|detail| {
                        div()
                            .id("startup-detail")
                            .max_h(px(132.))
                            .overflow_y_scroll()
                            .rounded(px(12.))
                            .bg(palette.material())
                            .px(px(14.))
                            .py(px(10.))
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .text_color(palette.muted)
                            .child(detail)
                    }))
                    .children(match (&self.update_state, content.install) {
                        (UpdateState::Failed(error), true) => Some(caption(error, palette.error)),
                        (UpdateState::Downloaded { release, error }, true) => Some(match error {
                            Some(error) => caption(error, palette.error),
                            None => caption(
                                format!("v{} 已下载，重启后安装。", release.Version),
                                palette.ink,
                            ),
                        }),
                        _ => None,
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.))
                            .pt(px(10.))
                            .child(primary.rounded_full().px(px(19.)))
                            .child(quit.rounded_full()),
                    ),
                point(px(0.), px(if reduced { 0. } else { 12. * (1. - opacity) })),
            ))
    }
}

struct IssueContent {
    title: &'static str,
    body: String,
    detail: Option<String>,
    install: bool,
    download: Option<String>,
    required: bool,
}

impl From<&LaunchIssue> for IssueContent {
    fn from(issue: &LaunchIssue) -> Self {
        let (title, body, detail) = match issue {
            LaunchIssue::Resources => (
                "界面资源未能载入",
                "请重新检查。若仍无法启动，请重新安装应用。".to_owned(),
                None,
            ),
            LaunchIssue::Key => ("启动失败", "请检查网络连接后重试。".to_owned(), None),
            LaunchIssue::IncompatibleBackend => (
                "其他版本的后端仍在运行",
                "请等任务结束后，退出其他版本的 WordTTS。若后台仍有 wordtts-server 进程，请结束该进程，再点「重新检查」。".to_owned(),
                None,
            ),
            LaunchIssue::Backend => (
                "后端连接失败",
                "请确认应用安装完整，然后重新连接。".to_owned(),
                None,
            ),
            LaunchIssue::RequiredUpdate(update) => {
                let (body, install, download) = if update.installable {
                    (
                        format!(
                            "当前版本 {INSTALLED_VERSION}。请下载并安装 {} 后继续。",
                            update.version
                        ),
                        true,
                        None,
                    )
                } else if let Some(url) = &update.download {
                    (
                        format!(
                            "当前版本 {INSTALLED_VERSION}。请下载并安装 {} 后继续。{}",
                            update.version,
                            installer_hint()
                        ),
                        false,
                        Some(url.clone()),
                    )
                } else {
                    (
                        format!(
                            "需要更新到 {}。当前设备的更新包暂不可用，请退出后稍后重试。",
                            update.version
                        ),
                        false,
                        None,
                    )
                };
                return Self {
                    title: "需要更新 WordTTS",
                    body,
                    detail: (!update.message.is_empty()).then(|| update.message.clone()),
                    install,
                    download,
                    required: true,
                };
            }
        };
        Self {
            title,
            body,
            detail,
            install: false,
            download: None,
            required: false,
        }
    }
}

fn splash_caption(
    center: Point<Pixels>,
    progress: BootProgress,
    value: f32,
    opacity: f32,
    palette: Palette,
) -> Div {
    let width = px(232.);
    div()
        .absolute()
        .left(center.x - width / 2.)
        .top(center.y + px(72.))
        .w(width)
        .flex()
        .flex_col()
        .items_center()
        .gap(px(17.))
        .opacity(opacity)
        .child(
            div()
                .text_size(px(23.))
                .line_height(px(29.))
                .font_weight(FontWeight::SEMIBOLD)
                .child("小猪 WordTTS"),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(progress_track(value, palette))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .justify_between()
                        .child(caption(progress.phase.label(), palette.muted).text_size(px(12.)))
                        .child(
                            caption(format!("{}%", (value * 100.).round() as u8), palette.muted)
                                .text_size(px(12.)),
                        ),
                ),
        )
}

fn logo_route(from: Point<Pixels>, to: Point<Pixels>, time: f32) -> Point<Pixels> {
    let travel = from - to;
    let lift = px(65.).min(travel.y * 0.27);
    let first = point(from.x - travel.x * 0.12, from.y - travel.y * 0.64);
    let second = point(to.x + travel.x * 0.34, to.y + lift);
    let a = from + (first - from) * time;
    let b = first + (second - first) * time;
    let c = second + (to - second) * time;
    let d = a + (b - a) * time;
    let e = b + (c - b) * time;
    d + (e - d) * time
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_follows_an_arc_and_lands_in_the_titlebar() {
        let start = point(px(530.), px(309.));
        let end = title_logo_center();
        assert_eq!(logo_route(start, end, 0.), start);
        assert_eq!(logo_route(start, end, 1.), end);
        let middle = logo_route(start, end, 0.5);
        let line_y = end.y + (start.y - end.y) * ((middle.x - end.x) / (start.x - end.x));
        assert!(middle.y < line_y - px(20.));
    }
}
