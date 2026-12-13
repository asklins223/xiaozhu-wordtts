use std::sync::Arc;

use gpui::{
    AppContext, BoxShadow, Context, Div, FontWeight, Pixels, Render, RenderImage, Rgba, Stateful,
    Window, WindowControlArea, div, img, linear_color_stop, linear_gradient, point, prelude::*, px,
    rgb, rgb_to_hsla,
};

use super::removal::{RemovalStep, RemovalWizard};
use super::{Cancel, InstallOptions, Step, TabNext, TabPrevious, Wizard};

const INK: u32 = 0x183652;
const MUTED: u32 = 0x435e76;
const ACCENT: u32 = 0x1b6899;
const SKY: u32 = 0x8acdf7;
const PAPER: u32 = 0xfafdff;
const FIELD: u32 = 0xedf6fc;
const LINE: u32 = 0xc9deef;
const HEADER_HEIGHT: f32 = 88.;
const CONTENT_INSET: f32 = 43.;

impl Render for Wizard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(next) = self.focus_next.take() {
            let focus = self.focus[next].clone();
            window.on_next_frame(move |window, cx| window.focus(&focus, cx));
        }
        let radius = crate::window_shape::corner_radius(window);
        wizard_root(cx, Self::cancel, radius)
            .child(title_bar(
                &self.brand,
                "安装向导",
                self.step != Step::Installing,
                Self::cancel,
                radius,
                cx,
            ))
            .child(self.page(cx))
            .child(self.footer(radius, cx))
    }
}

type WizardAction<T> = fn(&mut T, &mut Window, &mut Context<T>);

fn wizard_root<T: 'static>(
    cx: &mut Context<T>,
    dismiss: WizardAction<T>,
    radius: Pixels,
) -> Stateful<Div> {
    div()
        .id("setup")
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(radius)
        .bg(rgb(PAPER))
        .text_color(rgb(INK))
        .text_size(px(14.))
        .on_action(cx.listener(|_, _: &TabNext, window, cx| window.focus_next(cx)))
        .on_action(cx.listener(|_, _: &TabPrevious, window, cx| window.focus_prev(cx)))
        .on_action(cx.listener(move |this, _: &Cancel, window, cx| dismiss(this, window, cx)))
        .child(header_backdrop(radius))
}

fn title_bar<T: 'static>(
    brand: &Option<Arc<RenderImage>>,
    label: &'static str,
    can_close: bool,
    dismiss: WizardAction<T>,
    radius: Pixels,
    cx: &mut Context<T>,
) -> Div {
    div()
        .h(px(HEADER_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(16.))
        .px(px(CONTENT_INSET))
        .backdrop_blur(px(20.))
        .bg(tint(0xe2f4ff, 0.64))
        .rounded_tl(radius)
        .rounded_tr(radius)
        .border_b_1()
        .border_color(rgb(0xcde5f7))
        .child(
            div()
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .gap(px(14.))
                .window_control_area(WindowControlArea::Drag)
                .children(
                    brand
                        .clone()
                        .map(|image| img(image).size(px(41.)).rounded(px(11.))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(17.))
                                .line_height(px(22.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0x163b5e))
                                .child("小猪 WordTTS"),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(rgb(0x456b87))
                                .child(label),
                        ),
                ),
        )
        .when(cfg!(windows) && can_close, |row| {
            row.child(
                div()
                    .id("title-close")
                    .size(px(32.))
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_size(px(18.))
                    .text_color(rgb(0x416783))
                    .hover(|style| style.bg(rgb(0xeaf7ff)).text_color(rgb(0x173852)))
                    .child("×")
                    .on_click(cx.listener(move |this, _, window, cx| dismiss(this, window, cx))),
            )
        })
}

impl Wizard {
    fn page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let existing = self
            .options
            .as_ref()
            .is_some_and(|options| options.existing);
        let heading = match self.step {
            Step::Destination if self.options.is_none() => "无法打开安装向导",
            Step::Destination if existing => "更新或修复 WordTTS",
            Step::Destination => "选择安装目录",
            Step::Shortcuts => "选择快捷方式",
            Step::Installing => "正在安装 WordTTS",
            Step::Complete => "安装完成",
        };
        let title = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .when(self.step == Step::Complete, |row| {
                row.child(
                    div()
                        .size(px(30.))
                        .rounded(px(9.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(rgb(0xdcefff))
                        .text_color(rgb(ACCENT))
                        .text_size(px(17.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("✓"),
                )
            })
            .child(
                div()
                    .text_size(px(26.))
                    .line_height(px(34.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading),
            );
        div()
            .id("setup-page")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(CONTENT_INSET))
            .pt(px(36.))
            .pb(px(18.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(17.))
                    .child(title)
                    .children(
                        self.options
                            .as_ref()
                            .map(|options| self.fields(options, cx)),
                    )
                    .children(self.error.iter().cloned().map(alert)),
            )
    }

    fn fields(&self, options: &InstallOptions, cx: &mut Context<Self>) -> Div {
        match self.step {
            Step::Destination => div()
                .flex()
                .flex_col()
                .gap(px(18.))
                .child(note(if options.existing {
                    "将使用当前安装目录。历史任务和设置保存在用户数据目录。"
                } else {
                    "向导会在所选位置创建 XiaozhuWordTTS 文件夹。"
                }))
                .child(self.destination(options, cx)),
            Step::Shortcuts => div()
                .rounded(px(10.))
                .border_1()
                .border_color(rgb(LINE))
                .bg(rgb(FIELD))
                .p(px(3.))
                .child(self.checkbox(
                    "desktop",
                    "创建桌面快捷方式",
                    options.desktop,
                    Self::toggle_desktop,
                    cx,
                ))
                .child(div().mx(px(9.)).h(px(1.)).bg(rgb(LINE)))
                .child(self.checkbox(
                    "start-menu",
                    "添加到开始菜单",
                    options.start_menu,
                    Self::toggle_start_menu,
                    cx,
                )),
            Step::Installing => div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(note("正在复制文件，并在 Windows 设置中添加卸载入口。"))
                .child(self.destination(options, cx)),
            Step::Complete => div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(note(format!(
                    "小猪 WordTTS {} 已安装。",
                    env!("CARGO_PKG_VERSION")
                )))
                .child(note("可在 Windows 设置的「已安装的应用」中卸载。"))
                .children(self.warnings.iter().cloned().map(alert)),
        }
    }

    fn destination(&self, options: &InstallOptions, cx: &mut Context<Self>) -> Div {
        let path = options.destination.display().to_string();
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .p(px(4.))
            .min_h(px(50.))
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(FIELD))
            .child(
                div()
                    .id("install-path")
                    .flex_1()
                    .min_w_0()
                    .pl(px(9.))
                    .text_size(px(13.))
                    .whitespace_nowrap()
                    .text_ellipsis_middle()
                    .child(path.clone())
                    .tooltip(move |_, cx| cx.new(|_| PathTooltip(path.clone())).into()),
            )
            .when(self.step == Step::Destination && !options.existing, |row| {
                row.child(self.control("browse", "浏览…", Tone::Secondary, Self::browse, cx))
            })
    }

    fn footer(&self, radius: Pixels, cx: &mut Context<Self>) -> Div {
        let mut buttons = div().flex().items_center().gap(px(12.));
        buttons = match self.step {
            Step::Destination => buttons
                .child(self.control("close", "取消", Tone::Quiet, Self::cancel, cx))
                .when(self.options.is_some(), |buttons| {
                    buttons.child(self.control("next", "下一步", Tone::Primary, Self::next, cx))
                }),
            Step::Shortcuts => buttons
                .child(self.control("back", "上一步", Tone::Quiet, Self::back, cx))
                .child(self.control("install", "安装", Tone::Primary, Self::install, cx)),
            Step::Installing => buttons,
            Step::Complete => buttons
                .child(self.control("done", "完成", Tone::Quiet, Self::cancel, cx))
                .child(self.control("open", "打开 WordTTS", Tone::Primary, Self::launch, cx)),
        };
        footer_row(radius)
            .children(self.options.is_some().then(|| self.steps()))
            .child(div().flex_1())
            .child(buttons)
    }

    fn steps(&self) -> Div {
        let (current, label) = match self.step {
            Step::Destination => (0, "第 1 步，共 3 步"),
            Step::Shortcuts => (1, "第 2 步，共 3 步"),
            Step::Installing => (2, "第 3 步，共 3 步"),
            Step::Complete => (2, "3 步已完成"),
        };
        div()
            .flex()
            .items_center()
            .gap(px(12.))
            .child(div().flex().gap(px(4.)).children((0..3).map(|index| {
                div()
                    .w(px(18.))
                    .h(px(4.))
                    .rounded_full()
                    .bg(rgb(if index <= current { 0x64addd } else { 0xd3e5f2 }))
            })))
            .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(label))
    }

    fn control(
        &self,
        id: &'static str,
        label: &'static str,
        tone: Tone,
        run: fn(&mut Self, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        button(id, &self.focus[id], label, tone, run, cx)
    }

    fn checkbox(
        &self,
        id: &'static str,
        label: &'static str,
        checked: bool,
        toggle: fn(&mut Self, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        interactive(id, &self.focus[id], toggle, cx)
            .h(px(46.))
            .px(px(9.))
            .gap(px(10.))
            .hover(|style| style.bg(rgb(0xe2f1fc)))
            .child(
                div()
                    .size(px(18.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(rgb(if checked { ACCENT } else { 0x7b9bb7 }))
                    .bg(rgb(if checked { ACCENT } else { 0xffffff }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(0xffffff))
                    .text_size(px(12.))
                    .child(if checked { "✓" } else { "" }),
            )
            .child(label)
    }
}

fn button<T: 'static>(
    id: &'static str,
    focus: &gpui::FocusHandle,
    label: &'static str,
    tone: Tone,
    run: WizardAction<T>,
    cx: &mut Context<T>,
) -> Stateful<Div> {
    let (fill, border, hover, ink) = match tone {
        Tone::Primary => (rgb(SKY), rgb(0x7bbfee), rgb(0x68baec), rgb(0x123b5b)),
        Tone::Secondary => (rgb(PAPER), rgb(LINE), rgb(0xdff2ff), rgb(INK)),
        Tone::Quiet => (tint(0, 0.), tint(0, 0.), rgb(0xeaf4fb), rgb(MUTED)),
    };
    interactive(id, focus, run, cx)
        .h(px(38.))
        .min_w(px(84.))
        .px(px(12.))
        .justify_center()
        .bg(fill)
        .border_color(border)
        .text_color(ink)
        .text_size(px(13.))
        .when(matches!(tone, Tone::Primary), |control| {
            control.font_weight(FontWeight::SEMIBOLD)
        })
        .hover(move |style| style.bg(hover))
        .child(label)
}

fn interactive<T: 'static>(
    id: &'static str,
    focus: &gpui::FocusHandle,
    run: WizardAction<T>,
    cx: &mut Context<T>,
) -> Stateful<Div> {
    div()
        .id(id)
        .track_focus(focus)
        .cursor_pointer()
        .flex()
        .items_center()
        .rounded(px(7.))
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(|style| {
            style.border_color(rgb(0x2d7caf)).shadow(vec![BoxShadow {
                color: rgb_to_hsla(tint(0x2d7caf, 0.35)),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(2.),
                inset: false,
            }])
        })
        .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx)))
        .on_key_down(
            cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    if !event.is_held {
                        run(this, window, cx);
                    }
                }
            }),
        )
}

fn footer_row(radius: Pixels) -> Div {
    div()
        .flex_none()
        .h(px(76.))
        .px(px(CONTENT_INSET))
        .flex()
        .items_center()
        .gap(px(12.))
        .bg(rgb(0xf4f9fd))
        .rounded_bl(radius)
        .rounded_br(radius)
        .border_t_1()
        .border_color(rgb(0xdbe9f4))
}

enum Tone {
    Primary,
    Secondary,
    Quiet,
}

fn header_backdrop(radius: Pixels) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .top_0()
        .h(px(HEADER_HEIGHT))
        .overflow_hidden()
        .rounded_tl(radius)
        .rounded_tr(radius)
        .bg(linear_gradient(
            126.,
            linear_color_stop(rgb(0xdff3ff), 0.),
            linear_color_stop(rgb(0xa8dbfb), 1.),
        ))
        .child(
            div()
                .absolute()
                .right(px(55.))
                .top(px(-61.))
                .size(px(172.))
                .rounded_full()
                .bg(tint(0x8ccbf6, 0.72)),
        )
        .child(
            div()
                .absolute()
                .right(px(126.))
                .top(px(-40.))
                .w(px(205.))
                .h(px(118.))
                .rounded_full()
                .bg(tint(0xf6fbff, 0.83)),
        )
}

fn note(text: impl Into<gpui::SharedString>) -> Div {
    div()
        .text_size(px(13.))
        .line_height(px(21.))
        .text_color(rgb(MUTED))
        .child(text.into())
}

fn alert(message: String) -> Div {
    div()
        .rounded(px(8.))
        .bg(rgb(0xfbeef1))
        .px(px(10.))
        .py(px(6.))
        .text_size(px(13.))
        .line_height(px(20.))
        .text_color(rgb(0x922a33))
        .child(message)
}

struct PathTooltip(String);

impl Render for PathTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("full-install-path")
            .max_w(px(470.))
            .overflow_x_scroll()
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(PAPER))
            .text_color(rgb(INK))
            .text_size(px(13.))
            .whitespace_nowrap()
            .px(px(10.))
            .py(px(6.))
            .child(self.0.clone())
    }
}

fn tint(color: u32, alpha: f32) -> Rgba {
    Rgba {
        alpha,
        ..rgb(color)
    }
}

pub(super) fn brand() -> Option<Arc<RenderImage>> {
    let mut pixels = image::load_from_memory_with_format(
        include_bytes!("../../desktop/assets/brand.png"),
        image::ImageFormat::Png,
    )
    .ok()?
    .into_rgba8();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
}

impl Render for RemovalWizard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(next) = self.next_focus.take() {
            let focus = self.focus[next].clone();
            window.on_next_frame(move |window, cx| window.focus(&focus, cx));
        }
        let (heading, detail) = match self.step {
            RemovalStep::Confirm if self.target.is_none() => ("无法打开卸载向导", None),
            RemovalStep::Confirm => (
                "卸载小猪 WordTTS",
                Some("卸载会关闭 WordTTS 并移除程序与快捷方式。用户数据目录中的文稿和设置会保留。"),
            ),
            RemovalStep::InProgress => ("正在卸载", Some("正在移除程序与快捷方式。")),
            RemovalStep::Complete => (
                "卸载完成",
                Some("小猪 WordTTS 已移除。文稿和设置仍保存在用户数据目录。"),
            ),
        };
        let action = |id, label, tone, run, cx: &mut Context<Self>| {
            button(id, &self.focus[id], label, tone, run, cx)
        };
        let actions =
            match self.step {
                RemovalStep::Confirm => div()
                    .flex()
                    .gap(px(12.))
                    .child(action(
                        "removal-cancel",
                        "取消",
                        Tone::Quiet,
                        Self::cancel,
                        cx,
                    ))
                    .children(self.target.is_some().then(|| {
                        action("removal-confirm", "卸载", Tone::Primary, Self::confirm, cx)
                    })),
                RemovalStep::InProgress => div(),
                RemovalStep::Complete => div().child(action(
                    "removal-done",
                    "完成",
                    Tone::Primary,
                    Self::cancel,
                    cx,
                )),
            };
        let radius = crate::window_shape::corner_radius(window);
        wizard_root(cx, Self::cancel, radius)
            .child(title_bar(
                &self.brand,
                "卸载向导",
                self.step != RemovalStep::InProgress,
                Self::cancel,
                radius,
                cx,
            ))
            .child(
                div()
                    .id("removal-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(CONTENT_INSET))
                    .pt(px(36.))
                    .pb(px(18.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(17.))
                            .child(
                                div()
                                    .text_size(px(26.))
                                    .line_height(px(34.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(heading),
                            )
                            .children(detail.map(note))
                            .children(
                                self.target
                                    .as_ref()
                                    .filter(|_| self.step == RemovalStep::Confirm)
                                    .map(|target| {
                                        div()
                                            .rounded(px(10.))
                                            .border_1()
                                            .border_color(rgb(LINE))
                                            .bg(rgb(FIELD))
                                            .flex()
                                            .items_center()
                                            .min_h(px(50.))
                                            .px(px(12.))
                                            .text_size(px(13.))
                                            .whitespace_nowrap()
                                            .text_ellipsis_middle()
                                            .child(target.root.display().to_string())
                                    }),
                            )
                            .children(self.error.iter().cloned().map(alert)),
                    ),
            )
            .child(
                footer_row(radius)
                    .children(
                        self.target
                            .as_ref()
                            .filter(|_| self.step == RemovalStep::Confirm)
                            .map(|target| note(format!("当前版本 v{}", target.version))),
                    )
                    .child(div().flex_1())
                    .child(actions),
            )
    }
}
