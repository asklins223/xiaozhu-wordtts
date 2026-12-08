use super::super::retelling_prompt_image;
use image::{Rgba, RgbaImage};
use std::path::Path;
use wordtts_protocol::{ReviewEntry, ReviewFigureContent, ReviewGroup, SourceFormat};

#[test]
fn prompt_and_map_fit_wide_and_portrait_images_without_cropping() -> anyhow::Result<()> {
    let cue = RgbaImage::from_pixel(2000, 300, Rgba([240, 0, 0, 255]));
    for (width, height) in [(3000, 400), (500, 1500)] {
        let map = RgbaImage::from_pixel(width, height, Rgba([0, 0, 240, 255]));
        let screenshot = retelling_prompt_image(&cue, &map)?;

        assert_eq!(screenshot.dimensions(), (1800, 800));
        assert_eq!(screenshot.get_pixel(900, 20).0, [240, 0, 0, 255]);
        assert_eq!(screenshot.get_pixel(900, 400).0, [0, 0, 240, 255]);
        assert_eq!(screenshot.get_pixel(0, 50).0, [255, 255, 255, 255]);
        assert_eq!(screenshot.get_pixel(0, 799).0, [255, 255, 255, 255]);
    }
    Ok(())
}

#[test]
fn final_foshan_prompt_screenshot_uses_the_real_cue_and_full_map() -> anyhow::Result<()> {
    fn retelling<'a>(groups: &'a [ReviewGroup]) -> Option<&'a ReviewEntry> {
        groups.iter().find_map(|group| {
            if group.title == "信息转述" {
                group.entries.first()
            } else {
                retelling(&group.groups)
            }
        })
    }

    let filename = "佛山七上U6（综合）(1).docx";
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/documents")
        .join(filename);
    let parsed = crate::source::parse(&path, filename.to_owned(), SourceFormat::Docx)?;
    let review = parsed.manuscript.review.as_ref().expect("试卷 review");
    let entry = retelling(&review.groups).expect("信息转述题");
    let map_figure = entry
        .figure_ids
        .iter()
        .filter_map(|id| review.figures.iter().find(|figure| figure.id == *id))
        .find(|figure| matches!(&figure.content, ReviewFigureContent::Diagram { .. }))
        .expect("导图 figure");
    let cue_figure = entry
        .figure_ids
        .iter()
        .filter_map(|id| review.figures.iter().find(|figure| figure.id == *id))
        .find(|figure| matches!(&figure.content, ReviewFigureContent::ParagraphRange))
        .expect("提示语 figure");
    let (page_index, page, blocks) = review
        .render
        .as_ref()
        .expect("原文版面")
        .pages
        .iter()
        .enumerate()
        .find_map(|(index, page)| {
            let blocks = page
                .blocks
                .iter()
                .filter(|block| cue_figure.source.contains(block.paragraph))
                .collect::<Vec<_>>();
            (!blocks.is_empty()).then_some((index, page, blocks))
        })
        .expect("阅图提示原文位置");
    let page_image = image::load_from_memory(
        parsed
            .pages
            .as_ref()
            .expect("原文页图")
            .pages
            .get(page_index)
            .expect("提示语所在页"),
    )?
    .into_rgba8();
    let left = blocks
        .iter()
        .map(|block| block.x)
        .fold(f32::INFINITY, f32::min);
    let top = blocks
        .iter()
        .map(|block| block.y)
        .fold(f32::INFINITY, f32::min);
    let right = blocks
        .iter()
        .map(|block| block.x + block.width)
        .fold(f32::NEG_INFINITY, f32::max);
    let bottom = blocks
        .iter()
        .map(|block| block.y + block.height)
        .fold(f32::NEG_INFINITY, f32::max);
    let scale_x = page_image.width() as f32 / page.width;
    let scale_y = page_image.height() as f32 / page.height;
    let x = ((left - 4.0).max(0.0) * scale_x).floor() as u32;
    let y = ((top - 4.0).max(0.0) * scale_y).floor() as u32;
    let right = ((right + 4.0).min(page.width) * scale_x).ceil() as u32;
    let bottom = ((bottom + 4.0).min(page.height) * scale_y).ceil() as u32;
    let cue = image::imageops::crop_imm(&page_image, x, y, right - x, bottom - y).to_image();
    let map = image::load_from_memory(
        &parsed
            .images
            .iter()
            .find(|image| image.id == map_figure.id)
            .expect("最终导图 PNG")
            .bytes,
    )?
    .into_rgba8();
    let screenshot = retelling_prompt_image(&cue, &map)?;
    assert_eq!(screenshot.dimensions(), (1800, 800));
    assert!(
        nonwhite_pixels(&screenshot, 0, 96) > 100,
        "缺少顶部阅图提示"
    );
    assert!(
        nonwhite_pixels(&screenshot, 96, 800) > 10_000,
        "缺少完整思维导图"
    );
    assert!(screenshot.get_pixel(0, 799).0[0] > 245, "导图超出画布底部");

    if let Some(directory) = std::env::var_os("WORDTTS_DRAWING_AUDIT_DIR") {
        std::fs::create_dir_all(&directory)?;
        screenshot.save(Path::new(&directory).join("佛山七上U6-最终首图.png"))?;
    }
    Ok(())
}

fn nonwhite_pixels(image: &RgbaImage, top: u32, bottom: u32) -> usize {
    image
        .enumerate_pixels()
        .filter(|(x, y, pixel)| {
            *y >= top
                && *y < bottom
                && *x > 4
                && *x < image.width() - 4
                && pixel.0[..3].iter().any(|channel| *channel < 245)
        })
        .count()
}
