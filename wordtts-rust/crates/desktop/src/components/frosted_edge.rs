use gpui::{
    Bounds, Corners, Div, Filter, Pixels, canvas, div, linear_color_stop, linear_gradient, point,
    prelude::*, px, size,
};

use super::{Palette, material::alpha};

pub(crate) fn playback_backdrop(height: Pixels, palette: Palette) -> Div {
    let solid = palette.solid();
    let tint = linear_gradient(
        180.,
        linear_color_stop(alpha(palette.paper, 0.), 0.),
        linear_color_stop(alpha(palette.paper, if solid { 0.94 } else { 0.56 }), 1.),
    );
    div()
        .absolute()
        .left(px(16.))
        .right(px(16.))
        .bottom(px(6.))
        .h(height)
        .max_h_full()
        .when(!solid, |edge| {
            edge.child(
                canvas(
                    |_, _, _| {},
                    |bounds, _, window, _| {
                        // Clip each Gaussian filter to its band, keeping the upper text crisp.
                        // The tint above the filters varies continuously over the same region.
                        let mut top = bounds.top();
                        for (end, radius) in [(0.24, 0.7), (0.48, 1.6), (0.72, 3.), (1., 5.)] {
                            let bottom = bounds.top() + bounds.size.height * end;
                            window.paint_backdrop_filter(
                                Bounds::new(
                                    point(bounds.left(), top),
                                    size(bounds.size.width, bottom - top),
                                ),
                                Corners::default(),
                                &[Filter::Blur(px(radius))],
                            );
                            top = bottom;
                        }
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
        })
        .child(div().absolute().inset_0().rounded_b(px(12.)).bg(tint))
}
