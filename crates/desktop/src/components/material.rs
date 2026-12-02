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
            canvas: color(0xe2edf7, 0x151e2a),
            tint: color(0xc5e4fa, 0x22374e),
            ambient: color(0xf2faff, 0x27364a),
            paper: color(0xfafdff, 0x222d3b),
            glass: color(0xf1f8fe, 0x28394a),
            field: color(0xe9f3fb, 0x2e3d4f),
            ink: color(0x18344e, 0xeaf4fe),
            muted: color(0x435f79, 0xb5c9dc),
            border: color(0xd0e1ee, 0x3a4c62),
            outline: color(0x6787a3, 0x8faac4),
            rim: alpha(color(0xffffff, 0xa2c6e9), if dark { 0.24 } else { 0.86 }),
            shadow: alpha(color(0x385c80, 0x08121c), if dark { 0.56 } else { 0.17 }),
            action: color(0x8acdf7, 0x97d3fa),
            hover: color(0x75c1f2, 0xb0defd),
            pressed: color(0x64b3e7, 0x7bbcea),
            on_action: color(0x153a5b, 0x122f4c),
            blue: color(0x206a9e, 0x9bcfff),
            focus: color(0x2d7cb8, 0xb0d9fa),
            selected: color(0xd8edfc, 0x324d67),
            selected_text: color(0x195983, 0xc6e9ff),
            track: color(0xd8e7f4, 0x425870),
            success: color(0x236a99, 0xa8d9f8),
            warning: color(0x784911, 0xf2c383),
            warning_fill: color(0xf8edd2, 0x403528),
            error: color(0xa33343, 0xffa3af),
            scrim: alpha(color(0x20374e, 0x090f1a), if dark { 0.51 } else { 0.22 }),
            glass_alpha: if solid {
                1.
            } else if dark {
                0.83
            } else {
                0.81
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
        let highlight = rgb(if self.dark { 0x344558 } else { 0xfafdff });
        alpha(highlight, (self.glass_alpha + 0.09).min(1.))
    }

    pub(super) fn indicator(self) -> Rgba {
        if self.dark {
            self.selected
        } else {
            rgb(0xfbfdff)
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

pub(crate) fn backdrop(palette: Palette) -> Div {
    div()
        .absolute()
        .inset_0()
        .bg(gradient(132., palette.tint, palette.canvas, 0.70))
        .child(div().absolute().inset_0().bg(gradient(
            324.,
            alpha(palette.ambient, 0.56),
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
    let (radius, depth, blur, fill) = match kind {
        Surface::Paper => (17., 0.6, 0., palette.paper.into()),
        Surface::Well => (11., 0., 0., palette.field.into()),
        Surface::Toolbar => (14., 0., 0., palette.field.into()),
        Surface::Dock => (16., 0.65, 15., palette.material()),
        Surface::Playback => (18., 0.78, 19., palette.material()),
        Surface::Sheet => (19., 1.25, 22., palette.material()),
        Surface::Popover => (14., 0.88, 18., palette.material()),
    };
    let face = div()
        .rounded(px(radius))
        .bg(fill)
        .when(!palette.solid() && blur > 0., |face| {
            face.backdrop_blur(px(blur))
        });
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
