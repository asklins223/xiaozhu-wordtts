#![cfg_attr(windows, windows_subsystem = "windows")]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    App, Bounds, Context, FocusHandle, KeyBinding, PathPromptOptions, Render, RenderImage,
    TitlebarOptions, Window, WindowBounds, WindowOptions, actions, prelude::*, px, size,
};

#[cfg(windows)]
mod platform;
mod removal;
mod view;
#[path = "../../shared/window_shape.rs"]
mod window_shape;
#[cfg(windows)]
#[path = "../../shared/windows_installation.rs"]
mod windows_installation;

#[cfg(not(windows))]
mod platform {
    use std::path::Path;

    use anyhow::Result;

    use super::{InstallOptions, removal::RemovalTarget};

    pub(super) const INSTALL_FOLDER: &str = "XiaozhuWordTTS";

    pub(super) fn load() -> Result<InstallOptions> {
        anyhow::bail!("安装向导仅支持 Windows")
    }

    pub(super) fn validate_destination(_: &Path) -> Result<()> {
        anyhow::bail!("安装向导仅支持 Windows")
    }

    pub(super) fn install(_: &InstallOptions) -> Result<Vec<String>> {
        anyhow::bail!("安装向导仅支持 Windows")
    }

    pub(super) fn launch(_: &Path) -> Result<()> {
        anyhow::bail!("安装向导仅支持 Windows")
    }

    pub(super) fn load_removal() -> Result<RemovalTarget> {
        anyhow::bail!("卸载向导仅支持 Windows")
    }

    pub(super) fn remove(_: &RemovalTarget) -> Result<()> {
        anyhow::bail!("卸载向导仅支持 Windows")
    }

    pub(super) fn stage_removal() -> Result<()> {
        anyhow::bail!("卸载向导仅支持 Windows")
    }
}

actions!(setup, [TabNext, TabPrevious, Cancel]);

#[derive(Clone)]
struct InstallOptions {
    destination: PathBuf,
    existing: bool,
    desktop: bool,
    start_menu: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Destination,
    Shortcuts,
    Installing,
    Complete,
}

struct Wizard {
    options: Option<InstallOptions>,
    step: Step,
    error: Option<String>,
    warnings: Vec<String>,
    installing: Arc<AtomicBool>,
    focus: HashMap<&'static str, FocusHandle>,
    focus_next: Option<&'static str>,
    brand: Option<Arc<RenderImage>>,
}

impl Wizard {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        window_shape::install(window);
        let (options, error) = match platform::load() {
            Ok(options) => (Some(options), None),
            Err(error) => (None, Some(format!("{error:#}"))),
        };
        let installing = Arc::new(AtomicBool::new(false));
        let busy = installing.clone();
        window.on_window_should_close(cx, move |_, _| !busy.load(Ordering::Relaxed));
        let focus_next = Some(if options.is_some() { "next" } else { "close" });
        Self {
            options,
            step: Step::Destination,
            error,
            warnings: Vec::new(),
            installing,
            focus: [
                "browse",
                "desktop",
                "start-menu",
                "close",
                "back",
                "next",
                "install",
                "open",
                "done",
            ]
            .into_iter()
            .map(|id| (id, cx.focus_handle().tab_stop(true)))
            .collect(),
            focus_next,
            brand: view::brand(),
        }
    }

    fn browse(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择安装位置".into()),
        });
        cx.spawn(async move |wizard, cx| {
            let result = selected.await;
            let _ = wizard.update(cx, |this, cx| {
                if this.step != Step::Destination {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next()
                            && let Some(options) = this.options.as_mut()
                        {
                            options.destination = if path.file_name().is_some_and(|name| {
                                name.to_string_lossy()
                                    .eq_ignore_ascii_case(platform::INSTALL_FOLDER)
                            }) {
                                path
                            } else {
                                path.join(platform::INSTALL_FOLDER)
                            };
                            this.error = None;
                        }
                    }
                    Ok(Err(error)) => {
                        this.error = Some(format!("无法打开文件夹选择窗口：{error:#}"))
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(options) = &self.options else { return };
        match platform::validate_destination(&options.destination) {
            Ok(()) => {
                self.step = Step::Shortcuts;
                self.error = None;
                window.focus(&self.focus["desktop"], cx);
            }
            Err(error) => self.error = Some(format!("{error:#}")),
        }
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step = Step::Destination;
        self.error = None;
        window.focus(&self.focus["next"], cx);
        cx.notify();
    }

    fn install(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.step != Step::Shortcuts {
            return;
        }
        let Some(options) = self.options.clone() else {
            return;
        };
        self.error = None;
        self.step = Step::Installing;
        self.installing.store(true, Ordering::Relaxed);
        let install = cx
            .background_executor()
            .spawn(async move { platform::install(&options) });
        cx.spawn(async move |wizard, cx| {
            let result = install.await;
            let _ = wizard.update(cx, |this, cx| {
                this.installing.store(false, Ordering::Relaxed);
                match result {
                    Ok(warnings) => {
                        this.step = Step::Complete;
                        this.warnings = warnings;
                        this.focus_next = Some("open");
                    }
                    Err(error) => {
                        this.step = Step::Shortcuts;
                        this.error = Some(format!("{error:#}"));
                        this.focus_next = Some("install");
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn toggle_desktop(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(options) = &mut self.options {
            options.desktop = !options.desktop;
        }
        cx.notify();
    }

    fn toggle_start_menu(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(options) = &mut self.options {
            options.start_menu = !options.start_menu;
        }
        cx.notify();
    }

    fn launch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(options) = &self.options else { return };
        match platform::launch(&options.destination) {
            Ok(()) => window.remove_window(),
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
            }
        }
    }

    fn cancel(&mut self, window: &mut Window, _: &mut Context<Self>) {
        if self.step != Step::Installing {
            window.remove_window();
        }
    }
}

fn main() {
    use removal::RemovalWizard;

    let target = match std::env::args_os().nth(1).as_deref() {
        Some(value) if value == "--uninstall" => match platform::stage_removal() {
            Ok(()) => return,
            Err(error) => Some(Err(error)),
        },
        Some(value) if value == "--uninstall-ui" => Some(platform::load_removal()),
        _ => None,
    };
    match target {
        Some(target) => open_wizard("小猪 WordTTS 卸载程序", move |window, cx| {
            cx.new(|cx| RemovalWizard::new(target, window, cx))
        }),
        None => open_wizard("小猪 WordTTS 安装程序", |window, cx| {
            cx.new(|cx| Wizard::new(window, cx))
        }),
    }
}

fn open_wizard<T: Render + 'static>(
    title: &'static str,
    render: impl FnOnce(&mut Window, &mut App) -> gpui::Entity<T> + 'static,
) {
    gpui_platform::application().run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("tab", TabNext, None),
            KeyBinding::new("shift-tab", TabPrevious, None),
            KeyBinding::new("escape", Cancel, None),
        ]);
        let preferred = size(px(610.), px(390.));
        let window_size = cx.primary_display().map_or(preferred, |display| {
            let visible = display.visible_bounds().size;
            size(
                preferred.width.min(visible.width - px(24.)),
                preferred.height.min(visible.height - px(24.)),
            )
        });
        let bounds = Bounds::centered(None, window_size, cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                is_resizable: false,
                titlebar: Some(TitlebarOptions {
                    title: Some(title.into()),
                    appears_transparent: cfg!(windows),
                    ..Default::default()
                }),
                window_background: window_shape::window_background(),
                ..Default::default()
            },
            render,
        )
        .expect("无法打开 WordTTS 向导");
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
