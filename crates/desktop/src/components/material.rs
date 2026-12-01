use gpui::{
    Background, BoxShadow, ColorExt, Div, Rgba, WindowAppearance, div, linear_color_stop,
    linear_gradient, point, prelude::*, px, rgb, rgb_to_hsla,
};

use crate::local::Theme;

#[derive(Clone, Copy, PartialEq)]
pub struct Palette {
    dark: bool,
    pub canvas: Rgba,
    tint: Rgba,
    ambient: Rgba,
    pub paper: Rgba,
    pub glass: Rgba,
    pub field: Rgba,
    pub ink: Rgba,
    pub muted: Rgba,
    pub border: Rgba,
    pub outline: Rgba,
    pub rim: Rgba,
    pub shadow: Rgba,
    pub action: Rgba,
    pub hover: Rgba,
    pub pressed: Rgba,
    pub on_action: Rgba,
    pub blue: Rgba,
    pub focus: Rgba,
    pub selected: Rgba,
    pub selected_text: Rgba,
    pub track: Rgba,
    pub success: Rgba,
    pub warning: Rgba,
    pub warning_fill: Rgba,
    pub error: Rgba,
    pub scrim: Rgba,
    glass_alpha: f32,
}

impl Palette {
    pub fn new(theme: Theme, appearance: WindowAppearance, solid: bool) -> Self {
        let dark = match theme {
            Theme::System => matches!(
                appearance,
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
            Theme::Light => false,
            Theme::Dark => true,
        };
        let color = |light, night| rgb(if dark { night } else { light });
        Self {
            dark,
            canvas: color(0xeff2f7, 0x14161d),
            tint: color(0xd8e5fb, 0x202c46),
            ambient: color(0xe0eaff, 0x252d43),
            paper: color(0xfcfdff, 0x20232b),
            glass: color(0xf5f8fd, 0x282d39),
            field: color(0xecf0f7, 0x2c303b),
            ink: color(0x17202e, 0xf0f2f8),
            muted: color(0x536176, 0xaeb7ca),
            border: color(0xe1e7f0, 0x333947),
            outline: color(0x77889e, 0x8491aa),
            rim: alpha(color(0xffffff, 0xafc1ed), if dark { 0.18 } else { 0.84 }),
            shadow: alpha(color(0x304c79, 0x060810), if dark { 0.52 } else { 0.16 }),
            action: color(0x0063ee, 0x7cafff),
            hover: color(0x0058da, 0x95beff),
            pressed: color(0x004fca, 0x6a9ef2),
            on_action: color(0xffffff, 0x10233f),
            blue: color(0x1a73fc, 0x7cafff),
            focus: color(0x0c64e1, 0x9bc3ff),
            selected: color(0xe4eeff, 0x283d5f),
            selected_text: color(0x045acb, 0xa6c9ff),
            track: color(0xdce4f0, 0x3a4252),
            success: color(0x176540, 0x99dab0),
            warning: color(0x834c10, 0xf2c383),
            warning_fill: color(0xfff4dc, 0x403329),
            error: color(0xad2534, 0xffa3af),
            scrim: alpha(color(0x253652, 0x0a0c12), if dark { 0.60 } else { 0.25 }),
            glass_alpha: if solid {
                1.
            } else if dark {
                0.88
            } else {
                0.80
            },
        }
    }

    pub fn material(self) -> Background {
        gradient(
            154.,
            self.highlight(),
            alpha(self.glass, self.glass_alpha),
            1.,
        )
    }

    fn highlight(self) -> Rgba {
        let highlight = rgb(if self.dark { 0x343b4b } else { 0xffffff });
        alpha(highlight, (self.glass_alpha + 0.08).min(1.))
    }

    pub(super) fn indicator(self) -> Rgba {
        if self.dark {
            self.selected
        } else {
            rgb(0xfdfdff)
        }
    }

    pub(super) fn solid(self) -> bool {
        self.glass_alpha >= 1.
    }
}

pub(crate) fn alpha(color: Rgba, opacity: f32) -> Rgba {
    Rgba {
        alpha: opacity,
        ..color
    }
}

fn gradient(angle: f32, start: Rgba, end: Rgba, stop: f32) -> Background {
    linear_gradient(
        angle,
        linear_color_stop(start, 0.),
        linear_color_stop(end, stop),
    )
}

/// Static ambient light behind the document and the window's controls.
pub(crate) fn backdrop(palette: Palette) -> Div {
    div()
        .absolute()
        .inset_0()
        .bg(gradient(132., palette.tint, palette.canvas, 0.68))
        .child(div().absolute().inset_0().bg(gradient(
            324.,
            alpha(palette.ambient, 0.66),
            alpha(palette.ambient, 0.),
            0.65,
        )))
}

#[derive(Clone, Copy)]
pub(crate) enum Surface {
    Paper,
    Well,
    Toolbar,
    Dock,
    Playback,
    Sheet,
    Popover,
}

pub(crate) fn surface(kind: Surface, palette: Palette) -> Div {
    let (radius, depth, fill) = match kind {
        Surface::Paper => (18., 0.6, palette.paper.into()),
        Surface::Well => (13., 0., alpha(palette.field, palette.glass_alpha).into()),
        Surface::Toolbar => (20., 0., palette.material()),
        Surface::Dock => (18., 0.72, palette.material()),
        Surface::Playback => (
            18.,
            0.82,
            gradient(
                154.,
                alpha(palette.highlight(), palette.glass_alpha.max(0.97)),
                alpha(palette.glass, palette.glass_alpha.max(0.94)),
                1.,
            ),
        ),
        Surface::Sheet => (
            20.,
            1.4,
            gradient(
                157.,
                alpha(palette.highlight(), palette.glass_alpha.max(0.98)),
                palette.glass,
                0.80,
            ),
        ),
        Surface::Popover => (
            14.,
            0.9,
            gradient(
                155.,
                alpha(palette.highlight(), palette.glass_alpha.max(0.97)),
                palette.glass,
                0.84,
            ),
        ),
    };
    let face = div().rounded(px(radius)).bg(fill);
    match kind {
        Surface::Well | Surface::Toolbar => face,
        Surface::Paper => face.shadow(shadows(palette, depth)),
        _ => face
            .border_1()
            .border_color(palette.rim)
            .shadow(shadows(palette, depth)),
    }
}

fn shadows(palette: Palette, depth: f32) -> Vec<BoxShadow> {
    vec![
        shadow(palette, depth),
        BoxShadow {
            color: rgb_to_hsla(palette.shadow.opacity(0.36)),
            offset: point(px(0.), px(2.)),
            blur_radius: px(7. * depth),
            spread_radius: px(-3.),
            inset: false,
        },
    ]
}

pub(crate) fn shadow(palette: Palette, depth: f32) -> BoxShadow {
    BoxShadow {
        color: rgb_to_hsla(palette.shadow),
        offset: point(px(0.), px(10. * depth)),
        blur_radius: px(29. * depth),
        spread_radius: px(-7.),
        inset: false,
    }
}
