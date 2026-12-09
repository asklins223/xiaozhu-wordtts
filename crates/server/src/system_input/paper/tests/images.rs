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
        assert_eq!(screenshot.get_pixel(80, 20).0, [240, 0, 0, 255]);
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
    let (map_page_index, map_page, map_block) = review
        .render
        .as_ref()
        .expect("原文版面")
        .pages
        .iter()
        .enumerate()
        .find_map(|(index, page)| {
            page.blocks
                .iter()
                .find(|block| block.figure_id == Some(map_figure.id))
                .map(|block| (index, page, block))
        })
        .expect("原文版面没有思维导图定位区域");
    let rendered_page = image::load_from_memory(
        parsed
            .pages
            .as_ref()
            .expect("原文页图")
            .pages
            .get(map_page_index)
            .expect("导图所在原文页"),
    )?
    .into_rgba8();
    let page_scale = rendered_page.width() as f32 / map_page.width;
    assert!(
        (rendered_page.height() as f32 / page_scale - map_page.height).abs() < 1.5,
        "原文页画布未为思维导图留出完整高度"
    );
    let map_x = (map_block.x * page_scale).floor().max(0.0) as u32;
    let map_y = (map_block.y * page_scale).floor().max(0.0) as u32;
    let map_right = ((map_block.x + map_block.width) * page_scale)
        .ceil()
        .min(rendered_page.width() as f32) as u32;
    let map_bottom = ((map_block.y + map_block.height) * page_scale)
        .ceil()
        .min(rendered_page.height() as f32) as u32;
    assert!(
        rendered_page
            .enumerate_pixels()
            .filter(|(x, y, pixel)| {
                *x >= map_x
                    && *x < map_right
                    && *y >= map_y
                    && *y < map_bottom
                    && pixel.0[..3].iter().any(|channel| *channel < 245)
            })
            .count()
            > 1000,
        "原文页思维导图区域没有绘制内容"
    );
    let cue_text = entry
        .materials
        .iter()
        .filter_map(|material| {
            parsed
                .manuscript
                .segments
                .iter()
                .find(|segment| segment.id == material.segment_id)
        })
        .find(|segment| {
            segment
                .filename_stem
                .as_deref()
                .is_some_and(|stem| stem.starts_with("信息转述阅图提示-"))
        })
        .expect("阅图提示录音稿")
        .text
        .as_str();
    let cue = image::load_from_memory(&crate::source::render_cue_image(cue_text)?)?.into_rgba8();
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
        rendered_page.save(Path::new(&directory).join("佛山七上U6-原文导图页.png"))?;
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
