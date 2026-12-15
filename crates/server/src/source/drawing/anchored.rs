//! Word 可以把同一张导图的文本框、括号和连接线分别锚定到不同的空段落。
//! 以排版后的段落间距还原局部坐标，导图本身不包含相邻的正文或分页间隙。

use std::fmt::Write;
use std::sync::Arc;

use oxml_layout::{FontId, FontManager, MediaId, PositionedElement, Rect};
use rdocx_layout::{WordBodyLayoutFragment, WordLayoutResult, WordStory};
use wordtts_protocol::{ManuscriptReview, ReviewImageFormat};

use super::*;
use crate::source::{ExtractedImage, docx::DiagramParagraph};

pub(in crate::source) struct AnchoredDiagram {
    id: u32,
    shapes: Vec<(usize, Shape)>,
}

impl AnchoredDiagram {
    pub(in crate::source) fn read(id: u32, nodes: &[DiagramParagraph<'_, '_>]) -> Option<Self> {
        // 不改变单段组合图或左右分栏大括号的处理。
        if nodes.len() < 2
            || !nodes.iter().any(|part| {
                descendants_named(part.node, "prstGeom")
                    .any(|g| attr(g, "prst") == Some("rightBracket"))
            })
        {
            return None;
        }
        let mut shapes = Vec::new();
        for part in nodes {
            for container in part
                .node
                .descendants()
                .filter(|n| is_container(*n) && !in_fallback(*n))
            {
                if local_name(container) != "anchor"
                    || attr(child_named(container, "positionH")?, "relativeFrom") != Some("column")
                    || attr(child_named(container, "positionV")?, "relativeFrom")
                        != Some("paragraph")
                {
                    return None;
                }
                let mut members = container.descendants().filter(|n| is_shape(*n));
                let node = members.next()?;
                if members.next().is_some() || node.ancestors().any(is_group) {
                    return None;
                }
                let (x, y) = container_origin(container);
                let size = child_named(container, "extent")?;
                let width = attr_num(size, "cx").ok()?;
                let height = attr_num(size, "cy").ok()?;
                // 垂直或水平连接线的一个维度为零。
                let mut s = shape(node, x, y, width.max(1.), height.max(1.), width, height).ok()?;
                if s.geometry == "rightBracket" {
                    if s.rotation.rem_euclid(360.) != 270. {
                        return None;
                    }
                    // 旋转中心在原始矩形中心。计算边界前先变换长、短边。
                    s.x += (width - height) / 2.;
                    s.y += (height - width) / 2.;
                    s.width = height;
                    s.height = width;
                    s.rotation = 0.;
                    s.geometry = "topBracket".into();
                }
                shapes.push((part.body_index?, s));
            }
        }
        shapes
            .iter()
            .any(|(_, s)| s.geometry == "topBracket")
            .then_some(Self { id, shapes })
    }

    pub(in crate::source) fn place(
        &self,
        layout: &mut WordLayoutResult,
        review: &ManuscriptReview,
    ) -> Result<ExtractedImage> {
        let first = self.shapes.first().context("缺少导图锚点")?.0;
        let last = self.shapes.last().context("缺少导图锚点")?.0;
        let line_at = |index| -> Result<WordBodyLayoutFragment> {
            let [line] = layout.body_layout_fragments(index).unwrap_or_default() else {
                bail!("导图锚点不在独立段落中");
            };
            Ok(*line)
        };
        let mut last_line = line_at(first)?;
        let first_page = last_line.physical_page;
        let mut top = last_line.y;
        let mut offset = 0.;
        let mut shapes = Vec::with_capacity(self.shapes.len());
        let mut items = self.shapes.iter().peekable();
        for index in first..=last {
            let line = line_at(index)?;
            if line.physical_page == last_line.physical_page {
                offset += line.y - last_line.y;
            } else {
                offset += last_line.height;
                top = line.y;
            }
            last_line = line;
            while let Some((_, shape)) = items.next_if(|(slot, _)| *slot == index) {
                let mut shape = shape.clone();
                shape.y += offset as f32 * EMU_PER_POINT;
                shapes.push(shape);
            }
        }
        join_branches(&mut shapes);
        let bytes = render_shapes(&shapes, Some(&Serif::new()?))?;
        let size = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()?
            .into_dimensions()?;
        // 原文页用同一张完整导图替换孤立的文本框，给转述开头保留独立位置。
        let bottom = review
            .paragraphs
            .iter()
            .filter_map(|p| p.source_path.first())
            .find(|&&slot| slot > last)
            .and_then(|&slot| layout.body_layout_fragments(slot)?.first())
            .filter(|next| next.physical_page == last_line.physical_page)
            .map_or(last_line.y + last_line.height, |next| next.y);
        let scale = (last_line.width / f64::from(size.0)).min((bottom - top) / f64::from(size.1));
        ensure!(scale > 0., "导图没有可用的排版区域");
        let width = f64::from(size.0) * scale;
        let height = f64::from(size.1) * scale;
        let rect = Rect {
            x: last_line.x + (last_line.width - width) / 2.,
            y: top + (bottom - top - height) / 2.,
            width,
            height,
        };
        ensure!(
            first_page > 0
                && (first_page..=layout.layout.pages.len()).contains(&last_line.physical_page),
            "导图所在页不存在"
        );
        for index in first_page - 1..last_line.physical_page {
            let mut elements =
                std::mem::take(&mut Arc::make_mut(&mut layout.layout.pages[index]).elements);
            remove_box_text(&mut elements, &|source| {
                matches!(layout.source_node(source.node).map(|path| &path.story),
                    Some(WordStory::TextBox { owner_children, part_name })
                    if part_name.trim_start_matches('/') == "word/document.xml"
                        && owner_children.first().is_some_and(|i| (first..=last).contains(i)))
            });
            Arc::make_mut(&mut layout.layout.pages[index]).elements = elements;
        }
        let page = &mut layout.layout.pages[last_line.physical_page - 1];
        Arc::make_mut(page).elements.push(PositionedElement::Image {
            rect,
            media_id: MediaId::from_bytes(&bytes),
            data: bytes.clone(),
            content_type: "image/png".into(),
        });
        Ok(ExtractedImage {
            id: self.id,
            format: ReviewImageFormat::Png,
            bytes,
        })
    }
}

// 段前距和取整会使分散在相邻段落的竖线与横向括号略微错开。
// 只连接投影落在括号内且端点接近横线的短竖线，保留其与文本框的原始距离。
fn join_branches(shapes: &mut [Shape]) {
    let brackets: Vec<_> = shapes
        .iter()
        .filter(|s| s.geometry == "topBracket")
        .map(|s| (s.x..=s.x + s.width, s.y))
        .collect();
    for line in shapes.iter_mut().filter(|s| {
        matches!(s.geometry.as_str(), "line" | "lineInv")
            && s.width <= EMU_PER_POINT
            && s.height > s.width
    }) {
        for (range, y) in &brackets {
            if !range.contains(&line.x) {
                continue;
            }
            let bottom = line.y + line.height;
            let tolerance = (line.height / 2.).min(6. * EMU_PER_POINT);
            if (bottom - y).abs() <= tolerance {
                line.height = y - line.y;
            } else if (line.y - y).abs() <= tolerance {
                line.y = *y;
                line.height = bottom - y;
            }
        }
    }
}

fn remove_box_text(
    elements: &mut Vec<PositionedElement>,
    matches: &impl Fn(oxml_layout::SourceSpan) -> bool,
) {
    elements.retain_mut(|item| match item {
        PositionedElement::Text(run) => !run.source.is_some_and(matches),
        PositionedElement::MultilingualText(run) => !run.source.is_some_and(matches),
        PositionedElement::Group(group) => {
            remove_box_text(&mut group.children, matches);
            true
        }
        PositionedElement::MarkedContent { children, .. } => {
            remove_box_text(children, matches);
            true
        }
        _ => true,
    });
}

// 与 Word 的 Times New Roman 等宽的内置字体。换行和绘制使用相同的字形度量。
pub(super) struct Serif {
    pub(super) bytes: &'static [u8],
    fonts: FontManager,
    id: FontId,
}

impl Serif {
    fn new() -> Result<Self> {
        let (name, bytes) = oxml_layout::bundled_fonts::bundled_font_data()
            .into_iter()
            .find(|(name, _)| *name == "Liberation Serif")
            .context("缺少内置衬线字体")?;
        let mut fonts = FontManager::new_with_fonts(vec![(name.to_owned(), bytes.to_vec())]);
        let id = fonts.resolve_font(Some(name), false, false)?;
        Ok(Self { bytes, fonts, id })
    }

    pub(super) fn render_text(&self, svg: &mut String, shape: &Shape) -> Result<()> {
        let width = shape.width - shape.left_inset - shape.right_inset;
        let height = shape.height - shape.top_inset - shape.bottom_inset;
        ensure!(width > 0. && height > 0., "导图文本框尺寸无效");
        let mut size = shape.font_size;
        let measure = |s: &str| -> Result<f32> {
            Ok(self.fonts.shape_text(self.id, s, 100.)?.width as f32 / 100.)
        };
        let space = measure(" ")?;
        let mut lines = Vec::new();
        for paragraph in &shape.lines {
            let mut line = String::new();
            let mut used = 0.;
            for word in paragraph.split_whitespace() {
                let length = measure(word)?;
                size = size.min(width / length);
                if !line.is_empty() && (used + space + length) * size > width {
                    lines.push(std::mem::take(&mut line));
                    used = 0.;
                }
                if !line.is_empty() {
                    line.push(' ');
                    used += space;
                }
                line.push_str(word);
                used += length;
            }
            if !line.is_empty() {
                lines.push(line);
            }
        }
        let count = lines.len() as f32;
        size = size.min(height / ((count - 1.) * 1.15 + 1.));
        let spacing = ((height - size) / (count - 1.).max(1.)).min(size * 1.75);
        let x = match shape.align.as_str() {
            "middle" => shape.x + shape.width / 2.,
            "end" => shape.x + shape.width - shape.right_inset,
            _ => shape.x + shape.left_inset,
        };
        let y = shape.y
            + shape.top_inset
            + size * 0.85
            + if shape.vertical_center {
                (height - size - spacing * (count - 1.)) / 2.
            } else {
                0.
            };
        for (index, line) in lines.iter().enumerate() {
            write!(
                svg,
                r#"<text x="{x}" y="{}" text-anchor="{}" font-family="Liberation Serif, Noto Sans CJK SC" font-size="{size}" fill="{}">{}</text>"#,
                y + index as f32 * spacing,
                shape.align,
                shape.text_color,
                xml_escape(line)
            )?;
        }
        Ok(())
    }
}
