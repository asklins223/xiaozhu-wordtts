use super::*;
use crate::system_input::tests::parsed_job;

#[test]
fn information_choice_layout_only_affects_the_option_line() {
    let entry = ReviewEntry {
        prompt: "Which part of the bird was hurt?".into(),
        options: vec![
            ReviewOption {
                label: "A".into(),
                text: "A wing.".into(),
                correct: true,
            },
            ReviewOption {
                label: "B".into(),
                text: "A leg.".into(),
                correct: false,
            },
        ],
        ..Default::default()
    };

    assert_eq!(
        section_card_prompt("听选信息", &entry, ChoiceLayout::Inline),
        "Which part of the bird was hurt? (A wing. / A leg.)"
    );
    assert_eq!(
        section_card_prompt("听选信息", &entry, ChoiceLayout::NextLine),
        "Which part of the bird was hurt?\n(A wing. / A leg.)"
    );
    assert_eq!(
        section_card_prompt("听后选择", &entry, ChoiceLayout::NextLine),
        "Which part of the bird was hurt?"
    );
    let mut combined = entry;
    combined.prompt = "(W) Which part of the bird was hurt? (A wing. / A leg.)".into();
    let split = section_card_prompt("听选信息", &combined, ChoiceLayout::NextLine);
    assert_eq!(
        split,
        "Which part of the bird was hurt?\n(A wing. / A leg.)"
    );
    combined.prompt = split.clone();
    assert_eq!(
        section_card_prompt("听选信息", &combined, ChoiceLayout::NextLine),
        split
    );
    combined.prompt.clear();
    assert_eq!(
        section_card_prompt("听选信息", &combined, ChoiceLayout::NextLine),
        "(A wing. / A leg.)"
    );
}

#[test]
fn waiyan_paper_splits_all_six_choices_without_changing_prompt_audio() -> Result<()> {
    let job = parsed_job("佛山外研八上U6（综合）.docx")?;
    let section = &job.manuscript.review.as_ref().unwrap().groups[0].groups[1];
    let layout = ChoiceLayout::for_paper(&job, &test_paper_config(), &section.title);
    let choices = &section.groups[0];
    assert_eq!(choices.entries.len(), 6);
    assert_eq!(
        section_card_prompt(&choices.title, &choices.entries[0], layout),
        "How old is Julie now?\n(Five. / Ten. / Fifteen.)"
    );
    for entry in &choices.entries {
        let prompt = section_card_prompt(&choices.title, entry, layout);
        let (stem, options) = prompt.split_once('\n').context("选项应另起一行")?;
        assert_eq!(stem, entry.prompt);
        assert_eq!(options.lines().count(), 1);
        let audio = entry
            .materials
            .iter()
            .find(|item| item.is_prompt_audio())
            .unwrap();
        let segment = job
            .manuscript
            .segments
            .iter()
            .find(|segment| segment.id == audio.segment_id)
            .unwrap();
        assert_eq!(segment.text, stem);
    }
    let answers = &section.groups[1];
    for entry in &answers.entries {
        assert_eq!(
            section_card_prompt(&answers.title, entry, layout),
            entry.prompt
        );
    }
    Ok(())
}

#[test]
fn only_an_unambiguous_waiyan_edition_moves_choices() -> Result<()> {
    use ChoiceLayout::{Inline, NextLine};

    let mut job = parsed_job("7上-U2-信息获取.docx")?;
    let mut target = test_paper_config();
    for (file, title, name, template, expected) in [
        ("专项", "信息获取", "专项", "通用", Inline),
        ("外研八上", "信息获取", "专项", "通用", NextLine),
        ("专项", "外研八上", "专项", "通用", NextLine),
        ("专项", "信息获取", "外研八上", "通用", NextLine),
        ("专项", "信息获取", "专项", "外研版", NextLine),
        ("人教八上", "信息获取", "专项", "人教版", Inline),
        ("人教八上", "信息获取", "专项", "外研版", Inline),
        ("外研八上", "信息获取", "专项", "人教版", Inline),
    ] {
        job.manuscript.filename = format!("{file}.docx");
        job.manuscript.title = title.into();
        target.name = name.into();
        target.template_name = template.into();
        assert_eq!(
            ChoiceLayout::for_paper(&job, &target, "信息获取"),
            expected,
            "{file} / {title} / {name} / {template}"
        );
    }
    Ok(())
}
