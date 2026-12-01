use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Result, ensure};
use calamine::{FillPattern, HorizontalAlignment, Style};
use roxmltree::{Document, Node};
use wordtts_protocol::{ReviewCellAlignment, ReviewCellStyle, ReviewSheet};
use zip::{ZipArchive, result::ZipError};

use super::{MAX_WORKBOOK_COLUMNS, MAX_WORKBOOK_ROWS, MAX_XML_BYTES};

pub(super) fn read_layouts(path: &Path) -> Result<HashMap<String, ReviewSheet>> {
    let mut archive = ZipArchive::new(File::open(path)?)?;
    let workbook = read_xml(&mut archive, "xl/workbook.xml")?;
    let relationships = read_xml(&mut archive, "xl/_rels/workbook.xml.rels")?;
    let (Some(workbook), Some(relationships)) = (workbook.as_deref(), relationships.as_deref())
    else {
        return Ok(HashMap::new());
    };
    let relationships = Document::parse(relationships)?;
    let parts: HashMap<_, _> = relationships
        .descendants()
        .filter(|node| {
            node.has_tag_name("Relationship") && node.attribute("TargetMode") != Some("External")
        })
        .filter(|node| {
            node.attribute("Type")
                .is_some_and(|kind| kind.ends_with("/worksheet"))
        })
        .filter_map(|node| {
            let id = node.attribute("Id")?;
            let target = node.attribute("Target")?;
            let target = target.strip_prefix("/xl/").unwrap_or(target);
            if target
                .split('/')
                .any(|part| part.is_empty() || matches!(part, "." | ".."))
            {
                return None;
            }
            Some((id, format!("xl/{target}")))
        })
        .collect();
    let workbook = Document::parse(workbook)?;
    let mut layouts = HashMap::new();
    for sheet in workbook
        .descendants()
        .filter(|node| node.has_tag_name("sheet"))
    {
        let Some(name) = sheet.attribute("name") else {
            continue;
        };
        let id = sheet
            .attributes()
            .find(|attr| attr.name() == "id")
            .map(|attr| attr.value());
        if let Some(part) = id.and_then(|id| parts.get(id))
            && let Some(xml) = read_xml(&mut archive, part)?
        {
            layouts.insert(name.to_owned(), layout(name, &xml)?);
        }
    }
    Ok(layouts)
}

pub(super) fn default_layout(name: &str) -> ReviewSheet {
    ReviewSheet {
        name: name.to_owned(),
        row_count: 1,
        column_widths: Vec::new(),
        row_height: 20.0,
        custom_rows: Vec::new(),
        hidden_rows: Vec::new(),
        merged: Vec::new(),
    }
}

fn layout(name: &str, xml: &str) -> Result<ReviewSheet> {
    let document = Document::parse(xml)?;
    let root = document.root_element();
    let mut sheet = default_layout(name);
    let format = root
        .children()
        .find(|node| node.has_tag_name("sheetFormatPr"));
    let default_width = format
        .and_then(|node| size(node, "defaultColWidth"))
        .map_or(64.0, column_pixels);
    sheet.row_height = format
        .and_then(|node| size(node, "defaultRowHeight"))
        .map_or(20.0, row_pixels);
    sheet.column_widths = vec![default_width; MAX_WORKBOOK_COLUMNS as usize];
    for column in root
        .children()
        .filter(|node| node.has_tag_name("cols"))
        .flat_map(|node| node.children())
        .filter(|node| node.has_tag_name("col"))
    {
        let first = number(column, "min")
            .unwrap_or(1)
            .clamp(1, MAX_WORKBOOK_COLUMNS + 1);
        let last = number(column, "max")
            .unwrap_or(first)
            .min(MAX_WORKBOOK_COLUMNS);
        let width = if hidden(column) {
            0.0
        } else {
            size(column, "width").map_or(default_width, column_pixels)
        };
        for index in first..=last {
            sheet.column_widths[index as usize - 1] = width;
        }
    }
    for row in root
        .children()
        .filter(|node| node.has_tag_name("sheetData"))
        .flat_map(|node| node.children())
        .filter(|node| node.has_tag_name("row"))
    {
        let Some(index) = number(row, "r").filter(|index| (1..=MAX_WORKBOOK_ROWS).contains(index))
        else {
            continue;
        };
        sheet.row_count = sheet.row_count.max(index);
        if hidden(row) {
            sheet.hidden_rows.push(index);
        } else if let Some(height) = size(row, "ht") {
            sheet.custom_rows.push((index, row_pixels(height)));
        }
    }
    sheet.custom_rows.sort_unstable_by_key(|&(row, _)| row);
    sheet.hidden_rows.sort_unstable();
    Ok(sheet)
}

pub(super) fn cell_style(style: &Style) -> ReviewCellStyle {
    let alignment = style.alignment.as_ref();
    ReviewCellStyle {
        foreground: style
            .font
            .as_ref()
            .and_then(|font| font.color)
            .map(|color| color.to_argb()),
        background: style
            .fill
            .as_ref()
            .filter(|fill| fill.pattern == FillPattern::Solid)
            .and_then(|fill| fill.foreground_color)
            .map(|color| color.to_argb()),
        bold: style.font.as_ref().is_some_and(|font| font.is_bold()),
        wrap: alignment.is_some_and(|alignment| alignment.wrap_text),
        alignment: alignment.and_then(|alignment| match alignment.horizontal {
            HorizontalAlignment::Left => Some(ReviewCellAlignment::Left),
            HorizontalAlignment::Center | HorizontalAlignment::CenterContinuous => {
                Some(ReviewCellAlignment::Center)
            }
            HorizontalAlignment::Right => Some(ReviewCellAlignment::Right),
            _ => None,
        }),
    }
}

fn column_pixels(width: f32) -> f32 {
    (width * 7.0 + 5.0).round().clamp(18.0, 1600.0)
}

fn row_pixels(height: f32) -> f32 {
    (height * (4.0 / 3.0)).round().clamp(14.0, 500.0)
}

fn number(node: Node<'_, '_>, key: &str) -> Option<u32> {
    node.attribute(key)?.parse().ok()
}

fn size(node: Node<'_, '_>, key: &str) -> Option<f32> {
    node.attribute(key)?
        .parse::<f32>()
        .ok()
        .filter(|size| size.is_finite() && *size >= 0.0)
}

fn hidden(node: Node<'_, '_>) -> bool {
    matches!(node.attribute("hidden"), Some("1" | "true"))
}

fn read_xml(archive: &mut ZipArchive<File>, path: &str) -> Result<Option<String>> {
    let file = match archive.by_name(path) {
        Ok(file) => file,
        Err(ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(file.size() <= MAX_XML_BYTES, "工作表正文过大");
    let mut xml = String::new();
    file.take(MAX_XML_BYTES + 1).read_to_string(&mut xml)?;
    ensure!(xml.len() as u64 <= MAX_XML_BYTES, "工作表正文过大");
    Ok(Some(xml))
}
