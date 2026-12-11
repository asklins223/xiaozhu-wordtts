use std::time::Instant;

use gpui::{Context, Div, FontWeight, Stateful, Window, div, img, point, prelude::*, px};
use wordtts_protocol::{AutomationModelKind, ExtensionItem};

use super::{ago, toggle_label};
use crate::audio_import::AudioImportRetry;
use crate::components::motion::translated;
use crate::components::segmented::Segmented;
use crate::components::{Icon, Palette, Tone, caption, icon, title};
use crate::startup::{UpdateState, installer_hint};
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
        let (content, footer) = match self.settings_tab {
            SettingsTab::General => (self.settings_appearance(palette, cx), None),
            SettingsTab::Extensions => (self.settings_resources(palette, cx), None),
            SettingsTab::Data => (self.settings_collection(palette, cx), None),
            SettingsTab::Version => {
                let (content, footer) = self.settings_version(palette, cx);
                (content, Some(footer))
            }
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
            .children(footer)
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
        let model = status.as_ref().map(|status| &status.automation_model);
        let translation = status.as_ref().map(|status| &status.translation_model);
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
        let model_action = model.map(|entry| {
            self.control(
                "settings-automation-model",
                if entry.installed {
                    "重新导入"
                } else {
                    "导入模型"
                },
                Tone::Secondary,
                !self.settings_resource_request,
                palette,
                cx,
                |this, _, cx| this.choose_automation_model(AutomationModelKind::Decision, cx),
            )
        });
        let translation_action = translation.map(|entry| {
            self.control(
                "settings-translation-model",
                if entry.installed {
                    "重新导入"
                } else {
                    "导入模型"
                },
                Tone::Secondary,
                !self.settings_resource_request,
                palette,
                cx,
                |this, _, cx| this.choose_automation_model(AutomationModelKind::Translation, cx),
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
                AutomationModelKind::Decision.label(),
                availability(model, "已导入", "未导入", self.settings_resource_request),
                model.map(|item| item.detail.clone()).unwrap_or_default(),
                model_action,
                palette,
            ))
            .child(resource(
                AutomationModelKind::Translation.label(),
                availability(
                    translation,
                    "已导入",
                    "未导入",
                    self.settings_resource_request,
                ),
                translation
                    .map(|item| item.detail.clone())
                    .unwrap_or_default(),
                translation_action,
                palette,
            ))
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
