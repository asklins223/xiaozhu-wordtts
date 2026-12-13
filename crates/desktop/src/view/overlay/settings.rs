use std::time::Instant;

use gpui::{Context, Div, FontWeight, Window, div, img, point, prelude::*, px};

use super::{ago, toggle_label};
use crate::components::motion::translated;
use crate::components::segmented::Segmented;
use crate::components::{Icon, Palette, Tone, caption, icon, title};
use crate::startup::{UpdateState, installer_hint};
use crate::{Desktop, SettingsTab, Theme};

mod resources;

impl Desktop {
    pub(super) fn settings_panel(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let animate = self.animate_settings(cx);
        let now = Instant::now();
        let loading = match self.settings_tab {
            SettingsTab::Extensions => {
                self.extension_settings.status.is_none()
                    && self.extension_settings.request.is_some()
            }
            SettingsTab::Data => self.collection.is_none() && self.settings_data_loading,
            _ => false,
        };
        let (content, footer) = match self.settings_tab {
            SettingsTab::General => (self.settings_appearance(palette, window, cx), None),
            SettingsTab::Extensions => (self.settings_resources(palette, cx), None),
            SettingsTab::Data => (self.settings_collection(palette, cx), None),
            SettingsTab::Version => {
                let (content, footer) = self.settings_version(palette, cx);
                (content, Some(footer))
            }
        };
        let order = self.settings_tab as u8;
        let frame =
            self.view_motion
                .overlay_page
                .sample("settings", u64::from(order), order, animate, now);
        if frame.moving {
            window.request_animation_frame();
        }
        let max_height = (window.viewport_size().height - px(140.)).max(px(80.));
        let footer_height = if footer.is_some() { px(54.) } else { px(0.) };
        let body = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .id("settings-content")
                    .max_h(max_height - footer_height)
                    .track_scroll(&self.settings_scroll)
                    .overflow_y_scroll()
                    .child(
                        div()
                            .opacity(frame.opacity)
                            .child(translated(content, point(px(frame.offset * 2.), px(0.)))),
                    ),
            )
            .children(footer);
        self.view_motion
            .overlay
            .settings_height
            .fit(body, max_height, animate, loading, now)
    }

    pub(super) fn settings_navigation(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let rail = Segmented::new(
            self.settings_tab.tab().0,
            self.view_motion.settings.clone(),
            palette,
            self.animate_settings(cx),
        );
        rail.track().children(
            [
                SettingsTab::General,
                SettingsTab::Extensions,
                SettingsTab::Data,
                SettingsTab::Version,
            ]
            .map(|tab| {
                let (id, label) = tab.tab();
                self.sheet_tab(&rail, id, label, palette, cx, move |this, _, cx| {
                    this.select_settings_tab(tab, cx);
                })
            }),
        )
    }

    fn animate_settings(&self, cx: &Context<Self>) -> bool {
        !self.appearance.reduced_motion && !self.keyboard_focus && !cx.reduce_motion()
    }

    fn settings_appearance(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let themes = [Theme::System, Theme::Light, Theme::Dark].map(|theme| {
            let selected = theme == self.appearance.theme;
            let preview = Palette::new(theme, window.appearance(), true);
            let alternate = Palette::new(
                if !preview.is_dark() {
                    Theme::Dark
                } else {
                    Theme::Light
                },
                window.appearance(),
                true,
            );
            let stage = div()
                .relative()
                .w_full()
                .h(px(80.))
                .overflow_hidden()
                .rounded(px(8.))
                .bg(preview.canvas)
                .when(theme == Theme::System, |d| {
                    d.child(
                        div()
                            .absolute()
                            .inset_0()
                            .top(px(9.))
                            .left(px(28.))
                            .right(px(12.))
                            .bottom(px(-12.))
                            .child(theme_window(alternate)),
                    )
                })
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .top(px(if theme == Theme::System { 20. } else { 14. }))
                        .left(px(13.))
                        .right(px(if theme == Theme::System { 30. } else { 13. }))
                        .bottom(px(-6.))
                        .child(theme_window(preview)),
                );
            let body = div()
                .flex()
                .flex_col()
                .w_full()
                .gap(px(8.))
                .child(stage)
                .child(
                    div()
                        .px(px(5.))
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_color(if selected {
                            palette.selected_text
                        } else {
                            palette.ink
                        })
                        .child(theme.label())
                        .when(selected, |d| d.child(icon(Icon::Check, palette.blue, 14.))),
                );
            self.control(
                theme.label(),
                body,
                Tone::Neutral,
                true,
                palette,
                cx,
                move |this, _, cx| this.set_theme(theme, cx),
            )
            .flex_1()
            .h(px(126.))
            .px(px(5.))
            .rounded(px(13.))
            .border_1()
            .border_color(if selected {
                palette.blue
            } else {
                palette.border
            })
            .when(selected, |d| d.bg(palette.selected))
        });
        let options = [
            (
                "settings-solid",
                "降低透明度",
                "让面板和工具栏的背景更清晰",
                self.appearance.solid,
            ),
            (
                "settings-motion",
                "减少动态",
                "减少面板缩放和页面切换时的移动",
                self.appearance.reduced_motion,
            ),
        ]
        .map(|(id, name, detail, enabled)| {
            let row = div()
                .w_full()
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(title(name, 14.))
                        .child(caption(detail, palette.muted).truncate()),
                )
                .child(toggle_label("", enabled, palette).w(px(34.)));
            self.control(
                id,
                row,
                Tone::Neutral,
                true,
                palette,
                cx,
                move |this, _, cx| {
                    if id == "settings-solid" {
                        this.appearance.solid = !this.appearance.solid;
                    } else {
                        this.appearance.reduced_motion = !this.appearance.reduced_motion;
                    }
                    this.save_appearance(cx);
                },
            )
            .w_full()
            .h(px(62.))
            .px_0()
        });
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(div().flex().gap(px(10.)).children(themes))
            .child(preference_group(palette).children(options))
    }

    fn settings_collection(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let data = self.collection.clone();
        let mut content = div().flex().flex_col().gap(px(14.));
        if let Some(data) = data.as_ref() {
            let overview = preference_group(palette)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .p(px(12.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(title(format!("{} 项任务", data.tasks), 19.))
                                .child(caption(
                                    format!(
                                        "{} 项可用于训练，{} 项待补证据，{} 项已隔离",
                                        data.eligible, data.weak, data.quarantine
                                    ),
                                    palette.muted,
                                )),
                        )
                        .child(
                            self.control(
                                "settings-export",
                                if self.collection_busy {
                                    "正在导出…"
                                } else {
                                    "导出训练样本"
                                },
                                Tone::Secondary,
                                !self.collection_busy && data.tasks > 0,
                                palette,
                                cx,
                                |this, _, cx| this.export_collection(false, cx),
                            )
                            .bg(palette.glass),
                        ),
                )
                .child(
                    caption(
                        format!(
                            "{} 条自动执行与人工选择记录 · 本机采集 {:.1} MB",
                            data.automation_events,
                            data.bytes as f64 / 1_048_576.0
                        ),
                        palette.muted,
                    )
                    .px(px(12.))
                    .pb(px(10.)),
                );
            content = content.child(overview)
                .child(caption("训练样本包含原文片段和人工选择，排除归档任务。完整包还包含归档、原件、音频和平台记录。",palette.muted))
                .child(self.control("settings-full-export","另存完整包（含原件）",Tone::Secondary,!self.collection_busy && data.tasks>0,palette,cx,|this,_,cx|this.export_collection(true,cx)));
            if !data.exports_recent.is_empty() {
                content = content.child(title("导出记录", 14.));
                for entry in data.exports_recent.iter().rev() {
                    content = content.child(
                        preference_row(&format!("{} 项任务", entry.tasks), palette).child(caption(
                            format!(
                                "{}　{:.1} KB",
                                ago(entry.created_at),
                                entry.bytes as f64 / 1024.0
                            ),
                            palette.muted,
                        )),
                    );
                }
            }
        } else if self.settings_data_error.is_none() {
            content = content.child(caption("正在读取本机记录…", palette.muted));
        }
        if let Some(error) = self.settings_data_error.clone() {
            content = content.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(caption(error, palette.error).flex_1())
                    .child(self.control(
                        "settings-data-refresh",
                        "重试",
                        Tone::Neutral,
                        !self.settings_data_loading,
                        palette,
                        cx,
                        |this, _, cx| this.load_collection(cx),
                    )),
            );
        }
        content
    }

    fn settings_version(&mut self, palette: Palette, cx: &mut Context<Self>) -> (Div, Div) {
        let checking = matches!(self.update_state, UpdateState::Checking);
        let downloading = matches!(self.update_state, UpdateState::Downloading);
        let downloaded = matches!(self.update_state, UpdateState::Downloaded { .. });
        let update = self.available_update.clone();
        let (status, explanation, mark, color) = match (&self.update_state, &update) {
            (UpdateState::Checking, _) => (
                "正在检查更新",
                "正在获取最新的稳定版。".to_owned(),
                Icon::Reset,
                palette.muted,
            ),
            (UpdateState::Downloading, _) => (
                "正在下载更新",
                "下载期间可以继续使用 WordTTS。".to_owned(),
                Icon::Download,
                palette.blue,
            ),
            (UpdateState::Downloaded { release, error }, _) => (
                "更新已下载",
                error.clone().unwrap_or_else(|| {
                    format!("v{} 已就绪。选好时间后重启安装。", release.Version)
                }),
                Icon::Check,
                palette.blue,
            ),
            (UpdateState::Failed(error), Some(update)) => (
                "暂未安装更新",
                format!("可下载 v{} · {}", update.version, error),
                Icon::Reset,
                palette.warning,
            ),
            (_, Some(update)) => (
                "发现新版本",
                if update.installable {
                    format!("v{} 已发布，可以下载安装。", update.version)
                } else {
                    format!("v{} 已发布。{}", update.version, installer_hint())
                },
                Icon::Download,
                palette.blue,
            ),
            (UpdateState::Failed(error), None) => (
                "暂时无法检查更新",
                error.clone(),
                Icon::Reset,
                palette.warning,
            ),
            (UpdateState::Checked, None) => (
                "已是最新版本",
                "当前安装的是最新稳定版。".to_owned(),
                Icon::Check,
                palette.success,
            ),
        };
        let secondary = if downloaded {
            self.control(
                "settings-update-later",
                "稍后",
                Tone::Quiet,
                true,
                palette,
                cx,
                |this, window, cx| this.dismiss_overlay(window, cx),
            )
        } else {
            self.control(
                "settings-check-update",
                "检查更新",
                Tone::Quiet,
                !checking && !downloading,
                palette,
                cx,
                |this, _, cx| this.refresh_update(cx),
            )
        };
        let primary = update.as_ref().and_then(|update| {
            if update.installable {
                Some(self.control(
                    "settings-download-update",
                    self.update_state.action_label(),
                    Tone::Primary,
                    !checking && !downloading,
                    palette,
                    cx,
                    |this, _, cx| this.advance_update(cx),
                ))
            } else {
                update.download.clone().map(|url| {
                    self.control(
                        "settings-download-installer",
                        "下载安装包",
                        Tone::Primary,
                        true,
                        palette,
                        cx,
                        move |_, _, _| crate::startup::open_external(&url),
                    )
                })
            }
        });
        let target_version = match &self.update_state {
            UpdateState::Downloaded { release, .. } => Some(release.Version.clone()),
            _ => update.as_ref().map(|update| update.version.to_string()),
        };
        let mut content = div()
            .flex()
            .flex_col()
            .gap(px(13.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .rounded(px(11.))
                    .bg(palette.field)
                    .px(px(15.))
                    .py(px(10.))
                    .children(
                        self.brand
                            .clone()
                            .map(|image| img(image).size(px(34.)).rounded(px(9.))),
                    )
                    .child(version_label(
                        "当前版本",
                        crate::startup::INSTALLED_VERSION,
                        palette,
                    ))
                    .children(target_version.map(|version| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(14.))
                            .child(div().w(px(1.)).h(px(24.)).bg(palette.border))
                            .child(version_label("更新版本", &version, palette))
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(4.))
                    .child(icon(mark, color, 17.))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .flex_col()
                            .gap(px(4.))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(status))
                            .child(caption(explanation, palette.muted).line_height(px(19.))),
                    ),
            );
        if let Some(update) = update
            && !update.message.is_empty()
        {
            content = content.child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .rounded(px(12.))
                    .bg(palette.field)
                    .px(px(14.))
                    .py(px(9.))
                    .child(caption("更新内容", palette.muted).flex_none())
                    .child(
                        div()
                            .id("version-release-notes")
                            .flex_1()
                            .min_w_0()
                            .max_h(px(70.))
                            .overflow_y_scroll()
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .child(update.message),
                    ),
            );
        }
        let footer = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap(px(8.))
            .border_t_1()
            .border_color(palette.border)
            .pt(px(9.))
            .child(secondary)
            .children(primary);
        (content, footer)
    }
}

impl SettingsTab {
    fn tab(self) -> (&'static str, &'static str) {
        match self {
            Self::General => ("settings-appearance", "外观"),
            Self::Extensions => ("settings-resources", "扩展资源"),
            Self::Data => ("settings-data", "数据采集"),
            Self::Version => ("settings-version", "版本"),
        }
    }
}

fn version_label(label: &'static str, version: &str, palette: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(caption(label, palette.muted))
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("v{version}")),
        )
}

fn preference_row(label: &str, palette: Palette) -> Div {
    div()
        .w_full()
        .min_h(px(44.))
        .px(px(12.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(14.))
                .text_color(palette.ink)
                .child(label.to_owned()),
        )
}

fn preference_group(palette: Palette) -> Div {
    div().flex().flex_col().rounded(px(14.)).bg(palette.field)
}

/// A small document window in the actual palette, including the current accent.
fn theme_window(p: Palette) -> Div {
    let line = |width: f32| {
        div()
            .h(px(3.))
            .w(px(width))
            .rounded_full()
            .bg(p.muted)
            .opacity(0.38)
    };
    div()
        .size_full()
        .flex()
        .overflow_hidden()
        .rounded(px(6.))
        .border_1()
        .border_color(p.outline)
        .bg(p.paper)
        .child(
            div()
                .w(px(25.))
                .h_full()
                .bg(p.track)
                .flex()
                .flex_col()
                .items_center()
                .pt(px(9.))
                .gap(px(6.))
                .child(line(12.))
                .child(div().w(px(18.)).h(px(7.)).rounded(px(2.)).bg(p.selected))
                .child(line(12.)),
        )
        .child(
            div()
                .p(px(10.))
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(5.))
                .child(div().w(px(34.)).h(px(5.)).rounded_full().bg(p.ink))
                .child(line(59.))
                .child(line(43.))
                .child(
                    div()
                        .mt(px(4.))
                        .w(px(24.))
                        .h(px(8.))
                        .rounded_full()
                        .bg(p.action),
                ),
        )
}
