use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use oxml_layout::{Rect, Transform, walk};
use rdocx_layout::{PositionedElement, SourceNodeId, WordLayoutResult, WordStory};
use roxmltree::Document as XmlDocument;
use sha2::{Digest, Sha256};
use wordtts_protocol::{
    ManuscriptReview, ReviewDocumentBlock, ReviewDocumentPage, ReviewDocumentRender,
    ReviewFigureContent,
};
use zip::ZipArchive;

use super::ExtractedImage;

pub struct ReviewPageAsset {
    pub pages: Vec<Vec<u8>>,
}

#[derive(Default)]
struct NodeLayout {
    text: String,
    fragments: BTreeMap<usize, Fragment>,
}

#[derive(Default)]
struct Fragment {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Fragment {
    fn include(&mut self, x: f32, y: f32, width: f32, height: f32) {
        if self.width <= 0.0 || self.height <= 0.0 {
            *self = Self {
                x,
                y,
                width,
                height,
            };
            return;
        }
        let right = self.x + self.width;
        let bottom = self.y + self.height;
        self.x = self.x.min(x);
        self.y = self.y.min(y);
        self.width = right.max(x + width) - self.x;
        self.height = bottom.max(y + height) - self.y;
    }
}

pub fn render(
    path: &Path,
    review: &mut ManuscriptReview,
    extracted: &[ExtractedImage],
    drawing_owners: &HashMap<Vec<usize>, u32>,
) -> Result<Option<ReviewPageAsset>> {
    let document = rdocx::Document::open(path)?;
    let (fonts, aliases) = caller_fonts(path)?;
    let font_refs = fonts
        .iter()
        .map(|(family, bytes)| (family.as_str(), bytes.as_slice()))
        .collect::<Vec<_>>();
    let alias_refs = aliases
        .iter()
        .map(|(from, to)| (from.as_str(), to.as_str()))
        .collect::<Vec<_>>();
    let layout =
        document.layout_with_fonts_aliases_and_bundled_fallback(&font_refs, &alias_refs)?;
    let images = oxml_pdf::render_all_pages(&layout.layout, 144.0);
    ensure!(
        images.len() == layout.layout.pages.len(),
        "原文页面渲染数量不一致"
    );
    let pages = render_pages(review, &layout, extracted, drawing_owners);
    ensure!(!pages.is_empty(), "原文渲染没有生成页面");
    review.render = Some(ReviewDocumentRender { pages });
    Ok(Some(ReviewPageAsset { pages: images }))
}

fn caller_fonts(path: &Path) -> Result<(Vec<(String, Vec<u8>)>, Vec<(String, String)>)> {
    let names = declared_fonts(path)?;
    let mut selected = BTreeMap::<&str, Vec<String>>::new();
    for name in names {
        if let Some(family) = font_family(&name) {
            let aliases = selected.entry(family).or_default();
            if name != family && !aliases.contains(&name) {
                aliases.push(name);
            }
        }
    }
    let mut fonts = Vec::new();
    let mut aliases = Vec::new();
    for (family, names) in selected {
        let Some(path) = font_path(family) else {
            continue;
        };
        if !path.is_file() {
            continue;
        }
        let bytes = std::fs::read(&path)
            .with_context(|| format!("无法读取原文所需字体：{}", path.display()))?;
        fonts.push((family.to_owned(), bytes));
        aliases.extend(names.into_iter().map(|name| (name, family.to_owned())));
    }
    Ok((fonts, aliases))
}

fn declared_fonts(path: &Path) -> Result<Vec<String>> {
    let mut archive = ZipArchive::new(File::open(path)?)?;
    let mut xml = String::new();
    if let Some(file) = archive.by_name("word/fontTable.xml").ok() {
        file.take(4 * 1024 * 1024).read_to_string(&mut xml)?;
    }
    if xml.is_empty() {
        return Ok(Vec::new());
    }
    let document = XmlDocument::parse(&xml)?;
    let namespace = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    Ok(document
        .descendants()
        .filter(|node| node.tag_name().name() == "font")
        .filter_map(|node| node.attribute((namespace, "name")))
        .map(str::to_owned)
        .collect())
}

fn font_family(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "times new roman" => Some("Times New Roman"),
        "arial" => Some("Arial"),
        "courier new" => Some("Courier New"),
        "tahoma" => Some("Tahoma"),
        "wingdings" => Some("Wingdings"),
        _ if name == "宋体" || lower.contains("simsun") => Some("CJK"),
        _ if name == "黑体"
            || name == "微软雅黑"
            || lower.contains("simhei")
            || lower.contains("yahei")
            || lower.contains("pingfang")
            || lower.contains("stheiti") =>
        {
            Some("CJK")
        }
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn font_path(family: &str) -> Option<PathBuf> {
    let path = match family {
        "Times New Roman" => "/System/Library/Fonts/Supplemental/Times New Roman.ttf",
        "Arial" => "/System/Library/Fonts/Supplemental/Arial.ttf",
        "Courier New" => "/System/Library/Fonts/Supplemental/Courier New.ttf",
        "Tahoma" => "/System/Library/Fonts/Supplemental/Tahoma.ttf",
        "Wingdings" => "/System/Library/Fonts/Supplemental/Wingdings.ttf",
        "CJK" => "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        "Songti" => "/System/Library/Fonts/Supplemental/Songti.ttc",
        "STHeiti" => "/System/Library/Fonts/STHeiti Medium.ttc",
        _ => return None,
    };
    Some(PathBuf::from(path))
}

#[cfg(target_os = "windows")]
fn font_path(family: &str) -> Option<PathBuf> {
    let root =
        std::env::var_os("WINDIR").map_or_else(|| PathBuf::from("C:/Windows"), PathBuf::from);
    let file = match family {
        "Times New Roman" => "times.ttf",
        "Arial" => "arial.ttf",
        "Courier New" => "cour.ttf",
        "Tahoma" => "tahoma.ttf",
        "Wingdings" => "wingding.ttf",
        "CJK" => "arialuni.ttf",
        "Songti" => "simsun.ttc",
        "STHeiti" => "simhei.ttf",
        _ => return None,
    };
    Some(root.join("Fonts").join(file))
}

#[cfg(target_os = "linux")]
fn font_path(family: &str) -> Option<PathBuf> {
    let candidates: &[&str] = match family {
        "Times New Roman" => &[
            "/usr/share/fonts/truetype/msttcorefonts/Times_New_Roman.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSerif-Regular.ttf",
        ],
        "Arial" => &[
            "/usr/share/fonts/truetype/msttcorefonts/Arial.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
        ],
        "Courier New" => &[
            "/usr/share/fonts/truetype/msttcorefonts/Courier_New.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationMono-Regular.ttf",
        ],
        "CJK" => &[
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/opentype/unifont/unifont.otf",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        ],
        "Songti" => &[
            "/usr/share/fonts/opentype/noto/NotoSerifCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        ],
        "STHeiti" => &[
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        ],
        _ => return None,
    };
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
        .or_else(|| Some(PathBuf::from(candidates[0])))
}

fn render_pages(
    review: &ManuscriptReview,
    layout: &WordLayoutResult,
    extracted: &[ExtractedImage],
    drawing_owners: &HashMap<Vec<usize>, u32>,
) -> Vec<ReviewDocumentPage> {
    let mut nodes: BTreeMap<SourceNodeId, NodeLayout> = BTreeMap::new();
    let mut drawn_images: HashMap<Vec<u8>, Vec<(usize, Rect)>> = HashMap::new();
    for (page, frame) in layout.layout.pages.iter().enumerate() {
        walk(&frame.elements, &mut |element, transform| match element {
            PositionedElement::Text(run) => collect_run(page, run, *transform, &mut nodes),
            PositionedElement::MultilingualText(run) => {
                collect_run(page, &run.legacy_projection(), *transform, &mut nodes);
            }
            PositionedElement::Image { rect, data, .. } if !extracted.is_empty() => {
                drawn_images
                    .entry(Sha256::digest(data).to_vec())
                    .or_default()
                    .push((page, transform.transform_rect_bbox(*rect)));
            }
            _ => {}
        });
    }
    let mut blocks = vec![Vec::new(); layout.layout.pages.len()];
    let path_to_paragraph: HashMap<_, _> = review
        .paragraphs
        .iter()
        .filter(|paragraph| !paragraph.source_path.is_empty())
        .map(|paragraph| (paragraph.source_path.as_slice(), paragraph.number))
        .collect();
    let mut unmatched = HashMap::<String, Option<&NodeLayout>>::new();
    let diagrams: Vec<_> = review
        .figures
        .iter()
        .filter(|figure| matches!(figure.content, ReviewFigureContent::Diagram { .. }))
        .collect();
    let mut diagram_bounds = BTreeMap::<(usize, u32, u32), Fragment>::new();
    for (id, node) in &nodes {
        let Some(path) = layout.source_node(*id) else {
            continue;
        };
        if let WordStory::TextBox {
            part_name,
            owner_children,
        } = &path.story
            && part_name.trim_start_matches('/') == "word/document.xml"
            && let Some(&owner) = (1..owner_children.len())
                .rev()
                .find_map(|len| drawing_owners.get(&owner_children[..len]))
            && let Some(diagram) = diagrams
                .iter()
                .find(|diagram| diagram.source.contains(owner))
        {
            for (&page, fragment) in &node.fragments {
                diagram_bounds
                    .entry((page, diagram.source.first, diagram.id))
                    .or_default()
                    .include(fragment.x, fragment.y, fragment.width, fragment.height);
            }
        }
        if path.story != WordStory::Document {
            continue;
        }
        if let Some(&paragraph) = path_to_paragraph.get(path.children.as_slice()) {
            for (&page, fragment) in &node.fragments {
                push_block(
                    &mut blocks[page],
                    &layout.layout.pages[page],
                    fragment,
                    paragraph,
                    None,
                );
            }
        } else if !node.text.is_empty() {
            // A paragraph outside the supported Word path shapes can still be cited if its
            // exact text uniquely identifies one rendered block.
            unmatched
                .entry(normalize(&node.text))
                .and_modify(|candidate| *candidate = None)
                .or_insert(Some(node));
        }
    }
    let mut candidates = HashMap::<String, Option<u32>>::new();
    for paragraph in review
        .paragraphs
        .iter()
        .filter(|p| p.source_path.is_empty() && !p.text.is_empty())
    {
        candidates
            .entry(normalize(&paragraph.text))
            .and_modify(|candidate| *candidate = None)
            .or_insert(Some(paragraph.number));
    }
    for (text, number) in candidates {
        if let (Some(number), Some(Some(node))) = (number, unmatched.get(&text)) {
            for (&page, fragment) in &node.fragments {
                push_block(
                    &mut blocks[page],
                    &layout.layout.pages[page],
                    fragment,
                    number,
                    None,
                );
            }
        }
    }
    let mut original_images = HashMap::<Vec<u8>, Vec<(u32, u32)>>::new();
    for image in extracted {
        if let Some(figure) = review.figures.iter().find(|figure| figure.id == image.id) {
            original_images
                .entry(Sha256::digest(&image.bytes).to_vec())
                .or_default()
                .push((figure.source.first, figure.id));
        }
    }
    for (digest, mut original) in original_images {
        let Some(mut drawn) = drawn_images
            .remove(&digest)
            .filter(|drawn| drawn.len() == original.len())
        else {
            continue;
        };
        original.sort_unstable();
        drawn.sort_by(|(page, rect), (other_page, other_rect)| {
            page.cmp(other_page)
                .then_with(|| rect.y.total_cmp(&other_rect.y))
                .then_with(|| rect.x.total_cmp(&other_rect.x))
        });
        for ((number, figure), (page, rect)) in original.into_iter().zip(drawn) {
            let fragment = Fragment {
                x: rect.x as f32,
                y: rect.y as f32,
                width: rect.width as f32,
                height: rect.height as f32,
            };
            push_block(
                &mut blocks[page],
                &layout.layout.pages[page],
                &fragment,
                number,
                Some(figure),
            );
        }
    }
    for ((page, paragraph, id), fragment) in diagram_bounds {
        push_block(
            &mut blocks[page],
            &layout.layout.pages[page],
            &fragment,
            paragraph,
            Some(id),
        );
    }
    for table in review
        .figures
        .iter()
        .filter(|figure| matches!(figure.content, ReviewFigureContent::Table { .. }))
    {
        let start = review
            .paragraphs
            .partition_point(|paragraph| paragraph.number < table.source.first);
        let Some(body_index) = review.paragraphs[start..]
            .iter()
            .take_while(|paragraph| paragraph.number <= table.source.last)
            .find_map(|paragraph| match paragraph.source_path.as_slice() {
                [body, _, _, _] if paragraph.table => Some(*body),
                _ => None,
            })
        else {
            continue;
        };
        for fragment in layout.body_layout_fragments(body_index).unwrap_or_default() {
            let page = fragment.physical_page - 1;
            let bounds = Fragment {
                x: fragment.x as f32,
                y: fragment.y as f32,
                width: fragment.width as f32,
                height: fragment.height as f32,
            };
            push_block(
                &mut blocks[page],
                &layout.layout.pages[page],
                &bounds,
                table.source.first,
                Some(table.id),
            );
        }
    }
    layout
        .layout
        .pages
        .iter()
        .enumerate()
        .map(|(index, page)| {
            blocks[index].sort_by_key(|block| (block.paragraph, block.figure_id.is_none()));
            ReviewDocumentPage {
                width: page.width as f32,
                height: page.height as f32,
                blocks: std::mem::take(&mut blocks[index]),
            }
        })
        .collect()
}

fn push_block(
    blocks: &mut Vec<ReviewDocumentBlock>,
    page: &rdocx_layout::PageFrame,
    fragment: &Fragment,
    paragraph: u32,
    figure_id: Option<u32>,
) {
    let x = (fragment.x - 2.).max(0.);
    let y = (fragment.y - 1.).max(0.);
    let limit_x = (fragment.x + fragment.width + 2.).min(page.width as f32);
    let limit_y = (fragment.y + fragment.height + 1.).min(page.height as f32);
    if limit_x > x && limit_y > y {
        blocks.push(ReviewDocumentBlock {
            paragraph,
            figure_id,
            x,
            y,
            width: limit_x - x,
            height: limit_y - y,
        });
    }
}

fn collect_run(
    page: usize,
    run: &rdocx_layout::GlyphRun,
    transform: Transform,
    nodes: &mut BTreeMap<SourceNodeId, NodeLayout>,
) {
    let Some(source) = run.source else { return };
    let rect = transform.transform_rect_bbox(Rect {
        x: run.origin.x,
        y: run.origin.y - run.font_size,
        width: run.advances.iter().sum(),
        height: run.font_size * 1.2,
    });
    let node = nodes.entry(source.node).or_default();
    node.text.push_str(&run.text);
    node.fragments.entry(page).or_default().include(
        rect.x as f32,
        rect.y as f32,
        rect.width as f32,
        rect.height as f32,
    );
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_declared_chinese_fonts_to_one_bounded_fallback() {
        for name in [
            "宋体",
            "SimSun",
            "黑体",
            "SimHei",
            "微软雅黑",
            "Microsoft YaHei",
        ] {
            assert_eq!(font_family(name), Some("CJK"), "{name}");
        }
        assert_eq!(font_family("Times New Roman"), Some("Times New Roman"));
        assert_eq!(font_family("Unknown Font"), None);
    }

    #[test]
    fn reads_only_the_documents_declared_font_names() -> Result<()> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../examples/documents/课文跟读-G7-1.docx");
        let names = declared_fonts(&path)?;
        assert!(names.iter().any(|name| name == "Times New Roman"));
        assert!(names.iter().any(|name| name == "宋体"));
        assert!(names.iter().any(|name| name == "微软雅黑"));
        Ok(())
    }
}
