use super::{Palette, material::shadow, title};
use gpui::{Div, PathBuilder, Pixels, Point, Rgba, Window, canvas, div, point, prelude::*, px};

fn star(window: &mut Window, center: Point<Pixels>, r: f32, color: Rgba) {
    let at = |x: f32, y: f32| point(center.x + px(r * x), center.y + px(r * y));
    let mut path = PathBuilder::fill();
    path.move_to(at(0., -1.));
    for (x, y) in [(1., 0.), (0., 1.), (-1., 0.), (0., -1.)] {
        path.cubic_bezier_to(at(x, y), at(y * 0.25, -x * 0.25), at(x * 0.25, y * 0.25));
    }
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

pub(crate) fn mark(color: Rgba, side: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, w, _| {
            let at = |x: f32, y: f32| point(b.left() + px(side * x), b.top() + px(side * y));
            star(w, at(0.41, 0.55), side * 0.42, color);
            star(w, at(0.79, 0.19), side * 0.19, color);
            star(w, at(0.85, 0.82), side * 0.11, color);
        },
    )
    .size(px(side))
    .flex_none()
}

/// One sheet slides out behind the other, then the small seal settles.
pub(crate) fn manuscript(p: Palette, spread: f32, seal: f32) -> Div {
    let rear = canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let (sin, cos) = (-0.19 * spread).sin_cos();
            let at = |x: f32, y: f32| {
                point(
                    b.center().x + px(x * cos - y * sin - 13. * spread),
                    b.center().y + px(y * cos + x * sin - 6. * spread),
                )
            };
            let mut sheet = PathBuilder::fill();
            sheet.move_to(at(-30., -49.));
            sheet.line_to(at(30., -49.));
            sheet.cubic_bezier_to(at(40., -39.), at(36., -49.), at(40., -45.));
            sheet.line_to(at(40., 39.));
            sheet.cubic_bezier_to(at(30., 49.), at(40., 45.), at(36., 49.));
            sheet.line_to(at(-30., 49.));
            sheet.cubic_bezier_to(at(-40., 39.), at(-36., 49.), at(-40., 45.));
            sheet.line_to(at(-40., -39.));
            sheet.cubic_bezier_to(at(-30., -49.), at(-40., -45.), at(-36., -49.));
            sheet.close();
            if let Ok(sheet) = sheet.build() {
                window.paint_path(sheet, super::material::alpha(p.blue, 0.23));
            }
        },
    )
    .size_full();
    let page = div()
        .absolute()
        .top(px(14. + (1. - spread) * 7.))
        .left(px(34.))
        .w(px(84.))
        .h(px(104.))
        .bg(p.paper)
        .border_1()
        .border_color(p.rim)
        .rounded(px(11.))
        .shadow(vec![shadow(p, 1.1)])
        .flex()
        .flex_col()
        .pt(px(10.))
        .px(px(13.))
        .gap(px(8.))
        .child(
            title("Aa", 24.)
                .line_height(px(30.))
                .text_color(p.selected_text),
        )
        .children(
            [56., 48., 55., 31.].map(|w| div().w(px(w)).rounded_full().h(px(3.)).bg(p.track)),
        );
    let stamp = div()
        .absolute()
        .bottom(px(4. + seal * 7.))
        .right(px(4.))
        .size(px(41.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_2()
        .border_color(p.paper)
        .bg(p.action)
        .shadow(vec![shadow(p, 0.7)])
        .opacity(seal)
        .child(mark(p.on_action, 22.));
    div()
        .relative()
        .w(px(148.))
        .h(px(134.))
        .flex_none()
        .child(rear)
        .child(page)
        .child(stamp)
}
