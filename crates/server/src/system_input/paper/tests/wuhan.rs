use super::*;

fn wuhan_job(store: &Store) -> Result<Job> {
    let name = "武汉七上U5听说题3（26最新题型）.docx";
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/documents/regression")
        .join(name);
    let parsed = crate::source::parse(&path, name.into(), SourceFormat::Docx)?;
    parsed_paper_job(store, Uuid::new_v4(), parsed)
}

#[test]
fn wuhan_response_scoring_and_table_retelling_map() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let job = wuhan_job(&store)?;
    let review = job.manuscript.review.as_ref().context("缺少核对结构")?;
    let parts = &review.groups[0].groups;
    assert_eq!(parts.len(), 4);
    assert_eq!(job.manuscript.segments.len(), 19);
    assert!(review.issues.is_empty(), "{:?}", review.issues);

    let [first, second] = parts[1].groups.as_slice() else {
        panic!("听后应答应有两节");
    };
    assert_eq!(first.entries.len(), 5);
    assert_eq!(second.entries.len(), 5);
    assert_eq!(
        first.entries[0].response_stem().as_deref(),
        Some("★The science club. ★He can play the drum. ★He likes painting.")
    );
    assert_eq!(first.entries[0].prompt, "What club does Bill want to join?");
    assert_eq!(first.entries[4].figure_ids, [1]);
    let expected = [
        (
            "The science club.",
            "★The science club. ★He can play the drum. ★He likes painting.",
            "the science club",
            "he can play*drum||he likes painting",
            91,
            92,
        ),
        (
            "The violin.",
            "★The violin. ★The music club. ★On weekends.",
            "the violin",
            "music club||on weekends",
            99,
            100,
        ),
        (
            "Collect insects.",
            "★To the nature park. ★Collect insects. ★It's interesting.",
            "collect insects",
            "to the nature park||it's interesting",
            107,
            108,
        ),
        (
            "On Tuesday and Thursday.",
            "★Because I love singing. ★For three hours. ★On Tuesday and Thursday.",
            "on Tuesday and Thursday",
            "because I love singing||for three hours",
            115,
            116,
        ),
        (
            "The nature club",
            "★The sports club. ★The nature club. ★The art club.",
            "the nature club",
            "sports||art",
            124,
            125,
        ),
    ];
    let correct = [0_usize, 0, 1, 2, 1];
    for (i, (entry, (answer, stem, expected_keyword, wrong, keyword_paragraph, wrong_paragraph))) in
        first.entries.iter().zip(expected).enumerate()
    {
        assert_eq!(entry.number, Some(11 + i as u16));
        assert_eq!(entry.score, Some(1.0));
        assert_eq!(entry.answer_seconds, Some(5));
        assert_eq!(entry.response_stem().as_deref(), Some(stem));
        assert_eq!(
            entry
                .options
                .iter()
                .map(|option| option.label.as_str())
                .collect::<Vec<_>>(),
            ["A", "B", "C"]
        );
        assert_eq!(
            entry.options.iter().position(|option| option.correct),
            Some(correct[i])
        );
        assert_eq!(entry.answers, [answer]);
        let keyword = entry.scoring.keyword.as_ref().unwrap();
        assert_eq!(keyword.text, expected_keyword);
        assert_eq!(keyword.source, SourceSpan::paragraph(keyword_paragraph));
        let rejected = entry.scoring.wrong_answer.as_ref().unwrap();
        assert_eq!(rejected.text, wrong);
        assert_eq!(rejected.source, SourceSpan::paragraph(wrong_paragraph));
        assert_eq!(job.manuscript.segments[7 + i].text, entry.prompt);
    }
    assert_eq!(first.entries[4].options[1].text, "The nature club.");
    let expected = [
        ("piano", 9),
        ("park", 21),
        ("every Tuesday*Friday afternoon", 6),
        ("discovering new things||exploring new things", 18),
        ("loves*act out*stories||likes*act out*stories", 18),
    ];
    for (i, (entry, (expected_keyword, count))) in second.entries.iter().zip(expected).enumerate() {
        assert_eq!(entry.number, Some(16 + i as u16));
        assert_eq!(entry.score, Some(1.0));
        assert_eq!(entry.answer_seconds, Some(5));
        assert_eq!(entry.answers.len(), count);
        assert_eq!(
            entry.scoring.keyword.as_ref().unwrap().text,
            expected_keyword
        );
        assert!(entry.scoring.wrong_answer.is_none());
        assert!(entry.response_stem().is_none());
    }

    let imitation = &parts[2].entries[0];
    assert_eq!(imitation.number, Some(21));
    assert_eq!(imitation.materials[0].segment_id, 18);
    assert!(imitation.figure_ids.is_empty());
    let passage = &job.manuscript.segments[17].text;
    assert!(passage.starts_with("Hello everyone! Welcome to our Fun Clubs Day."));
    assert_eq!(imitation.answers, [passage.as_str()]);

    let entry = &parts[3].entries[0];
    assert_eq!(entry.number, Some(22));
    assert_eq!(entry.prompt, "There are many fun clubs at Kevin's school.");
    assert_eq!(entry.answers.len(), 16);
    assert_eq!(entry.figure_ids, [3]);
    let figure = review
        .figures
        .iter()
        .find(|figure| figure.id == 3)
        .context("缺少转述题导图")?;
    let ReviewFigureContent::Table { rows } = &figure.content else {
        panic!("转述题导图应为表格");
    };
    assert_eq!(
        rows,
        &vec![
            vec!["Activities in Cooking Club".to_owned()],
            vec!["Where", "When", "What", "How"]
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>(),
            vec![
                "in the school dining hall",
                "every Wednesday afternoon",
                "learn to make noodles and fruit salad; take the food home and share it with his family",
                "have a wonderful time",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        ]
    );

    let raw = fs::read(figure_path(&store, &job, 3, false, None, None)?)?;
    let raw_map = image::load_from_memory(&raw)?.into_rgb8();
    assert!(
        raw_map.height() > 220,
        "导图跨页部分未拼接完整：{:?}",
        raw_map.dimensions()
    );
    let raw_dark = |x, y| {
        let [r, g, b] = raw_map.get_pixel(x, y).0;
        u32::from(r) + u32::from(g) + u32::from(b) < 450
    };
    let bottom_ink = (200..raw_map.height())
        .flat_map(|y| (0..raw_map.width()).map(move |x| (x, y)))
        .filter(|&(x, y)| raw_dark(x, y))
        .count();
    assert!(bottom_ink > 1000, "导图下方内容格缺失");
    let raw_blue = |x, y| {
        let [r, _, b] = raw_map.get_pixel(x, y).0;
        b.saturating_sub(r) > 70
    };
    let connectors = (0..raw_map.height())
        .flat_map(|y| (0..raw_map.width()).map(move |x| (x, y)))
        .filter(|&(x, y)| raw_blue(x, y))
        .count();
    assert!(connectors > 100, "导图连线缺失");
    for y in raw_map.height() - 2..raw_map.height() {
        assert!(
            (0..raw_map.width()).all(|x| raw_map.get_pixel(x, y).0[..3]
                .iter()
                .all(|channel| *channel > 240)),
            "导图截图底部混入正文"
        );
    }
    let preview = fs::read(preview_figure_path(&store, &job, 3)?)?;
    let upload = fs::read(figure_path(&store, &job, 3, true, None, None)?)?;
    assert_eq!(preview, upload);
    let map = image::load_from_memory(&preview)?.into_rgb8();
    assert_eq!(map.dimensions(), (1800, 800));
    let lower_ink = (480..720)
        .flat_map(|y| (0..map.width()).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let [r, g, b] = map.get_pixel(x, y).0;
            u32::from(r) + u32::from(g) + u32::from(b) < 720
        })
        .count();
    assert!(lower_ink > 1000, "1800×800 导图缺少下方内容行");
    let prompt_map = fs::read(figure_path(
        &store,
        &job,
        3,
        true,
        Some(3),
        Some("现在你有15秒钟的时间阅读思维导图。"),
    )?)?;
    assert_eq!(
        image::load_from_memory(&prompt_map)?
            .into_rgb8()
            .dimensions(),
        (1800, 800)
    );
    Ok(())
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn wuhan_response_fills_all_ten_cards_and_verifies_scoring() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let job = wuhan_job(&store)?;
    let group = &job.manuscript.review.as_ref().unwrap().groups[0].groups[1];
    let (address, stop, fixture) =
        serve_fixture(response_fixture_page(ResponseFixture::Continuous))?;
    let mut browser = Browser::open_headless(
        &directory.path().join("browser"),
        &format!("http://{address}/"),
    )?;
    let result = (|| -> Result<()> {
        let mut page = browser.page();
        page.wait_for_text_timeout("第11题(录音题)", Duration::from_secs(10))?;
        fill_group(&mut page, &store, &job, group)?;
        verify_saved_groups(&mut page, &job, group)?;
        let map =
            &job.manuscript.review.as_ref().unwrap().groups[0].groups[3].entries[0].figure_ids;
        page.eval(r#"document.body.insertAdjacentHTML('beforeend', `<div id="retelling"><div class="contentImgBorder">
            <input type="file" accept="image/png" onchange="this.nextElementSibling.src=window.URL.createObjectURL(this.files[0])"><img>
        </div></div>`)"#)?;
        let scope = "document.getElementById('retelling')";
        fill_figure_fields(&mut page, &store, &job, map, scope, "22", true)?;
        let dimensions = page.eval("document.querySelector('#retelling img').decode().then(() => {const img = document.querySelector('#retelling img'); return [img.naturalWidth,img.naturalHeight];})")?;
        assert_eq!(dimensions, json!([1800, 800]));
        let actual = page.eval(r#"['s1c1-prompt', 's1c1-a1', 's1c1-keyword', 's1c1-wrong', 's1c5-prompt', 's2c2-keyword', 's2c3-keyword', 's2c5-wrong'].map(id => {
            const field = document.getElementById(id);
            return field.value ?? field.textContent;
        })"#)?;
        assert_eq!(
            actual,
            json!([
                "★The science club. ★He can play the drum. ★He likes painting.",
                "The science club.",
                "the science club",
                "he can play*drum||he likes painting",
                "★The sports club. ★The nature club. ★The art club.",
                "park",
                "every Tuesday*Friday afternoon",
                ""
            ])
        );
        let image = page.eval(
            "document.querySelector('#s1c5 .contentImgBorder img')?.getAttribute('src') || null",
        )?;
        assert!(
            image.as_str().is_some_and(|src| !src.is_empty()),
            "第15题配图未上传"
        );
        page.fill_expression("document.getElementById('s2c2-keyword')", "par")?;
        let error = verify_saved_groups(&mut page, &job, group).expect_err("应发现关键词被截断");
        assert!(format!("{error:#}").contains("关键词"), "{error:#}");
        page.fill_expression("document.getElementById('s2c2-keyword')", "park")?;
        page.fill_expression("document.getElementById('s1c1-wrong')", "")?;
        let error = verify_saved_groups(&mut page, &job, group).expect_err("应发现错误回答被清空");
        assert!(format!("{error:#}").contains("错误回答"), "{error:#}");
        Ok(())
    })();
    let _ = browser.close();
    stop.store(true, Ordering::Relaxed);
    fixture.join().unwrap()?;
    result
}
