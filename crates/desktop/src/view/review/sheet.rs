use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, Context, Div, FontWeight, ListOffset, TextAlign, canvas, div, list, point,
    prelude::*, px, rgb, rgba,
};
use wordtts_protocol::{ReviewCellAlignment, ReviewSheet, ReviewTableRow};

use crate::Desktop;
use crate::components::{Icon, Palette, Tone, caption, icon, title, with_tip};
use crate::review::{ReviewModel, SheetCache};

use super::compare::{Citation, opacity, panel_viewport};

const ROW_LABEL_WIDTH: f32 = 39.0;
const HEADER_HEIGHT: f32 = 25.0;

impl Desktop {
    pub(super) fn workbook_comparison(
        &mut self,
        model: &ReviewModel,
        width: f32,
        citation: Citation,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let current = self.review.source_sheet.clone();
        let state = current.as_ref();
        let sheet_name = state
            .map(|(name, _)| name.as_str())
            .or_else(|| model.document.rows.first().map(|row| row.sheet.as_str()))
            .unwrap_or("");
        let needs_cache = self
            .review
            .sheet_cache
            .as_ref()
            .is_none_or(|cache| cache.name != sheet_name);
        if needs_cache {
            let layout = model
                .document
                .sheets
                .iter()
                .find(|sheet| sheet.name == sheet_name);
            let rows: HashMap<_, _> = model
                .document
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.sheet == sheet_name)
                .map(|(index, row)| (row.number, index))
                .collect();
            let fallback = || ReviewSheet {
                name: sheet_name.to_owned(),
                row_count: rows.keys().copied().max().unwrap_or(1),
                column_widths: vec![
                    108.;
                    rows.values()
                        .map(|&index| model.document.rows[index].cells.len())
                        .max()
                        .unwrap_or(1)
                ],
                row_height: 27.,
                custom_rows: Vec::new(),
                hidden_rows: Vec::new(),
                merged: Vec::new(),
            };
            let layout = layout.cloned().unwrap_or_else(fallback);
            let visible_rows: Rc<Vec<_>> = Rc::new(
                (1..=layout.row_count)
                    .filter(|row| layout.hidden_rows.binary_search(row).is_err())
                    .collect(),
            );
            let total_width = layout.column_widths.iter().sum::<f32>() + ROW_LABEL_WIDTH;
            self.review.sheet_cache = Some(Rc::new(SheetCache {
                name: sheet_name.to_owned(),
                layout,
                rows,
                visible_rows,
                total_width,
            }));
        }
        let cache = Rc::clone(self.review.sheet_cache.as_ref().unwrap());
        let active_cell = state.map(|(_, row)| *row).filter(|row| *row != 0);
        let target = self.review.sheet_column;
        let current_key = (sheet_name.to_owned(), cache.visible_rows.len());
        let horizontal = self.review.sheet_horizontal.clone();
        let same_sheet = self.review.sheet_list_key.as_ref() == Some(&current_key);
        if !same_sheet {
            self.review.sheet_list.reset(cache.visible_rows.len());
            self.review.sheet_list_key = Some(current_key);
            horizontal.set_offset(point(px(0.), px(0.)));
        }
        let sheet = &cache.layout;
        let visible_rows = cache.visible_rows.clone();
        let total = cache.total_width;
        if std::mem::take(&mut self.review.reveal_sheet_row) {
            if let Some(row) = active_cell
                && let Ok(index) = visible_rows.binary_search(&row)
            {
                self.review.sheet_list.scroll_to(ListOffset {
                    item_ix: index.saturating_sub(2),
                    offset_in_item: px(0.),
                });
            }
            if let Some(column) = target
                .map(|value| value as usize)
                .filter(|&value| value < sheet.column_widths.len())
            {
                let left = ROW_LABEL_WIDTH + sheet.column_widths[..column].iter().sum::<f32>();
                horizontal.set_offset(point(px(-(left - ROW_LABEL_WIDTH).max(0.)), px(0.)));
            }
        }
        let enabled = self.can_browse_paper();
        let mut toolbar = div()
            .flex_none()
            .flex()
            .items_center()
            .h(px(35.))
            .gap(px(5.))
            .child(title("Excel 原表", 14.).flex_1())
            .children(active_cell.map(|row| {
                let address = target.map_or_else(
                    || format!("第 {row} 行"),
                    |col| format!("{}{row}", column_label(col)),
                );
                caption(address, palette.selected_text)
            }));
        for (previous, id, label) in [
            (true, "review-sheet-left", "向左查看单元格"),
            (false, "review-sheet-right", "向右查看单元格"),
        ] {
            let scroll = horizontal.clone();
            toolbar = toolbar.child(with_tip(
                self.control(
                    id,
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
                    enabled && total > width,
                    palette,
                    cx,
                    move |_, _, _| {
                        let offset = scroll.offset();
                        let shift = px(width * 0.58 * if previous { 1. } else { -1. });
                        let min_x = -scroll.max_offset().x.max(px(0.));
                        scroll.set_offset(point((offset.x + shift).clamp(min_x, px(0.)), offset.y));
                    },
                )
                .h(px(27.))
                .w(px(26.))
                .px_0(),
                label,
                palette,
            ));
        }
        let gutter = (-horizontal.offset().x).max(px(0.));
        let columns = div()
            .relative()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .flex()
            .bg(rgb(0xeef3fa))
            .child(div().w(px(ROW_LABEL_WIDTH)).flex_none())
            .children(
                sheet
                    .column_widths
                    .iter()
                    .enumerate()
                    .filter_map(|(column, &width)| {
                        (width > 0.).then(|| grid_cell_label(column_label(column as u32), width))
                    }),
            )
            .child(
                grid_cell_label(String::new(), ROW_LABEL_WIDTH)
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(gutter)
                    .bg(rgb(0xeef3fa)),
            );
        let entity = cx.entity();
        let grid_model = self.review.model.clone().unwrap();
        let viewport = panel_viewport(citation.clone());
        let grid_rows = Rc::clone(&cache);
        let grid = list(self.review.sheet_list.clone(), move |index, _, cx| {
            let row_number = visible_rows[index];
            let row = grid_rows
                .rows
                .get(&row_number)
                .and_then(|index| grid_model.document.rows.get(*index));
            entity.update(cx, |this, cx| {
                this.workbook_row(
                    &grid_model,
                    &grid_rows.layout,
                    row_number,
                    row,
                    citation.clone(),
                    palette,
                    cx,
                )
            })
        })
        .size_full();
        let tabs = if model.document.sheets.is_empty() {
            div()
                .h(px(28.))
                .flex_none()
                .flex()
                .items_center()
                .child(caption(sheet_name.to_owned(), palette.muted))
        } else {
            let mut tabs = div()
                .id("review-sheet-tabs")
                .h(px(30.))
                .flex_none()
                .flex()
                .items_center()
                .overflow_x_scroll()
                .gap(px(4.));
            for sheet in &model.document.sheets {
                let name = sheet.name.clone();
                let selected = name == sheet_name;
                tabs = tabs.child(
                    self.control(
                        &format!("review-sheet-tab-{name}"),
                        name.clone(),
                        if selected {
                            Tone::Selected
                        } else {
                            Tone::Quiet
                        },
                        enabled,
                        palette,
                        cx,
                        move |this, _, cx| {
                            if !selected {
                                this.show_review_sheet(name.clone(), cx);
                            }
                        },
                    )
                    .h(px(25.))
                    .px(px(8.))
                    .rounded_full(),
                );
            }
            div().child(tabs)
        };
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(toolbar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        div()
                            .id("review-sheet-grid")
                            .size_full()
                            .overflow_x_scroll()
                            .overflow_y_hidden()
                            .track_scroll(&horizontal)
                            .rounded(px(11.))
                            .bg(rgb(0xffffff))
                            .child(
                                div()
                                    .w(px(width.max(total)))
                                    .h_full()
                                    .flex_none()
                                    .flex()
                                    .flex_col()
                                    .child(columns)
                                    .child(div().flex_1().min_h_0().child(grid)),
                            ),
                    )
                    .child(viewport),
            )
            .child(tabs)
    }

    fn workbook_row(
        &mut self,
        model: &ReviewModel,
        sheet: &ReviewSheet,
        number: u32,
        row: Option<&ReviewTableRow>,
        citation: Citation,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entries = model.row_entries(&sheet.name, number);
        let entry = entries.first().copied();
        let selected = self
            .review
            .source_sheet
            .as_ref()
            .is_some_and(|(name, selected)| name == &sheet.name && *selected == number);
        let height = sheet
            .custom_rows
            .binary_search_by_key(&number, |&(row, _)| row)
            .ok()
            .map_or(sheet.row_height, |index| sheet.custom_rows[index].1);
        let name = sheet.name.clone();
        let active = self.can_browse_paper();
        let keyboard_focus = self.keyboard_focus;
        let focus = self.focus_item(&format!("review-sheet-row-{number}"), cx);
        let focus_on_click = focus.clone();
        let key_name = name.clone();
        let linked_columns: Vec<_> = entries
            .iter()
            .filter_map(|id| model.entry(*id))
            .flat_map(|entry| {
                entry
                    .materials
                    .iter()
                    .filter_map(|item| item.sheet_column.map(|col| (col, entry.id)))
            })
            .collect();
        let anchor_column = selected
            .then(|| {
                self.review
                    .sheet_column
                    .or_else(|| linked_columns.first().map(|(col, _)| *col))
            })
            .flatten();
        let row_label = div()
            .id(("review-sheet-row", number as usize))
            .w(px(ROW_LABEL_WIDTH))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .border_b_1()
            .border_r_1()
            .border_color(rgb(0xdce5f0))
            .text_size(px(10.))
            .text_color(rgb(0x465a74))
            .bg(if selected {
                rgb(0xcce5ff)
            } else {
                rgb(0xf2f6fc)
            })
            .when(active, |cell| {
                cell.track_focus(&focus)
                    .cursor_pointer()
                    .when(keyboard_focus, move |cell| {
                        cell.focus(move |style| style.bg(palette.selected))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&focus_on_click, cx);
                        this.choose_cited_row(name.clone(), number, None, entry, cx)
                    }))
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space")
                            && !event.is_held
                        {
                            this.choose_cited_row(key_name.clone(), number, None, entry, cx);
                            cx.stop_propagation();
                        }
                    }))
            })
            .child(number.to_string())
            .absolute()
            .top_0()
            .bottom_0()
            .left((-self.review.sheet_horizontal.offset().x).max(px(0.)));
        let mut line = div()
            .relative()
            .w_full()
            .h(px(height))
            .flex()
            .flex_none()
            .child(div().w(px(ROW_LABEL_WIDTH)).flex_none());
        if let Some(row) = row {
            debug_assert_eq!(row.number, number);
        }
        let mut index = 0;
        while index < sheet.column_widths.len() {
            let merge = sheet.merged.iter().find(|area| {
                (area.first_row..=area.last_row).contains(&number)
                    && (area.first_column..=area.last_column).contains(&(index as u32))
            });
            let start = index;
            let end = merge
                .map_or(start, |area| area.last_column as usize)
                .min(sheet.column_widths.len() - 1);
            index = end + 1;
            let width = sheet.column_widths[start..=end].iter().sum::<f32>();
            if width <= 0. {
                continue;
            }
            let continuation = merge.is_some_and(|area| area.first_row != number);
            let last_row = merge.is_none_or(|area| area.last_row == number);
            let cell = (!continuation)
                .then(|| row.and_then(|row| row.text_at(start as u32)))
                .flatten()
                .unwrap_or("")
                .to_owned();
            let style = row
                .and_then(|row| {
                    row.styles
                        .iter()
                        .find(|(column, _)| *column == start as u32)
                })
                .map(|(_, style)| style);
            let hit = linked_columns
                .iter()
                .find(|(col, _)| (start as u32..=end as u32).contains(col));
            let result = hit
                .map(|(_, entry)| *entry)
                .or_else(|| linked_columns.is_empty().then_some(entry).flatten());
            let linked = result.is_some();
            let last_cited =
                anchor_column.is_some_and(|value| (start as u32..=end as u32).contains(&value));
            let active_result =
                selected && linked && (self.review.sheet_column.is_none() || last_cited);
            let highlight = if active_result {
                0.38
            } else if linked {
                0.14
            } else {
                0.
            };
            let color = rgb(0x2588ff);
            let name = sheet.name.clone();
            let capture = (last_cited && linked).then(|| citation.clone());
            let focus = self.focus_item(&format!("review-sheet-cell-{number}-{start}"), cx);
            let focus_on_click = focus.clone();
            let key_name = name.clone();
            let mut field = div()
                .id(("review-sheet-cell", (number as usize) * 16_384 + start))
                .relative()
                .w(px(width))
                .h_full()
                .flex_none()
                .min_w_0()
                .px(px(5.))
                .border_r_1()
                .when(last_row, |cell| cell.border_b_1())
                .border_color(rgb(0xe3e9f1))
                .bg(style
                    .and_then(|style| style.background)
                    .map_or(rgb(0xffffff), excel_color))
                .text_color(
                    style
                        .and_then(|style| style.foreground)
                        .map_or(rgb(0x19263b), excel_color),
                )
                .text_size(px(12.))
                .line_height(px(16.))
                .content_center()
                .overflow_hidden()
                .when(style.is_some_and(|style| style.bold), |cell| {
                    cell.font_weight(FontWeight::SEMIBOLD)
                })
                .when(style.is_none_or(|style| !style.wrap), |cell| {
                    cell.whitespace_nowrap()
                })
                .when(active, |cell| {
                    cell.track_focus(&focus)
                        .cursor_pointer()
                        .when(keyboard_focus, move |cell| {
                            cell.focus(move |style| style.bg(palette.selected))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            window.focus(&focus_on_click, cx);
                            this.choose_cited_row(
                                name.clone(),
                                number,
                                Some(start as u32),
                                result,
                                cx,
                            );
                        }))
                        .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                && !event.is_held
                            {
                                this.choose_cited_row(
                                    key_name.clone(),
                                    number,
                                    Some(start as u32),
                                    result,
                                    cx,
                                );
                                cx.stop_propagation();
                            }
                        }))
                });
            field = field.child(
                div()
                    .relative()
                    .min_w_0()
                    .w_full()
                    .text_align(match style.and_then(|style| style.alignment) {
                        Some(ReviewCellAlignment::Center) => TextAlign::Center,
                        Some(ReviewCellAlignment::Right) => TextAlign::Right,
                        _ => TextAlign::Left,
                    })
                    .child(cell),
            );
            line = line.child(
                field
                    .when(highlight > 0., |cell| {
                        cell.child(
                            div()
                                .absolute()
                                .inset_0()
                                .bg(opacity(rgb(0x74b6ff), highlight)),
                        )
                    })
                    .children(capture.map(|citation| {
                        div().absolute().inset_0().child(
                            canvas(
                                move |bounds, _, _| {
                                    let mut bounds = bounds;
                                    bounds.origin.y += (bounds.size.height - px(2.)).max(px(0.));
                                    bounds.size.height = px(0.);
                                    citation.source.set(Some((bounds, color)));
                                },
                                |_, _, _, _| {},
                            )
                            .size_full(),
                        )
                    })),
            );
        }
        line.child(row_label).into_any_element()
    }
}

fn grid_cell_label(text: String, width: f32) -> Div {
    div()
        .flex_none()
        .w(px(width))
        .flex()
        .items_center()
        .justify_center()
        .border_b_1()
        .border_r_1()
        .border_color(rgb(0xdce5f0))
        .text_size(px(10.))
        .text_color(rgb(0x465a74))
        .child(text)
}

fn excel_color(argb: u32) -> gpui::Rgba {
    rgba(argb.rotate_left(8))
}

pub(super) fn column_label(mut index: u32) -> String {
    let mut label = Vec::new();
    loop {
        label.push(char::from(b'A' + (index % 26) as u8));
        if index < 26 {
            break;
        }
        index = index / 26 - 1;
    }
    label.into_iter().rev().collect()
}
