use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, AppContext, Context, Div, FontWeight, PathBuilder, Render, RenderImage, Rgba,
    SharedString, Stateful, Window, canvas, div, point, prelude::*, px,
};

use crate::Desktop;

pub(crate) mod document_mark;
pub(crate) mod frosted_edge;
pub(crate) mod material;
pub(crate) mod motion;
pub(crate) mod segmented;
pub(crate) mod selection;
pub(crate) mod text_editor;
pub(crate) mod timeline;
pub(crate) mod workflow_orb;

pub use material::Palette;

pub fn brand() -> Option<Arc<RenderImage>> {
    let bytes = include_bytes!("../assets/brand.png");
    let pixels = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();
    Some(image_frame(pixels))
}

pub fn image_frame(mut pixels: image::RgbaImage) -> Arc<RenderImage> {
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new([image::Frame::new(pixels)]))
}

#[derive(Clone, Copy)]
pub enum Tone {
    Primary,
    Secondary,
    Quiet,
    Neutral,
    Selected,
    Plain,
    Bare,
}

impl Tone {
    fn accepts_click(self, count: usize) -> bool {
        // Compact overlays can put a new primary action directly under their launcher.
        !matches!(self, Self::Primary) || count <= 1
    }
}

impl Desktop {
    pub fn control(
        &mut self,
        id: &str,
        child: impl IntoElement,
        tone: Tone,
        enabled: bool,
        palette: Palette,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let mut button = div()
            .id(SharedString::from(id.to_owned()))
            .h(px(36.))
            .px(px(12.))
            .min_w_0()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .rounded(px(10.))
            .when(matches!(tone, Tone::Primary), |button| {
                button.rounded_full()
            })
            .border_2()
            .border_color(gpui::transparent_black())
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM);
        if !enabled {
            return button
                .when(
                    !matches!(tone, Tone::Quiet | Tone::Neutral | Tone::Plain | Tone::Bare),
                    |button| button.bg(palette.field),
                )
                .text_color(palette.muted)
                .child(child);
        }
        let focus = self.focus_item(id, cx);
        let show_keyboard_focus = self.keyboard_focus;
        let action = Rc::new(action);
        button = match tone {
            Tone::Primary => button
                .bg(palette.action)
                .text_color(palette.on_action)
                .hover(move |style| style.bg(palette.hover))
                .active(move |style| style.bg(palette.pressed)),
            Tone::Secondary => button
                .bg(palette.field)
                .text_color(palette.ink)
                .hover(move |style| style.bg(palette.selected))
                .active(move |style| style.bg(palette.track)),
            Tone::Quiet => button
                .text_color(palette.muted)
                .hover(move |style| style.bg(palette.field).text_color(palette.ink))
                .active(move |style| style.bg(palette.track)),
            Tone::Neutral => button
                .text_color(palette.ink)
                .hover(move |style| style.bg(palette.field))
                .active(move |style| style.bg(palette.track)),
            Tone::Selected => button
                .bg(palette.selected)
                .text_color(palette.selected_text)
                .active(move |style| style.bg(palette.track)),
            Tone::Plain => button
                .text_color(palette.ink)
                .hover(move |style| style.border_color(palette.border))
                .active(move |style| style.border_color(palette.focus)),
            Tone::Bare => button.text_color(palette.ink),
        };
        button
            .cursor_pointer()
            .track_focus(&focus)
            .when(show_keyboard_focus, |button| {
                button.focus(move |style| style.border_color(palette.focus))
            })
            .on_click(cx.listener({
                let action = action.clone();
                move |this, event: &gpui::ClickEvent, window, cx| {
                    if !tone.accepts_click(event.click_count()) {
                        cx.stop_propagation();
                        return;
                    }
                    window.focus(&focus, cx);
                    this.keyboard_focus = false;
                    action(this, window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_key_down(
                cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.is_held {
                        this.keyboard_focus = true;
                        action(this, window, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
            )
            .child(child)
    }
}

pub fn caption(text: impl Into<SharedString>, tone: Rgba) -> Div {
    div()
        .text_color(tone)
        .text_size(px(12.))
        .line_height(px(18.))
        .child(text.into())
}

pub fn title(text: impl Into<SharedString>, pixels: f32) -> Div {
    div()
        .text_size(px(pixels))
        .line_height(px(pixels + 8.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

pub fn with_tip(
    element: Stateful<Div>,
    label: impl Into<SharedString>,
    palette: Palette,
) -> Stateful<Div> {
    let label = label.into();
    element.tooltip(move |_, cx| {
        cx.new(|_| Tooltip {
            label: label.clone(),
            palette,
        })
        .into()
    })
}

struct Tooltip {
    label: SharedString,
    palette: Palette,
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        material::surface(material::Surface::Popover, self.palette)
            .max_w(px(360.))
            .px(px(8.))
            .py(px(4.))
            .rounded(px(8.))
            .child(caption(self.label.clone(), self.palette.ink))
    }
}

#[derive(Clone, Copy)]
pub enum Icon {
    Arrow,
    Chevron,
    ChevronLeft,
    ChevronRight,
    Check,
    Plus,
    History,
    Theme,
    Paper,
    Waveform,
    Microphone,
    Play,
    Pause,
    Stop,
    Close,
    Reset,
    Download,
    Gear,
    Minimize,
    Maximize,
    Restore,
}

pub fn icon(symbol: Icon, color: Rgba, size: f32) -> AnyElement {
    icon_rotated(symbol, color, size, 0.)
}

/// Down chevron that turns from pointing right to pointing down as `open` runs 0 → 1.
pub fn disclosure_chevron(open: f32, color: Rgba, size: f32) -> AnyElement {
    icon_rotated(Icon::Chevron, color, size, -90. * (1. - open.clamp(0., 1.)))
}

/// Right arrow that turns downward as `open` runs 0 → 1.
pub fn disclosure_arrow(open: f32, color: Rgba, size: f32) -> AnyElement {
    icon_rotated(Icon::Arrow, color, size, 90. * open.clamp(0., 1.))
}

pub fn icon_rotated(symbol: Icon, color: Rgba, size: f32, degrees: f32) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let unit = bounds.size.width / 16.;
            let (sin, cos) = degrees.to_radians().sin_cos();
            let at = |x: f32, y: f32| {
                let dx = x - 8.;
                let dy = y - 8.;
                point(
                    bounds.origin.x + unit * (dx * cos - dy * sin + 8.),
                    bounds.origin.y + unit * (dx * sin + dy * cos + 8.),
                )
            };
            let mut path = if matches!(symbol, Icon::Play | Icon::Pause | Icon::Stop) {
                PathBuilder::fill()
            } else {
                PathBuilder::stroke(unit * 1.48)
            };
            let mut trace = |points: &[(f32, f32)], close: bool| {
                path.move_to(at(points[0].0, points[0].1));
                for &(x, y) in &points[1..] {
                    path.line_to(at(x, y));
                }
                if close {
                    path.close();
                }
            };
            match symbol {
                Icon::Arrow => {
                    trace(&[(2.5, 8.), (13., 8.)], false);
                    trace(&[(9., 4.), (13., 8.), (9., 12.)], false);
                }
                Icon::Chevron => trace(&[(4., 6.), (8., 10.), (12., 6.)], false),
                Icon::ChevronLeft => trace(&[(10., 4.), (6., 8.), (10., 12.)], false),
                Icon::ChevronRight => trace(&[(6., 4.), (10., 8.), (6., 12.)], false),
                Icon::Check => trace(&[(3., 8.), (6.5, 11.5), (13., 5.)], false),
                Icon::Stop => trace(&[(4., 4.), (12., 4.), (12., 12.), (4., 12.)], true),
                Icon::Microphone => {
                    path.move_to(at(5.6, 4.));
                    path.cubic_bezier_to(at(10.4, 4.), at(5.6, 0.8), at(10.4, 0.8));
                    path.line_to(at(10.4, 7.));
                    path.cubic_bezier_to(at(5.6, 7.), at(10.4, 10.2), at(5.6, 10.2));
                    path.close();
                    path.move_to(at(3., 7.));
                    path.cubic_bezier_to(at(13., 7.), at(3., 13.7), at(13., 13.7));
                    path.move_to(at(8., 12.));
                    path.line_to(at(8., 15.));
                }
                Icon::Waveform => {
                    for (x, half) in [(2., 1.5), (5., 3.5), (8., 5.5), (11., 3.5), (14., 1.5)] {
                        trace(&[(x, 8. - half), (x, 8. + half)], false);
                    }
                }
                Icon::Reset => {
                    trace(
                        &[
                            (3.1, 6.2),
                            (5.2, 3.1),
                            (8.3, 2.2),
                            (11.7, 3.6),
                            (13.7, 6.3),
                            (13.8, 9.5),
                            (11.9, 12.3),
                            (8.9, 13.7),
                            (5.8, 13.2),
                        ],
                        false,
                    );
                    trace(&[(2.9, 2.7), (2.9, 6.6), (6.7, 6.6)], false);
                }
                Icon::Gear => {
                    let center = (8.0_f32, 8.0_f32);
                    let ring = 20;
                    let mut ring_points = Vec::new();
                    for index in 0..ring {
                        let angle = index as f32 * std::f32::consts::TAU / ring as f32;
                        ring_points
                            .push((center.0 + angle.cos() * 5.1, center.1 + angle.sin() * 5.1));
                    }
                    trace(&ring_points, true);
                    let hole = 12;
                    let mut hole_points = Vec::new();
                    for index in 0..hole {
                        let angle = index as f32 * std::f32::consts::TAU / hole as f32;
                        hole_points
                            .push((center.0 + angle.cos() * 1.7, center.1 + angle.sin() * 1.7));
                    }
                    trace(&hole_points, true);
                    let teeth = 8;
                    for index in 0..teeth {
                        let angle = index as f32 * std::f32::consts::TAU / teeth as f32
                            + std::f32::consts::FRAC_PI_8;
                        let x0 = center.0 + angle.cos() * 5.9;
                        let y0 = center.1 + angle.sin() * 5.9;
                        let x1 = center.0 + angle.cos() * 7.5;
                        let y1 = center.1 + angle.sin() * 7.5;
                        trace(&[(x0, y0), (x1, y1)], false);
                    }
                }
                Icon::Plus => {
                    trace(&[(8., 3.), (8., 13.)], false);
                    trace(&[(3., 8.), (13., 8.)], false);
                }
                Icon::History => {
                    trace(
                        &[
                            (2.9, 4.1),
                            (5., 2.6),
                            (8., 1.9),
                            (11., 2.7),
                            (13.2, 5.1),
                            (14., 8.),
                            (13., 11.),
                            (10.7, 13.2),
                            (7.5, 14.),
                            (4.5, 12.8),
                        ],
                        false,
                    );
                    trace(&[(2.6, 2.5), (2.6, 5.5), (5.6, 5.5)], false);
                    trace(&[(8.1, 4.8), (8.1, 8.), (10.5, 9.4)], false);
                }
                Icon::Theme => {
                    trace(
                        &[
                            (8., 1.6),
                            (11.2, 2.5),
                            (13.5, 4.8),
                            (14.4, 8.),
                            (13.5, 11.2),
                            (11.2, 13.5),
                            (8., 14.4),
                            (4.8, 13.5),
                            (2.5, 11.2),
                            (1.6, 8.),
                            (2.5, 4.8),
                            (4.8, 2.5),
                        ],
                        true,
                    );
                    trace(
                        &[
                            (10.7, 2.6),
                            (7.9, 4.7),
                            (6.8, 7.6),
                            (7.5, 10.7),
                            (9.3, 12.7),
                            (10.7, 13.4),
                        ],
                        false,
                    );
                }
                Icon::Paper => {
                    trace(
                        &[
                            (3.5, 1.5),
                            (9.2, 1.5),
                            (12.5, 5.),
                            (12.5, 14.5),
                            (3.5, 14.5),
                        ],
                        true,
                    );
                    trace(&[(9., 1.5), (9., 5.5), (12.5, 5.5)], false);
                    trace(&[(6., 8.5), (10., 8.5)], false);
                    trace(&[(6., 11.5), (10., 11.5)], false);
                }
                Icon::Play => trace(&[(5., 3.), (13., 8.), (5., 13.)], true),
                Icon::Pause => {
                    trace(&[(4., 3.), (6.8, 3.), (6.8, 13.), (4., 13.)], true);
                    trace(&[(9.2, 3.), (12., 3.), (12., 13.), (9.2, 13.)], true);
                }
                Icon::Close => {
                    trace(&[(4., 4.), (12., 12.)], false);
                    trace(&[(4., 12.), (12., 4.)], false);
                }
                Icon::Download => {
                    trace(&[(8., 2.5), (8., 10.5)], false);
                    trace(&[(5., 7.5), (8., 10.5), (11., 7.5)], false);
                    trace(&[(3., 12.), (3., 14.), (13., 14.), (13., 12.)], false);
                }
                Icon::Minimize => trace(&[(3., 8.), (13., 8.)], false),
                Icon::Maximize => {
                    trace(&[(3.5, 3.5), (12.5, 3.5), (12.5, 12.5), (3.5, 12.5)], true)
                }
                Icon::Restore => {
                    trace(&[(5., 3.), (12.5, 3.), (12.5, 10.5)], false);
                    trace(&[(3., 5.5), (10.5, 5.5), (10.5, 13.), (3., 13.)], true);
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(size))
    .flex_none()
    .into_any_element()
}

#[cfg(test)]
mod activation_tests {
    use super::Tone;

    #[test]
    fn a_double_click_cannot_start_the_new_primary_action_under_the_pointer() {
        assert!(Tone::Primary.accepts_click(1));
        assert!(!Tone::Primary.accepts_click(2));
        assert!(!Tone::Primary.accepts_click(3));
        assert!(Tone::Quiet.accepts_click(2));
    }
}
