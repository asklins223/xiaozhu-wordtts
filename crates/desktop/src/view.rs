use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, Context, Div, DragMoveEvent, ExternalPaths, FontWeight, MouseButton, Pixels, Point,
    Render, Stateful, Window, div, img, list, point, prelude::*, px,
};
use wordtts_protocol::{InputRunStatus, InputUnitStatus, SegmentKind, SourceFormat, Stage};

use crate::components::material::{Surface, backdrop, shadow, surface};
use crate::components::motion::{
    PageMotion, RevealFrame, RevealStates, Transition, ease_out, translated,
};
use crate::components::segmented::SelectionMotion;
use crate::components::selection::{SelectionStates, selection_fill};
use crate::components::timeline::progress_track;
pub(super) use crate::components::timeline::time;
use crate::components::{Icon, Palette, Tone, caption, disclosure_chevron, icon, title, with_tip};
use crate::{
    CloseWindow, Desktop, NoticeKind, OpenDocument, Overlay, TabNext, TabPrevious, fraction, tray,
};

mod flow;
mod overlay;
mod playback;
mod review;
mod split;
mod studio;

#[derive(Default)]
pub(super) struct ViewMotion {
    cover_started: Option<Instant>,
    split: split::Split,
    overlay: overlay::OverlayMotion,
    review: SelectionMotion,
    review_paper: review::ReviewPaperMotion,
    history: SelectionMotion,
    settings: SelectionMotion,
    theme: SelectionMotion,
    paper_category: SelectionMotion,
    batch_mode: SelectionMotion,
    overlay_page: PageMotion,
    pub(super) voice_detail: PageMotion,
    system_input_page: PageMotion,
    textbook_record: PageMotion,
    pub(super) voice_filter: SelectionMotion,
    selection: SelectionStates,
    reveals: RevealStates,
    playback_height: Rc<Cell<Pixels>>,
}

impl ViewMotion {
    pub(crate) fn clear_job(&mut self) {
        self.review_paper.clear();
        self.selection.clear();
        self.reveals.clear();
    }
}

const PLAN_WIDTH: f32 = 376.;
const PLAN_INSET: f32 = 18.;

fn dock_plan(width: Pixels) -> bool {
    width >= px(1000.)
}

const TITLE_BAR_HEIGHT: f32 = 52.;
const TITLE_BAR_LEFT: f32 = if cfg!(target_os = "macos") { 87. } else { 15. };
const TITLE_BAR_RIGHT: f32 = if cfg!(target_os = "windows") { 0. } else { 15. };
const TITLE_BRAND_INSET: f32 = 9.;
pub(crate) const TITLE_LOGO_SIZE: f32 = 23.;

pub(crate) fn title_logo_center() -> Point<Pixels> {
    point(
        px(TITLE_BAR_LEFT + TITLE_BRAND_INSET + TITLE_LOGO_SIZE / 2.),
        px(TITLE_BAR_HEIGHT / 2.),
    )
}

pub(crate) fn title_bar_base() -> Div {
    div()
        .h(px(TITLE_BAR_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.))
        .pl(px(TITLE_BAR_LEFT))
        .pr(px(TITLE_BAR_RIGHT))
}

pub(crate) fn title_bar_drag(region: Div) -> Div {
    #[cfg(target_os = "macos")]
    return region.on_mouse_down(MouseButton::Left, |event, window, _| {
        if event.click_count == 2 {
            window.titlebar_double_click();
        } else {
            window.start_window_move();
        }
    });
    #[cfg(not(target_os = "macos"))]
    region.window_control_area(gpui::WindowControlArea::Drag)
}

/// Windows 的最小化/最大化/关闭三键：自绘外观，命中区交给系统，
/// 双击标题栏最大化、贴边分屏等仍是系统窗口行为。
pub(crate) fn window_controls(window: &Window, palette: Palette) -> Option<Div> {
    if !cfg!(target_os = "windows") {
        return None;
    }
    let maximize = if window.is_maximized() {
        Icon::Restore
    } else {
        Icon::Maximize
    };
    Some(
        div()
            .flex()
            .flex_none()
            .items_center()
            .h_full()
            .ml(px(4.))
            .child(window_control(
                "window-min",
                gpui::WindowControlArea::Min,
                icon(Icon::Minimize, palette.muted, 15.),
                palette,
            ))
            .child(window_control(
                "window-max",
                gpui::WindowControlArea::Max,
                icon(maximize, palette.muted, 15.),
                palette,
            ))
            .child(
                window_control(
                    "window-close",
                    gpui::WindowControlArea::Close,
                    icon(Icon::Close, palette.muted, 15.),
                    palette,
                )
                .rounded_tr(crate::window_shape::corner_radius(window)),
            ),
    )
}

fn window_control(
    id: &'static str,
    area: gpui::WindowControlArea,
    glyph: AnyElement,
    palette: Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(46.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .window_control_area(area)
        .hover(move |style| style.bg(palette.field))
        .active(move |style| style.bg(palette.track))
        .child(glyph)
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.view_motion.reveals.reset_frame();
        self.begin_review_asset_frame();
        let palette = Palette::new(
            self.appearance.theme,
            window.appearance(),
            self.appearance.solid,
        );
        if !self.advance_launch(window, cx) {
            return self.startup_view(palette, window, cx);
        }
        self.begin_workflow_welcome(window, cx);
        let available = dock_plan(window.viewport_size().width);
        let plan = self.showing_plan();
        let docked = self
            .view_motion
            .split
            .arrange(&mut self.overlay, available, plan);
        let animate = available
            && !self.appearance.reduced_motion
            && !cx.reduce_motion()
            && (!self.keyboard_focus || self.view_motion.split.resizing);
        let closing = self.view_motion.overlay.closing_plan();
        let reserved = px(self
            .view_motion
            .split
            .sample(docked, closing, animate, Instant::now()));
        if self.view_motion.split.resizing {
            window.request_animation_frame();
        }
        let width = window.viewport_size().width - reserved;
        let top = self.title_bar(palette, window, cx);
        let main = if self.job.is_some() {
            self.view_motion.cover_started = None;
            self.workspace(width, palette, window, cx)
        } else {
            self.start_screen(palette, window, cx)
        };
        let footer = self.footer(window.viewport_size().width, palette, cx);
        let workflow_welcome = self.workflow_welcome_layer(window, palette, cx);
        let dock = docked.then(|| self.plan_view(None, palette, window, cx));
        let layer = self
            .overlay_frame(window, cx)
            .filter(|(overlay, _)| !docked || *overlay != Overlay::Automation)
            .map(|(overlay, frame)| self.overlay_view(overlay, frame, palette, window, cx));
        let import_layer = self.document_import_layer(palette, window, cx);
        let drop_layer = self.file_drop_layer(window, palette, cx);
        let notice = self.notice_layer(palette, window);
        if let Some(next) = self.focus_after_render.take() {
            let handle = self.focus_item(next, cx);
            window.on_next_frame(move |window, cx| window.focus(&handle, cx));
        }

        let view = div()
            .id("wordtts")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_color(palette.ink)
            .text_size(px(14.))
            .on_action(cx.listener(|this, _: &TabNext, window, cx| {
                if this.document_import.is_some() {
                    cx.stop_propagation();
                    return;
                }
                this.keyboard_focus = true;
                window.focus_next(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &TabPrevious, window, cx| {
                if this.document_import.is_some() {
                    cx.stop_propagation();
                    return;
                }
                this.keyboard_focus = true;
                window.focus_prev(cx);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.keyboard_focus {
                        this.keyboard_focus = false;
                        cx.notify();
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &OpenDocument, window, cx| {
                if this.overlay.is_none() && this.document_import.is_none() {
                    this.show_files(window, cx);
                }
            }))
            .on_action(cx.listener(|_, _: &CloseWindow, window, _| tray::close_window(window)))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape"
                    && !event.is_held
                    && this.document_import.is_none()
                {
                    if this.front_panel() == Some(Overlay::Automation) {
                        this.close_overlay_panel(window, cx);
                    } else if this.overlay.is_some() {
                        this.dismiss_overlay(window, cx);
                    } else if !this.dismiss_workflow_welcome(cx) && this.review.entry_open {
                        this.leave_input_view(cx);
                    }
                }
            }))
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                    if this.update_file_drop(event.drag(cx).paths()) {
                        cx.notify();
                    }
                }),
            )
            .on_drop(cx.listener(|this, event: &ExternalPaths, _, cx| {
                this.receive_files(event.paths(), cx);
            }))
            .child(backdrop(
                palette,
                crate::window_shape::corner_radius(window),
            ))
            .child(top)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .pr(reserved)
                    .child(main),
            )
            .child(footer)
            .children(workflow_welcome)
            .children(dock)
            .children(layer)
            .children(notice)
            .children(import_layer)
            .children(drop_layer)
            .into_any_element();
        if self.view_motion.reveals.animating() {
            window.request_animation_frame();
        }
        view
    }
}

impl Desktop {
    /// Enter/exit progress for disclosures such as answer lists and detail sections.
    pub(super) fn reveal(&self, id: impl Into<String>, open: bool) -> RevealFrame {
        self.view_motion.reveals.sample(
            id,
            open,
            !self.appearance.reduced_motion && !self.keyboard_focus,
            Instant::now(),
            Duration::from_millis(190),
            Duration::from_millis(140),
        )
    }

    /// Enter/exit progress for dropdown menus, which should settle faster.
    pub(super) fn menu_reveal(&self, id: impl Into<String>, open: bool) -> RevealFrame {
        self.view_motion.reveals.sample(
            id,
            open,
            !self.appearance.reduced_motion && !self.keyboard_focus,
            Instant::now(),
            Duration::from_millis(160),
            Duration::from_millis(110),
        )
    }

    pub(super) fn selectable_control(
        &mut self,
        id: &str,
        child: impl IntoElement,
        selected: bool,
        enabled: bool,
        palette: Palette,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Div {
        self.selectable_control_inset(id, child, selected, enabled, palette, cx, px(12.), action)
    }

    pub(super) fn selectable_control_flush(
        &mut self,
        id: &str,
        child: impl IntoElement,
        selected: bool,
        enabled: bool,
        palette: Palette,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Div {
        self.selectable_control_inset(id, child, selected, enabled, palette, cx, px(0.), action)
    }

    fn selectable_control_inset(
        &mut self,
        id: &str,
        child: impl IntoElement,
        selected: bool,
        enabled: bool,
        palette: Palette,
        cx: &mut Context<Self>,
        inset: Pixels,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Div {
        let control = self
            .control(id, child, Tone::Plain, enabled, palette, cx, action)
            .relative()
            .w_full()
            .h_auto()
            .self_stretch()
            .px(inset);
        div()
            .relative()
            .flex()
            .w_full()
            .h(px(36.))
            .child(selection_fill(
                &self.view_motion.selection,
                id,
                selected,
                palette.selected,
                10.,
                !self.appearance.reduced_motion && !self.keyboard_focus && !cx.reduce_motion(),
            ))
            .child(control)
    }

    fn title_bar(&mut self, palette: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let active = self.overlay.is_none();
        let can_open = active && self.client.is_some() && self.busy.is_none();
        let filename = self.job.as_ref().map(|job| job.manuscript.filename.clone());
        let utilities = [
            (
                "open",
                "导入文稿",
                Icon::Plus,
                Desktop::show_files as fn(&mut Desktop, &mut Window, &mut Context<Desktop>),
            ),
            ("history", "历史任务", Icon::History, Desktop::show_history),
            ("settings", "设置中心", Icon::Gear, Desktop::show_settings),
        ]
        .into_iter()
        .filter(|(id, _, _, _)| *id != "open" || filename.is_some())
        .map(|(id, label, symbol, action)| {
            let has_update = id == "settings" && self.available_update.is_some();
            let glyph = div()
                .relative()
                .size(px(19.))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(symbol, palette.muted, 17.))
                .when(has_update, |glyph| {
                    glyph.child(
                        div()
                            .absolute()
                            .top(px(-1.))
                            .right(px(-2.))
                            .size(px(8.))
                            .rounded_full()
                            .bg(palette.error)
                            .border_1()
                            .border_color(palette.glass),
                    )
                });
            with_tip(
                self.control(id, glyph, Tone::Quiet, can_open, palette, cx, action)
                    .w(px(34.))
                    .px_0(),
                if has_update {
                    "设置中心 · 有新版本"
                } else {
                    label
                },
                palette,
            )
        })
        .collect::<Vec<_>>();
        let appearance = with_tip(
            self.control(
                "appearance",
                icon(Icon::Theme, palette.muted, 17.),
                Tone::Quiet,
                active,
                palette,
                cx,
                |this, window, cx| this.present(Overlay::Appearance, window, cx),
            )
            .w(px(34.))
            .px_0(),
            "外观",
            palette,
        );
        title_bar_base()
            .child(self.title_bar_brand(true))
            .child(title_bar_drag(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .justify_center()
                    .items_center()
                    .children(
                        filename.map(|name| caption(name, palette.muted).truncate().max_w_full()),
                    ),
            ))
            .child(
                surface(Surface::Toolbar, palette)
                    .flex()
                    .flex_none()
                    .items_center()
                    .p(px(2.))
                    .gap(px(1.))
                    .rounded_full()
                    .children(utilities)
                    .child(appearance),
            )
            .children(window_controls(window, palette))
    }

    pub(crate) fn title_bar_brand(&self, icon_visible: bool) -> Div {
        let logo = div().size(px(TITLE_LOGO_SIZE)).children(
            self.brand
                .clone()
                .filter(|_| icon_visible)
                .map(|brand| img(brand).size_full().rounded(px(TITLE_LOGO_SIZE * 0.26))),
        );
        title_bar_drag(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(7.))
                .pl(px(TITLE_BRAND_INSET))
                .h_full()
                .child(logo)
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("小猪 WordTTS"),
                ),
        )
    }

    fn workspace(
        &mut self,
        width: Pixels,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.review.model.is_some() {
            return self.review_workspace(width.into(), palette, window, cx);
        }
        let narrow = width < px(860.);
        let stage = self.visible_stage();
        let flow = self.flow_entry(palette, cx);
        let paper = self.manuscript_view(palette, cx);
        let inspector = (!matches!(stage, Stage::Draft | Stage::Failed))
            .then(|| self.inspector(narrow, palette, window, cx));
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .justify_center()
            .px(px(
                25. + 28. * ((f32::from(width) - 720.) / 280.).clamp(0., 1.)
            ))
            .child(
                div()
                    .size_full()
                    .max_w(px(952.))
                    .flex()
                    .flex_col()
                    .pb(px(15.))
                    .child(
                        div()
                            .flex_none()
                            .w_full()
                            .h(px(51.))
                            .flex()
                            .items_center()
                            .justify_end()
                            .child(flow),
                    )
                    .child(
                        div()
                            .flex_1()
                            .w_full()
                            .min_h_0()
                            .flex()
                            .when(narrow, |region| region.flex_col().gap(px(9.)))
                            .when(!narrow, |region| region.items_start().pb(px(7.)))
                            .child(paper)
                            .children(inspector),
                    ),
            )
            .into_any_element()
    }

    fn manuscript_view(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let job = self.job.as_ref().unwrap();
        let headline = job.manuscript.title.clone();
        let format = job.manuscript.format.extension().to_uppercase();
        let editable = matches!(job.stage, Stage::Draft | Stage::Failed)
            && !job.archived
            && self.workflow.allows_manual_changes();
        let count = job
            .manuscript
            .segments
            .iter()
            .filter(|s| s.included)
            .count();
        let total = job.manuscript.segments.len();
        let playback = self.scrubber(palette, cx);
        let scroll_inset = playback.as_ref().map_or(px(0.), |dock| dock.scroll_inset);
        let entity = cx.entity();
        let document = list(self.manuscript.clone(), move |index, _, cx| {
            entity.update(cx, |this, cx| this.segment_row(index, palette, cx))
        })
        .size_full()
        .pb(scroll_inset);
        surface(Surface::Paper, palette)
            .relative()
            .flex_1()
            .min_w_0()
            .min_h(px(210.))
            .h_full()
            .flex()
            .flex_col()
            .px(px(29.))
            .py(px(25.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(icon(Icon::Paper, palette.muted, 14.))
                    .child(caption(
                        if editable {
                            format!("选择朗读段落 · {format}")
                        } else {
                            format!("音频预览 · {format}")
                        },
                        palette.muted,
                    ))
                    .children(editable.then(|| {
                        self.control(
                            "manual-select-all",
                            if count == total {
                                "取消全选"
                            } else {
                                "全选"
                            },
                            Tone::Quiet,
                            self.busy.is_none() && self.overlay.is_none(),
                            palette,
                            cx,
                            move |this, _, cx| this.set_manual_selection(None, count != total, cx),
                        )
                    })),
            )
            .child(title(headline, 31.).truncate().mt(px(7.)).mb(px(16.)))
            .child(div().flex_1().min_h_0().overflow_hidden().child(document))
            .children(playback.map(|dock| dock.element))
    }

    fn set_manual_selection(&mut self, id: Option<u32>, included: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() || !self.workflow.allows_manual_changes() || self.overlay.is_some() {
            return;
        }
        if let Some(job) = self
            .job
            .as_mut()
            .filter(|job| !job.archived && matches!(job.stage, Stage::Draft | Stage::Failed))
        {
            self.workflow.original_selection.get_or_insert_with(|| {
                job.manuscript.segments.iter().map(|s| s.included).collect()
            });
            for s in &mut job.manuscript.segments {
                if id.is_none_or(|id| id == s.id) {
                    s.included = included;
                }
            }
            if self.plan_docked() {
                self.reload_workflow_plan(cx);
            }
            cx.notify();
        }
    }

    fn segment_row(
        &mut self,
        index: usize,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(job) = self.job.as_ref() else {
            return div().into_any_element();
        };
        let Some(segment) = job.manuscript.segments.get(index) else {
            return div().into_any_element();
        };
        let id = segment.id;
        let kind = segment.kind;
        let body = segment.text.clone();
        let included = segment.included;
        let editable = matches!(job.stage, Stage::Draft | Stage::Failed)
            && !job.archived
            && self.workflow.allows_manual_changes();
        let is_sheet = job.manuscript.format == SourceFormat::Xlsx;
        let location = is_sheet.then(|| segment.location.clone());
        let selected = self.selected == Some(id) && (included || self.player.is_some());
        let controls = self.overlay.is_none();
        let keyboard_focus = self.keyboard_focus;
        let focus = self.focus_item(&format!("segment-{id}"), cx);
        let focus_on_click = focus.clone();
        let (font_size, leading, vertical, color) = match kind {
            SegmentKind::Heading => (17., 24., 3., palette.ink),
            SegmentKind::Reference => (13.5, 22., 0., palette.muted),
            SegmentKind::Text => (
                18.,
                28.,
                4.,
                if included { palette.ink } else { palette.muted },
            ),
        };
        let text = div()
            .flex_1()
            .min_w_0()
            .py(px(vertical))
            .rounded(px(4.))
            .when(selected, |text| text.bg(palette.selected))
            .children(location.map(|location| caption(location, palette.muted)))
            .child(
                div()
                    .pl(px(8.))
                    .pr(px(4.))
                    .text_size(px(font_size))
                    .line_height(px(leading))
                    .text_color(color)
                    .when(kind == SegmentKind::Text, |text| {
                        text.font_family("Georgia")
                    })
                    .when(kind == SegmentKind::Heading, |text| {
                        text.font_weight(FontWeight::SEMIBOLD)
                    })
                    .child(body),
            );

        let marker = if editable {
            div()
                .size(px(18.))
                .flex_none()
                .rounded(px(5.))
                .border_1()
                .border_color(if included {
                    palette.blue
                } else {
                    palette.muted
                })
                .flex()
                .items_center()
                .justify_center()
                .when(included, |d| {
                    d.bg(palette.blue)
                        .child(icon(Icon::Check, palette.on_action, 13.))
                })
                .into_any_element()
        } else {
            div()
                .size(px(23.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |marker| {
                    marker.child(div().w(px(2.)).h(px(16.)).rounded_full().bg(palette.blue))
                })
                .into_any_element()
        };
        let tag = (!editable)
            .then(|| self.audio_tag(id, "", palette, cx))
            .flatten();

        div()
            .id(("manuscript-line", index))
            .w_full()
            .flex()
            .items_center()
            .gap(px(4.))
            .py(px(1.))
            .pr(px(4.))
            .rounded(px(6.))
            .children(tag)
            .border_2()
            .border_color(gpui::transparent_black())
            .when(controls, |row| {
                row.track_focus(&focus)
                    .cursor_pointer()
                    .when(keyboard_focus, |row| {
                        row.focus(move |style| style.border_color(palette.focus))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&focus_on_click, cx);
                        if editable {
                            this.set_manual_selection(Some(id), !included, cx);
                        } else {
                            this.select_segment(id, cx);
                        }
                    }))
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space")
                            && !event.is_held
                        {
                            if editable {
                                this.set_manual_selection(Some(id), !included, cx);
                            } else {
                                this.select_segment(id, cx);
                            }
                            cx.stop_propagation();
                        }
                    }))
            })
            .child(marker)
            .children(editable.then(|| caption(format!("{id:02}"), palette.muted).ml(px(4.))))
            .child(text)
            .into_any_element()
    }

    fn inspector(
        &mut self,
        narrow: bool,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let stage = self.visible_stage();
        let controls = self.overlay.is_none();
        let panel = match stage {
            Stage::Draft | Stage::Failed => return div().into_any_element(),
            Stage::Generating => self.generating(palette, window),
            Stage::Ready => div()
                .flex()
                .flex_col()
                .gap(px(7.))
                .child(title("试听音频", 24.))
                .child(
                    self.control(
                        "adjust-voice",
                        "调整朗读",
                        Tone::Quiet,
                        controls && self.busy.is_none(),
                        palette,
                        cx,
                        |this, window, cx| this.adjust(window, cx),
                    )
                    .justify_start()
                    .px(px(6.)),
                ),
            Stage::Accepted => self.delivery_panel(palette),
        };
        surface(Surface::Dock, palette)
            .flex_none()
            .when(narrow, |panel| panel.w_full())
            .when(!narrow, |panel| panel.w(px(275.)).ml(px(-13.)).mt(px(66.)))
            .p(px(if narrow { 12. } else { 16. }))
            .child(panel)
            .into_any_element()
    }

    fn generating(&mut self, palette: Palette, window: &Window) -> Div {
        let paused = self.job.as_ref().is_some_and(|job| job.generation_paused);
        let panel = div().flex().flex_col().gap(px(9.)).child(title(
            if paused {
                "生成已暂停"
            } else {
                "生成音频"
            },
            24.,
        ));
        let Some(status) = self.progress.as_ref() else {
            return panel;
        };
        let label = if paused {
            "已暂停"
        } else {
            status.phase.as_deref().unwrap_or("正在生成")
        }
        .to_owned();
        let number = format!("{} / {} 段", status.generated, status.total);
        let value = self.animated_fraction(fraction(status), window);
        panel.child(progress_bar(&label, number, value, palette))
    }

    fn delivery_panel(&mut self, palette: Palette) -> Div {
        let input = self
            .system_input
            .state
            .as_ref()
            .filter(|i| self.job.as_ref().is_some_and(|j| i.current_for(j)));
        let mut panel = div().flex().flex_col().gap(px(10.)).child(
            div()
                .flex()
                .items_center()
                .gap(px(7.))
                .child(icon(Icon::Check, palette.success, 18.))
                .child(title(
                    if self.job.as_ref().is_some_and(|job| {
                        job.approval == Some(wordtts_protocol::AudioApproval::Automatic)
                    }) {
                        "文件已核验 · 自动"
                    } else {
                        "音频已确认"
                    },
                    22.,
                )),
        );
        let excluded = self.job.as_ref().map_or(0, |job| {
            job.manuscript
                .segments
                .iter()
                .filter(|segment| !segment.included)
                .count()
        });
        if excluded > 0 {
            panel = panel.child(caption(
                format!("{excluded} 段未交付 · 未选入本次朗读"),
                palette.warning,
            ));
        }
        if let Some(input) = input.filter(|state| state.status.is_active()) {
            let verified = input
                .units
                .iter()
                .filter(|unit| unit.status == InputUnitStatus::Confirmed)
                .count();
            let total = input.units.len();
            panel = panel.child(progress_bar(
                "已核对",
                format!("{verified} / {total} 条"),
                verified as f32 / total.max(1) as f32,
                palette,
            ));
        }
        panel
    }

    fn animated_fraction(&mut self, target: f32, window: &Window) -> f32 {
        let now = Instant::now();
        if self.appearance.reduced_motion {
            self.progress_motion = Transition::at(target, now);
            return target;
        }
        self.progress_motion
            .retarget(target, now, Duration::from_millis(160));
        let (value, moving) = self.progress_motion.sample(now);
        if moving {
            window.request_animation_frame();
        }
        value
    }

    fn footer(&mut self, width: Pixels, palette: Palette, cx: &mut Context<Self>) -> Div {
        use crate::components::workflow_orb::{BOTTOM, anchor_right};

        let compact = width < px(720.);
        let idle = self.overlay.is_none() && self.busy.is_none();
        let mut status = self
            .error
            .as_ref()
            .or_else(|| {
                self.job
                    .as_ref()
                    .filter(|job| job.stage == Stage::Failed)
                    .and_then(|job| job.error.as_ref())
            })
            .map(|error| (error.clone(), palette.error));
        let selected = self.job.as_ref().map_or(0, |job| {
            job.manuscript
                .segments
                .iter()
                .filter(|s| s.included)
                .count()
        });
        let mut primary = None;
        let mut secondary = None;
        if self.job.is_some() {
            let stage = self.visible_stage();
            if status.is_none() {
                let note = match stage {
                    Stage::Draft | Stage::Failed => {
                        let all = self.job.as_ref().unwrap().manuscript.segments.len();
                        format!("已选 {selected} / {all} 段音频")
                    }
                    Stage::Generating => "生成中".into(),
                    Stage::Ready => format!("{selected} 段可试听"),
                    Stage::Accepted => format!("{selected} 段 · MP3"),
                };
                status = Some((note, palette.muted));
            }
            if let Some(busy) = self.busy {
                primary = Some(self.control(
                    "busy",
                    busy,
                    Tone::Primary,
                    false,
                    palette,
                    cx,
                    |_, _, _| {},
                ));
            } else if self.review.entry_open
                && !self.plan_docked()
                && let Some(state) = self.workflow_input()
            {
                if state.can_run() {
                    let label = if state.status == InputRunStatus::Ready {
                        "开始录入".to_owned()
                    } else if state.status == InputRunStatus::Cancelled {
                        "继续录入".to_owned()
                    } else {
                        let count = state
                            .units
                            .iter()
                            .filter(|unit| unit.status.can_attempt())
                            .count();
                        format!("重试剩余 {count} 条")
                    };
                    primary = Some(self.control(
                        "system-input-run",
                        label,
                        Tone::Primary,
                        idle && self.workflow.allows_manual_changes(),
                        palette,
                        cx,
                        |this, _, cx| this.run_system_input(cx),
                    ));
                } else if !state.status.is_active() {
                    let complete = state.status == InputRunStatus::Succeeded;
                    primary = Some(self.control(
                        "system-input-finish",
                        if complete { "完成" } else { "返回文稿" },
                        if complete {
                            Tone::Primary
                        } else {
                            Tone::Secondary
                        },
                        idle,
                        palette,
                        cx,
                        |this, _, cx| this.leave_input_view(cx),
                    ));
                } else if self.error.is_none() {
                    status = Some(("可以切回文稿，录入会继续".into(), palette.muted));
                }
            } else {
                match stage {
                    Stage::Draft | Stage::Failed => {
                        if self
                            .job
                            .as_ref()
                            .is_some_and(|job| job.stage == Stage::Draft)
                        {
                            secondary = Some(self.control(
                                "import-existing-audio",
                                "导入已有音频",
                                Tone::Quiet,
                                idle,
                                palette,
                                cx,
                                |this, window, cx| this.show_audio_files(window, cx),
                            ));
                        }
                        primary = Some(self.control(
                            "reading-settings",
                            "朗读设置",
                            Tone::Secondary,
                            idle,
                            palette,
                            cx,
                            |this, window, cx| this.present(Overlay::ReadingSettings, window, cx),
                        ));
                    }
                    Stage::Ready | Stage::Accepted => {
                        let can_enter = self.entry_available();
                        let export = self.control(
                            "export",
                            "导出音频",
                            if can_enter || self.plan_docked() {
                                Tone::Secondary
                            } else {
                                Tone::Primary
                            },
                            idle,
                            palette,
                            cx,
                            |this, window, cx| this.choose_export(window, cx),
                        );
                        if can_enter && !self.plan_docked() {
                            secondary = Some(export);
                            let label = match self
                                .system_input
                                .state
                                .as_ref()
                                .filter(|i| self.job.as_ref().is_some_and(|j| i.current_for(j)))
                                .map(|state| state.status)
                            {
                                Some(status) if status.is_active() => "录入进度",
                                Some(InputRunStatus::Succeeded) => "录入结果",
                                Some(_) => "查看录入任务",
                                None => "系统录入",
                            };
                            primary = Some(self.control(
                                "system-input",
                                label,
                                Tone::Primary,
                                idle,
                                palette,
                                cx,
                                |this, _, cx| this.show_system_input(cx),
                            ));
                        } else {
                            primary = Some(export);
                        }
                    }
                    Stage::Generating => {
                        let paused = self.job.as_ref().is_some_and(|job| job.generation_paused);
                        secondary = Some(self.control(
                            "generation-pause",
                            if paused { "继续生成" } else { "暂停" },
                            Tone::Secondary,
                            idle,
                            palette,
                            cx,
                            // paused 是按钮当前状态，点击后切到相反状态。
                            move |this, _, cx| this.set_generation_paused(!paused, cx),
                        ));
                        primary = Some(self.control(
                            "generation-stop",
                            "停止",
                            Tone::Quiet,
                            idle,
                            palette,
                            cx,
                            |this, _, cx| this.stop_generation(cx),
                        ));
                    }
                }
            }
        }
        let workflow = self.workflow_button(
            idle || (self.overlay.is_none() && self.workflow.active()),
            palette,
            cx,
        );
        if self.error.is_none()
            && !self.workflow_open()
            && let Some(message) = self.workflow_message()
        {
            status = Some((message, palette.muted));
        }
        let plan_button = (!self.workflow.active()
            && self.job.as_ref().is_some_and(|j| !j.archived)
            && matches!(
                self.visible_stage(),
                Stage::Draft | Stage::Failed | Stage::Ready | Stage::Accepted
            )
            && !self
                .system_input
                .state
                .as_ref()
                .is_some_and(|s| s.status.is_active())
            && self.audio_import_state.is_none())
        .then(|| {
            let draft =
                !self.plan_docked() && matches!(self.visible_stage(), Stage::Draft | Stage::Failed);
            self.control(
                "execution-plan",
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(crate::components::document_mark::mark(
                        if !idle {
                            palette.muted
                        } else if draft {
                            palette.on_action
                        } else {
                            palette.selected_text
                        },
                        16.,
                    ))
                    .child(self.plan_button_label(compact)),
                if draft {
                    Tone::Primary
                } else {
                    Tone::Secondary
                },
                idle,
                palette,
                cx,
                |this, window, cx| this.present(Overlay::Automation, window, cx),
            )
            .rounded_full()
        });
        if self.workflow.active() {
            if self.visible_stage() != Stage::Generating {
                secondary = None;
            }
            primary = Some(self.control(
                "workflow-progress",
                "执行状态",
                Tone::Secondary,
                self.overlay.is_none(),
                palette,
                cx,
                |this, window, cx| this.present(Overlay::Automation, window, cx),
            ));
        }
        let reconnect = idle
            && self.error.is_some()
            && self
                .job
                .as_ref()
                .is_some_and(|job| job.stage == Stage::Generating);
        let copy = self.available_task_config_copy().map(|target| {
            self.control(
                "copy-task-config",
                target.label(),
                Tone::Quiet,
                idle,
                palette,
                cx,
                move |this, _, cx| this.copy_task_config(target, cx),
            )
        });
        if status.is_none() && primary.is_none() {
            return div()
                .absolute()
                .right(anchor_right(width))
                .bottom(px(BOTTOM))
                .children(workflow);
        }
        let text = status.map(|(message, color)| {
            with_tip(
                caption(message.lines().collect::<Vec<_>>().join(" "), color)
                    .id("task-footer-status")
                    .truncate(),
                message,
                palette,
            )
        });
        let dock = surface(Surface::Dock, palette)
            .min_h(px(47.))
            .flex_1()
            .min_w_0()
            .max_w(px(810.))
            .flex()
            .items_center()
            .gap(px(if compact { 6. } else { 10. }))
            .px(px(9.))
            .py(px(6.))
            .child(div().flex_1().min_w_0().pl(px(9.)).children(text))
            .when(reconnect, |bar| {
                bar.child(self.control(
                    "reconnect",
                    "刷新任务",
                    Tone::Secondary,
                    true,
                    palette,
                    cx,
                    |this, _, cx| this.connect(cx),
                ))
            })
            .when(self.adjustments.is_some(), |bar| {
                bar.child(self.control(
                    "discard-reading-adjustments",
                    "取消调整",
                    Tone::Quiet,
                    idle,
                    palette,
                    cx,
                    |this, _, cx| this.discard_reading_adjustments(cx),
                ))
            })
            .children(copy.map(|button| button.when(compact, |button| button.px(px(8.)))))
            .children(secondary.map(|button| button.when(compact, |button| button.px(px(8.)))))
            .children(primary.map(|button| {
                button
                    .rounded_full()
                    .px(px(if compact { 10. } else { 15. }))
            }))
            .children(plan_button);
        let has_workflow = workflow.is_some();
        div()
            .px(px(if compact { 12. } else { 25. }))
            .pb(px(BOTTOM))
            .flex_none()
            .w_full()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(crate::components::workflow_orb::ROW_WIDTH))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(crate::components::workflow_orb::GAP))
                    .when(has_workflow && !compact, |row| {
                        row.child(
                            div()
                                .w(px(crate::components::workflow_orb::DIAMETER))
                                .flex_none(),
                        )
                    })
                    .child(dock)
                    .children(workflow),
            )
    }

    fn notice_layer(&mut self, palette: Palette, window: &Window) -> Option<AnyElement> {
        let (text, busy, since) = {
            let notice = self.notice.as_ref()?;
            (
                notice.text.clone(),
                notice.kind == NoticeKind::Busy,
                notice.since,
            )
        };
        let elapsed = since.elapsed().as_secs_f32();
        let duration = crate::SAVE_NOTICE_DURATION.as_secs_f32();
        let fade = crate::SAVE_NOTICE_FADE.as_secs_f32();
        if !busy && elapsed >= duration {
            self.notice = None;
            return None;
        }
        let reduced = self.appearance.reduced_motion;
        let alpha = if busy {
            1.
        } else {
            ease_out(elapsed / 0.18).min(1. - ease_out((elapsed - (duration - fade)) / fade))
        };
        let offset = if reduced { 0. } else { (1. - alpha) * 8. };
        if !busy && (elapsed < 0.18 || elapsed >= duration - fade) {
            window.request_animation_frame();
        }
        let status = if busy { format!("{text}…") } else { text };
        Some(
            translated(
                surface(Surface::Popover, palette)
                    .absolute()
                    .right(px(25.))
                    .bottom(px(88.))
                    .max_w(px(430.))
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .px(px(14.))
                    .py(px(10.))
                    .opacity(alpha)
                    .child(icon(
                        if busy { Icon::Download } else { Icon::Check },
                        if busy { palette.blue } else { palette.success },
                        17.,
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.ink)
                            .child(status),
                    ),
                point(px(0.), px(offset)),
            )
            .into_any_element(),
        )
    }

    pub(crate) fn visible_stage(&self) -> Stage {
        if self.adjustments.is_some() {
            Stage::Draft
        } else {
            self.job.as_ref().unwrap().stage
        }
    }

    fn entry_flow_is_current(&self) -> bool {
        self.job.is_some()
            && self.visible_stage() == Stage::Accepted
            && (self.workflow_input().is_some()
                || matches!(
                    self.overlay,
                    Some(
                        Overlay::SystemInput
                            | Overlay::SystemInputBatch
                            | Overlay::SystemInputReconcile(_)
                    )
                ))
    }
}

fn row_with_icon(text: impl Into<gpui::SharedString>, symbol: Icon, color: gpui::Rgba) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(7.))
        .child(div().min_w_0().truncate().child(text.into()))
        .child(icon(symbol, color, 15.))
}

pub(super) fn row_with_disclosure(
    text: impl Into<gpui::SharedString>,
    progress: f32,
    color: gpui::Rgba,
) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(7.))
        .child(div().min_w_0().truncate().child(text.into()))
        .child(disclosure_chevron(progress, color, 12.))
}

pub(super) fn progress_bar(label: &str, number: String, value: f32, palette: Palette) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .w_full()
                .flex()
                .justify_between()
                .items_center()
                .gap(px(6.))
                .child(caption(label.to_owned(), palette.muted))
                .child(caption(number, palette.selected_text)),
        )
        .child(progress_track(value, palette))
}

fn sheet_shadow(palette: Palette) -> gpui::BoxShadow {
    shadow(palette, 1.)
}
