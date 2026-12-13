use gpui::{
    AnyElement, Context, Div, ListOffset, Pixels, Window, canvas, div, img, list, point,
    prelude::*, px, rgb,
};
use wordtts_protocol::ReviewDocumentPage;

use crate::Desktop;
use crate::components::{Icon, Palette, Tone, caption, icon, title, with_tip};
use crate::review::{FigureAsset, ReviewModel, ReviewPageScroll};

use super::compare::{Citation, legend_row, opacity, panel_viewport};

const ZOOM: [f32; 4] = [1., 1.25, 1.5, 2.];
const PAGE_INSET: f32 = 12.;

impl Desktop {
    pub(super) fn word_comparison(
        &mut self,
        model: &ReviewModel,
        width: f32,
        citation: Citation,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        self.sync_review_page_list(model);
        let render = model.document.render.as_ref().unwrap();
        let current = self
            .review
            .visible_page
            .min(render.pages.len().saturating_sub(1));
        let page_count = render.pages.len();
        let fit_width = (width - PAGE_INSET * 2.).max(100.);
        let page_width = fit_width * ZOOM[self.review.word_zoom];
        let document_width = width.max(page_width + PAGE_INSET * 2.);
        let on_page = |page: usize| {
            render
                .pages
                .get(page)?
                .blocks
                .iter()
                .find(|block| {
                    self.review
                        .cites_word_block(block.paragraph, block.figure_id)
                })
                .map(|block| (page, block))
        };
        let cited_block = on_page(current)
            .or_else(|| model.first_word_citation(self.review.source, self.review.source_figure));
        let target = cited_block.map(|(page, block)| (page, block.paragraph, block.figure_id));
        let cited_block = cited_block.map(|(page, block)| (page, block.clone()));
        let enabled = self.can_browse_paper();
        let mut page_buttons = div().flex().items_center().gap(px(2.));
        for (previous, target) in [
            (true, current.checked_sub(1)),
            (false, (current + 1 < page_count).then_some(current + 1)),
        ] {
            if !previous {
                page_buttons = page_buttons.child(caption(
                    format!("{} / {page_count} 页", current + 1),
                    palette.muted,
                ));
            }
            let label = if previous { "上一页" } else { "下一页" };
            page_buttons = page_buttons.child(with_tip(
                self.control(
                    if previous {
                        "review-word-page-prev"
                    } else {
                        "review-word-page-next"
                    },
                    icon(
                        if previous {
                            Icon::ChevronLeft
                        } else {
                            Icon::ChevronRight
                        },
                        palette.muted,
                        13.,
                    ),
                    Tone::Quiet,
                    enabled && target.is_some(),
                    palette,
                    cx,
                    move |this, _, cx| {
                        if let Some(page) = target {
                            this.go_to_review_page(page, cx);
                        }
                    },
                )
                .h(px(28.))
                .w(px(26.))
                .px_0(),
                label,
                palette,
            ));
        }
        let zoom = self.review.word_zoom;
        let mut zoom_buttons = div()
            .flex()
            .items_center()
            .gap(px(1.))
            .rounded_full()
            .bg(palette.field);
        for (id, label, tooltip, target) in [
            (
                "review-word-zoom-out",
                "−".to_owned(),
                "缩小",
                zoom.checked_sub(1),
            ),
            (
                "review-word-zoom-fit",
                if zoom == 0 {
                    "适宽".to_owned()
                } else {
                    format!("{}%", (ZOOM[zoom] * 100.) as u16)
                },
                "回到适宽",
                Some(0),
            ),
            (
                "review-word-zoom-in",
                "+".to_owned(),
                "放大",
                (zoom + 1 < ZOOM.len()).then_some(zoom + 1),
            ),
        ] {
            let citation = citation.clone();
            let cited_block = cited_block.clone();
            zoom_buttons = zoom_buttons.child(with_tip(
                self.control(
                    id,
                    label,
                    Tone::Quiet,
                    enabled && target.is_some(),
                    palette,
                    cx,
                    move |this, _, _| {
                        if let Some(zoom) = target.filter(|&zoom| zoom != this.review.word_zoom) {
                            let ratio = ZOOM[zoom] / ZOOM[this.review.word_zoom];
                            let horizontal = &this.review.sheet_horizontal;
                            let offset = horizontal.offset();
                            let inset = px(PAGE_INSET);
                            let x = offset.x.max(-inset) + (offset.x + inset).min(px(0.)) * ratio;
                            horizontal.set_offset(point(x, offset.y));
                            this.review.page_list.remeasure();
                            this.review.word_zoom = zoom;
                            if let Some((page, block)) = &cited_block
                                && let (Some((source, _)), Some(viewport)) =
                                    (citation.source.get(), citation.viewport.get())
                                && viewport.intersects(&source)
                            {
                                this.review.reveal_word_block(*page, block.clone());
                            }
                        }
                    },
                )
                .h(px(26.))
                .px(px(6.))
                .rounded_full(),
                tooltip,
                palette,
            ));
        }
        let horizontal = self.review.sheet_horizontal.clone();
        if let Some(scroll) = self.review.take_pending_page() {
            let page = match &scroll {
                ReviewPageScroll::Top(index) | ReviewPageScroll::Citation { page: index, .. } => {
                    *index
                }
            };
            let list = self.review.page_list.clone();
            if matches!(scroll, ReviewPageScroll::Top(_))
                || list.logical_scroll_top().item_ix != page
            {
                list.scroll_to(ListOffset {
                    item_ix: page,
                    offset_in_item: px(0.),
                });
            }
            if let ReviewPageScroll::Citation { block, .. } = scroll
                && let Some(layout) = render.pages.get(page)
            {
                let scale = page_width / layout.width;
                let desktop = cx.entity().downgrade();
                let job = self.job.as_ref().map(|job| job.id);
                let selection = (self.review.source, self.review.source_figure);
                let horizontal = horizontal.clone();
                window.on_next_frame(move |window, cx| {
                    let Some(desktop) = desktop.upgrade() else {
                        return;
                    };
                    let desktop = desktop.read(cx);
                    if !desktop.review.source_open
                        || desktop.job.as_ref().map(|job| job.id) != job
                        || desktop.review.visible_page != page
                        || (desktop.review.source, desktop.review.source_figure) != selection
                    {
                        return;
                    }
                    let viewport = list.viewport_bounds();
                    let Some(item) = list.bounds_for_item(page) else {
                        return;
                    };
                    let top = item.top() - viewport.top() + px(PAGE_INSET + block.y * scale);
                    let mut delta_y =
                        reveal_delta(viewport.size.height, top, px(block.height * scale));
                    let offset = list.logical_scroll_top();
                    if offset.item_ix == page {
                        delta_y = delta_y.max(-offset.offset_in_item);
                    }
                    let offset = horizontal.offset();
                    let left = offset.x + px(PAGE_INSET + block.x * scale);
                    let delta_x = reveal_delta(
                        horizontal.bounds().size.width,
                        left,
                        px(block.width * scale),
                    );
                    let x = (offset.x - delta_x).clamp(-horizontal.max_offset().x, px(0.));
                    if delta_y != px(0.) || x != offset.x {
                        list.scroll_by(delta_y);
                        horizontal.set_offset(point(x, offset.y));
                        window.refresh();
                    }
                });
            }
        }
        let weak = cx.entity().downgrade();
        self.review
            .page_list
            .set_scroll_handler(move |event, _, cx| {
                let index = event.visible_range.start;
                let weak = weak.clone();
                cx.defer(move |cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if this.review.visible_page != index {
                            this.review.visible_page = index;
                            cx.notify();
                        }
                    });
                });
            });
        let entity = cx.entity();
        let model = self.review.model.clone().unwrap();
        let viewport = panel_viewport(citation.clone());
        let pages = list(self.review.page_list.clone(), move |index, _, cx| {
            entity.update(cx, |this, cx| {
                let page = &model.document.render.as_ref().unwrap().pages[index];
                this.word_page(
                    &model,
                    page,
                    index,
                    target,
                    page_width,
                    citation.clone(),
                    palette,
                    cx,
                )
            })
        })
        .size_full();
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(35.))
                    .child(title("Word 原文", 14.).flex_1().min_w_0().truncate())
                    .child(page_buttons)
                    .child(zoom_buttons),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        div()
                            .id("review-word-scroll")
                            .size_full()
                            .overflow_x_scroll()
                            .overflow_y_hidden()
                            .track_scroll(&horizontal)
                            .rounded(px(12.))
                            .bg(palette.canvas)
                            .child(
                                div()
                                    .w(px(document_width))
                                    .flex_none()
                                    .h_full()
                                    .child(pages),
                            ),
                    )
                    .child(viewport),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .child(legend_row(palette))
                    .when(self.review.source.is_some() && target.is_none(), |bar| {
                        bar.child(
                            caption("当前来源没有可定位的版式坐标", palette.warning).ml_auto(),
                        )
                    }),
            )
    }

    fn word_page(
        &mut self,
        model: &ReviewModel,
        page: &ReviewDocumentPage,
        index: usize,
        target: Option<(usize, u32, Option<u32>)>,
        page_width: f32,
        citation: Citation,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_review_page(index, cx);
        let mut surface = div()
            .relative()
            .w(px(page_width))
            .h(px(page_width * page.height / page.width))
            .bg(rgb(0xffffff))
            .shadow(vec![super::super::sheet_shadow(palette)]);
        let number = index as u32 + 1;
        if let Some(FigureAsset::Ready(image)) = self.review.page_images.get(&number) {
            surface = surface.child(img(image.clone()).size_full());
            for block in &page.blocks {
                let matches = model.word_block_entries(block);
                let paragraph = block.paragraph;
                let figure = block.figure_id;
                let scale = page_width / page.width;
                let current = target == Some((index, paragraph, figure));
                let linked = matches.contains(&self.review.entry.unwrap_or_default());
                let selected = current && (linked || self.review.entry.is_none());
                let inferred = matches.iter().any(|id| {
                    model.entry(*id).is_some_and(|entry| {
                        entry.inferred_number
                            && entry
                                .source
                                .is_some_and(|span| span.first == block.paragraph)
                    })
                });
                let material = block.figure_id.is_none()
                    && !model.paragraph_materials(block.paragraph).is_empty();
                let color = if matches.is_empty() {
                    rgb(0x8896a9)
                } else if inferred {
                    rgb(0xe1a32d)
                } else {
                    rgb(0x2588ff)
                };
                let fill = if matches.is_empty() {
                    rgb(0xc0cbd9)
                } else if inferred {
                    rgb(0xffcb62)
                } else {
                    rgb(0x74b6ff)
                };
                let tint = if selected {
                    0.37
                } else if inferred {
                    0.32
                } else if material {
                    0.22
                } else if !matches.is_empty() {
                    0.09
                } else {
                    0.
                };
                let id = matches
                    .iter()
                    .copied()
                    .find(|id| Some(*id) == self.review.entry)
                    .or_else(|| matches.first().copied());
                let capture = (linked && current).then(|| citation.clone());
                let clickable = self.can_browse_paper();
                let keyboard_focus = self.keyboard_focus;
                let focus = self.focus_item(
                    &figure.map_or_else(
                        || format!("review-word-band-{index}-p{paragraph}"),
                        |id| format!("review-word-band-{index}-f{id}"),
                    ),
                    cx,
                );
                let focus_on_click = focus.clone();
                let band = div()
                    .id(
                        figure.map_or(("review-word-block", paragraph as usize), |id| {
                            ("review-word-figure", id as usize)
                        }),
                    )
                    .absolute()
                    .left(px(block.x * scale))
                    .top(px(block.y * scale))
                    .w(px((block.width * scale).max(8.)))
                    .h(px((block.height * scale).max(8.)))
                    .rounded(px(2.))
                    .bg(opacity(fill, tint))
                    .border_2()
                    .border_color(gpui::transparent_black())
                    .when(selected, |band| {
                        band.border_l_2()
                            .border_r_0()
                            .border_t_0()
                            .border_b_0()
                            .border_color(color)
                    })
                    .when(clickable, |band| {
                        band.track_focus(&focus)
                            .cursor_pointer()
                            .hover(move |style| style.bg(opacity(fill, 0.43)))
                            .when(keyboard_focus, move |band| {
                                band.focus(move |style| style.border_color(palette.focus))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                window.focus(&focus_on_click, cx);
                                this.choose_cited_paragraph(paragraph, figure, id, index, cx)
                            }))
                            .on_key_down(cx.listener(
                                move |this, event: &gpui::KeyDownEvent, _, cx| {
                                    if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                        && !event.is_held
                                    {
                                        this.choose_cited_paragraph(
                                            paragraph, figure, id, index, cx,
                                        );
                                        cx.stop_propagation();
                                    }
                                },
                            ))
                    })
                    .children(capture.map(|citation| {
                        canvas(
                            move |bounds, _, _| citation.source.set(Some((bounds, color))),
                            |_, _, _, _| {},
                        )
                        .size_full()
                    }));
                surface = surface.child(band);
            }
        } else {
            let message = match self.review.page_images.get(&number) {
                Some(FigureAsset::Missing(_)) => "原文页面读取失败",
                _ => "正在读取原文",
            };
            surface = surface.child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(caption(message, rgb(0x53637a))),
            );
        }
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(PAGE_INSET))
            .pb(px(4.))
            .gap(px(5.))
            .child(surface)
            .child(caption(format!("第 {number} 页"), palette.muted))
            .into_any_element()
    }
}

fn reveal_delta(viewport: Pixels, start: Pixels, extent: Pixels) -> Pixels {
    let margin = px(18.).min(viewport / 4.);
    let visible_extent = extent.min(viewport - margin * 2.);
    if start < margin {
        start - margin
    } else {
        (start + visible_extent + margin - viewport).max(px(0.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_page_context_when_citation_is_already_visible() {
        assert_eq!(reveal_delta(px(450.), px(220.), px(20.)), px(0.));
        assert_eq!(reveal_delta(px(450.), px(430.), px(20.)), px(18.));
        assert_eq!(reveal_delta(px(450.), px(-12.), px(20.)), px(-30.));
        assert_eq!(reveal_delta(px(450.), px(100.), px(600.)), px(82.));
    }
}
