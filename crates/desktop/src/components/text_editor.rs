//! 自绘单行文本输入：自带选区、光标、水平滚动和平台输入法接入。
//!
//! 旧 `input_editor` 依赖 `KeyDownEvent.key_char` 逐键拼接文本，中文输入法
//! 的预编辑串、UTF-16 选区和候选窗位置都不完整。本组件实现
//! `EntityInputHandler`，在 `paint` 里通过 `ElementInputHandler` 把平台
//! 文本输入（含 IME 组合态）接到实体：
//!
//! 宿主管理焦点、确认动作及主题，实体持有文本、选区与输入法组合状态。

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, ColorExt, Context, CursorStyle, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, GlobalElementId, IntoElement,
    KeyDownEvent, LayoutId, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PaintQuad, Pixels, Point, Render, ShapedLine, SharedString, Style, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window, div, fill, point, prelude::*, px, relative,
    rgb_to_hsla, size,
};

use crate::components::Palette;

/// 焦点由宿主通过 `focus_item` 管理；文本、选区和组合态由组件自己维护。
pub(crate) struct TextEditor {
    focus_handle: FocusHandle,
    content: String,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    placeholder: SharedString,
    palette: Option<Palette>,
    scroll_x: Pixels,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
}

impl TextEditor {
    pub(crate) fn new(initial: String, focus_handle: FocusHandle) -> Self {
        let initial = single_line_text(&initial);
        let cursor = initial.len();
        Self {
            focus_handle,
            content: initial,
            selected_range: cursor..cursor,
            selection_reversed: false,
            marked_range: None,
            placeholder: SharedString::default(),
            palette: None,
            scroll_x: px(0.),
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
        }
    }

    pub(crate) fn style(&mut self, placeholder: &'static str, palette: Palette) {
        self.placeholder = placeholder.into();
        self.palette = Some(palette);
    }

    pub(crate) fn text(&self) -> &str {
        &self.content
    }

    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        self.delete_range(0..self.content.len(), cx);
    }

    pub(crate) fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = single_line_text(text);
        self.insert_text(0..self.content.len(), &text, cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        use EditorCommand::*;
        let Some(command) = editor_command(
            event.keystroke.key.as_str(),
            event.keystroke.modifiers,
            self.marked_range.is_some(),
        ) else {
            return;
        };
        if event.is_held && matches!(command, SelectAll | Copy | Cut | Paste) {
            return;
        }
        match command {
            ConsumeEnter => {}
            MoveLeft => {
                let offset = if self.selected_range.is_empty() {
                    previous_boundary(&self.content, self.cursor_offset())
                } else {
                    self.selected_range.start
                };
                self.move_to(offset, cx);
            }
            MoveRight => {
                let offset = if self.selected_range.is_empty() {
                    next_boundary(&self.content, self.cursor_offset())
                } else {
                    self.selected_range.end
                };
                self.move_to(offset, cx);
            }
            SelectLeft => {
                let offset = previous_boundary(&self.content, self.cursor_offset());
                self.select_to(offset, cx);
            }
            SelectRight => {
                let offset = next_boundary(&self.content, self.cursor_offset());
                self.select_to(offset, cx);
            }
            MoveHome => self.move_to(0, cx),
            MoveEnd => self.move_to(self.content.len(), cx),
            SelectHome => self.select_to(0, cx),
            SelectEnd => self.select_to(self.content.len(), cx),
            Backspace => {
                let range = if self.selected_range.is_empty() {
                    let start = previous_boundary(&self.content, self.cursor_offset());
                    start..self.cursor_offset()
                } else {
                    self.edit_range()
                };
                self.delete_range(range, cx);
            }
            Delete => {
                let range = if self.selected_range.is_empty() {
                    let cursor = self.cursor_offset();
                    cursor..next_boundary(&self.content, cursor)
                } else {
                    self.edit_range()
                };
                self.delete_range(range, cx);
            }
            SelectAll => {
                self.selection_reversed = false;
                self.selected_range = 0..self.content.len();
                self.marked_range = None;
                cx.notify();
            }
            Copy => self.copy_selection(cx),
            Cut => {
                if !self.selected_range.is_empty() {
                    self.copy_selection(cx);
                    self.delete_range(self.edit_range(), cx);
                }
            }
            Paste => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    let text = single_line_text(&text);
                    if !text.is_empty() {
                        let range = self.edit_range();
                        self.insert_text(range, &text, cx);
                    }
                }
            }
        }
        cx.stop_propagation();
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.is_selecting = true;
        let offset = self.index_for_mouse_position(event.position);
        if event.modifiers.shift {
            self.select_to(offset, cx);
        } else {
            self.move_to(offset, cx);
        }
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting {
            let offset = self.index_for_mouse_position(event.position);
            self.select_to(offset, cx);
        }
    }

    fn on_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.is_selecting = false;
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.marked_range = None;
        cx.notify();
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn edit_range(&self) -> Range<usize> {
        self.marked_range
            .clone()
            .unwrap_or_else(|| self.selected_range.clone())
    }

    fn insert_text(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        let cursor = range.start + text.len();
        self.content = splice(&self.content, range, text);
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }

    fn delete_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        if range.is_empty() {
            return;
        }
        self.content = splice(&self.content, range.clone(), "");
        self.selected_range = range.start..range.start;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }

    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.content[self.selected_range.clone()].to_owned(),
        ));
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return self.cursor_offset();
        };
        if !self.matches_layout(&line.text) {
            return self.cursor_offset();
        }
        let x = position.x - bounds.left() + self.scroll_x;
        line.closest_index_for_x(x).min(self.content.len())
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        utf16_to_byte(&self.content, offset)
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        byte_to_utf16(&self.content, offset)
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn matches_layout(&self, text: &str) -> bool {
        text == self.content
    }
}

impl EntityInputHandler for TextEditor {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        adjusted_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        // 单行输入不接收换行：平台把回车转成文本插入时直接丢弃。
        let text = strip_line_breaks(new_text);
        let range = range.start.min(self.content.len())..range.end.min(self.content.len());
        if text.is_empty() && range.is_empty() {
            return;
        }
        self.insert_text(range, &text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let range = range.start.min(self.content.len())..range.end.min(self.content.len());
        let text = strip_line_breaks(new_text);
        self.content = splice(&self.content, range.clone(), &text);
        let inserted = range.start..range.start + text.len();
        self.marked_range = (!text.is_empty()).then_some(inserted.clone());
        self.selected_range = match new_selected_range_utf16 {
            Some(selected) => {
                let start = inserted.start + utf16_to_byte(&text, selected.start);
                let end = inserted.start + utf16_to_byte(&text, selected.end);
                start.min(inserted.end)..end.min(inserted.end).max(start.min(inserted.end))
            }
            None => inserted.end..inserted.end,
        };
        self.selection_reversed = false;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.last_layout.as_ref()?;
        if !self.matches_layout(&line.text) {
            return None;
        }
        let range = self.range_from_utf16(&range_utf16);
        Some(Bounds::from_corners(
            point(
                bounds.left() - self.scroll_x + line.x_for_index(range.start),
                bounds.top(),
            ),
            point(
                bounds.left() - self.scroll_x + line.x_for_index(range.end),
                bounds.bottom(),
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        if self.content.is_empty() {
            return Some(0);
        }
        let bounds = self.last_bounds?;
        let line = self.last_layout.as_ref()?;
        if !self.matches_layout(&line.text) {
            return Some(self.offset_to_utf16(self.cursor_offset()));
        }
        let line_point = bounds.localize(&point)?;
        let x = line_point.x + self.scroll_x;
        let utf8_index = line.closest_index_for_x(x).min(self.content.len());
        Some(self.offset_to_utf16(utf8_index))
    }
}

impl Render for TextEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w_full()
            .h(window.line_height())
            .flex()
            .items_center()
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .tab_stop(true)
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_key_down(cx.listener(Self::on_key_down))
            .child(TextElement {
                editor: cx.entity(),
            })
    }
}

struct TextElement {
    editor: Entity<TextEditor>,
}

struct TextPrepaint {
    line: Option<ShapedLine>,
    selection: Option<PaintQuad>,
    cursor: Option<PaintQuad>,
    scroll_x: Pixels,
}

impl IntoElement for TextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = TextPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let editor = self.editor.read(cx);
        let content = editor.content.clone();
        let selected_range = editor.selected_range.clone();
        let marked_range = editor.marked_range.clone();
        let cursor = editor.cursor_offset();
        let palette = editor.palette;
        let scroll_x = editor.scroll_x;
        let placeholder = editor.placeholder.clone();

        let style = window.text_style();
        let use_placeholder = content.is_empty() && !placeholder.is_empty();
        let display_text: SharedString = if use_placeholder {
            placeholder
        } else {
            SharedString::from(content.clone())
        };
        let color = palette.map_or(style.color, |palette| {
            rgb_to_hsla(if use_placeholder {
                palette.muted
            } else {
                palette.ink
            })
        });
        let selection_color = palette.map_or(style.color.opacity(0.18), |palette| {
            rgb_to_hsla(palette.selected)
        });
        let caret_color = palette.map_or(style.color, |palette| rgb_to_hsla(palette.blue));

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
            letter_spacing: None,
        };
        let runs = match marked_range {
            Some(marked_range) if !use_placeholder && marked_range.end <= display_text.len() => {
                vec![
                    TextRun {
                        len: marked_range.start,
                        ..run.clone()
                    },
                    TextRun {
                        len: marked_range.end - marked_range.start,
                        underline: Some(UnderlineStyle {
                            color: Some(run.color),
                            thickness: px(1.),
                            wavy: false,
                        }),
                        ..run.clone()
                    },
                    TextRun {
                        len: display_text.len() - marked_range.end,
                        ..run
                    },
                ]
                .into_iter()
                .filter(|run| run.len > 0)
                .collect()
            }
            _ => vec![run],
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text.clone(), font_size, &runs, None);
        let line_width = line.width;
        let cursor_x = line.x_for_index(cursor.min(display_text.len()));
        let scroll = reveal_scroll(cursor_x, scroll_x, bounds.size.width, line_width);

        let selection = (!use_placeholder && !selected_range.is_empty()).then(|| {
            let start_x = line.x_for_index(selected_range.start.min(display_text.len())) - scroll;
            let end_x = line.x_for_index(selected_range.end.min(display_text.len())) - scroll;
            fill(
                Bounds::from_corners(
                    point(bounds.left() + start_x, bounds.top()),
                    point(bounds.left() + end_x, bounds.bottom()),
                ),
                selection_color,
            )
        });
        let cursor_quad = selected_range.is_empty().then(|| {
            fill(
                Bounds::new(
                    point(bounds.left() + cursor_x - scroll, bounds.top()),
                    size(px(2.), bounds.size.height),
                ),
                caret_color,
            )
        });

        TextPrepaint {
            line: Some(line),
            selection,
            cursor: cursor_quad,
            scroll_x: scroll,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let editor = self.editor.read(cx);
        let focus_handle = editor.focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.editor.clone()),
            cx,
        );
        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection);
        }
        if let Some(line) = prepaint.line.as_ref() {
            line.paint(
                point(bounds.left() - prepaint.scroll_x, bounds.top()),
                window.line_height(),
                TextAlign::Left,
                None,
                window,
                cx,
            )
            .ok();
        }
        if focus_handle.is_focused(window)
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }
        let line = prepaint.line.take();
        self.editor.update(cx, |editor, _cx| {
            editor.last_layout = line;
            editor.last_bounds = Some(bounds);
            editor.scroll_x = prepaint.scroll_x;
        });
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EditorCommand {
    MoveLeft,
    MoveRight,
    SelectLeft,
    SelectRight,
    MoveHome,
    MoveEnd,
    SelectHome,
    SelectEnd,
    Backspace,
    Delete,
    SelectAll,
    Copy,
    Cut,
    Paste,
    /// 组合输入中按回车：停止冒泡让输入法确认候选，不触发宿主确认。
    ConsumeEnter,
}

/// 把按键映射成编辑动作；返回 `None` 表示不处理、不拦截事件。
fn editor_command(key: &str, modifiers: Modifiers, composing: bool) -> Option<EditorCommand> {
    use EditorCommand::*;
    if composing {
        return (key == "enter").then_some(ConsumeEnter);
    }
    if modifiers.secondary() && !modifiers.alt {
        return match key {
            "a" => Some(SelectAll),
            "c" => Some(Copy),
            "x" => Some(Cut),
            "v" => Some(Paste),
            "left" => Some(if modifiers.shift {
                SelectHome
            } else {
                MoveHome
            }),
            "right" => Some(if modifiers.shift { SelectEnd } else { MoveEnd }),
            _ => None,
        };
    }
    if modifiers.control || modifiers.platform || modifiers.alt {
        return None;
    }
    match key {
        "left" => Some(if modifiers.shift {
            SelectLeft
        } else {
            MoveLeft
        }),
        "right" => Some(if modifiers.shift {
            SelectRight
        } else {
            MoveRight
        }),
        "home" => Some(if modifiers.shift {
            SelectHome
        } else {
            MoveHome
        }),
        "end" => Some(if modifiers.shift { SelectEnd } else { MoveEnd }),
        "backspace" => Some(Backspace),
        "delete" => Some(Delete),
        _ => None,
    }
}

fn splice(content: &str, range: Range<usize>, inserted: &str) -> String {
    let mut next =
        String::with_capacity(content.len() - range.len().min(content.len()) + inserted.len());
    next.push_str(&content[..range.start]);
    next.push_str(inserted);
    next.push_str(&content[range.end..]);
    next
}

fn strip_line_breaks(text: &str) -> String {
    text.chars()
        .filter(|ch| !matches!(ch, '\r' | '\n'))
        .collect()
}

fn single_line_text(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\r' | '\n') {
            if !normalized.ends_with(' ') {
                normalized.push(' ');
            }
        } else {
            normalized.push(ch);
        }
    }
    normalized.trim_end_matches(' ').to_owned()
}

#[cfg(test)]
fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

fn utf16_to_byte(text: &str, utf16_offset: usize) -> usize {
    let mut utf16 = 0;
    for (byte, ch) in text.char_indices() {
        if utf16 >= utf16_offset {
            return byte;
        }
        utf16 += ch.len_utf16();
    }
    text.len()
}

fn byte_to_utf16(text: &str, byte_offset: usize) -> usize {
    let mut utf16 = 0;
    for (byte, ch) in text.char_indices() {
        if byte >= byte_offset {
            break;
        }
        utf16 += ch.len_utf16();
    }
    utf16
}

fn previous_boundary(text: &str, offset: usize) -> usize {
    let offset = offset.min(text.len());
    text.char_indices()
        .take_while(|(index, _)| *index < offset)
        .last()
        .map(|(index, _)| index)
        .unwrap_or(0)
}

fn next_boundary(text: &str, offset: usize) -> usize {
    let offset = offset.min(text.len());
    text[offset..]
        .chars()
        .next()
        .map(|ch| offset + ch.len_utf8())
        .unwrap_or(text.len())
}

fn reveal_scroll(
    cursor_x: Pixels,
    current: Pixels,
    view_width: Pixels,
    line_width: Pixels,
) -> Pixels {
    let caret = px(2.);
    let view = view_width.max(px(0.));
    let max_scroll = (line_width + caret - view).max(px(0.));
    let mut scroll = current.max(px(0.)).min(max_scroll);
    if cursor_x - scroll < px(0.) {
        scroll = cursor_x.max(px(0.)).min(max_scroll);
    } else if cursor_x - scroll + caret > view {
        scroll = (cursor_x + caret - view).max(px(0.)).min(max_scroll);
    }
    scroll
}

#[cfg(test)]
mod tests {
    use super::*;
    use EditorCommand::*;

    fn secondary() -> Modifiers {
        Modifiers::secondary_key()
    }

    fn secondary_shift() -> Modifiers {
        Modifiers {
            shift: true,
            ..Modifiers::secondary_key()
        }
    }

    fn plain() -> Modifiers {
        Modifiers::none()
    }

    fn shift() -> Modifiers {
        Modifiers {
            shift: true,
            ..Default::default()
        }
    }

    fn alt() -> Modifiers {
        Modifiers {
            alt: true,
            ..Default::default()
        }
    }

    #[test]
    fn utf16_ranges_cover_cjk_and_surrogate_pairs() {
        let text = "英语😀ab";
        assert_eq!(text.len(), 12);
        assert_eq!(utf16_len(text), 6);
        assert_eq!(byte_to_utf16(text, 0), 0);
        assert_eq!(byte_to_utf16(text, 3), 1);
        assert_eq!(byte_to_utf16(text, 6), 2);
        assert_eq!(byte_to_utf16(text, 10), 4);
        assert_eq!(byte_to_utf16(text, 12), 6);
        assert_eq!(byte_to_utf16(text, 99), 6);
        assert_eq!(utf16_to_byte(text, 0), 0);
        assert_eq!(utf16_to_byte(text, 2), 6);
        // 偏移落在代理对内部时按旧版实现推进到该字符之后的边界。
        assert_eq!(utf16_to_byte(text, 3), 10);
        assert_eq!(utf16_to_byte(text, 4), 10);
        assert_eq!(utf16_to_byte(text, 6), 12);
        assert_eq!(utf16_to_byte(text, 99), 12);
    }

    #[test]
    fn boundary_stepping_stays_on_char_boundaries() {
        let text = "a英😀b";
        let mut previous = 9;
        for expected in [8, 4, 1, 0] {
            previous = previous_boundary(text, previous);
            assert_eq!(previous, expected);
            assert!(text.is_char_boundary(previous));
        }
        assert_eq!(previous_boundary(text, 0), 0);
        assert_eq!(previous_boundary(text, 2), 1);
        let mut next = 0;
        for expected in [1, 4, 8, 9] {
            next = next_boundary(text, next);
            assert_eq!(next, expected);
            assert!(text.is_char_boundary(next));
        }
        assert_eq!(next_boundary(text, 9), 9);
    }

    #[test]
    fn line_breaks_are_stripped_or_flattened() {
        assert_eq!(strip_line_breaks("a\r\nb\rc\nd"), "abcd");
        assert_eq!(strip_line_breaks("英语\r\n"), "英语");
        assert_eq!(single_line_text("a\r\nb\rc\nd"), "a b c d");
        assert_eq!(single_line_text("英语\n第二行"), "英语 第二行");
        assert_eq!(single_line_text("没有换行"), "没有换行");
    }

    #[test]
    fn splice_replaces_byte_ranges() {
        assert_eq!(splice("英语测试", 3..6, "文"), "英文测试");
        assert_eq!(splice("英语", 6..6, "A"), "英语A");
        assert_eq!(splice("", 0..0, "x"), "x");
        assert_eq!(splice("abc", 1..2, ""), "ac");
        assert_eq!(splice("英语😀", 6..10, "ok"), "英语ok");
    }

    #[test]
    fn reveal_scroll_keeps_caret_visible() {
        assert_eq!(reveal_scroll(px(40.), px(0.), px(100.), px(300.)), px(0.));
        assert_eq!(reveal_scroll(px(120.), px(0.), px(100.), px(300.)), px(22.));
        assert_eq!(reveal_scroll(px(10.), px(50.), px(100.), px(300.)), px(10.));
        assert_eq!(
            reveal_scroll(px(300.), px(0.), px(100.), px(300.)),
            px(202.)
        );
        // 内容比可视区窄时不会残留旧滚动量。
        assert_eq!(reveal_scroll(px(0.), px(30.), px(100.), px(40.)), px(0.));
    }

    #[test]
    fn enter_passes_through_unless_composing() {
        // 普通回车不产生编辑动作，宿主确认动作继续收到事件。
        assert_eq!(editor_command("enter", plain(), false), None);
        assert_eq!(editor_command("enter", shift(), false), None);
        assert_eq!(editor_command("enter", secondary(), false), None);
        // 组合态回车只停止冒泡，不动宿主确认。
        assert_eq!(
            editor_command("enter", plain(), true),
            Some(EditorCommand::ConsumeEnter)
        );
        // 组合态下其他按键交给输入法。
        assert_eq!(editor_command("left", plain(), true), None);
        assert_eq!(editor_command("a", secondary(), true), None);
    }

    #[test]
    fn editing_shortcuts_follow_platform_secondary_modifier() {
        assert_eq!(editor_command("a", secondary(), false), Some(SelectAll));
        assert_eq!(editor_command("c", secondary(), false), Some(Copy));
        assert_eq!(editor_command("x", secondary(), false), Some(Cut));
        assert_eq!(editor_command("v", secondary(), false), Some(Paste));
        assert_eq!(editor_command("left", secondary(), false), Some(MoveHome));
        assert_eq!(
            editor_command("left", secondary_shift(), false),
            Some(SelectHome)
        );
        assert_eq!(editor_command("right", secondary(), false), Some(MoveEnd));
        assert_eq!(
            editor_command("right", secondary_shift(), false),
            Some(SelectEnd)
        );
        // 纯字母键不经编辑器处理，走平台文本输入。
        assert_eq!(editor_command("a", plain(), false), None);
    }

    #[test]
    fn navigation_keys_respect_shift_and_leave_system_keys_alone() {
        assert_eq!(editor_command("left", plain(), false), Some(MoveLeft));
        assert_eq!(editor_command("left", shift(), false), Some(SelectLeft));
        assert_eq!(editor_command("right", plain(), false), Some(MoveRight));
        assert_eq!(editor_command("right", shift(), false), Some(SelectRight));
        assert_eq!(editor_command("home", plain(), false), Some(MoveHome));
        assert_eq!(editor_command("home", shift(), false), Some(SelectHome));
        assert_eq!(editor_command("end", plain(), false), Some(MoveEnd));
        assert_eq!(editor_command("end", shift(), false), Some(SelectEnd));
        assert_eq!(editor_command("backspace", plain(), false), Some(Backspace));
        assert_eq!(editor_command("delete", plain(), false), Some(Delete));
        assert_eq!(editor_command("left", alt(), false), None);
        assert_eq!(editor_command("tab", plain(), false), None);
        assert_eq!(editor_command("escape", plain(), false), None);
    }
}
