use super::*;
use crate::components::document_mark;
use gpui::{Bounds, PathBuilder, canvas};
use wordtts_protocol::DocumentPhase;

impl Desktop {
    pub(super) fn start_screen(
        &mut self,
        p: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Crossfade the home artwork so it doesn't peek out behind the small sheet.
        let cover_opacity = self.document_import.as_ref().map_or(1., |import| {
            1. - import_opacity(
                import.started,
                self.appearance.reduced_motion || cx.reduce_motion() || !window.is_window_active(),
            )
        });
        if cover_opacity <= 0. {
            return div().flex_1().into_any_element();
        }
        let connected = self.client.is_some();
        let idle = self.overlay.is_none() && self.busy.is_none();
        let small = window.viewport_size().height < px(640.);
        let next = if connected {
            self.control(
                "choose-file",
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .child(icon(
                        Icon::Plus,
                        if idle { p.on_action } else { p.muted },
                        16.,
                    ))
                    .child("选择文稿"),
                Tone::Primary,
                idle,
                p,
                cx,
                |this, window, cx| this.show_files(window, cx),
            )
        } else {
            self.control(
                "connect",
                self.busy.unwrap_or("重连后端"),
                Tone::Primary,
                idle,
                p,
                cx,
                |this, _, cx| this.connect(cx),
            )
        };
        let elapsed = self
            .view_motion
            .cover_started
            .get_or_insert_with(Instant::now)
            .elapsed()
            .as_secs_f32();
        let animate = idle
            && !self.appearance.reduced_motion
            && !cx.reduce_motion()
            && window.is_window_active()
            && !self.keyboard_focus;
        let phase = if animate { elapsed } else { 1. };
        if phase < 0.42 {
            window.request_animation_frame();
        }
        let art =
            document_mark::manuscript(p, ease_out(phase / 0.38), ease_out((phase - 0.12) / 0.30));
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .px(px(28.))
            .opacity(cover_opacity)
            .child(
                div()
                    .w_full()
                    .max_w(px(568.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .pb(px(if small { 24. } else { 62. }))
                    .child(art)
                    .child(title("文稿智能配音", if small { 30. } else { 34. }).mt(px(10.)))
                    .child(
                        caption("识别文稿结构，匹配角色音色，按段生成音频", p.muted)
                            .text_size(px(15.))
                            .mt(px(9.)),
                    )
                    .child(
                        next.h(px(44.))
                            .px(px(27.))
                            .text_size(px(15.))
                            .mt(px(if small { 22. } else { 30. })),
                    )
                    .child(caption("或将 DOCX、XLSX 文件拖入窗口", p.muted).mt(px(13.))),
            )
            .into_any_element()
    }

    pub(super) fn document_import_layer(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let importing = self.document_import.as_ref()?;
        let elapsed = importing.started.elapsed().as_secs_f32();
        let filename = importing.filename.clone();
        let label = import_title(importing.phase);
        let reduced =
            self.appearance.reduced_motion || cx.reduce_motion() || !window.is_window_active();
        let opacity = import_opacity(importing.started, reduced);
        let rotation = if reduced {
            -90.
        } else {
            (elapsed * 240.) % 360.
        };
        if !reduced {
            window.request_animation_frame();
        }
        let focus = self.focus_item("document-import-loading", cx);
        let spinner = div()
            .size(px(34.))
            .flex_none()
            .rounded_full()
            .bg(palette.selected)
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        paint_loading_arc(bounds, rotation, palette, window)
                    },
                )
                .size_full(),
            );
        Some(
            div()
                .id("document-import-loading")
                .track_focus(&focus)
                .absolute()
                .inset_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(crate::window_shape::corner_radius(window))
                        .bg(palette.scrim)
                        .opacity(opacity),
                )
                .child(
                    surface(Surface::Sheet, palette)
                        .w(px(340.))
                        .max_w_full()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .px(px(17.))
                        .py(px(14.))
                        .opacity(opacity)
                        .child(spinner)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(title(label, 16.))
                                .child(caption(filename, palette.muted).truncate()),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn import_opacity(started: Instant, reduced: bool) -> f32 {
    if reduced {
        1.
    } else {
        ease_out(started.elapsed().as_secs_f32() / 0.14)
    }
}

fn paint_loading_arc(bounds: Bounds<Pixels>, rotation: f32, palette: Palette, window: &mut Window) {
    let center = bounds.center();
    let radius = bounds.size.width * 0.34;
    let mut path = PathBuilder::stroke(px(2.4));
    for step in 0..=28 {
        let angle = (rotation + step as f32 * 4.5).to_radians();
        let point = point(
            center.x + angle.cos() * radius,
            center.y + angle.sin() * radius,
        );
        if step == 0 {
            path.move_to(point);
        } else {
            path.line_to(point);
        }
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, palette.blue);
    }
}

fn import_title(phase: DocumentPhase) -> &'static str {
    match phase {
        DocumentPhase::Receiving => "正在接收文件",
        DocumentPhase::Reading => crate::READING_DOCUMENT,
        DocumentPhase::Analyzing => "正在识别题型和朗读段落",
        DocumentPhase::Rendering => "正在生成原文预览",
        DocumentPhase::Saving => "正在保存任务",
    }
}
