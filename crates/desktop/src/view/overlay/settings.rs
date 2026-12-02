use std::time::Instant;

use gpui::{Context, Div, FontWeight, Stateful, Window, div, img, point, prelude::*, px};
use wordtts_protocol::ExtensionItem;

use super::{ago, toggle_label};
use crate::audio_import::AudioImportRetry;
use crate::components::motion::translated;
use crate::components::segmented::Segmented;
use crate::components::{Icon, Palette, Tone, caption, icon, title};
use crate::startup::UpdateState;
use crate::view::progress_bar;
use crate::{Desktop, SettingsTab};

impl Desktop {
    pub(super) fn settings_panel(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let tabs = [
            (SettingsTab::General, "settings-appearance", "外观"),
            (SettingsTab::Extensions, "settings-resources", "资源"),
            (SettingsTab::Data, "settings-data", "数据采集"),
            (SettingsTab::Version, "settings-version", "版本"),
        ];
        let order = tabs
            .iter()
            .position(|(tab, _, _)| *tab == self.settings_tab)
            .unwrap_or(0);
        let selected = tabs[order].1;
        let rail = Segmented::new(
            selected,
            self.view_motion.settings.clone(),
            palette,
            !self.appearance.reduced_motion && !self.keyboard_focus,
        );
        let mut navigation = rail.track();
        for (tab, id, label) in tabs {
            navigation = navigation.child(self.sheet_tab(
                &rail,
                id,
                label,
                palette,
                cx,
                move |this, _, cx| this.select_settings_tab(tab, cx),
            ));
        }
        let content = match self.settings_tab {
            SettingsTab::General => self.settings_appearance(palette, cx),
            SettingsTab::Extensions => self.settings_resources(palette, cx),
            SettingsTab::Data => self.settings_collection(palette, cx),
            SettingsTab::Version => self.settings_version(palette, cx),
        };
        let frame = self.view_motion.overlay_page.sample(
            "settings",
            order as u64,
            order as u8,
            !self.appearance.reduced_motion && !self.keyboard_focus,
            Instant::now(),
        );
        if frame.moving {
            window.request_animation_frame();
        }
        div()
            .h_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(13.))
            .child(div().flex_none().flex().child(navigation))
            .child(
                div().relative().flex_1().min_h_0().flex().flex_col().child(
                    div()
                        .id("settings-content")
                        .flex_1()
                        .min_h_0()
                        .track_scroll(&self.settings_scroll)
                        .overflow_y_scroll()
                        .pr(px(7.))
                        .child(
                            div()
                                .opacity(frame.opacity)
                                .child(translated(content, point(px(frame.offset), px(0.)))),
                        ),
                ),
            )
    }

    fn settings_appearance(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let themes = self.theme_picker(palette, cx).max_w(px(256.));
        let transparency = self.appearance.solid;
        let reduced_motion = self.appearance.reduced_motion;
        let toggle = |state| toggle_label("", state, palette).w(px(34.));
        preference_group(palette)
            .child(preference_row("主题", palette).child(themes))
            .child(
                self.control(
                    "settings-solid",
                    preference_row("降低透明度", palette).child(toggle(transparency)),
                    Tone::Neutral,
                    true,
                    palette,
                    cx,
                    |this, _, cx| {
                        this.appearance.solid = !this.appearance.solid;
                        this.save_appearance(cx);
                    },
                )
                .h(px(48.))
                .px_0()
                .w_full(),
            )
            .child(
                self.control(
                    "settings-motion",
                    preference_row("减少动态", palette).child(toggle(reduced_motion)),
                    Tone::Neutral,
                    true,
                    palette,
                    cx,
                    |this, _, cx| {
                        this.appearance.reduced_motion = !this.appearance.reduced_motion;
                        this.save_appearance(cx);
                    },
                )
                .h(px(48.))
                .px_0()
                .w_full(),
            )
    }

    fn settings_resources(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let status = self.extensions.clone();
        let asr = status.as_ref().map(|status| &status.asr);
        let browser = status.as_ref().map(|status| &status.browser);
        let cache = status.as_ref().map(|status| &status.voice_cache);

        let continuing_import = self.audio_model_settings_requested();
        let asr_action = asr
            .filter(|entry| !entry.busy && (!entry.installed || continuing_import))
            .map(|_| {
                let ready = asr.is_some_and(|entry| entry.installed);
                self.control(
                    "settings-asr-install",
                    if ready {
                        "继续导入"
                    } else {
                        "下载模型"
                    },
                    if continuing_import {
                        Tone::Primary
                    } else {
                        Tone::Secondary
                    },
                    !self.settings_resource_request,
                    palette,
                    cx,
                    move |this, _, cx| {
                        if ready {
                            this.retry_audio_import(AudioImportRetry::Start, cx);
                        } else {
                            this.install_asr_extension(cx);
                        }
                    },
                )
            });
        let browser_action = self.control(
            "settings-browser-refresh",
            "重新检测",
            Tone::Secondary,
            !self.settings_resource_request,
            palette,
            cx,
            |this, _, cx| this.load_extensions(cx),
        );
        let cache_action = cache.filter(|status| status.installed).map(|_| {
            self.control(
                "settings-voice-cache-clear",
                "清理缓存",
                Tone::Secondary,
                !self.settings_resource_request,
                palette,
                cx,
                |this, _, cx| this.clear_voice_cache(cx),
            )
        });
        let progress = asr.filter(|entry| entry.busy).map(|entry| {
            let ratio = (entry.processed as f32 / entry.total.max(1) as f32).clamp(0., 1.);
            div().px(px(12.)).pb(px(8.)).child(progress_bar(
                "下载并校验模型",
                format!("{:.0}%", ratio * 100.),
                ratio,
                palette,
            ))
        });
        let browser_name = browser.filter(|entry| entry.installed).map(|entry| {
            entry
                .detail
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&entry.detail)
                .to_owned()
        });
        let cache_detail = cache.map(|entry| entry.detail.clone());
        let asr_error = asr
            .filter(|entry| !entry.installed)
            .and_then(|entry| entry.error.clone());
        let asr_detail = asr
            .filter(|entry| !entry.installed && entry.total > 0)
            .map(|entry| {
                format!(
                    "约 {:.0} MB，下载后可离线识别",
                    entry.total as f64 / 1_000_000.
                )
            })
            .unwrap_or_else(|| "用于匹配并切分已有录音".into());
        preference_group(palette)
            .children(
                self.settings_resource_error
                    .clone()
                    .map(|error| caption(error, palette.error).px(px(12.)).pt(px(8.))),
            )
            .child(resource(
                "语音识别模型",
                availability(asr, "已安装", "未安装", self.settings_resource_request),
                asr_detail,
                asr_action,
                palette,
            ))
            .children(asr_error.map(|error| caption(error, palette.error).px(px(12.)).pb(px(8.))))
            .children(progress)
            .child(resource(
                "录入浏览器",
                availability(browser, "可用", "未找到", self.settings_resource_request),
                browser_name.unwrap_or_else(|| "Chrome、Edge 或 Chromium".to_owned()),
                Some(browser_action),
                palette,
            ))
            .child(resource(
                "讯飞音色缓存",
                availability(cache, "已缓存", "暂无缓存", self.settings_resource_request),
                cache_detail.unwrap_or_default(),
                cache_action,
                palette,
            ))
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
                                    "导出数据包"
                                },
                                Tone::Secondary,
                                !self.collection_busy && data.tasks > 0,
                                palette,
                                cx,
                                |this, _, cx| this.export_collection(cx),
                            )
                            .bg(palette.glass),
                        ),
                )
                .child(
                    caption(
                        format!("本机占用 {:.1} MB", data.bytes as f64 / 1_048_576.0),
                        palette.muted,
                    )
                    .px(px(12.))
                    .pb(px(10.)),
                );
            content = content.child(overview);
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

    fn settings_version(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let checking = matches!(self.update_state, UpdateState::Checking);
        let downloading = matches!(self.update_state, UpdateState::Downloading);
        let update = self.available_update.clone();
        let (status, explanation, mark, color) = match (&self.update_state, &update) {
            (UpdateState::Checking, _) => (
                "正在检查更新",
                "正在获取最新的稳定版。".to_owned(),
                Icon::Reset,
                palette.muted,
            ),
            (UpdateState::Downloading, _) => (
                "正在下载并安装更新",
                "完成后应用会自动重启。".to_owned(),
                Icon::Download,
                palette.blue,
            ),
            (UpdateState::Failed(error), Some(update)) => (
                "检查失败，保留上次结果",
                format!("可下载 v{} · {}", update.version, error),
                Icon::Reset,
                palette.warning,
            ),
            (_, Some(update)) => (
                "发现新版本",
                format!("v{} 已发布，可以下载安装。", update.version),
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
        let check = self
            .control(
                "settings-check-update",
                if checking {
                    "检查中"
                } else {
                    "检查更新"
                },
                Tone::Secondary,
                !checking && !downloading,
                palette,
                cx,
                |this, _, cx| this.refresh_update(cx),
            )
            .rounded_full();
        let download = update.as_ref().map(|update| {
            self.control(
                "settings-download-update",
                if downloading {
                    "更新中…"
                } else {
                    "下载更新"
                },
                Tone::Primary,
                update.installable && !downloading,
                palette,
                cx,
                |this, _, cx| this.install_update(cx),
            )
        });
        let logo = self
            .brand
            .clone()
            .map(|image| img(image).size(px(42.)).rounded(px(11.)));
        let mut content = div()
            .flex()
            .flex_col()
            .gap(px(13.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .p(px(13.))
                    .rounded(px(16.))
                    .bg(palette.field)
                    .children(logo)
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("小猪 WordTTS"),
                            )
                            .child(caption(
                                concat!("当前版本  v", env!("CARGO_PKG_VERSION")),
                                palette.muted,
                            )),
                    )
                    .child(
                        caption("稳定版", palette.muted)
                            .px(px(10.))
                            .py(px(5.))
                            .rounded_full()
                            .bg(palette.paper),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.))
                    .px(px(4.))
                    .child(
                        div()
                            .size(px(34.))
                            .flex_none()
                            .rounded_full()
                            .bg(palette.field)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(mark, color, 16.)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(150.))
                            .flex_col()
                            .gap(px(3.))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(status))
                            .child(caption(explanation, palette.muted).line_height(px(19.))),
                    )
                    .children(download)
                    .child(check),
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
        content.child(caption("启动时自动检查更新", palette.muted).px(px(4.)))
    }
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

fn availability(
    item: Option<&ExtensionItem>,
    installed: &'static str,
    absent: &'static str,
    loading: bool,
) -> &'static str {
    match item {
        Some(item) if item.busy => "下载中",
        Some(item) if item.installed => installed,
        Some(_) => absent,
        None if loading => "读取中",
        None => "",
    }
}

fn resource(
    name: &'static str,
    state: &'static str,
    detail: String,
    action: Option<Stateful<Div>>,
    palette: Palette,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(12.))
        .py(px(8.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(title(name, 14.))
                .children((!detail.is_empty()).then(|| caption(detail, palette.muted).truncate())),
        )
        .children((!state.is_empty()).then(|| caption(state, palette.muted).flex_none()))
        .children(action.map(|button| button.h(px(31.)).flex_none()))
}
