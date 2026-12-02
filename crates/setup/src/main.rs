#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    App, Bounds, Context, FontWeight, Render, RenderImage, Rgba, TitlebarOptions, Window,
    WindowBackgroundAppearance, WindowBounds, WindowOptions, div, img, prelude::*, px, rgb, size,
};

#[derive(Default)]
struct SetupState {
    status: String,
    failed: bool,
    finished: bool,
}

struct SetupView {
    state: Arc<Mutex<SetupState>>,
    brand: Option<Arc<RenderImage>>,
}

impl SetupView {
    fn new(cx: &mut Context<Self>) -> Self {
        let state = Arc::new(Mutex::new(SetupState {
            status: "正在安装 小猪 WordTTS…".to_owned(),
            ..SetupState::default()
        }));
        let view = Self {
            state: state.clone(),
            brand: brand(),
        };
        view.start(state, cx);
        view
    }

    fn start(&self, state: Arc<Mutex<SetupState>>, cx: &mut Context<Self>) {
        let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let bg = cx.background_executor().clone();
        let work_state = state.clone();
        let work_child = child_slot.clone();
        bg.spawn({
            let bg = bg.clone();
            async move {
                let exe = std::env::current_exe().ok();
                let setup = exe.as_ref().and_then(|exe| {
                    let dir = exe.parent()?;
                    std::fs::read_dir(dir)
                        .ok()?
                        .flatten()
                        .map(|entry| entry.path())
                        .find(|path| {
                            let name = path
                                .file_name()
                                .map(|name| name.to_string_lossy().to_lowercase())
                                .unwrap_or_default();
                            name.contains("setup")
                                && name.ends_with(".exe")
                                && path.as_path() != exe.as_path()
                        })
                });
                let Some(setup) = setup else {
                    let mut state = work_state.lock().unwrap();
                    state.status = "未找到安装组件，请重新下载安装包".to_owned();
                    state.failed = true;
                    state.finished = true;
                    return;
                };
                let mut command = Command::new(&setup);
                command.arg("--silent");
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::process::CommandExt;
                    command.creation_flags(0x08000000);
                }
                let child = match command.spawn() {
                    Ok(child) => child,
                    Err(_) => {
                        let mut state = work_state.lock().unwrap();
                        state.status = "无法启动安装，请重试".to_owned();
                        state.failed = true;
                        state.finished = true;
                        return;
                    }
                };
                *work_child.lock().unwrap() = Some(child);
                loop {
                    bg.timer(Duration::from_millis(150)).await;
                    let outcome = {
                        let mut guard = work_child.lock().unwrap();
                        match guard.as_mut() {
                            Some(child) => match child.try_wait() {
                                Ok(Some(status)) => Some(status.success()),
                                Ok(None) => None,
                                Err(_) => Some(false),
                            },
                            None => Some(false),
                        }
                    };
                    match outcome {
                        Some(true) => {
                            let mut state = work_state.lock().unwrap();
                            state.status = "安装完成，正在启动应用…".to_owned();
                            state.finished = true;
                            break;
                        }
                        Some(false) => {
                            let mut state = work_state.lock().unwrap();
                            state.status = "安装未完成，请重新下载安装包后重试".to_owned();
                            state.failed = true;
                            state.finished = true;
                            break;
                        }
                        None => {}
                    }
                }
            }
        })
        .detach();

        let poll_state = state.clone();
        cx.spawn(async move |this, cx| {
            loop {
                bg.timer(Duration::from_millis(150)).await;
                let finished = poll_state.lock().unwrap().finished;
                let _ = this.update(cx, |_, cx| cx.notify());
                if finished {
                    break;
                }
            }
            bg.timer(Duration::from_millis(1400)).await;
            let _ = this.update(cx, |_, cx| cx.quit());
        })
        .detach();
    }
}

impl Render for SetupView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.lock().unwrap();
        let veil = Rgba {
            alpha: 0.62,
            ..rgb(0xf2f5fa)
        };
        let status_color = if state.failed {
            rgb(0xad2534)
        } else {
            rgb(0x536176)
        };
        let fill = if state.failed {
            0.
        } else if state.finished {
            1.
        } else {
            0.62
        };
        let mut content = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(14.))
            .text_color(rgb(0x17202e));
        if let Some(brand) = self.brand.clone() {
            content = content.child(img(brand).size(px(64.)).rounded(px(16.)));
        }
        content = content
            .child(
                div()
                    .text_size(px(21.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("小猪 WordTTS"),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(status_color)
                    .child(state.status.clone()),
            )
            .child(
                div()
                    .w(px(232.))
                    .h(px(4.))
                    .rounded_full()
                    .bg(rgb(0xdce4f0))
                    .child(
                        div()
                            .w(px(232. * fill))
                            .h_full()
                            .rounded_full()
                            .bg(rgb(0x1a73fc)),
                    ),
            );
        div()
            .size_full()
            .bg(veil)
            .flex()
            .items_center()
            .justify_center()
            .child(content)
    }
}

fn brand() -> Option<Arc<RenderImage>> {
    let bytes = include_bytes!("../../desktop/assets/brand.png");
    let mut pixels = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
}

fn main() {
    let application = gpui_platform::application();
    application.run(move |cx: &mut App| {
        let handle = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(420.), px(300.)),
                        cx,
                    ))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("小猪 WordTTS 安装程序".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                move |window, cx| {
                    if cfg!(target_os = "windows") {
                        window.set_background_appearance(WindowBackgroundAppearance::Blurred);
                    }
                    cx.new(|cx| SetupView::new(cx))
                },
            )
            .expect("无法打开安装程序窗口");
        let _ = handle;
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
    });
}
