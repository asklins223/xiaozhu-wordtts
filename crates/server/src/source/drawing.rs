use anyhow::{Context, Result, bail, ensure};
use image::{Rgba, RgbaImage};
use resvg::usvg::{self, Tree};
use roxmltree::Node;

mod anchored;
pub(super) use anchored::AnchoredDiagram;

#[derive(Default)]
pub(super) struct Drawings {
    pub owners: std::collections::HashMap<Vec<usize>, u32>,
    pub textboxes: Vec<TextBoxLayout>,
    pub anchored: Vec<AnchoredDiagram>,
}

const WP_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing";
const A_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const WPS_NS: &str = "http://schemas.microsoft.com/office/word/2010/wordprocessingShape";
const WPG_NS: &str = "http://schemas.microsoft.com/office/word/2010/wordprocessingGroup";
const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const OUTPUT_WIDTH: u32 = 1800;
const MAX_OUTPUT_HEIGHT: u32 = 1600;
const EMU_PER_POINT: f32 = 12_700.0;

#[derive(Clone)]
pub(super) struct TextBoxLayout {
    pub owner: u32,
    pub text: String,
    pub width: f32,
    pub height: f32,
    pub left_inset: f32,
    pub top_inset: f32,
    pub align: TextAlign,
    pub vertical_center: bool,
}

#[derive(Clone, Copy)]
pub(super) enum TextAlign {
    Start,
    Center,
    End,
}

pub(super) fn paragraph_textboxes(paragraph: Node<'_, '_>, owner: u32) -> Vec<TextBoxLayout> {
    let mut output = Vec::new();
    for shape in paragraph
        .descendants()
        .filter(|node| is_shape(*node) && local_name(*node) == "wsp" && !in_fallback(*node))
    {
        let Some(container) = nearest_container(shape) else {
            continue;
        };
        let Some((width, height)) = extent(container) else {
            continue;
        };
        let paragraphs = shape
            .descendants()
            .filter(|node| local_name(*node) == "p" && node.tag_name().namespace() == Some(W_NS))
            .collect::<Vec<_>>();
        let text = paragraphs
            .iter()
            .map(|paragraph| paragraph_text(*paragraph))
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if text.is_empty() {
            continue;
        }
        let body = descendants_named(shape, "bodyPr").next();
        let inset = |name: &str, default: f32| {
            body.and_then(|body| attr(body, name))
                .and_then(|value| value.parse::<f32>().ok())
                .unwrap_or(default)
        };
        let alignment = paragraphs
            .iter()
            .flat_map(|paragraph| paragraph.descendants())
            .find(|node| local_name(*node) == "jc" && node.tag_name().namespace() == Some(W_NS))
            .and_then(|node| attr(node, "val"))
            .unwrap_or("left");
        let align = match alignment {
            "center" => TextAlign::Center,
            "right" | "end" => TextAlign::End,
            _ => TextAlign::Start,
        };
        output.push(TextBoxLayout {
            owner,
            text,
            width,
            height,
            left_inset: inset("lIns", 91_440.0),
            top_inset: inset("tIns", 45_720.0),
            align,
            vertical_center: body.and_then(|body| attr(body, "anchor")) == Some("ctr"),
        });
    }
    output
}

#[derive(Clone)]
struct Shape {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    geometry: String,
    fill: String,
    stroke: String,
    stroke_width: f32,
    lines: Vec<String>,
    font_size: f32,
    text_color: String,
    align: String,
    vertical_center: bool,
    rotation: f32,
    left_inset: f32,
    right_inset: f32,
    top_inset: f32,
    bottom_inset: f32,
    bold: bool,
}

pub(super) fn render_paragraph(paragraph: Node<'_, '_>) -> Result<Option<Vec<u8>>> {
    let mut shapes = Vec::new();
    for container in paragraph.descendants().filter(|node| is_container(*node)) {
        if in_fallback(container) {
            continue;
        }
        let Some((width, height)) = extent(container) else {
            continue;
        };
        if container
            .descendants()
            .any(|node| local_name(node) == "blip" && node.tag_name().namespace() == Some(A_NS))
        {
            bail!("含有内嵌图片的思维导图暂不支持矢量截图");
        }
        let (origin_x, origin_y) = container_origin(container);
        let groups = container
            .descendants()
            .filter(|node| is_group(*node) && nearest_container(*node) == Some(container))
            .collect::<Vec<_>>();
        let start = shapes.len();
        if groups.is_empty() {
            let nodes = container
                .descendants()
                .filter(|node| {
                    is_shape(*node)
                        && !in_fallback(*node)
                        && nearest_container(*node) == Some(container)
                        && !node.ancestors().any(is_group)
                })
                .collect::<Vec<_>>();
            let positioned = nodes
                .iter()
                .map(|node| {
                    let transform = shape_transform(*node).context("思维导图形状缺少坐标")?;
                    let offset = descendants_named(transform, "off")
                        .next()
                        .context("思维导图形状缺少坐标起点")?;
                    let x = attr_num(offset, "x")?;
                    let y = attr_num(offset, "y")?;
                    let (shape_width, shape_height) =
                        shape_extent(transform).context("思维导图形状缺少尺寸")?;
                    Ok((*node, x, y, shape_width, shape_height))
                })
                .collect::<Result<Vec<_>>>()?;
            if !positioned.is_empty() {
                let min_x = positioned
                    .iter()
                    .map(|(_, x, _, _, _)| *x)
                    .fold(f32::INFINITY, f32::min);
                let min_y = positioned
                    .iter()
                    .map(|(_, _, y, _, _)| *y)
                    .fold(f32::INFINITY, f32::min);
                let max_x = positioned
                    .iter()
                    .map(|(_, x, _, shape_width, _)| x + shape_width)
                    .fold(f32::NEG_INFINITY, f32::max);
                let max_y = positioned
                    .iter()
                    .map(|(_, _, y, _, shape_height)| y + shape_height)
                    .fold(f32::NEG_INFINITY, f32::max);
                let source_width = max_x - min_x;
                let source_height = max_y - min_y;
                ensure!(
                    source_width > 0.0 && source_height > 0.0,
                    "思维导图形状边界无效"
                );
                let scale_x = width / source_width;
                let scale_y = height / source_height;
                for (node, x, y, shape_width, shape_height) in positioned {
                    shapes.push(shape(
                        node,
                        origin_x + (x - min_x) * scale_x,
                        origin_y + (y - min_y) * scale_y,
                        shape_width * scale_x,
                        shape_height * scale_y,
                        width,
                        height,
                    )?);
                }
            }
        } else {
            for group in &groups {
                render_group(*group, origin_x, origin_y, width, height, &mut shapes)?;
            }
            let frame = groups
                .first()
                .map(|group| group_coordinate_frame(*group, width, height))
                .transpose()?;
            for node in container.descendants().filter(|node| is_shape(*node)) {
                if in_fallback(node)
                    || nearest_container(node) != Some(container)
                    || node.ancestors().any(is_group)
                {
                    continue;
                }
                let Some((child_x, child_y, scale_x, scale_y)) = frame else {
                    continue;
                };
                let transform = shape_transform(node).context("思维导图连接线缺少坐标")?;
                let offset = descendants_named(transform, "off")
                    .next()
                    .context("思维导图连接线缺少坐标起点")?;
                let x = attr_num(offset, "x")?;
                let y = attr_num(offset, "y")?;
                let (shape_width, shape_height) =
                    shape_extent(transform).context("思维导图连接线缺少尺寸")?;
                shapes.push(shape(
                    node,
                    origin_x + (x - child_x) * scale_x,
                    origin_y + (y - child_y) * scale_y,
                    shape_width * scale_x,
                    shape_height * scale_y,
                    width,
                    height,
                )?);
            }
        }
        normalize_braces(&mut shapes[start..], origin_x, origin_y, width, height);
    }
    if shapes.is_empty() {
        return Ok(None);
    }
    render_shapes(&shapes, None).map(Some)
}

pub(crate) fn render_cue_image(text: &str) -> Result<Vec<u8>> {
    const WIDTH: u32 = 1500;
    const HEIGHT: u32 = 96;
    ensure!(!text.trim().is_empty(), "阅图提示文字为空");
    ensure!(text.chars().count() <= 120, "阅图提示文字过长");

    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" viewBox="0 0 {WIDTH} {HEIGHT}"><rect width="{WIDTH}" height="{HEIGHT}" fill="white"/><text x="8" y="66" font-family="Noto Sans CJK SC" font-size="48" fill="black">{}</text></svg>"#,
        xml_escape(text.trim())
    );
    let mut options = usvg::Options::default();
    options
        .fontdb_mut()
        .load_font_source(usvg::fontdb::Source::Binary(std::sync::Arc::new(
            super::render::fallback_cjk()?,
        )));
    options.font_family = "Noto Sans CJK SC".to_owned();
    let tree = Tree::from_str(&svg, &options).context("阅图提示 SVG 解析失败")?;
    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(WIDTH, HEIGHT).context("阅图提示截图缓冲区创建失败")?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::default(),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().context("阅图提示 PNG 编码失败")
}

fn render_group(
    group: Node<'_, '_>,
    origin_x: f32,
    origin_y: f32,
    width: f32,
    height: f32,
    output: &mut Vec<Shape>,
) -> Result<()> {
    let (child_x, child_y, scale_x, scale_y) = group_coordinate_frame(group, width, height)?;
    for node in group.descendants().filter(|node| is_shape(*node)) {
        if nearest_group(node) != Some(group) || in_fallback(node) {
            continue;
        }
        let transform = shape_transform(node).context("思维导图形状缺少坐标")?;
        let offset = descendants_named(transform, "off")
            .next()
            .context("思维导图形状缺少坐标起点")?;
        let x = attr_num(offset, "x")?;
        let y = attr_num(offset, "y")?;
        let ext = shape_extent(transform).context("思维导图形状缺少尺寸")?;
        output.push(shape(
            node,
            origin_x + (x - child_x) * scale_x,
            origin_y + (y - child_y) * scale_y,
            ext.0 * scale_x,
            ext.1 * scale_y,
            width,
            height,
        )?);
    }
    Ok(())
}

fn group_coordinate_frame(
    group: Node<'_, '_>,
    width: f32,
    height: f32,
) -> Result<(f32, f32, f32, f32)> {
    let group_properties = descendants_named(group, "grpSpPr")
        .next()
        .context("思维导图分组缺少 grpSpPr")?;
    let transform = descendants_named(group_properties, "xfrm")
        .next()
        .context("思维导图分组缺少坐标变换")?;
    let child_offset = descendants_named(transform, "chOff")
        .next()
        .context("思维导图分组缺少子坐标起点")?;
    let child_extent = descendants_named(transform, "chExt")
        .next()
        .context("思维导图分组缺少子坐标尺寸")?;
    let child_x = attr_num(child_offset, "x")?;
    let child_y = attr_num(child_offset, "y")?;
    let child_width = attr_num(child_extent, "cx")?;
    let child_height = attr_num(child_extent, "cy")?;
    ensure!(
        child_width > 0.0 && child_height > 0.0,
        "思维导图子坐标尺寸无效"
    );
    ensure!(
        !group
            .descendants()
            .any(|node| is_group(node) && node != group),
        "暂不支持嵌套的思维导图分组"
    );
    Ok((child_x, child_y, width / child_width, height / child_height))
}

fn normalize_braces(shapes: &mut [Shape], origin_x: f32, origin_y: f32, width: f32, height: f32) {
    let root_width = shapes
        .iter()
        .filter(|shape| shape.geometry == "rect" && !shape.lines.is_empty())
        .map(|shape| shape.width)
        .min_by(f32::total_cmp);
    let Some(root_width) = root_width else {
        return;
    };
    let rows = shapes
        .iter()
        .filter(|shape| {
            shape.geometry == "rect" && !shape.lines.is_empty() && shape.width > root_width * 1.5
        })
        .collect::<Vec<_>>();
    let (Some(row_left), Some(row_top), Some(row_bottom)) = (
        rows.iter().map(|shape| shape.x).min_by(f32::total_cmp),
        rows.iter().map(|shape| shape.y).min_by(f32::total_cmp),
        rows.iter()
            .map(|shape| shape.y + shape.height)
            .max_by(f32::total_cmp),
    ) else {
        return;
    };
    for brace in shapes.iter_mut().filter(|shape| {
        matches!(
            shape.geometry.as_str(),
            "leftBrace" | "rightBrace" | "bracePair"
        ) && (shape.x < origin_x
            || shape.y < origin_y
            || shape.x + shape.width > origin_x + width
            || shape.y + shape.height > origin_y + height)
    }) {
        brace.x = row_left - brace.width;
        brace.y = row_top;
        brace.height = row_bottom - row_top;
    }
}

fn shape(
    node: Node<'_, '_>,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    _container_width: f32,
    _container_height: f32,
) -> Result<Shape> {
    ensure!(
        width > 0.0 && height > 0.0 && width.is_finite() && height.is_finite(),
        "思维导图形状尺寸无效"
    );
    let properties = descendants_named(node, "spPr")
        .next()
        .context("思维导图形状缺少属性")?;
    let geometry_node = descendants_named(properties, "prstGeom")
        .next()
        .context("思维导图形状使用了不支持的自定义路径")?;
    let geometry = attr(geometry_node, "prst").unwrap_or("rect").to_owned();
    ensure!(
        matches!(
            geometry.as_str(),
            "rect"
                | "roundRect"
                | "ellipse"
                | "line"
                | "lineInv"
                | "rightBracket"
                | "leftBrace"
                | "rightBrace"
                | "bracePair"
        ),
        "思维导图包含暂不支持的形状：{geometry}"
    );

    let line = descendants_named(properties, "ln").next();
    let theme_line = descendants_named(node, "lnRef")
        .next()
        .filter(|line| attr(*line, "idx") != Some("0"));
    let stroke = line
        .or(theme_line)
        .map(color)
        .unwrap_or_else(|| "black".to_owned());
    let stroke = if line.is_some_and(has_no_fill) {
        "none".to_owned()
    } else {
        stroke
    };
    let stroke_width = line
        .and_then(|line| attr(line, "w"))
        .and_then(|value| value.parse::<f32>().ok())
        .unwrap_or(if line.is_none() && theme_line.is_some() {
            12_700.0
        } else {
            6_350.0
        })
        .max(0.5);
    let fill = if matches!(
        geometry.as_str(),
        "line" | "lineInv" | "rightBracket" | "leftBrace" | "rightBrace" | "bracePair"
    ) {
        "none".to_owned()
    } else {
        color(properties)
    };

    let paragraphs = node
        .descendants()
        .filter(|item| local_name(*item) == "p" && item.tag_name().namespace() == Some(W_NS))
        .collect::<Vec<_>>();
    let mut lines = Vec::new();
    for paragraph in &paragraphs {
        let text = paragraph_text(*paragraph);
        if !text.trim().is_empty() {
            lines.extend(text.split('\n').map(str::to_owned));
        }
    }
    let font_size = paragraphs
        .iter()
        .flat_map(|paragraph| paragraph.descendants())
        .filter(|item| local_name(*item) == "sz" && item.tag_name().namespace() == Some(W_NS))
        .find_map(|item| attr(item, "val")?.parse::<f32>().ok())
        .map(|half_points| half_points * 0.5 * EMU_PER_POINT)
        .unwrap_or(11.0 * EMU_PER_POINT);
    let text_color = paragraphs
        .iter()
        .flat_map(|paragraph| paragraph.descendants())
        .filter(|item| local_name(*item) == "color" && item.tag_name().namespace() == Some(W_NS))
        .find_map(|item| attr(item, "val"))
        .map(word_color)
        .unwrap_or_else(|| "black".to_owned());
    let alignment = paragraphs
        .iter()
        .flat_map(|paragraph| paragraph.descendants())
        .find(|item| local_name(*item) == "jc" && item.tag_name().namespace() == Some(W_NS))
        .and_then(|item| attr(item, "val"))
        .unwrap_or("left");
    let align = match alignment {
        "center" => "middle",
        "right" | "end" => "end",
        _ => "start",
    }
    .to_owned();
    let body = descendants_named(node, "bodyPr").next();
    let inset = |name: &str, default: f32| {
        body.and_then(|body| attr(body, name))
            .and_then(|value| value.parse::<f32>().ok())
            .unwrap_or(default)
    };
    let rotation = shape_transform(node)
        .and_then(|transform| attr(transform, "rot"))
        .and_then(|value| value.parse::<f32>().ok())
        .unwrap_or(0.0)
        / 60_000.0;
    let bold = paragraphs
        .iter()
        .flat_map(|paragraph| paragraph.descendants())
        .any(|item| {
            local_name(item) == "b"
                && item.tag_name().namespace() == Some(W_NS)
                && attr(item, "val") != Some("0")
        });
    Ok(Shape {
        x,
        y,
        width,
        height,
        geometry,
        fill,
        stroke,
        stroke_width,
        lines,
        font_size,
        text_color,
        align,
        vertical_center: body.and_then(|body| attr(body, "anchor")) == Some("ctr"),
        rotation,
        left_inset: inset("lIns", 91_440.0),
        right_inset: inset("rIns", 91_440.0),
        top_inset: inset("tIns", 45_720.0),
        bottom_inset: inset("bIns", 45_720.0),
        bold,
    })
}

fn render_shapes(shapes: &[Shape], serif: Option<&anchored::Serif>) -> Result<Vec<u8>> {
    let left = shapes
        .iter()
        .map(|shape| shape.x)
        .fold(f32::INFINITY, f32::min);
    let top = shapes
        .iter()
        .map(|shape| shape.y)
        .fold(f32::INFINITY, f32::min);
    let right = shapes
        .iter()
        .map(|shape| shape.x + shape.width)
        .fold(f32::NEG_INFINITY, f32::max);
    let bottom = shapes
        .iter()
        .map(|shape| shape.y + shape.height)
        .fold(f32::NEG_INFINITY, f32::max);
    let source_width = right - left;
    let source_height = bottom - top;
    ensure!(
        source_width > 0.0
            && source_height > 0.0
            && source_width.is_finite()
            && source_height.is_finite(),
        "思维导图边界尺寸无效"
    );
    let padding = source_width * 0.025;
    let view_width = source_width + padding * 2.0;
    let view_height = source_height + padding * 2.0;
    let height = (OUTPUT_WIDTH as f32 * view_height / view_width).round() as u32;
    ensure!(
        (1..=MAX_OUTPUT_HEIGHT).contains(&height),
        "思维导图比例过高，无法完整输出截图"
    );
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{OUTPUT_WIDTH}" height="{height}" viewBox="{} {} {view_width} {view_height}"><rect x="{}" y="{}" width="{view_width}" height="{view_height}" fill="white"/>"#,
        left - padding,
        top - padding,
        left - padding,
        top - padding
    );
    for shape in shapes {
        render_shape_svg(&mut svg, shape, serif)?;
    }
    svg.push_str("</svg>");

    let mut options = usvg::Options::default();
    if let Some(serif) = serif {
        options.fontdb_mut().load_font_data(serif.bytes.to_vec());
        options.font_family = "Liberation Serif".to_owned();
    }
    if serif.is_none()
        || shapes
            .iter()
            .flat_map(|s| &s.lines)
            .any(|line| !line.is_ascii())
    {
        options
            .fontdb_mut()
            .load_font_source(usvg::fontdb::Source::Binary(std::sync::Arc::new(
                super::render::fallback_cjk()?,
            )));
        if serif.is_none() {
            options.font_family = "Noto Sans CJK SC".to_owned();
        }
    }
    let tree = Tree::from_str(&svg, &options).context("思维导图 SVG 解析失败")?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(OUTPUT_WIDTH, height)
        .context("思维导图截图缓冲区创建失败")?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::default(),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().context("思维导图 PNG 编码失败")
}

fn render_shape_svg(
    svg: &mut String,
    shape: &Shape,
    serif: Option<&anchored::Serif>,
) -> Result<()> {
    let x = shape.x;
    let y = shape.y;
    let width = shape.width;
    let height = shape.height;
    let rotation = if shape.rotation.abs() > 0.001 {
        format!(
            r#" transform="rotate({} {} {})""#,
            shape.rotation,
            x + width / 2.0,
            y + height / 2.0
        )
    } else {
        String::new()
    };
    match shape.geometry.as_str() {
        "rect" => svg.push_str(&format!(
            r#"<rect x="{x}" y="{y}" width="{width}" height="{height}" fill="{}" stroke="{}" stroke-width="{}"{rotation}/>"#,
            shape.fill, shape.stroke, shape.stroke_width
        )),
        "roundRect" => svg.push_str(&format!(
            r#"<rect x="{x}" y="{y}" width="{width}" height="{height}" rx="{}" fill="{}" stroke="{}" stroke-width="{}"{rotation}/>"#,
            (width.min(height) * 0.08).max(1.0),
            shape.fill,
            shape.stroke,
            shape.stroke_width
        )),
        "ellipse" => svg.push_str(&format!(
            r#"<ellipse cx="{}" cy="{}" rx="{}" ry="{}" fill="{}" stroke="{}" stroke-width="{}"{rotation}/>"#,
            x + width / 2.0,
            y + height / 2.0,
            width / 2.0,
            height / 2.0,
            shape.fill,
            shape.stroke,
            shape.stroke_width
        )),
        "line" | "lineInv" => {
            let (x1, y1, x2, y2) = if shape.geometry == "lineInv" {
                (x, y + height, x + width, y)
            } else {
                (x, y, x + width, y + height)
            };
            svg.push_str(&format!(
                r#"<line x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}" stroke="{}" stroke-width="{}" stroke-linecap="round"{rotation}/>"#,
                shape.stroke, shape.stroke_width
            ));
        }
        "topBracket" => {
            let radius = (height * 0.12).min(width / 2.);
            let right = x + width;
            let bottom = y + height;
            svg.push_str(&format!(
                r#"<path d="M {x} {bottom} Q {x} {y} {} {y} H {} Q {right} {y} {right} {bottom}" fill="none" stroke="{}" stroke-width="{}"{rotation}/>"#,
                x + radius, right - radius, shape.stroke, shape.stroke_width
            ));
        }
        "rightBracket" => {
            let radius = (width * 0.12).min(height / 2.);
            let right = x + width;
            let bottom = y + height;
            svg.push_str(&format!(
                r#"<path d="M {x} {y} Q {right} {y} {right} {} V {} Q {right} {bottom} {x} {bottom}" fill="none" stroke="{}" stroke-width="{}"{rotation}/>"#,
                y + radius,
                bottom - radius,
                shape.stroke,
                shape.stroke_width
            ));
        }
        "leftBrace" | "rightBrace" | "bracePair" => {
            let path = brace_path(shape);
            svg.push_str(&format!(
                r#"<path d="{path}" fill="none" stroke="{}" stroke-width="{}" stroke-linecap="round" stroke-linejoin="round"{rotation}/>"#,
                shape.stroke, shape.stroke_width
            ));
        }
        other => bail!("思维导图包含暂不支持的形状：{other}"),
    }
    if !shape.lines.is_empty() {
        match serif {
            Some(serif) => serif.render_text(svg, shape)?,
            None => render_text_svg(svg, shape)?,
        }
    }
    Ok(())
}

fn render_text_svg(svg: &mut String, shape: &Shape) -> Result<()> {
    let available_width = (shape.width - shape.left_inset - shape.right_inset).max(shape.font_size);
    let available_height =
        (shape.height - shape.top_inset - shape.bottom_inset).max(shape.font_size);
    let minimum_font = (shape.font_size * 0.55).max(6.0 * EMU_PER_POINT);
    let mut font_size = shape.font_size;
    let (font_size, lines, line_height) = loop {
        let max_em = available_width / font_size * 0.92;
        let lines = shape
            .lines
            .iter()
            .flat_map(|line| wrap_line(line, max_em))
            .collect::<Vec<_>>();
        let line_height = font_size * 1.2;
        let has_unbreakable_word = shape.lines.iter().any(|line| {
            line.split_whitespace()
                .any(|word| word.chars().map(character_em).sum::<f32>() > max_em)
        });
        if (!has_unbreakable_word && lines.len() as f32 * line_height <= available_height * 1.15)
            || font_size <= minimum_font
        {
            break (font_size, lines, line_height);
        }
        font_size = (font_size * 0.9).max(minimum_font);
    };
    ensure!(
        lines.len() as f32 * line_height <= available_height * 1.15,
        "思维导图文本无法放入形状边界（{} 行，可用高度 {:.1} pt）：{}",
        lines.len(),
        available_height / EMU_PER_POINT,
        shape.lines.join(" / ")
    );
    let text_height = lines.len() as f32 * line_height;
    let first_baseline = if shape.vertical_center {
        shape.y + (shape.height - text_height) / 2.0 + font_size * 0.9
    } else {
        shape.y + shape.top_inset + font_size * 0.9
    };
    let anchor_x = match shape.align.as_str() {
        "middle" => shape.x + shape.width / 2.0,
        "end" => shape.x + shape.width - shape.right_inset,
        _ => shape.x + shape.left_inset,
    };
    svg.push_str(&format!(
        r#"<text x="{anchor_x}" y="{first_baseline}" text-anchor="{}" font-family="Noto Sans CJK SC" font-size="{}" fill="{}" font-weight="{}">"#,
        shape.align,
        font_size,
        shape.text_color,
        if shape.bold { "bold" } else { "normal" }
    ));
    for (index, line) in lines.iter().enumerate() {
        let dy = if index == 0 { 0.0 } else { line_height };
        svg.push_str(&format!(
            r#"<tspan x="{anchor_x}" dy="{dy}">{}</tspan>"#,
            xml_escape(line)
        ));
    }
    svg.push_str("</text>");
    Ok(())
}

fn wrap_line(line: &str, max_em: f32) -> Vec<String> {
    let mut output = Vec::new();
    let mut current = String::new();
    let mut width = 0.0;
    for character in line.chars() {
        let char_width = character_em(character);
        if character == ' ' && width + char_width > max_em && !current.is_empty() {
            output.push(current.trim_end().to_owned());
            current.clear();
            width = 0.0;
            continue;
        }
        if width + char_width > max_em && !current.is_empty() {
            if current.ends_with(' ') {
                output.push(current.trim_end().to_owned());
                current.clear();
                width = 0.0;
            } else if let Some(space) = current.rfind(' ') {
                let carry = current.split_off(space + 1);
                current.truncate(space);
                output.push(std::mem::take(&mut current));
                current = carry;
                width = current.chars().map(character_em).sum();
            } else {
                output.push(std::mem::take(&mut current));
                width = 0.0;
            }
        }
        if current.is_empty() && character == ' ' {
            continue;
        }
        current.push(character);
        width += char_width;
    }
    if !current.is_empty() {
        output.push(current.trim_end().to_owned());
    }
    output
}

fn character_em(character: char) -> f32 {
    match character {
        ' ' => 0.30,
        'i' | 'j' | 'l' | 'I' | '!' | '.' | ',' | ':' | ';' | '\'' | '"' | '(' | ')' => 0.30,
        'M' | 'W' | 'm' | 'w' | '@' => 0.86,
        character if character.is_ascii_uppercase() => 0.66,
        character if character.is_ascii() => 0.55,
        _ => 1.0,
    }
}

fn brace_path(shape: &Shape) -> String {
    let x = shape.x;
    let y = shape.y;
    let w = shape.width;
    let h = shape.height;
    let left = match shape.geometry.as_str() {
        "leftBrace" => true,
        "rightBrace" => false,
        _ => true,
    };
    let (a, b, middle_x) = if left {
        (x, x + w, x + w * 0.32)
    } else {
        (x + w, x, x + w * 0.68)
    };
    format!(
        "M {b} {y} C {middle_x} {y}, {middle_x} {} {a} {} C {a} {} {a} {} {a} {} C {middle_x} {} {middle_x} {} {b} {}",
        y + h * 0.35,
        y + h * 0.45,
        y + h * 0.49,
        y + h * 0.51,
        y + h * 0.55,
        y + h * 0.65,
        y + h,
        y + h
    )
}

fn container_origin(container: Node<'_, '_>) -> (f32, f32) {
    if local_name(container) != "anchor" {
        return (0.0, 0.0);
    }
    let x = child_named(container, "positionH")
        .and_then(|position| descendants_named(position, "posOffset").next())
        .and_then(|offset| offset.text())
        .and_then(|value| value.parse::<f32>().ok())
        .unwrap_or(0.0);
    let y = child_named(container, "positionV")
        .and_then(|position| descendants_named(position, "posOffset").next())
        .and_then(|offset| offset.text())
        .and_then(|value| value.parse::<f32>().ok())
        .unwrap_or(0.0);
    (x, y)
}

fn extent(node: Node<'_, '_>) -> Option<(f32, f32)> {
    let extent = node.children().find(|child| {
        local_name(*child) == "extent" && child.tag_name().namespace() == Some(WP_NS)
    })?;
    let width = attr(extent, "cx")?.parse::<f32>().ok()?;
    let height = attr(extent, "cy")?.parse::<f32>().ok()?;
    (width > 0.0 && height > 0.0).then_some((width, height))
}

fn shape_transform<'a, 'input>(node: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    let properties = descendants_named(node, "spPr").next()?;
    descendants_named(properties, "xfrm").next()
}

fn shape_extent(transform: Node<'_, '_>) -> Option<(f32, f32)> {
    let ext = descendants_named(transform, "ext").next()?;
    Some((
        attr(ext, "cx")?.parse().ok()?,
        attr(ext, "cy")?.parse().ok()?,
    ))
}

fn attr_num(node: Node<'_, '_>, name: &str) -> Result<f32> {
    attr(node, name)
        .context("思维导图坐标缺失")?
        .parse::<f32>()
        .context("思维导图坐标格式有误")
}

fn paragraph_text(paragraph: Node<'_, '_>) -> String {
    let mut output = String::new();
    for node in paragraph.descendants() {
        if node.tag_name().namespace() != Some(W_NS) {
            continue;
        }
        match local_name(node) {
            "t" => output.push_str(node.text().unwrap_or("")),
            "tab" => output.push(' '),
            "br" | "cr" => output.push('\n'),
            _ => {}
        }
    }
    output.trim().to_owned()
}

fn color(node: Node<'_, '_>) -> String {
    if local_name(node) == "noFill" {
        return "none".to_owned();
    }
    let Some(paint) = (if matches!(local_name(node), "solidFill" | "lnRef") {
        Some(node)
    } else {
        node.children().find(|child| {
            child.is_element() && matches!(local_name(*child), "solidFill" | "noFill")
        })
    }) else {
        return "none".to_owned();
    };
    if local_name(paint) == "noFill" {
        return "none".to_owned();
    }
    descendants_named(paint, "srgbClr")
        .next()
        .and_then(|color| attr(color, "val"))
        .map(|value| format!("#{value}"))
        .or_else(|| {
            descendants_named(paint, "prstClr")
                .next()
                .and_then(|color| attr(color, "val"))
                .map(word_color)
        })
        .or_else(|| {
            descendants_named(paint, "schemeClr")
                .next()
                .and_then(|color| attr(color, "val"))
                .map(|value| match value {
                    "lt1" | "bg1" => "white".to_owned(),
                    "dk1" | "tx1" => "black".to_owned(),
                    "accent1" => "#4472C4".to_owned(),
                    "accent2" => "#ED7D31".to_owned(),
                    "accent3" => "#A5A5A5".to_owned(),
                    "accent4" => "#FFC000".to_owned(),
                    "accent5" => "#5B9BD5".to_owned(),
                    "accent6" => "#70AD47".to_owned(),
                    _ => "black".to_owned(),
                })
        })
        .unwrap_or_else(|| "none".to_owned())
}

fn word_color(value: &str) -> String {
    match value {
        "auto" | "000000" | "black" => "black".to_owned(),
        "FFFFFF" | "ffffff" | "white" => "white".to_owned(),
        "red" => "#FF0000".to_owned(),
        "blue" => "#0000FF".to_owned(),
        "green" => "#008000".to_owned(),
        value if value.len() == 6 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
            format!("#{value}")
        }
        _ => "black".to_owned(),
    }
}

fn has_no_fill(node: Node<'_, '_>) -> bool {
    descendants_named(node, "noFill").next().is_some()
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn is_container(node: Node<'_, '_>) -> bool {
    node.tag_name().namespace() == Some(WP_NS) && matches!(local_name(node), "anchor" | "inline")
}

fn is_group(node: Node<'_, '_>) -> bool {
    node.tag_name().namespace() == Some(WPG_NS) && local_name(node) == "grpSp"
}

fn is_shape(node: Node<'_, '_>) -> bool {
    matches!(node.tag_name().namespace(), Some(WPS_NS) | Some(WPG_NS))
        && matches!(local_name(node), "wsp" | "cxnSp")
}

fn nearest_container<'a, 'input>(node: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    node.ancestors().find(|ancestor| is_container(*ancestor))
}

fn nearest_group<'a, 'input>(node: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    node.ancestors().find(|ancestor| is_group(*ancestor))
}

fn in_fallback(node: Node<'_, '_>) -> bool {
    node.ancestors()
        .any(|ancestor| local_name(ancestor) == "Fallback")
}

fn local_name<'input>(node: Node<'_, 'input>) -> &'input str {
    node.tag_name().name()
}

fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attribute| attribute.name() == name)
        .map(|attribute| attribute.value())
}

fn child_named<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    node.children()
        .find(|child| child.is_element() && local_name(*child) == name)
}

fn descendants_named<'a, 'input>(
    node: Node<'a, 'input>,
    name: &'a str,
) -> impl Iterator<Item = Node<'a, 'input>> + 'a {
    node.descendants()
        .filter(move |child| child.is_element() && local_name(*child) == name)
}

pub(super) fn combine_vertical(images: &[Vec<u8>]) -> Option<Vec<u8>> {
    const MAX_COMBINED_HEIGHT: u32 = 16_000;
    if images.is_empty() {
        return None;
    }
    if images.len() == 1 {
        return Some(images[0].clone());
    }
    let decoded = images
        .iter()
        .map(|bytes| {
            let image = image::load_from_memory(bytes).ok()?.into_rgba8();
            (image.width() > 0 && image.height() > 0).then_some(image)
        })
        .collect::<Option<Vec<_>>>()?;
    let gap = 28_u32;
    let total_gap = gap.saturating_mul(u32::try_from(decoded.len().saturating_sub(1)).ok()?);
    let mut canvas_height = total_gap;
    let mut resized = Vec::with_capacity(decoded.len());
    for image in decoded {
        let target_height = if image.width() == OUTPUT_WIDTH {
            image.height()
        } else {
            let scaled = (f64::from(image.height()) * f64::from(OUTPUT_WIDTH)
                / f64::from(image.width()))
            .round();
            if !scaled.is_finite() || scaled > f64::from(MAX_COMBINED_HEIGHT) {
                return None;
            }
            (scaled as u32).max(1)
        };
        canvas_height = canvas_height.saturating_add(target_height);
        if canvas_height > MAX_COMBINED_HEIGHT {
            return None;
        }
        let image = if image.width() == OUTPUT_WIDTH {
            image
        } else {
            image::imageops::resize(
                &image,
                OUTPUT_WIDTH,
                target_height,
                image::imageops::FilterType::Lanczos3,
            )
        };
        resized.push(image);
    }
    if canvas_height == 0 {
        return None;
    }
    let mut canvas = RgbaImage::from_pixel(OUTPUT_WIDTH, canvas_height, Rgba([255; 4]));
    let mut y = 0_i64;
    for image in resized {
        let height = image.height();
        image::imageops::overlay(&mut canvas, &image, 0, y);
        y = y
            .saturating_add(i64::from(height))
            .saturating_add(i64::from(gap));
    }
    if canvas_height > MAX_OUTPUT_HEIGHT {
        let scale = MAX_OUTPUT_HEIGHT as f32 / canvas_height as f32;
        let width = (OUTPUT_WIDTH as f32 * scale).round().max(1.0) as u32;
        canvas = image::imageops::resize(
            &canvas,
            width,
            MAX_OUTPUT_HEIGHT,
            image::imageops::FilterType::Lanczos3,
        );
    }
    let mut cursor = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(canvas)
        .write_to(&mut cursor, image::ImageFormat::Png)
        .ok()?;
    Some(cursor.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_shape(geometry: &str) -> Shape {
        Shape {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 200.0,
            geometry: geometry.to_owned(),
            fill: "none".to_owned(),
            stroke: "black".to_owned(),
            stroke_width: 2.0,
            lines: Vec::new(),
            font_size: 11.0 * EMU_PER_POINT,
            text_color: "black".to_owned(),
            align: "start".to_owned(),
            vertical_center: false,
            rotation: 0.0,
            left_inset: 0.0,
            right_inset: 0.0,
            top_inset: 0.0,
            bottom_inset: 0.0,
            bold: false,
        }
    }

    #[test]
    fn renders_right_bracket_and_symmetric_right_brace() -> Result<()> {
        let mut svg = String::new();
        render_shape_svg(&mut svg, &test_shape("rightBracket"), None)?;
        assert!(svg.contains("<path d=\"M 10 20 Q 110 20 110 32 V 208 Q 110 220 10 220\""));

        let right_brace = brace_path(&test_shape("rightBrace"));
        assert!(
            right_brace.starts_with("M 10 20 C 78 20, 78 90 110 110 C 110 118 110 122 110 130")
        );
        Ok(())
    }

    #[test]
    fn combine_vertical_uses_resized_heights_and_caps_oversized_canvas() {
        let make_png = |width: u32, height: u32| {
            let image = RgbaImage::from_pixel(width, height, Rgba([10, 20, 30, 255]));
            let mut cursor = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(image)
                .write_to(&mut cursor, image::ImageFormat::Png)
                .unwrap();
            cursor.into_inner()
        };
        let a = make_png(900, 100);
        let b = make_png(900, 100);
        let combined = combine_vertical(&[a, b]).unwrap();
        let decoded = image::load_from_memory(&combined).unwrap();
        // Each 900x100 image scales to 1800x200, plus 28px gap => 1800x428.
        assert_eq!(decoded.width(), OUTPUT_WIDTH);
        assert_eq!(decoded.height(), 428);

        let tall = make_png(100, 1000);
        assert!(combine_vertical(&[tall.clone(), tall]).is_none());
    }
}
